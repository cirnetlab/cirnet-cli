use super::*;
use crate::{process::ProcessJob, runtime::Process};
use std::{
    fs::File,
    io,
    process::ExitStatus,
    thread,
    time::{Duration, Instant},
};

const OWNER: &str = "cnl-process.json";
const PENDING: &str = "cnl-install.json";
const STAMP: &str = ".cnl-install.json";

#[derive(Deserialize, Serialize)]
struct Owner {
    process: Process,
    session: String,
}

#[derive(Deserialize, Serialize)]
struct Install {
    generation: String,
    replace_inputs: bool,
    had_inputs: bool,
}

#[derive(Deserialize, Serialize)]
struct Stamp {
    generation: String,
    fingerprint: String,
    #[serde(default)]
    bootstrap: String,
    npm_lock: Option<String>,
}

pub(crate) fn lock_web(
    web: &Path,
    process: &Process,
    session: &str,
    tools: Option<&crate::toolchains::Environment>,
) -> Result<File> {
    let mut git = tool_command(tools, "git")?;
    apply_tools(tools, &mut git)?;
    isolate_git(&mut git);
    capture(
        git.current_dir(web)
            .args(["check-ignore", "--", ".runtime/"]),
    )
    .context(message(localization::INTERFACE_RUNTIME_DIRECTORY))?;
    let runtime = web.join(".runtime");
    fs::create_dir_all(&runtime)?;
    check_directory(&runtime)?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(runtime.join("cnl-process.lock"))?;
    lock.try_lock().with_context(|| format!(
        "This Interface checkout is in use by another CNL runtime or build. Stop its profile or wait for the build: {}", web.display()
    ))?;
    let record = runtime.join(OWNER);
    if let Some(old) = read_json::<Owner>(&record)? {
        if old.process.active()? {
            bail!(
                "The prior Interface checkout owner has not exited yet. Inspect {} and retry.",
                record.display()
            );
        }
        ProcessJob::verify_released(&old.session)?;
    }
    recover(web)?;
    write_json(
        &record,
        &Owner {
            process: process.clone(),
            session: session.to_owned(),
        },
    )?;
    Ok(lock)
}

