use super::*;
use crate::process::{ManagedChild, ProcessJob, exec_managed, hidden, isolate_stdio};
use std::{
    ffi::OsStr,
    io::{Read, Write},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};

const POLL: Duration = Duration::from_millis(100);
const STOP_TIMEOUT: Duration = Duration::from_secs(150);

#[derive(Serialize, Deserialize)]
struct Launch {
    state_dir: PathBuf,
    instance: Instance,
    receipt: PathBuf,
    web: Option<PathBuf>,
    initialize: bool,
    open_browser: bool,
    vi: bool,
}

#[derive(Serialize, Deserialize)]
struct Reply {
    id: String,
    error: Option<String>,
}

pub(crate) fn private_command() -> Option<Result<()>> {
    let mut args = std::env::args_os().skip(1);
    let action = args.next()?;
    let handler = match action.to_str()? {
        "__managed-exec" => exec_managed,
        "__runtime-owner" => supervise,
        _ => return None,
    };
    Some((|| {
        let path = PathBuf::from(args.next().context("Missing managed invocation path")?);
        if args.next().is_some() || !path.is_absolute() {
            bail!("Invalid managed invocation path");
        }
        handler(&path)
    })())
}

pub(super) fn start(
    workspace: &Workspace,
    state: &State,
    args: &ArgMatches,
    target: Target,
    dev: bool,
    open_browser: bool,
) -> Result<Value> {
    let _lock = state.lock()?;
    let prior = read_instance(state)?;
    if let Some(prior) = &prior {
        if let Some(owner) = &prior.managed {
            if owner.workspace != workspace.root || prior.target != target {
                bail!(
                    "This profile belongs to another workspace or launch target. Use the original workspace and profile to stop it."
                );
            }
        } else if prior.supervisor.active()? || browser_active(prior)? {
            bail!("{}", message(localization::RUNTIME_ALREADY_OWNED));
        } else {
            reconcile_exited(state, prior, ownership::windows_boot_time)?;
        }
    }
    let candidate = build::candidate(workspace, state, args.get_one("receipt"))?;
    let data = state.dir.join("data");
    let initialize = args.get_flag("initialize-db");
    if !data.join("cirnet.db").is_file() && !initialize {
        bail!(
            "{} {}. {}",
            message(localization::SQLITE_MISSING),
            data.display(),
            message(localization::SQLITE_INITIALIZE)
        );
    }
    let web = dev
        .then(|| workspace.require(Repo::Interface))
        .transpose()?;
    if let Some(prior) = prior.filter(|prior| prior.managed.is_some()) {
        stop(state, &prior, true)?;
    }
    verify_ports(&runtime_ports(&state.profile, dev))?;
    let log_dir = build::output_dir(&state.dir.join("logs"), "runtime")?;
    let (fingerprint, launcher_hash, remote_hash) = runtime_identity(&candidate)?;
    let invocation = log_dir.join("launch.json");
    let mut command = Command::new(std::env::current_exe()?);
    let supervisor_log = File::options()
        .write(true)
        .create_new(true)
        .open(log_dir.join("owner.log"))?;
    isolate_stdio()?;
    hidden(
        command
            .arg("__runtime-owner")
            .arg(&invocation)
            .env_remove("CNL_TUI_REPORT")
            .stdin(Stdio::piped())
            .stdout(supervisor_log.try_clone()?)
            .stderr(supervisor_log),
    );
    let mut owner = command
        .spawn()
        .context("Could not start the detached CNL runtime owner")?;
    let mut gate = owner.stdin.take().expect("piped owner handshake");
    let identity = Process::identify(owner.id())?;
    let session = log_dir
        .file_name()
        .and_then(OsStr::to_str)
        .context("Invalid runtime session directory")?
        .to_owned();
    let launch = Launch {
        state_dir: state.dir.clone(),
        instance: Instance {
            profile: state.profile.clone(),
            bundle: candidate.directory,
            digest: candidate.manifest_sha256,
            launcher_hash,
            remote_hash,
            fingerprint,
            log_dir: log_dir.clone(),
            supervisor: identity.clone(),
            browser_server: None,
            dev,
            target,
            native_stopped: false,
            native_run_id: None,
            managed: Some(Managed {
                owner: identity,
                workspace: workspace.root.clone(),
                session,
                browser_opened: open_browser,
            }),
        },
        receipt: candidate.receipt,
        web,
        initialize,
        open_browser,
        vi: localization::requested_language(std::env::args_os()),
    };
    write_json(&invocation, &launch)?;
    write_json(&record_path(state), &launch.instance)?;
    gate.write_all(b"s")?;
    let deadline = Instant::now() + Duration::from_secs(600);
    let ready = log_dir.join("startup.json");
    loop {
        if let Some(result) = read_json::<Value>(&ready)? {
            if let Some(error) = result["error"].as_str() {
                bail!(
                    "{error}\n{} {}",
                    message(localization::RUNTIME_START_FAILED),
                    log_dir.display()
                );
            }
            gate.write_all(b"a")?;
            if open_browser {
                open_url(&url(&launch.instance));
            }
            return Ok(result);
        }
        if owner.try_wait()?.is_some() || Instant::now() >= deadline {
            bail!(
                "CNL runtime startup did not complete. Inspect {}",
                log_dir.display()
            );
        }
        thread::sleep(POLL);
    }
}

