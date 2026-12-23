use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use clap::ArgMatches;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    environment::{State, write_json},
    localization::{self, MISSING_INVENTORY, message},
    process::{capture, isolate_git, powershell, run},
    workspace::{Repo, Workspace, canonical},
};

#[cfg(windows)]
mod web_dependencies;
#[cfg(windows)]
pub(crate) use web_dependencies::{lock_web, prepare_web};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub directory: PathBuf,
    pub manifest_sha256: String,
    #[serde(skip)]
    pub receipt: PathBuf,
}

impl Candidate {
    pub fn session(&self) -> &Path {
        self.receipt.parent().expect("absolute receipt parent")
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CandidateSelection {
    schema_version: u8,
    workspace: PathBuf,
    state_directory: PathBuf,
    profile: String,
    receipt: PathBuf,
    manifest_sha256: String,
}

impl CandidateSelection {
    fn new(workspace: &Workspace, state: &State, candidate: &Candidate) -> Self {
        Self {
            schema_version: 1,
            workspace: workspace.root.clone(),
            state_directory: state.dir.clone(),
            profile: state.name.clone(),
            receipt: candidate.receipt.clone(),
            manifest_sha256: candidate.manifest_sha256.clone(),
        }
    }

    fn validate_scope(&self, workspace: &Workspace, state: &State) -> Result<()> {
        if self.schema_version != 1 {
            bail!(
                "{} {}",
                message(localization::CANDIDATE_SCHEMA),
                self.schema_version
            );
        }
        if self.workspace != workspace.root
            || self.state_directory != state.dir
            || self.profile != state.name
        {
            bail!(
                "{} {} · {} · {}. {}",
                message(localization::CANDIDATE_SCOPE),
                self.workspace.display(),
                self.profile,
                self.state_directory.display(),
                message(localization::CANDIDATE_SCOPE_GUIDANCE)
            );
        }
        Ok(())
    }
}

fn validate_candidate_replacement(
    pointer: &Path,
    workspace: &Workspace,
    state: &State,
) -> Result<()> {
    let bytes = match fs::read(pointer) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let saved: Value = serde_json::from_slice(&bytes)?;
    // A retired path-only pointer may be replaced after a successful build, but
    // it supplies no input or authority for that build. The receipt stays on disk.
    if saved.is_string() {
        return Ok(());
    }
    let record: CandidateSelection = serde_json::from_value(saved).with_context(|| {
        format!(
            "{} {}. {}",
            message(localization::CANDIDATE_SELECTION_FILE),
            pointer.display(),
            message(localization::CANDIDATE_SCOPE_GUIDANCE)
        )
    })?;
    record.validate_scope(workspace, state)
}

pub fn candidate(
    workspace: &Workspace,
    state: &State,
    receipt: Option<&PathBuf>,
) -> Result<Candidate> {
    candidate_with_tools(workspace, state, receipt, None)
}

fn candidate_with_tools(
    workspace: &Workspace,
    state: &State,
    receipt: Option<&PathBuf>,
    tools: Option<&crate::toolchains::Environment>,
) -> Result<Candidate> {
    let pointer = state.dir.join("candidate.json");
    let (path, digest) = if let Some(receipt) = receipt {
        (receipt.clone(), None)
    } else {
        let saved = (|| -> Result<_> {
            let record: CandidateSelection = serde_json::from_slice(&fs::read(&pointer)?)?;
            record.validate_scope(workspace, state)?;
            if !record.receipt.is_absolute() || !valid_sha(&record.manifest_sha256) {
                bail!("{}", message(localization::CANDIDATE_RECORDED_RECEIPT));
            }
            Ok((record.receipt, Some(record.manifest_sha256)))
        })();
        saved.with_context(|| {
            format!(
                "{} {} · {} · {}. {} {}. {}",
                message(localization::CANDIDATE_SELECT),
                workspace.root.display(),
                state.name,
                state.dir.display(),
                message(localization::CANDIDATE_SELECTION_FILE),
                pointer.display(),
                message(localization::CANDIDATE_SELECT_GUIDANCE),
            )
        })?
    };
    read_candidate(workspace, &path, digest.as_deref(), tools).with_context(|| {
        format!(
            "{} {} · {} · {} · {}. {}",
            message(localization::RECEIPT_UNUSABLE),
            path.display(),
            workspace.root.display(),
            state.name,
            state.dir.display(),
            message(localization::RECEIPT_GUIDANCE),
        )
    })
}

fn read_candidate(
    workspace: &Workspace,
    path: &Path,
    digest: Option<&str>,
    tools: Option<&crate::toolchains::Environment>,
) -> Result<Candidate> {
    let path = canonical(path)?;
    let mut candidate: Candidate = serde_json::from_slice(&fs::read(&path)?)?;
    candidate.receipt = path;
    if candidate.directory.parent() != Some(candidate.session())
        || canonical(&candidate.directory)? != candidate.directory
        || !candidate.directory.is_dir()
        || !valid_sha(&candidate.manifest_sha256)
    {
        bail!("{}", message(localization::RECEIPT_SESSION));
    }
    if digest.is_some_and(|expected| expected != candidate.manifest_sha256) {
        bail!("{}", message(localization::RECEIPT_DIGEST));
    }
    let remote = require_build_checkout(workspace, Repo::Remote, tools)?;
    let mut verifier = tool_command(tools, "node")?;
    apply_tools(tools, &mut verifier)?;
    verifier
        .arg(remote.join("scripts/verify-native-windows.mjs"))
        .arg(&candidate.directory)
        .arg(&candidate.manifest_sha256);
    capture(in_build_directory(&mut verifier, &remote))?;
    Ok(candidate)
}

pub fn sha(path: &Path) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(fs::read(path)?)))
}