pub(crate) fn prepare_web(
    web: &Path,
    candidate: &Candidate,
    offline: bool,
    job: &ProcessJob,
    logs: &Path,
    tools: Option<&crate::toolchains::Environment>,
    cancelled: &impl Fn() -> bool,
) -> Result<()> {
    let inputs = candidate.session().join("interface-input.json");
    let selected = trusted_web_inputs(candidate, &inputs)?;
    let previous = checked_web_inputs(web, tools)?;
    let fingerprint = fingerprint(web, &selected, tools)?;
    let bootstrap = bootstrap_fingerprint(web)?;
    let dependencies = web.join("node_modules");
    let prior_stamp = if dependencies.try_exists()? {
        check_directory(&dependencies)?;
        read_json::<Stamp>(&dependencies.join(STAMP))?
    } else {
        None
    };
    let replace_inputs = prior_stamp
        .as_ref()
        .is_none_or(|stamp| stamp.bootstrap != bootstrap)
        || previous.as_ref().is_none_or(|current| {
            WEB_ROLES
                .iter()
                .any(|role| current[role]["sha256"] != selected[role]["sha256"])
        });
    if !replace_inputs
        && let Some(stamp) = &prior_stamp
        && stamp.fingerprint == fingerprint
        && usable_dependencies(&dependencies, stamp)?
    {
        return Ok(());
    }

    let runtime = web.join(".runtime");
    let stage = output_dir(&runtime, "cnl-install")?;
    let install = Install {
        generation: stage
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .context("Invalid npm staging directory")?
            .to_owned(),
        replace_inputs,
        had_inputs: previous.is_some(),
    };
    write_json(&runtime.join(PENDING), &install)?;
    let result = (|| -> Result<()> {
        if replace_inputs {
            if install.had_inputs {
                let previous = stage.join("previous-inputs");
                rename_with_retry(&web.join(".artifacts"), &previous)?;
                eprintln!(
                    "{} {}",
                    message(localization::INTERFACE_INPUTS_PRESERVED),
                    previous.display()
                );
            }
            let mut bootstrap = tool_command(tools, "node")?;
            in_build_directory(&mut bootstrap, web)
                .arg(web.join("scripts/bootstrap-contracts.mjs"))
                .arg("--manifest")
                .arg(&inputs);
            apply_tools(tools, &mut bootstrap)?;
            checked_job(
                job,
                with_candidate_artifacts(&mut bootstrap, candidate)?,
                &logs.join("bootstrap.log"),
                cancelled,
            )?;
        }
        let cache = checked_web_inputs(web, tools)?
            .context("Interface bootstrap did not produce a verified cache")?;
        let copied = stage.join(".artifacts");
        fs::create_dir(&copied)?;
        for role in WEB_ROLES {
            if cache[role]["sha256"] != selected[role]["sha256"] {
                bail!("The Interface bootstrap selected unexpected {role} inputs");
            }
            let path = Path::new(
                cache[role]["path"]
                    .as_str()
                    .context("Missing verified Interface input")?,
            );
            fs::copy(
                path,
                copied.join(path.file_name().context("Missing artifact filename")?),
            )?;
        }
        for name in ["package.json", "package-lock.json", ".npmrc"] {
            let source = web.join(name);
            if name != ".npmrc" || source.try_exists()? {
                fs::copy(source, stage.join(name))?;
            }
        }
        let mut npm = tool_command(tools, "npm.cmd")?;
        npm.args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
            .current_dir(&stage);
        if offline {
            npm.env("npm_config_offline", "true");
        }
        apply_tools(tools, &mut npm)?;
        install_npm(job, &npm, logs, cancelled)?;
        if crate::build::sha(&stage.join("package-lock.json"))?
            != crate::build::sha(&web.join("package-lock.json"))?
            || self::fingerprint(web, &selected, tools)? != fingerprint
            || bootstrap_fingerprint(web)? != bootstrap
        {
            bail!("Interface installation inputs changed during npm ci. Retry with stable inputs.");
        }
        let installed = stage.join("node_modules");
        check_directory(&installed)?;
        let stamp = Stamp {
            generation: install.generation,
            fingerprint,
            bootstrap,
            npm_lock: optional_sha(&installed.join(".package-lock.json"))?,
        };
        if !usable_dependencies(&installed, &stamp)? {
            bail!(
                "npm ci did not install the expected Interface dependencies. Inspect {}",
                logs.display()
            );
        }
        write_json(&installed.join(STAMP), &stamp)?;
        if cancelled() {
            bail!("Interface dependency preparation was cancelled");
        }
        if dependencies.try_exists()? {
            rename_with_retry(&dependencies, &stage.join("previous-dependencies"))?;
        }
        rename_with_retry(&installed, &dependencies)?;
        Ok(())
    })();
    // Resolve the journal with the job quiescent. A crash leaves it for the
    // next holder of the checkout lock.
    job.wait_empty(Duration::from_secs(5))?;
    recover(web)?;
    result?;
    if prior_stamp.is_some() {
        // A previous CNL installation is disposable once the replacement is
        // committed. Retain it if another program still has a file open.
        let previous = stage.join("previous-dependencies");
        if previous.try_exists()?
            && check_directory(&previous).is_ok()
            && let Err(error) = fs::remove_dir_all(&previous)
        {
            eprintln!(
                "Could not remove retired Interface dependencies at {}: {error}",
                previous.display()
            );
        }
    }
    Ok(())
}

fn recover(web: &Path) -> Result<()> {
    let runtime = web.join(".runtime");
    let pending = runtime.join(PENDING);
    let Some(install) = read_json::<Install>(&pending)? else {
        return Ok(());
    };
    if !install.generation.starts_with("cnl-install-")
        || !install
            .generation
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'-' || byte.is_ascii_lowercase())
    {
        bail!("Invalid Interface installation journal");
    }
    let stage = runtime.join(&install.generation);
    check_directory(&stage)?;
    let dependencies = web.join("node_modules");
    let old = stage.join("previous-dependencies");
    let committed = if dependencies.try_exists()? {
        check_directory(&dependencies)?;
        read_json::<Stamp>(&dependencies.join(STAMP))?
            .is_some_and(|stamp| stamp.generation == install.generation)
    } else {
        false
    };
    if !committed {
        if old.try_exists()? {
            check_directory(&old)?;
            if dependencies.try_exists()? {
                bail!(
                    "Interface rollback found an unexpected node_modules directory. Inspect {}",
                    stage.display()
                );
            }
            rename_with_retry(&old, &dependencies)?;
        }
        let cache = web.join(".artifacts");
        let backup = stage.join("previous-inputs");
        if install.replace_inputs && (backup.try_exists()? || !install.had_inputs) {
            if cache.try_exists()? {
                check_directory(&cache)?;
                rename_with_retry(&cache, &stage.join("failed-inputs"))?;
            }
            if backup.try_exists()? {
                check_directory(&backup)?;
                rename_with_retry(&backup, &cache)?;
            }
        }
    }
    let project_config = stage.join(".npmrc");
    match fs::remove_file(&project_config) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "Could not remove temporary npm configuration {}",
                    project_config.display()
                )
            });
        }
    }
    fs::remove_file(pending)?;
    Ok(())
}