pub(super) fn stop(state: &State, instance: &Instance, replace: bool) -> Result<()> {
    let owner = checked_owner(state, instance)?;
    if owner.owner.active()? {
        if replace && !instance.dev && owner.browser_opened {
            bail!(
                "A packaged Interface session opened in the default browser. Save your work and stop that profile with cnl stop --desktop interface before starting it again."
            );
        }
        let id = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        );
        let request = instance.log_dir.join("stop-request.json");
        write_json(&request, &json!({"id":id, "replace":replace}))?;
        let deadline = Instant::now() + STOP_TIMEOUT;
        while owner.owner.active()? {
            if let Some(reply) = read_json::<Reply>(&instance.log_dir.join("stop-reply.json"))?
                && reply.id == id
                && let Some(error) = reply.error
            {
                bail!("{error}");
            }
            if Instant::now() >= deadline {
                bail!(
                    "The previous Interface session did not stop. Save your work, close its tabs and inspect {}",
                    instance.log_dir.display()
                );
            }
            thread::sleep(POLL);
        }
    }
    // Read again after the owner exits. The stopping owner may have recorded
    // the last native run ID or its clean shutdown just before it exited.
    let current = read_instance(state)?.context("Managed runtime record disappeared")?;
    if checked_owner(state, &current)?.session != owner.session {
        bail!("The managed runtime record changed during shutdown");
    }
    reconcile_exited(state, &current, ownership::windows_boot_time)
}

pub(super) fn checked_owner<'a>(state: &State, instance: &'a Instance) -> Result<&'a Managed> {
    let owner = instance
        .managed
        .as_ref()
        .context("Missing CNL process ownership record")?;
    if instance.log_dir != state.dir.join("logs").join(&owner.session)
        || !owner.session.starts_with("runtime-")
        || !owner
            .session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || crate::workspace::canonical(&instance.log_dir)? != instance.log_dir
    {
        bail!("Invalid CNL runtime session directory. Inspect the profile record before retrying.");
    }
    Ok(owner)
}

pub(super) fn released(state: &State, instance: &Instance) -> Result<bool> {
    if instance.managed.is_none() {
        return Ok(false);
    }
    let owner = checked_owner(state, instance)?;
    if owner.owner.active()? {
        bail!("The CNL runtime owner is still active");
    }
    ProcessJob::verify_released(&owner.session)?;
    Ok(true)
}