pub(crate) fn valid_sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn output_dir(parent: &Path, label: &str) -> Result<PathBuf> {
    fs::create_dir_all(parent)?;
    let moment = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let dir = parent.join(format!("{label}-{moment}-{}", std::process::id()));
    fs::create_dir(&dir)?;
    Ok(dir)
}

fn storage_allocator(
    workspace: &Workspace,
    tools: Option<&crate::toolchains::Environment>,
) -> Result<PathBuf> {
    Ok(require_build_checkout(workspace, Repo::Contracts, tools)?
        .join("packages/artifact-paths/cirnet_artifact_paths/artifact-paths.mjs"))
}

fn development_output(
    workspace: &Workspace,
    root: &Path,
    tools: Option<&crate::toolchains::Environment>,
) -> Result<PathBuf> {
    let mut allocator = tool_command(tools, "node")?;
    apply_tools(tools, &mut allocator)?;
    isolate_git(&mut allocator);
    let output = capture(
        allocator
            .arg(storage_allocator(workspace, tools)?)
            .current_dir(root),
    )?;
    Ok(PathBuf::from(output.trim()))
}

fn validate_inherited_output(
    workspace: &Workspace,
    root: &Path,
    tools: Option<&crate::toolchains::Environment>,
) -> Result<()> {
    if ["CIRNET_ARTIFACTS_SESSION", "NETCIRCUIT_ARTIFACTS_SESSION"]
        .iter()
        .all(|name| env::var_os(name).is_none())
    {
        if env::var_os("CARGO_TARGET_DIR").is_some() {
            bail!("Set CARGO_TARGET_DIR inside an existing owned artifact session");
        }
        return Ok(());
    }
    let allocator = storage_allocator(workspace, tools)?;
    let mut command = tool_command(tools, "node")?;
    apply_tools(tools, &mut command)?;
    isolate_git(&mut command);
    capture(
        command
            .arg(&allocator)
            .arg("--session-info")
            .current_dir(root),
    )?;
    Ok(())
}

fn lock_component_output(output: &Path) -> Result<fs::File> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(output.join("cnl-component.lock"))?;
    lock.try_lock()
        .context("Artifact session is in use by another CLI component operation")?;
    Ok(lock)
}

fn selected(arguments: &ArgMatches) -> Vec<Repo> {
    arguments
        .get_many::<String>("repo")
        .into_iter()
        .flatten()
        .map(|name| Repo::parse(name))
        .collect()
}