fn fingerprint(
    web: &Path,
    selected: &Value,
    tools: Option<&crate::toolchains::Environment>,
) -> Result<String> {
    let mut node = tool_command(tools, "node")?;
    apply_tools(tools, &mut node)?;
    let runtime = installation_metadata(node.args(["-p",
        "JSON.stringify([process.execPath,process.version,process.platform,process.arch,process.versions.modules])"])
        .current_dir(web))?;
    let mut npm = tool_command(tools, "npm.cmd")?;
    apply_tools(tools, &mut npm)?;
    let npm = installation_metadata(npm.arg("--version").current_dir(web))?;
    // Include effective npm configuration without persisting its contents.
    let mut config = tool_command(tools, "npm.cmd")?;
    apply_tools(tools, &mut config)?;
    let config = installation_metadata(config.args(["config", "list", "--json"]).current_dir(web))?;
    let fields = json!([
        1,
        runtime,
        npm,
        sha(web.join("package.json").as_path())?,
        sha(web.join("package-lock.json").as_path())?,
        optional_sha(&web.join(".npmrc"))?,
        format!("{:x}", Sha256::digest(config)),
        WEB_ROLES.map(|role| &selected[role]["sha256"])
    ]);
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&fields)?)
    ))
}

fn bootstrap_fingerprint(web: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    for path in [
        "integration/contracts-artifacts.json",
        "scripts/bootstrap-contracts.mjs",
        "scripts/contracts/contracts-artifacts.mjs",
        "scripts/utilities/environment.mjs",
    ] {
        hash.update(sha(&web.join(path))?);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn installation_metadata(command: &mut Command) -> Result<String> {
    let (status, bytes) =
        crate::process::metadata_output(command, Duration::from_secs(8), 128 * 1024).with_context(
            || {
                format!(
                    "Could not read installation metadata from {:?}. Check Node.js and npm.",
                    command.get_program()
                )
            },
        )?;
    if !status.success() {
        bail!(
            "Could not read installation metadata from {:?} ({status}). Check its configuration.",
            command.get_program()
        );
    }
    Ok(String::from_utf8(bytes)?.trim().to_owned())
}

fn usable_dependencies(directory: &Path, stamp: &Stamp) -> Result<bool> {
    if optional_sha(&directory.join(".package-lock.json"))? != stamp.npm_lock {
        return Ok(false);
    }
    let files = [
        "vite/dist/node/index.js",
        if cfg!(windows) {
            ".bin/vite.cmd"
        } else {
            ".bin/vite"
        },
        "esbuild/lib/main.js",
        "rollup/dist/native.js",
        "@cirnet/contracts/package.json",
        "@cirnet/artifact-paths/package.json",
    ];
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        _ => return Ok(false),
    };
    let (node_platform, esbuild, rollup) = match std::env::consts::OS {
        "windows" => ("win32", "esbuild.exe", format!("win32-{arch}-msvc")),
        "linux" => ("linux", "bin/esbuild", format!("linux-{arch}-gnu")),
        "macos" => ("darwin", "bin/esbuild", format!("darwin-{arch}")),
        _ => return Ok(false),
    };
    Ok(files.iter().all(|name| directory.join(name).is_file())
        && directory
            .join(format!("@esbuild/{node_platform}-{arch}/{esbuild}"))
            .is_file()
        && directory
            .join(format!("@rollup/rollup-{rollup}/rollup.{rollup}.node"))
            .is_file())
}

fn optional_sha(path: &Path) -> Result<Option<String>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(format!("{:x}", Sha256::digest(bytes)))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn check_directory(path: &Path) -> Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() || canonical(path)? != path {
        bail!(
            "Refusing to move or modify an unverified Interface directory: {}",
            path.display()
        );
    }
    Ok(())
}

fn rename_with_retry(from: &Path, to: &Path) -> Result<()> {
    for attempt in 0..3 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) if attempt < 2 && matches!(error.raw_os_error(), Some(32 | 33)) => {
                thread::sleep(Duration::from_millis(250 * (attempt + 1)));
            }
            Err(error) => return Err(error).with_context(|| {
                format!(
                    "Could not move {} to {}. Close processes holding Interface files and retry.",
                    from.display(),
                    to.display()
                )
            }),
        }
    }
    unreachable!()
}