fn supervise(invocation: &Path) -> Result<()> {
    // EOF before the first byte means the caller exited before publishing
    // ownership. EOF before the acknowledgement means startup was cancelled.
    let mut start = [0];
    if std::io::stdin().read_exact(&mut start).is_err() || start != *b"s" {
        return Ok(());
    }
    let mut launch: Launch = serde_json::from_slice(&fs::read(invocation)?)?;
    localization::set_language(launch.vi);
    let handshake = Arc::new(AtomicU8::new(0));
    {
        let handshake = Arc::clone(&handshake);
        thread::spawn(move || {
            let mut ack = [0];
            let accepted = std::io::stdin().read_exact(&mut ack).is_ok() && ack == *b"a";
            handshake.store(if accepted { 1 } else { 2 }, Ordering::Release);
        });
    }
    let state = State {
        dir: launch.state_dir.clone(),
        name: String::new(),
        profile: launch.instance.profile.clone(),
    };
    let owner = checked_owner(&state, &launch.instance)?;
    if !owner.owner.active()? || owner.owner.pid != std::process::id() {
        bail!("CNL runtime owner does not match its recorded process identity");
    }
    let job = ProcessJob::named(&owner.session)?;
    let system_shutdown = shutdown_notice::listen()?;
    let web_lease = launch
        .web
        .as_deref()
        .map(|web| build::lock_web(web, &owner.owner, &owner.session, None))
        .transpose();
    let cancelled =
        || handshake.load(Ordering::Acquire) == 2 || system_shutdown.load(Ordering::Acquire) != 0;
    let result = match &web_lease {
        Ok(_) => start_services(&state, &mut launch, &job, &cancelled),
        Err(error) => Err(anyhow::anyhow!("{error:#}")),
    };
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            if launch.instance.native_run_id.is_some() {
                let _ = stop_services(&state, &mut launch.instance, &job, false, false);
            } else {
                job.terminate()?;
            }
            write_json(
                &launch.instance.log_dir.join("startup.json"),
                &json!({"error":format!("{error:#}")}),
            )?;
            return Err(error);
        }
    };
    write_json(&launch.instance.log_dir.join("startup.json"), &result)?;
    let request = launch.instance.log_dir.join("stop-request.json");
    let reply = launch.instance.log_dir.join("stop-reply.json");
    let closed = launch.instance.log_dir.join("vite.closed");
    let mut seen = String::new();
    let mut fault = None;
    loop {
        if cancelled() {
            return stop_services(
                &state,
                &mut launch.instance,
                &job,
                false,
                system_shutdown.load(Ordering::Acquire) != 0,
            );
        }
        let next = read_json::<Value>(&request);
        if let Ok(Some(request)) = next
            && let Some(id) = request["id"].as_str()
            && id != seen
        {
            seen = id.to_owned();
            let outcome = stop_services(
                &state,
                &mut launch.instance,
                &job,
                request["replace"] == true,
                false,
            );
            if let Err(error) = write_json(
                &reply,
                &Reply {
                    id: seen.clone(),
                    error: outcome.as_ref().err().map(|e| format!("{e:#}")),
                },
            ) {
                eprintln!("Could not publish the stop reply: {error:#}");
            }
            if outcome.is_ok() {
                return Ok(());
            }
        }
        let maintenance = (|| -> Result<bool> {
            if closed.try_exists()? {
                fs::remove_file(&closed)?;
                stop_services(&state, &mut launch.instance, &job, true, false)?;
                return Ok(true);
            }
            if !launch.instance.supervisor.active()?
                || (launch.instance.dev && !browser_active(&launch.instance)?)
            {
                stop_services(&state, &mut launch.instance, &job, false, false)?;
                return Ok(true);
            }
            Ok(false)
        })();
        match maintenance {
            Ok(true) => return Ok(()),
            Ok(false) => fault = None,
            Err(error) => {
                let detail = format!("{error:#}");
                if fault.as_ref() != Some(&detail) {
                    eprintln!("CNL could not complete runtime cleanup: {detail}");
                    fault = Some(detail);
                }
            }
        }
        thread::sleep(POLL);
    }
}