pub fn build(workspace: &Workspace, state: &State, args: &ArgMatches) -> Result<Value> {
    let all = args.get_flag("all");
    let selection = if all {
        Repo::ALL[1..].to_vec()
    } else {
        Repo::ordered(&selected(args))
    };
    let names = selection.iter().map(|repo| repo.name()).collect::<Vec<_>>();
    let reuse = args.get_flag("reuse-candidate");
    if args.get_flag("dry-run") {
        return Ok(
            json!({"dryRun":true,"buildOrder":names,"reuseCandidate":reuse,"stateDirectory":state.dir}),
        );
    }
    let needs_remote = all
        || selection
            .iter()
            .any(|repo| matches!(repo, Repo::Interface | Repo::Embedded));
    let remote_tools = if needs_remote && args.get_flag("managed-tools") {
        managed_tools(
            args,
            &workspace.checkout_path(Repo::Remote)?,
            &["node", "git", "pwsh"],
        )?
    } else {
        None
    };
    let _lock = state.lock()?;
    let pointer = state.dir.join("candidate.json");
    if all {
        validate_candidate_replacement(&pointer, workspace, state)?;
    }
    if reuse {
        let selected = candidate_with_tools(
            workspace,
            state,
            args.get_one("receipt"),
            remote_tools.as_ref(),
        )?;
        let evidence = canonical(
            args.get_one::<PathBuf>("verification-evidence")
                .context("Missing verification evidence")?,
        )?;
        let evidence_sha = args
            .get_one::<String>("verification-sha256")
            .context("Missing verification SHA-256")?;
        let remote = require_build_checkout(workspace, Repo::Remote, remote_tools.as_ref())?;
        let mut check = tool_command(remote_tools.as_ref(), "node")?;
        apply_tools(remote_tools.as_ref(), &mut check)?;
        capture(
            in_build_directory(&mut check, &remote)
                .arg(remote.join("scripts/native-source-selection.mjs"))
                .arg("reuse-check")
                .arg(&selected.receipt)
                .arg(evidence)
                .arg(evidence_sha)
                .arg(&selected.manifest_sha256),
        )?;
        write_json(
            &pointer,
            &CandidateSelection::new(workspace, state, &selected),
        )?;
        return Ok(
            json!({"state":"reused","receipt":selected.receipt,"bundle":selected.directory,"manifestSha256":selected.manifest_sha256}),
        );
    }
    if all {
        let package = canonical(
            args.get_one::<PathBuf>("nhspice-package")
                .context("Missing NHSPICE package")?,
        )?;
        let digest = args
            .get_one::<String>("nhspice-manifest-sha256")
            .context("Missing NHSPICE manifest SHA-256")?;
        let tools = remote_tools;
        let remote = require_build_checkout(workspace, Repo::Remote, tools.as_ref())?;
        let mut allocator = tool_command(tools.as_ref(), "node")?;
        in_build_directory(&mut allocator, &remote);
        apply_tools(tools.as_ref(), &mut allocator)?;
        let parent = capture(
            allocator
                .arg(storage_allocator(workspace, tools.as_ref())?)
                .arg("--parent-info"),
        )?;
        let parent = PathBuf::from(parent.trim());
        let output = output_dir(&parent, "build")?;
        let selection = output.join("selection.json");
        let mut select = tool_command(tools.as_ref(), "node")?;
        select
            .arg(remote.join("scripts/native-source-selection.mjs"))
            .arg("lock")
            .arg(&selection);
        in_build_directory(&mut select, &remote);
        apply_tools(tools.as_ref(), &mut select)?;
        run(&mut select)?;
        let driver = output.join("build.ps1");
        fs::write(&driver, include_str!("../scripts/windows-build.ps1"))?;
        let mut command = tool_powershell(tools.as_ref())?;
        command
            .arg(driver)
            .arg("-Remote")
            .arg(&remote)
            .arg("-Selection")
            .arg(selection)
            .arg("-OutputParent")
            .arg(&output)
            .arg("-NhspicePackage")
            .arg(package)
            .arg("-NhspiceManifestSha256")
            .arg(digest);
        if args.get_flag("offline") {
            command.arg("-Offline");
        }
        in_build_directory(&mut command, &remote);
        command.env_remove("CIRNET_ARTIFACTS_DIR");
        command.env_remove("NETCIRCUIT_ARTIFACTS_DIR");
        apply_tools(tools.as_ref(), &mut command)?;
        run(&mut command)?;
        let toolchains = record_toolchains(tools.as_ref(), &output, "system-driver", None)?;
        let mut receipts = Vec::new();
        for entry in fs::read_dir(&output)? {
            let path = entry?.path().join("assembly-result.json");
            if path.is_file() {
                receipts.push(path);
            }
        }
        if receipts.len() != 1 {
            bail!("{}", message(localization::ASSEMBLY_RECEIPT_COUNT));
        }
        let receipt = receipts.pop().unwrap();
        let build = candidate_with_tools(workspace, state, Some(&receipt), tools.as_ref())?;
        write_json(&pointer, &CandidateSelection::new(workspace, state, &build))?;
        let mut report = json!({"state":"built","buildOrder":names,"receipt":build.receipt,"bundle":build.directory,
            "manifestSha256":build.manifest_sha256});
        if let Some(path) = toolchains {
            report["toolchainEvidence"] = json!([path]);
        }
        return Ok(report);
    }

    let components = selection
        .into_iter()
        .map(|repo| {
            let dir = workspace.checkout_path(repo)?;
            let tools = component_tools(args, repo, &dir, false)?;
            require_build_checkout(workspace, repo, tools.as_ref())?;
            Ok((repo, dir, tools))
        })
        .collect::<Result<Vec<_>>>()?;
    for (_, dir, tools) in &components {
        validate_inherited_output(workspace, dir, tools.as_ref())?;
    }
    let chosen = if needs_remote {
        Some(candidate_with_tools(
            workspace,
            state,
            args.get_one("receipt"),
            remote_tools.as_ref(),
        )?)
    } else {
        None
    };
    let mut outputs = Vec::new();
    let mut provenance = Vec::new();
    for (repo, dir, tools) in components {
        let output = development_output(workspace, &dir, tools.as_ref())?;
        let _output_lock = lock_component_output(&output)?;
        match repo {
            Repo::Interface => {
                #[cfg(not(windows))]
                bail!("The Interface component build requires Windows npm.cmd");
                #[cfg(windows)]
                {
                    let build = chosen.as_ref().unwrap();
                    crate::runtime::verify_unmanaged_web_inactive(state)?;
                    let logs = output_dir(&output, "interface-build")?;
                    let session = logs
                        .file_name()
                        .and_then(std::ffi::OsStr::to_str)
                        .context("Invalid build session")?;
                    let job = crate::process::ProcessJob::named(session)?;
                    let owner = crate::runtime::Process::identify(std::process::id())?;
                    let _web = lock_web(&dir, &owner, session, tools.as_ref())?;
                    prepare_web(
                        &dir,
                        build,
                        args.get_flag("offline"),
                        &job,
                        &logs,
                        tools.as_ref(),
                        &|| false,
                    )?;
                    let mut npm = tool_command(tools.as_ref(), "npm.cmd")?;
                    npm.args(["run", "build"]).current_dir(&dir);
                    apply_tools(tools.as_ref(), &mut npm)?;
                    npm.env(
                        "CIRNET_ARTIFACT_PATHS_MODULE",
                        storage_allocator(workspace, tools.as_ref())?,
                    )
                    .env("CIRNET_ARTIFACTS_SESSION", &output)
                    .env("NETCIRCUIT_ARTIFACTS_SESSION", &output);
                    web_dependencies::run_build(&job, &npm, &logs.join("build.log"))?;
                }
            }
            Repo::Embedded => rtl(
                workspace,
                &dir,
                chosen.as_ref().unwrap(),
                args,
                &output,
                tools.as_ref(),
            )?,
            _ => cargo(
                workspace,
                &dir,
                &output,
                "build",
                args.get_flag("offline"),
                tools.as_ref(),
            )?,
        }
        provenance.extend(record_toolchains(tools.as_ref(), &output, "build", None)?);
        outputs.push(output);
    }
    let mut report =
        json!({"state":"built","buildOrder":names,"output":outputs.last(),"outputs":outputs});
    if !provenance.is_empty() {
        report["toolchainEvidence"] = json!(provenance);
    }
    Ok(report)
}