fn install_npm(
    job: &ProcessJob,
    command: &Command,
    logs: &Path,
    cancelled: &impl Fn() -> bool,
) -> Result<()> {
    for attempt in 1..=3 {
        let log = logs.join(format!("npm-ci-{attempt}.log"));
        let status = run_job(job, command, &log, cancelled)?;
        if status.success() {
            return Ok(());
        }
        let diagnostic = fs::read_to_string(&log)?.to_ascii_lowercase();
        let locking = (diagnostic.contains("npm error code eperm")
            || diagnostic.contains("npm error code ebusy"))
            && ["unlink", "rename", "rmdir"]
                .iter()
                .any(|action| diagnostic.contains(&format!("npm error syscall {action}")));
        if !locking || attempt == 3 {
            bail!(
                "npm ci exited with {status}. {}Inspect {}",
                if locking {
                    "Close processes holding the named dependency files and retry. "
                } else {
                    ""
                },
                log.display()
            );
        }
        thread::sleep(Duration::from_millis(250 * attempt));
    }
    unreachable!()
}

pub(super) fn run_build(job: &ProcessJob, command: &Command, log: &Path) -> Result<()> {
    checked_job(job, command, log, &|| false)
}

fn checked_job(
    job: &ProcessJob,
    command: &Command,
    log: &Path,
    cancelled: &impl Fn() -> bool,
) -> Result<()> {
    let status = run_job(job, command, log, cancelled)?;
    if !status.success() {
        bail!(
            "{:?} exited with {status}. Inspect {}",
            command.get_program(),
            log.display()
        );
    }
    Ok(())
}

fn run_job(
    job: &ProcessJob,
    command: &Command,
    log: &Path,
    cancelled: &impl Fn() -> bool,
) -> Result<ExitStatus> {
    let mut child = job.spawn(command, log)?;
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        if cancelled() || Instant::now() >= deadline {
            job.terminate()?;
            bail!(
                "Interface command was cancelled or timed out. Inspect {}",
                log.display()
            );
        }
        if let Some(status) = child.try_wait()? {
            job.wait_empty(Duration::from_secs(5))?;
            return Ok(status);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        web: PathBuf,
        stage: PathBuf,
    }

    impl Fixture {
        fn new(case: &str) -> Self {
            let web = canonical(
                &output_dir(&env::temp_dir(), &format!("cnl-web-recovery-{case}")).unwrap(),
            )
            .unwrap();
            let runtime = web.join(".runtime");
            let stage = runtime.join("cnl-install-123");
            fs::create_dir_all(stage.join("previous-dependencies")).unwrap();
            fs::create_dir_all(stage.join("previous-inputs")).unwrap();
            fs::create_dir(web.join(".artifacts")).unwrap();
            fs::write(stage.join("previous-dependencies/previous.txt"), "old").unwrap();
            fs::write(stage.join("previous-inputs/selection.json"), "previous").unwrap();
            fs::write(web.join(".artifacts/selection.json"), "new").unwrap();
            fs::write(stage.join(".npmrc"), "fixture").unwrap();
            write_json(
                &runtime.join(PENDING),
                &Install {
                    generation: "cnl-install-123".into(),
                    replace_inputs: true,
                    had_inputs: true,
                },
            )
            .unwrap();
            Self { web, stage }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.web);
        }
    }

    #[test]
    fn interrupted_install_restores_old_dependencies_and_inputs() {
        let fixture = Fixture::new("rollback");
        recover(&fixture.web).unwrap();
        assert_eq!(
            fs::read(fixture.web.join("node_modules/previous.txt")).unwrap(),
            b"old"
        );
        assert_eq!(
            fs::read(fixture.web.join(".artifacts/selection.json")).unwrap(),
            b"previous"
        );
        assert_eq!(
            fs::read(fixture.stage.join("failed-inputs/selection.json")).unwrap(),
            b"new"
        );
        assert!(!fixture.stage.join(".npmrc").exists());
        recover(&fixture.web).unwrap();
    }

    #[test]
    fn recovery_does_not_roll_back_after_dependency_commit() {
        let fixture = Fixture::new("committed");
        let installed = fixture.web.join("node_modules");
        fs::create_dir(&installed).unwrap();
        write_json(
            &installed.join(STAMP),
            &Stamp {
                generation: "cnl-install-123".into(),
                fingerprint: "fixture".into(),
                bootstrap: "fixture".into(),
                npm_lock: None,
            },
        )
        .unwrap();
        recover(&fixture.web).unwrap();
        assert_eq!(
            fs::read(fixture.web.join(".artifacts/selection.json")).unwrap(),
            b"new"
        );
        assert!(
            fixture
                .stage
                .join("previous-dependencies/previous.txt")
                .exists()
        );
        assert!(
            fixture
                .stage
                .join("previous-inputs/selection.json")
                .exists()
        );
        assert!(!fixture.stage.join(".npmrc").exists());
    }
}