fn start_services(
    state: &State,
    launch: &mut Launch,
    job: &ProcessJob,
    cancelled: &impl Fn() -> bool,
) -> Result<Value> {
    let instance = &mut launch.instance;
    if let Some(web) = &launch.web {
        let candidate = Candidate {
            directory: instance.bundle.clone(),
            manifest_sha256: instance.digest.clone(),
            receipt: launch.receipt.clone(),
        };
        build::prepare_web(
            web,
            &candidate,
            false,
            job,
            &instance.log_dir,
            None,
            cancelled,
        )?;
    }
    if cancelled() {
        bail!("CNL runtime startup was cancelled");
    }
    let profile = &instance.profile;
    let mut native = launcher(
        &instance.bundle,
        &instance.digest,
        &state.dir.join("data"),
        profile,
        "Start",
    );
    if instance.dev {
        native.args(["-DevPort", &profile.dev_port.to_string()]);
    }
    if launch.initialize {
        native.arg("-InitializeDatabase");
    }
    let native_log = instance.log_dir.join("native.log");
    let mut child = job.spawn(&native, &native_log)?;
    instance.supervisor = Process::identify(child.pid)?;
    write_json(&record_path(state), instance)?;
    wait_ready(
        &mut child,
        &native_log,
        &format!("CIRNET_NATIVE_READY=http://127.0.0.1:{}", profile.port),
        cancelled,
    )?;
    instance.native_run_id = Some(native_run_id(state)?);
    write_json(&record_path(state), instance)?;
    fs::write(
        instance.log_dir.join("probe.mjs"),
        include_str!("../../scripts/probe.mjs"),
    )?;
    let backend = startup_probe(instance, false, job, cancelled)?;
    if backend["healthy"] != true {
        bail!(
            "{} · {backend}",
            message(localization::NATIVE_READINESS_FAILED)
        );
    }
    if let Some(web) = &launch.web {
        let script = instance.log_dir.join("vite.mjs");
        fs::write(&script, include_str!("../../scripts/vite.mjs"))?;
        let mut command = Command::new("node");
        command
            .arg(script)
            .arg(web)
            .arg(profile.dev_port.to_string())
            .arg(instance.log_dir.join("vite.stop"))
            .arg(if launch.open_browser {
                "desktop"
            } else {
                "service"
            })
            .current_dir(web)
            .env(
                "CIRNET_DEV_API_TARGET",
                format!("http://127.0.0.1:{}", profile.port),
            );
        let log = instance.log_dir.join("vite.log");
        let mut child = job.spawn(&command, &log)?;
        instance.browser_server = Some(Process::identify(child.pid)?);
        write_json(&record_path(state), instance)?;
        wait_ready(
            &mut child,
            &log,
            &format!("CIRNET_VITE_READY=http://127.0.0.1:{}", profile.dev_port),
            cancelled,
        )?;
        if startup_probe(instance, true, job, cancelled)?["healthy"] != true {
            bail!("{}", message(localization::VITE_READINESS_FAILED));
        }
    }
    Ok(
        json!({"state":"ready","mode":Mode::from_dev(instance.dev),"target":instance.target,
        "url":url(instance),"native":backend,"ports":profile,"logDirectory":instance.log_dir,
        "receipt":launch.receipt,"manifestSha256":instance.digest}),
    )
}