fn with_candidate_artifacts<'a>(
    command: &'a mut Command,
    candidate: &Candidate,
) -> Result<&'a mut Command> {
    let session = candidate.session();
    let ownership: Value =
        serde_json::from_slice(&fs::read(session.join(".cirnet-artifact-session.json"))?)?;
    let context = ownership["context"].to_string();
    let parent = session.parent().context("Missing artifact parent")?;
    for prefix in ["CIRNET", "NETCIRCUIT"] {
        command
            .env(format!("{prefix}_ARTIFACTS_CONTEXT"), &context)
            .env(format!("{prefix}_ARTIFACTS_SESSION"), session)
            .env(format!("{prefix}_ARTIFACTS_DIR"), parent);
    }
    Ok(command)
}

#[cfg(windows)]
const WEB_ROLES: [&str; 4] = ["npm", "dev_npm", "native_crate", "remote_openapi"];

#[cfg(windows)]
fn trusted_web_inputs(candidate: &Candidate, inputs: &Path) -> Result<Value> {
    let selected: Value = serde_json::from_slice(&fs::read(inputs)?)?;
    let manifest: Value =
        serde_json::from_slice(&fs::read(candidate.directory.join("native-manifest.json"))?)?;
    for (role, packaged) in [
        ("npm", "extras/cirnet-contracts"),
        ("dev_npm", "extras/cirnet-artifact-paths"),
        ("native_crate", "extras/contracts-source.crate"),
        ("remote_openapi", "receipts/remote-openapi.json"),
    ] {
        let declared = &selected[role];
        let records = manifest["files"]
            .as_array()
            .context(message(MISSING_INVENTORY))?;
        let expected = records
            .iter()
            .find(|record| {
                record["path"].as_str().is_some_and(|path| {
                    path == packaged
                        || matches!(role, "npm" | "dev_npm")
                            && path.starts_with(&format!("{packaged}-"))
                            && path.ends_with(".tgz")
                })
            })
            .with_context(|| {
                format!("{} {role}", message(localization::CANDIDATE_INPUT_MISSING))
            })?;
        if declared["sha256"].is_null() || declared["sha256"] != expected["sha256"] {
            bail!(
                "Interface {role} · {}",
                message(localization::CANDIDATE_INPUT_MISMATCH)
            );
        }
    }
    Ok(selected)
}

#[cfg(windows)]
fn checked_web_inputs(
    web: &Path,
    tools: Option<&crate::toolchains::Environment>,
) -> Result<Option<Value>> {
    let cache = web.join(".artifacts");
    if !cache.try_exists()? {
        return Ok(None);
    }
    let marker = cache.join("selection.json");
    let current: Value = serde_json::from_slice(
        &fs::read(&marker).context(message(localization::INTERFACE_SELECTION_MISSING))?,
    )?;
    let mut git = tool_command(tools, "git")?;
    apply_tools(tools, &mut git)?;
    isolate_git(&mut git);
    let ignored =
        capture(
            git.current_dir(web)
                .args(["check-ignore", "--", ".artifacts/", ".runtime/"]),
        )?;
    if !ignored.lines().any(|line| line == ".artifacts/")
        || !ignored.lines().any(|line| line == ".runtime/")
        || canonical(&cache)? != cache
    {
        bail!("{}", message(localization::INTERFACE_CACHE_UNOWNED));
    }
    let mut expected = vec![marker];
    for role in WEB_ROLES {
        let file = current[role]["path"]
            .as_str()
            .context(message(localization::INTERFACE_CACHED_ARTIFACT_MISSING))?;
        let file = PathBuf::from(file);
        if file.parent() != Some(cache.as_path())
            || canonical(&file)? != file
            || current[role]["sha256"] != sha(&file)?
        {
            bail!(
                "Interface {role} · {} {}",
                message(localization::INTERFACE_CACHED_ARTIFACT_MISMATCH),
                cache.display()
            );
        }
        expected.push(file);
    }
    let inventory = fs::read_dir(&cache)?.collect::<std::io::Result<Vec<_>>>()?;
    if inventory.len() != expected.len()
        || !inventory.iter().all(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_file()) && expected.contains(&entry.path())
        })
    {
        bail!(
            "{} {}",
            message(localization::INTERFACE_CACHE_UNKNOWN_FILES),
            cache.display()
        );
    }
    Ok(Some(current))
}