fn stop_services(
    state: &State,
    instance: &mut Instance,
    job: &ProcessJob,
    guard_browser: bool,
    ending: bool,
) -> Result<()> {
    let stop_native = instance.supervisor.active()? && !instance.native_stopped;
    if stop_native {
        verify_launcher(instance)?;
        if Some(native_run_id(state)?.as_str()) != instance.native_run_id.as_deref() {
            bail!("{}", message(localization::RUNTIME_RUN_MISMATCH));
        }
    }
    let vite = stop_vite(instance, guard_browser, ending);
    if guard_browser {
        vite?;
    } else if let Err(error) = vite {
        eprintln!("Vite shutdown was not confirmed: {error:#}");
    }
    if stop_native {
        let id = instance.native_run_id.as_deref().expect("checked run ID");
        let data = state.dir.join("data");
        let request = data.join(format!("stop-{id}"));
        match File::options().write(true).create_new(true).open(&request) {
            Ok(_) => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists
                    && fs::symlink_metadata(&request)?.is_file() => {}
            Err(error) => return Err(error.into()),
        }
        wait_for_exit(
            &instance.supervisor,
            Duration::from_secs(if ending { 3 } else { 125 }),
        )?;
        if fs::read(data.join(format!("result-{id}")))? != b"clean"
            || data.join("supervisor.json").try_exists()?
        {
            bail!("{}", message(localization::RUNTIME_RESULT_UNCLEAN));
        }
        instance.native_stopped = true;
        write_json(&record_path(state), instance)?;
    }
    if job.wait_empty(Duration::from_secs(3)).is_err() {
        // Only the data-free Vite tree or leftover children of a native
        // launcher that already exited can reach this point.
        job.terminate()?;
    }
    Ok(())
}

fn startup_probe(
    instance: &Instance,
    dev: bool,
    job: &ProcessJob,
    cancelled: &impl Fn() -> bool,
) -> Result<Value> {
    let mut next = 0;
    probe_with(instance, dev, |command| {
        next += 1;
        let name = if dev { "vite" } else { "native" };
        let log = instance.log_dir.join(format!("{name}-probe-{next}.log"));
        job.capture(command, &log, Duration::from_secs(20), cancelled)
    })
}

fn stop_vite(instance: &Instance, guard: bool, ending: bool) -> Result<()> {
    let Some(server) = &instance.browser_server else {
        return Ok(());
    };
    if !server.active()? {
        return Ok(());
    }
    let request = instance.log_dir.join("vite.stop");
    let result = instance.log_dir.join("vite.result");
    let _ = fs::remove_file(&result);
    write_json(&request, &guard)?;
    let deadline = Instant::now() + Duration::from_secs(if ending { 1 } else { 15 });
    loop {
        if let Ok(outcome) = fs::read_to_string(&result) {
            match outcome.trim() {
                "busy" => bail!(
                    "Interface still has open browser tabs. Save your changes, close all tabs for this session and retry."
                ),
                "clean" => return wait_for_exit(server, Duration::from_secs(3)),
                _ => bail!("{}", message(localization::VITE_CLEANUP)),
            }
        }
        if Instant::now() >= deadline || !server.active()? {
            bail!(
                "Vite did not confirm shutdown. Inspect {}",
                instance.log_dir.display()
            );
        }
        thread::sleep(POLL);
    }
}

fn wait_ready(
    child: &mut ManagedChild,
    log: &Path,
    marker: &str,
    cancelled: &impl Fn() -> bool,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(90);
    while Instant::now() < deadline {
        if cancelled() {
            bail!("CNL runtime startup was cancelled");
        }
        if let Some(status) = child.try_wait()? {
            bail!(
                "{} {status} · {} {}",
                message(localization::SERVICE_EXITED),
                message(localization::READINESS_BEFORE),
                log.display()
            );
        }
        if fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .any(|line| line.trim() == marker)
        {
            return Ok(());
        }
        thread::sleep(POLL);
    }
    bail!("{} {}", message(localization::READY_TIMEOUT), log.display())
}

fn open_url(url: &str) {
    let mut command = Command::new("rundll32.exe");
    hidden(
        command
            .arg("url.dll,FileProtocolHandler")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    );
    if let Err(error) = command.spawn() {
        eprintln!(
            "{} {url} ({error}).",
            message(localization::BROWSER_OPEN_GUIDANCE)
        );
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

mod shutdown_notice;