pub fn verify(workspace: &Workspace, state: &State, args: &ArgMatches) -> Result<Value> {
    let targets = selected(args);
    if args.get_flag("dry-run") {
        return Ok(
            json!({"dryRun":true,"targets":targets.iter().map(|repo| repo.name()).collect::<Vec<_>>(),
            "integration":targets.is_empty(), "stateDirectory":state.dir}),
        );
    }
    let _lock = state.lock()?;
    let needs_candidate = targets.is_empty()
        || targets
            .iter()
            .any(|repo| matches!(repo, Repo::Embedded | Repo::Interface));
    let remote_tools = if needs_candidate && args.get_flag("managed-tools") {
        managed_tools(
            args,
            &workspace.checkout_path(Repo::Remote)?,
            &["node", "git", "pwsh"],
        )?
    } else {
        None
    };
    if targets.is_empty() {
        let candidate = candidate_with_tools(
            workspace,
            state,
            args.get_one("receipt"),
            remote_tools.as_ref(),
        )?;
        let runner = candidate
            .session()
            .join("src/cirnet-remote/scripts/test-native-windows.mjs");
        if !runner.is_file() {
            bail!("{}", message(localization::VERIFY_RUNNER_MISSING));
        }
        let default_browser = state.dir.join("chromium");
        let browser = args
            .get_one::<PathBuf>("browser-cache")
            .cloned()
            .or_else(|| default_browser.is_dir().then_some(default_browser));
        let tools = if args.get_flag("managed-tools") {
            Some(crate::toolchains::resolve_for(
                &candidate.session().join("src/cirnet-remote"),
                &["node", "git"],
                true,
            )?)
        } else {
            None
        };
        let mut command = tool_command(tools.as_ref(), "node")?;
        in_build_directory(&mut command, candidate.session())
            .arg(runner)
            .arg(&candidate.directory)
            .arg(&candidate.manifest_sha256);
        if let Some(cache) = &browser {
            command.arg(canonical(cache)?);
        }
        apply_tools(tools.as_ref(), &mut command)?;
        run(&mut command)?;
        let mut report =
            json!({"state":"verified","receipt":candidate.receipt,"browser":browser.is_some()});
        if let Some(path) = record_toolchains(
            tools.as_ref(),
            candidate.session(),
            "candidate-verify",
            Some(&candidate.manifest_sha256),
        )? {
            report["toolchainEvidence"] = json!([path]);
        }
        return Ok(report);
    }
    let chosen = if needs_candidate {
        Some(candidate_with_tools(
            workspace,
            state,
            args.get_one("receipt"),
            remote_tools.as_ref(),
        )?)
    } else {
        None
    };
    let components = targets
        .iter()
        .map(|repo| {
            let dir = workspace.checkout_path(*repo)?;
            let managed_directory = if *repo == Repo::Interface {
                chosen
                    .as_ref()
                    .unwrap()
                    .session()
                    .join("src/cirnet-interface")
            } else {
                dir.clone()
            };
            let tools = component_tools(args, *repo, &managed_directory, true)?;
            require_build_checkout(workspace, *repo, tools.as_ref())?;
            Ok((repo, dir, tools))
        })
        .collect::<Result<Vec<_>>>()?;
    for (repo, dir, tools) in &components {
        if **repo != Repo::Interface {
            validate_inherited_output(workspace, dir, tools.as_ref())?;
        }
    }
    let mut outputs = Vec::new();
    let mut provenance = Vec::new();
    for (repo, dir, tools) in components {
        let output = if *repo == Repo::Interface {
            chosen.as_ref().unwrap().session().to_path_buf()
        } else {
            development_output(workspace, &dir, tools.as_ref())?
        };
        let _output_lock = lock_component_output(&output)?;
        let mut candidate_digest = None;
        match repo {
            Repo::Embedded => rtl(
                workspace,
                &dir,
                chosen.as_ref().unwrap(),
                args,
                &output,
                tools.as_ref(),
            )?,
            Repo::Interface => {
                let build = chosen.as_ref().unwrap();
                let web = build.session().join("src/cirnet-interface");
                candidate_digest = Some(build.manifest_sha256.clone());
                let mut npm = tool_command(tools.as_ref(), "npm.cmd")?;
                npm.args(["test", "--", "--all-script-tests"])
                    .current_dir(web)
                    .env(
                        "CIRNET_CONTRACTS_ARTIFACT_MANIFEST",
                        build.session().join("interface-input.json"),
                    );
                apply_tools(tools.as_ref(), &mut npm)?;
                run(with_candidate_artifacts(&mut npm, build)?)?;
            }
            _ => cargo(workspace, &dir, &output, "test", false, tools.as_ref())?,
        }
        provenance.extend(record_toolchains(
            tools.as_ref(),
            &output,
            "verify",
            candidate_digest.as_deref(),
        )?);
        outputs.push(output);
    }
    let mut report = json!({"state":"verified","targets":targets.iter().map(|repo| repo.name()).collect::<Vec<_>>(),
        "output":outputs.last(),"outputs":outputs});
    if !provenance.is_empty() {
        report["toolchainEvidence"] = json!(provenance);
    }
    Ok(report)
}

fn cargo(
    workspace: &Workspace,
    root: &Path,
    output: &Path,
    task: &str,
    offline: bool,
    tools: Option<&crate::toolchains::Environment>,
) -> Result<()> {
    let driver = output.join("cargo.ps1");
    fs::write(&driver, include_str!("../scripts/windows-build.ps1"))?;
    let mut command = tool_powershell(tools)?;
    in_build_directory(&mut command, root)
        .arg(driver)
        .arg("-Component")
        .arg(root)
        .args(["-CargoOperation", task])
        .env("CARGO_TARGET_DIR", output.join("cargo"));
    if let Some(tools) = tools {
        command
            .arg("-ManagedCargo")
            .arg(tools.program("cargo.exe")?)
            .arg("-ManagedNode")
            .arg(tools.program("node")?);
    }
    if env::var_os("CIRNET_LOCAL_STORAGE_ROOT").is_some() {
        command
            .arg("-ArtifactAllocator")
            .arg(storage_allocator(workspace, tools)?)
            .env("CIRNET_ARTIFACTS_SESSION", output)
            .env("NETCIRCUIT_ARTIFACTS_SESSION", output);
        for name in [
            "CIRNET_ARTIFACTS_CONTEXT",
            "NETCIRCUIT_ARTIFACTS_CONTEXT",
            "CARGO_TARGET_DIR",
        ] {
            if let Some(value) = env::var_os(name) {
                command.env(name, value);
            }
        }
    }
    if offline {
        command.arg("-Offline");
    }
    apply_tools(tools, &mut command)?;
    run(&mut command)
}

fn require_build_checkout(
    workspace: &Workspace,
    repo: Repo,
    tools: Option<&crate::toolchains::Environment>,
) -> Result<PathBuf> {
    let path = workspace.checkout_path(repo)?;
    let mut git = tool_command(tools, "git")?;
    apply_tools(tools, &mut git)?;
    crate::workspace::validate_checkout(&path, git)?;
    Ok(path)
}

fn tool_command(tools: Option<&crate::toolchains::Environment>, program: &str) -> Result<Command> {
    tools.map_or_else(|| Ok(Command::new(program)), |tools| tools.command(program))
}

fn tool_powershell(tools: Option<&crate::toolchains::Environment>) -> Result<Command> {
    tools.map_or_else(
        || Ok(powershell()),
        |tools| Ok(crate::process::powershell_with(tools.program("pwsh.exe")?)),
    )
}

fn record_toolchains(
    tools: Option<&crate::toolchains::Environment>,
    output: &Path,
    operation: &str,
    candidate: Option<&str>,
) -> Result<Option<PathBuf>> {
    let Some(tools) = tools else { return Ok(None) };
    let directory = output_dir(output, "toolchain-evidence")?;
    let path = directory.join("environment.json");
    write_json(
        &path,
        &json!({"operation":operation, "environment":tools.provenance(candidate)?}),
    )?;
    Ok(Some(path))
}

fn managed_tools(
    args: &ArgMatches,
    repository: &Path,
    additional: &[&str],
) -> Result<Option<crate::toolchains::Environment>> {
    args.get_flag("managed-tools")
        .then(|| crate::toolchains::resolve_for(repository, additional, false))
        .transpose()
}

fn component_tools(
    args: &ArgMatches,
    repo: Repo,
    path: &Path,
    verification: bool,
) -> Result<Option<crate::toolchains::Environment>> {
    let tools: &[&str] = match repo {
        Repo::Interface => &["node", "git", "npm"],
        Repo::Embedded => &["node", "git", "python"],
        _ => &["node", "git", "pwsh", "cargo"],
    };
    args.get_flag("managed-tools")
        .then(|| crate::toolchains::resolve_for(path, tools, verification))
        .transpose()
}

fn apply_tools(
    tools: Option<&crate::toolchains::Environment>,
    command: &mut Command,
) -> Result<()> {
    if let Some(tools) = tools {
        tools.apply(command)?;
    }
    Ok(())
}

fn in_build_directory<'a>(command: &'a mut Command, directory: &Path) -> &'a mut Command {
    isolate_git(command);
    for name in [
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
        "CARGO_BUILD_BUILD_DIR",
        "CARGO_BUILD_DIR",
        "CARGO_BUILD_TARGET",
        "CARGO_ENCODED_RUSTFLAGS",
        "RUSTFLAGS",
        "RUSTUP_TOOLCHAIN",
        "CIRNET_ARTIFACTS_CONTEXT",
        "CIRNET_ARTIFACTS_SESSION",
        "NETCIRCUIT_ARTIFACTS_CONTEXT",
        "NETCIRCUIT_ARTIFACTS_SESSION",
    ] {
        command.env_remove(name);
    }
    command.current_dir(directory)
}

fn python() -> std::ffi::OsString {
    env::var_os("CNL_VERIFICATION_PYTHON").unwrap_or_else(|| "python".into())
}

fn rtl(
    workspace: &Workspace,
    root: &Path,
    candidate: &Candidate,
    args: &ArgMatches,
    output: &Path,
    tools: Option<&crate::toolchains::Environment>,
) -> Result<()> {
    let toolchain = args
        .get_one::<PathBuf>("fpga-toolchain")
        .cloned()
        .or_else(|| env::var_os("CIRNET_FPGA_TOOLCHAIN_ROOT").map(PathBuf::from))
        .context(message(localization::RTL_TOOLCHAIN_REQUIRED))?;
    let toolchain = canonical(&toolchain)?;
    let receipt = candidate
        .session()
        .join("contracts/contracts-native-manifest.json");
    let centralized = env::var_os("CIRNET_LOCAL_STORAGE_ROOT").is_some();
    let allocator = if centralized {
        storage_allocator(workspace, tools)?
    } else {
        candidate.session().join(
            "src/cirnet-contracts/packages/artifact-paths/cirnet_artifact_paths/artifact-paths.mjs",
        )
    };
    let mut command = if tools.is_some() {
        tool_command(tools, "python")?
    } else {
        Command::new(python())
    };
    let parent = if centralized {
        output.parent().context("Missing artifact parent")?
    } else {
        output
    };
    for prefix in ["CIRNET", "NETCIRCUIT"] {
        command.env(format!("{prefix}_ARTIFACTS_DIR"), parent);
        if centralized {
            command.env(format!("{prefix}_ARTIFACTS_SESSION"), output);
        } else {
            command
                .env_remove(format!("{prefix}_ARTIFACTS_SESSION"))
                .env_remove(format!("{prefix}_ARTIFACTS_CONTEXT"));
        }
    }
    apply_tools(tools, &mut command)?;
    run(command
        .current_dir(root)
        .args(["-B", "scripts/check_rtl.py", "--toolchain-root"])
        .arg(toolchain)
        .arg("--contracts-receipt")
        .arg(&receipt)
        .arg("--contracts-sha256")
        .arg(sha(&receipt)?)
        .env("CIRNET_ARTIFACTS_CLI_SHA256", sha(&allocator)?)
        .env("CIRNET_ARTIFACTS_CLI", allocator))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_selection_pins_scope_and_digest_and_rejects_unscoped_paths() {
        let root = output_dir(&env::temp_dir(), "cnl-candidate-test").unwrap();
        let workspace = Workspace {
            root: canonical(&root).unwrap(),
        };
        let state = State::resolve(&workspace, Some(&root.join("state")), "fixture").unwrap();
        state.prepare().unwrap();
        let pointer = state.dir.join("candidate.json");
        let candidate = Candidate {
            directory: root.join("bundle"),
            manifest_sha256: "a".repeat(64),
            receipt: root.join("assembly-result.json"),
        };
        let record = CandidateSelection::new(&workspace, &state, &candidate);
        write_json(&pointer, &candidate.receipt).unwrap();
        validate_candidate_replacement(&pointer, &workspace, &state).unwrap();
        let rejection = candidate_for_test(&workspace, &state, None);
        assert!(
            rejection.contains("candidate.json") && rejection.contains("--receipt"),
            "{rejection}"
        );
        assert!(
            !rejection.contains(message(localization::RECEIPT_UNUSABLE)),
            "{rejection}"
        );

        write_json(&pointer, &record).unwrap();
        let bytes = fs::read(&pointer).unwrap();
        let roundtrip: CandidateSelection = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(roundtrip.receipt, candidate.receipt);
        assert_eq!(roundtrip.manifest_sha256, candidate.manifest_sha256);
        roundtrip.validate_scope(&workspace, &state).unwrap();
        for (wrong_workspace, wrong_state) in [
            (
                Workspace {
                    root: workspace.root.join("other"),
                },
                State::resolve(&workspace, Some(&root.join("state")), "fixture").unwrap(),
            ),
            (
                Workspace {
                    root: workspace.root.clone(),
                },
                State::resolve(&workspace, Some(&root.join("state")), "other").unwrap(),
            ),
            (
                Workspace {
                    root: workspace.root.clone(),
                },
                State::resolve(&workspace, Some(&root.join("other-state")), "fixture").unwrap(),
            ),
        ] {
            assert!(
                roundtrip
                    .validate_scope(&wrong_workspace, &wrong_state)
                    .is_err()
            );
            assert!(
                validate_candidate_replacement(&pointer, &wrong_workspace, &wrong_state).is_err()
            );
        }

        let failed = candidate_for_test(&workspace, &state, None);
        assert!(
            failed.contains("assembly-result.json")
                && failed.contains("--receipt")
                && failed.contains("fixture"),
            "{failed}"
        );
        let alternate = candidate_for_test(&workspace, &state, Some(&root.join("alternate.json")));
        assert!(alternate.contains("alternate.json"), "{alternate}");
        fs::create_dir(&candidate.directory).unwrap();
        write_json(
            &candidate.receipt,
            &json!({
                "directory": canonical(&candidate.directory).unwrap(),
                "manifestSha256": "b".repeat(64),
            }),
        )
        .unwrap();
        let mismatch = candidate_for_test(&workspace, &state, None);
        assert!(
            mismatch.contains(message(localization::RECEIPT_DIGEST)),
            "{mismatch}"
        );
        assert_eq!(fs::read(&pointer).unwrap(), bytes);
    }

    fn candidate_for_test(workspace: &Workspace, state: &State, path: Option<&PathBuf>) -> String {
        format!("{:#}", candidate(workspace, state, path).unwrap_err())
    }

    #[test]
    fn subprocess_directory_and_artifact_overrides_are_independent_of_the_caller() {
        let root = env::current_dir().unwrap();
        let mut command = Command::new("node");
        let names = [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "CARGO_TARGET_DIR",
            "CIRNET_ARTIFACTS_CONTEXT",
        ];
        for name in names {
            command.env(name, "ambient override");
        }
        in_build_directory(&mut command, &root);
        assert_eq!(command.get_current_dir(), Some(root.as_path()));
        for name in names {
            assert!(
                command
                    .get_envs()
                    .any(|(key, value)| key == name && value.is_none()),
                "{name}"
            );
        }
    }
}
