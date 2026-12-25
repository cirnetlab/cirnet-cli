use std::{
    env,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use clap::{Arg, ArgAction, ArgMatches, value_parser};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::localization::{Localized, text};

pub(crate) fn command() -> clap::Command {
    use clap::Command as Cli;
    let repo = || {
        Arg::new("repository")
            .long("repository")
            .value_parser(value_parser!(PathBuf))
    };
    let id = || {
        Arg::new("job-id")
            .required(true)
            .value_parser(value_parser!(u64))
    };
    let offline = || {
        Arg::new("offline")
            .long("offline")
            .action(ArgAction::SetTrue)
    };
    let selection = || {
        [
            Arg::new("revision").long("revision"),
            Arg::new("verification")
                .long("verification")
                .action(ArgAction::SetTrue),
            Arg::new("tool").long("tool").action(ArgAction::Append),
        ]
    };
    let fingerprint = || Arg::new("preview-id").long("preview-id");
    let approval = || {
        Arg::new("allow-installer")
            .long("allow-installer")
            .action(ArgAction::SetTrue)
    };
    let mut commands = vec![
        Cli::new("start"),
        Cli::new("status"),
        Cli::new("stop"),
        Cli::new("profiles"),
        Cli::new("storage")
            .arg(
                Arg::new("development-root")
                    .long("development-root")
                    .value_parser(value_parser!(PathBuf)),
            )
            .arg(
                Arg::new("testing-root")
                    .long("testing-root")
                    .value_parser(value_parser!(PathBuf)),
            ),
        Cli::new("inventory").arg(repo()).arg(
            Arg::new("tier")
                .long("tier")
                .value_parser(["development", "testing", "system"])
                .conflicts_with("repository"),
        ),
        Cli::new("workspace")
            .args(
                [
                    "testing-root",
                    "development-root",
                    "managed-root",
                    "existing-root",
                ]
                .map(|id| {
                    Arg::new(id)
                        .long(id)
                        .value_parser(value_parser!(PathBuf))
                        .requires("auto")
                }),
            )
            .arg(
                Arg::new("workspace-root")
                    .long("workspace-root")
                    .value_parser(value_parser!(PathBuf)),
            )
            .arg(
                Arg::new("auto")
                    .long("auto")
                    .action(ArgAction::SetTrue)
                    .conflicts_with_all(["section", "json"]),
            )
            .arg(repo().action(ArgAction::Append))
            .arg(offline())
            .arg(fingerprint().conflicts_with("section"))
            .arg(Arg::new("section").long("section").value_parser([
                "repositories",
                "skipped",
                "tool_groups",
            ]))
            .arg(
                Arg::new("offset")
                    .long("offset")
                    .requires("section")
                    .value_parser(value_parser!(usize)),
            )
            .arg(Arg::new("review-id").long("review-id").requires("section")),
        Cli::new("workspace-jobs")
            .arg(fingerprint().required(true))
            .arg(
                Arg::new("after")
                    .long("after")
                    .value_parser(value_parser!(u64)),
            ),
        Cli::new("diagnose").arg(repo()),
        Cli::new("resolve")
            .arg(repo().required(true))
            .args(selection()),
        Cli::new("preview")
            .arg(repo().required(true))
            .args(selection())
            .arg(offline())
            .arg(
                Arg::new("operation")
                    .value_parser(["setup", "install", "update", "repair", "verify"])
                    .default_value("setup"),
            ),
        Cli::new("jobs"),
        Cli::new("job").arg(id()),
        Cli::new("logs").arg(id()),
        Cli::new("cancel").arg(id()),
        Cli::new("recover")
            .arg(id())
            .arg(fingerprint().required(true))
            .arg(approval()),
        Cli::new("exec")
            .arg(repo().required(true))
            .args(selection())
            .arg(
                Arg::new("program")
                    .required(true)
                    .num_args(1..)
                    .last(true)
                    .value_parser(value_parser!(std::ffi::OsString)),
            ),
    ];
    commands.extend(
        ["setup", "install", "update", "repair", "verify"].map(|name| {
            Cli::new(name)
                .arg(repo().required(true))
                .args(selection())
                .arg(offline())
                .arg(fingerprint())
                .arg(approval().requires("preview-id"))
        }),
    );
    Cli::new("tools").subcommands(commands)
}

pub(crate) const LABEL: Localized = ["Tools & Environments", "Công cụ và môi trường"];
pub(crate) const DETAIL: Localized = [
    "Manage local toolchains and background jobs.",
    "Quản lý toolchain và tác vụ nền cục bộ.",
];

pub(crate) fn description(name: &str, vi: bool) -> Option<&'static str> {
    let label = match name {
        "start" => [
            "Start the Toolchains service",
            "Khởi động dịch vụ Toolchains",
        ],
        "status" => [
            "Show Toolchains service status",
            "Xem trạng thái dịch vụ Toolchains",
        ],
        "stop" => [
            "Stop an idle Toolchains service",
            "Dừng dịch vụ Toolchains khi rảnh",
        ],
        "profiles" => [
            "List supported repository profiles",
            "Liệt kê hồ sơ kho mã được hỗ trợ",
        ],
        "inventory" => ["List detected tools", "Liệt kê công cụ đã phát hiện"],
        "storage" => [
            "Inspect or select tier storage",
            "Xem hoặc chọn kho lưu trữ theo nhóm",
        ],
        "workspace" => [
            "Preview or provision CIRNETLAB checkouts",
            "Xem trước hoặc cấp phát cho các checkout CIRNETLAB",
        ],
        "workspace-jobs" => [
            "Find jobs for a reviewed workspace",
            "Tìm tác vụ của workspace đã rà soát",
        ],
        "diagnose" => [
            "Inspect tool discovery and service configuration",
            "Kiểm tra công cụ và cấu hình dịch vụ",
        ],
        "resolve" => [
            "Show the repository environment lock",
            "Xem bản khóa môi trường của kho mã",
        ],
        "preview" => [
            "Preview provisioning and review its fingerprint",
            "Xem trước cấp phát và rà soát mã băm",
        ],
        "setup" => [
            "Set up a repository environment",
            "Thiết lập môi trường cho kho mã",
        ],
        "install" => ["Install missing tools", "Cài công cụ còn thiếu"],
        "update" => [
            "Apply reviewed tool updates",
            "Áp dụng bản cập nhật đã rà soát",
        ],
        "repair" => [
            "Repair a managed installation",
            "Sửa bản cài đặt được quản lý",
        ],
        "verify" => ["Verify resolved tools", "Xác minh các công cụ đã phân giải"],
        "jobs" => ["List recent jobs", "Liệt kê tác vụ gần đây"],
        "job" => ["Show job progress", "Xem tiến độ tác vụ"],
        "logs" => ["Read job logs", "Đọc nhật ký tác vụ"],
        "cancel" => [
            "Cancel a queued or running job",
            "Hủy tác vụ đang chờ hoặc đang chạy",
        ],
        "recover" => [
            "Resubmit an interrupted or failed job",
            "Gửi lại tác vụ bị gián đoạn hoặc thất bại",
        ],
        "exec" => [
            "Run a command in a resolved environment",
            "Chạy lệnh trong môi trường đã phân giải",
        ],
        _ => return None,
    };
    Some(text(label, vi))
}

pub(crate) enum Outcome {
    Report(Value),
    Process(ExitStatus),
}

pub(crate) fn execute(args: &ArgMatches) -> Result<Outcome> {
    let (action, opts) = args.subcommand().unwrap_or(("inventory", args));
    let repository = || -> Result<Option<PathBuf>> {
        opts.try_get_one::<PathBuf>("repository")?
            .map(|path| {
                path.canonicalize()
                    .with_context(|| format!("Open repository {}", path.display()))
            })
            .transpose()
    };
    let profile = || -> Result<Value> {
        let mut profile = json!({"repository": repository()?.context("Select a repository")?});
        if let Some(revision) = opts.get_one::<String>("revision") {
            profile["revision"] = json!(revision);
        }
        if opts.get_flag("verification") {
            profile["verification"] = true.into();
        }
        if let Some(tools) = opts.get_many::<String>("tool") {
            profile["additional_tools"] = json!(tools.collect::<Vec<_>>());
        }
        Ok(profile)
    };
    let id = || *opts.get_one::<u64>("job-id").unwrap();
    let preview = || opts.get_one::<String>("preview-id");
    let start = !matches!(action, "status" | "stop");
    let request = match action {
        "start" => json!({"action":"status"}),
        "storage" => {
            json!({"action":"storage", "development_root":opts.get_one::<PathBuf>("development-root"),"testing_root":opts.get_one::<PathBuf>("testing-root")})
        }
        "workspace" if opts.get_flag("auto") => {
            return Ok(Outcome::Process(workspace_auto(opts)?));
        }
        "workspace" => return Ok(Outcome::Report(workspace_setup(opts)?)),
        "workspace-jobs" => {
            return Ok(Outcome::Report(rpc(
                json!({
                    "action":"workspace_jobs",
                    "fingerprint": opts.get_one::<String>("preview-id"),
                    "after": opts.get_one::<u64>("after").copied().unwrap_or_default(),
                }),
                true,
            )?));
        }
        "inventory" if opts.try_get_one::<String>("tier").ok().flatten().is_some() => {
            json!({"action":"tier_inventory", "tier":opts.get_one::<String>("tier")})
        }
        "inventory" | "diagnose" => {
            let repo = if args.subcommand().is_some() {
                repository()?
            } else {
                None
            };
            let inventory = json!({"action":"inventory", "repository":repo});
            if action == "diagnose" {
                return Ok(Outcome::Report(json!({
                    "service": rpc(json!({"action":"status"}), start)?,
                    "inventory": rpc(inventory, start)?,
                    "client": executable()?,
                })));
            }
            inventory
        }
        "resolve" => {
            let mut request = profile()?;
            request["action"] = action.into();
            request
        }
        "preview" => json!({"action":action, "profile":profile()?,
            "operation":opts.get_one::<String>("operation"), "offline":opts.get_flag("offline")}),
        "setup" | "install" | "update" | "repair" | "verify" => {
            let mut request = json!({"action":"preview", "profile":profile()?, "operation":action,
                "offline":opts.get_flag("offline")});
            if let Some(preview) = preview() {
                request["action"] = json!("submit");
                request["preview"] = json!(preview);
                request["allow_installer"] = json!(opts.get_flag("allow-installer"));
            }
            request
        }
        "job" | "logs" | "cancel" => json!({"action":action,"id":id()}),
        "recover" => {
            json!({"action":action,"id":id(),"preview":preview(),"allow_installer":opts.get_flag("allow-installer")})
        }
        "exec" => {
            ensure!(
                !opts.get_flag("json"),
                "tools exec uses the child's standard streams"
            );
            let repo = repository()?.context("Select a repository")?;
            let selection = profile()?;
            let mut request = selection.clone();
            request["action"] = "resolve".into();
            let environment = resolve_request(&repo, request)?;
            let mut argv = opts.get_many::<std::ffi::OsString>("program").unwrap();
            let program = argv.next().unwrap();
            let executable = environment.tools.iter().find(|tool| {
                tool.executable
                    .file_name()
                    .is_some_and(|file| file.eq_ignore_ascii_case(program))
                    || tool
                        .executable
                        .file_stem()
                        .is_some_and(|file| file.eq_ignore_ascii_case(program))
            });
            let name = Path::new(program)
                .file_stem()
                .and_then(|name| name.to_str())
                .filter(|name| environment.tools.iter().any(|tool| tool.tool == *name))
                .or_else(|| executable.map(|tool| tool.tool.as_str()))
                .context(
                    "Program is absent from the resolved environment. Select it with --tool.",
                )?;
            if let Some(revision) = selection["revision"].as_str() {
                let source = environment.provenance(None)?;
                ensure!(
                    source["revision"] == revision && source["workingTreeDirty"] == false,
                    "Execution at --revision requires a clean checkout of that commit"
                );
            }
            let mut command = environment.command(if cfg!(windows) && name == "npm" {
                "npm.cmd"
            } else {
                name
            })?;
            command.current_dir(repo).args(argv);
            environment.apply(&mut command)?;
            return Ok(Outcome::Process(command.status()?));
        }
        _ => json!({"action":action}),
    };
    Ok(Outcome::Report(rpc(request, start)?))
}

pub(crate) fn local_executable_path(path: &Path) -> bool {
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return false;
    }
    path.is_absolute()
}

fn workspace_setup(opts: &ArgMatches) -> Result<Value> {
    let root = if let Some(path) = opts.get_one::<PathBuf>("workspace-root") {
        path.canonicalize()?
    } else {
        let output = Command::new(executable()?)
            .args(["workspace-setup", "--locate"])
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        serde_json::from_slice::<PathBuf>(&output.stdout)?
    };
    let selected = opts
        .get_many::<PathBuf>("repository")
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let offline = opts.get_flag("offline");
    let mut request = json!({"root":root,"repositories":selected,"offline":offline});
    if let Some(fingerprint) = opts.get_one::<String>("preview-id") {
        request["action"] = "workspace_submit".into();
        request["preview"] = json!(fingerprint);
        return rpc(request, true).with_context(|| {
            format!("Workspace submission could not be confirmed. Run cnl tools workspace-jobs --preview-id {fingerprint} to check for queued jobs.")
        });
    }
    request["action"] = "workspace".into();
    request["preview"] = true.into();
    if let Some(section) = opts.get_one::<String>("section") {
        request["page"] = json!({
            "section": section,
            "offset": opts.get_one::<usize>("offset").copied().unwrap_or_default(),
            "fingerprint": opts.get_one::<String>("review-id"),
        });
    }
    rpc(request, true)
}

fn workspace_auto(opts: &ArgMatches) -> Result<ExitStatus> {
    let mut command = Command::new(executable()?);
    command.args(["workspace-setup", "--configure"]);
    if let Some(root) = opts.get_one::<PathBuf>("workspace-root") {
        command.arg("--workspace-root").arg(root.canonicalize()?);
    }
    for path in opts.get_many::<PathBuf>("repository").into_iter().flatten() {
        command.arg("--repository").arg(path);
    }
    for id in [
        "testing-root",
        "development-root",
        "managed-root",
        "existing-root",
    ] {
        if let Some(path) = opts.get_one::<PathBuf>(id) {
            command.arg(format!("--{id}")).arg(path);
        }
    }
    if let Some(fingerprint) = opts.get_one::<String>("preview-id") {
        command.arg("--preview-id").arg(fingerprint);
    }
    if opts.get_flag("offline") {
        command.arg("--offline");
    }
    Ok(command.status()?)
}

fn installed_client_root() -> Option<PathBuf> {
    #[cfg(windows)]
    return env::var_os("LOCALAPPDATA")
        .map(|path| PathBuf::from(path).join("CIRNETLAB/Toolchains"));
    #[cfg(target_os = "macos")]
    return env::var_os("HOME").map(|path| {
        PathBuf::from(path).join("Library/Application Support/CIRNETLAB/Toolchains/macos-arm64")
    });
    #[cfg(not(any(windows, target_os = "macos")))]
    env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|path| PathBuf::from(path).join(".local/share")))
        .map(|path| path.join("cirnetlab/toolchains/linux-x64"))
}

fn executable() -> Result<PathBuf> {
    let name = format!("cirnet-toolchains{}", env::consts::EXE_SUFFIX);
    if let Some(path) = env::var_os("CIRNET_TOOLCHAINS_EXE").map(PathBuf::from) {
        ensure!(
            local_executable_path(&path) && path.is_file(),
            "CIRNET_TOOLCHAINS_EXE must point to an existing executable on a local drive"
        );
        if let Ok(expected) = env::var("CIRNET_TOOLCHAINS_SHA256") {
            ensure!(
                crate::build::valid_sha(&expected) && crate::build::sha(&path)? == expected,
                "Explicit Toolchains client checksum does not match"
            );
        }
        return Ok(path);
    }
    if let Some(root) = env::var_os("CIRNET_TOOLCHAINS_ROOT")
        .map(PathBuf::from)
        .or_else(installed_client_root)
        .filter(|path| local_executable_path(path))
    {
        let record = root.join("client.json");
        if record.is_file() {
            let selection: Value = serde_json::from_slice(&std::fs::read(record)?)?;
            let digest = selection["sha256"]
                .as_str()
                .filter(|sha| crate::build::valid_sha(sha))
                .context("Invalid Toolchains client checksum")?;
            ensure!(
                selection["schema"] == 1,
                "Unsupported Toolchains client selection"
            );
            let executable = root.join("clients").join(digest).join(&name);
            ensure!(
                crate::build::sha(&executable)? == digest,
                "Installed Toolchains client checksum changed"
            );
            return Ok(executable);
        }
    }
    bail!(
        "Toolchains client unavailable. Run Toolchains Setup.ps1 or setup.sh, or set CIRNET_TOOLCHAINS_EXE."
    )
}

fn rpc(request: Value, start: bool) -> Result<Value> {
    let mut command = Command::new(executable()?);
    command
        .arg("request")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if matches!(request["action"].as_str(), Some("workspace" | "preview")) {
        command.arg("--local-preview");
    } else if start {
        command.arg("--start");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().context("Launch Toolchains client")?;
    let write = child.stdin.take().unwrap().write_all(&serde_json::to_vec(
        &json!({"version":1,"request":request}),
    )?);
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "Toolchains client failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    write?;
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    ensure!(
        reply["version"] == 1,
        "Unsupported Toolchains client protocol"
    );
    if reply["ok"] != true {
        bail!(
            "{}: {}",
            reply["error"]["code"].as_str().unwrap_or("toolchains"),
            reply["error"]["message"]
                .as_str()
                .unwrap_or("Toolchains request failed")
        );
    }
    reply
        .get("result")
        .cloned()
        .context("Missing Toolchains result")
}

#[derive(Deserialize, Serialize)]
struct Tool {
    tool: String,
    executable: PathBuf,
    version: String,
    sha256: String,
    source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    package_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    entrypoints: std::collections::BTreeMap<PathBuf, String>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Environment {
    schema: u32,
    repository: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repository_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    verification: bool,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    additional_tools: std::collections::BTreeSet<String>,
    inputs: std::collections::BTreeMap<String, String>,
    fingerprint: String,
    tools: Vec<Tool>,
    missing: std::collections::BTreeMap<String, Value>,
    path_prepend: Vec<PathBuf>,
    variables: std::collections::BTreeMap<String, String>,
}

impl Environment {
    pub fn apply(&self, command: &mut Command) -> Result<()> {
        ensure!(self.schema == 1, "Unsupported Toolchains environment");
        ensure!(
            self.missing.is_empty(),
            "Unresolved tools: {}",
            self.missing.keys().cloned().collect::<Vec<_>>().join(", ")
        );
        ensure!(
            self.path_prepend.iter().all(|path| path.is_absolute()),
            "Toolchains returned a relative PATH entry"
        );
        crate::process::isolate_git(command);
        command.env("PATH", self.path()?).envs(&self.variables);
        command
            .env_remove("CIRNET_TOOLCHAINS_PWSH")
            .env_remove("CIRNET_TOOLCHAINS_PWSH_SHA256");
        if let Ok(pwsh) = self.tool("pwsh") {
            command
                .env("CIRNET_TOOLCHAINS_PWSH", &pwsh.executable)
                .env("CIRNET_TOOLCHAINS_PWSH_SHA256", &pwsh.sha256);
        }
        for name in [
            "NODE_OPTIONS",
            "NODE_PATH",
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "CARGO_BUILD_RUSTC",
            "CARGO_BUILD_RUSTC_WRAPPER",
            "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
            "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER",
            "PYTHONHOME",
            "PYTHONPATH",
        ] {
            command.env_remove(name);
        }
        Ok(())
    }

    fn path(&self) -> Result<std::ffi::OsString> {
        let mut paths = self.path_prepend.clone();
        #[cfg(windows)]
        if let Some(root) = env::var_os("SystemRoot")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            paths.extend([root.join("System32"), root]);
        }
        #[cfg(unix)]
        paths.extend([PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
        #[cfg(target_os = "macos")]
        paths.extend([PathBuf::from("/usr/sbin"), PathBuf::from("/sbin")]);
        Ok(env::join_paths(paths)?)
    }

    pub fn program(&self, requested: &str) -> Result<&std::ffi::OsStr> {
        Ok(self.tool(requested)?.executable.as_os_str())
    }

    fn tool(&self, requested: &str) -> Result<&Tool> {
        let path = Path::new(requested);
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(requested);
        self.tools
            .iter()
            .find(|tool| tool.tool == name)
            .with_context(|| format!("Toolchains did not resolve {requested}"))
    }

    pub fn command(&self, requested: &str) -> Result<Command> {
        if requested == "pip" {
            let tool = self.tool("pip")?;
            let mut command = Command::new(&tool.executable);
            command.args(["-I", "-m", "pip"]);
            return Ok(command);
        }
        if matches!(
            requested,
            "npm" | "npm.cmd" | "eslint" | "playwright" | "vitest"
        ) {
            let tool = self.tool(requested)?;
            let entry = match requested {
                "eslint" => "eslint.js",
                "playwright" => "cli.js",
                "vitest" => "vitest.mjs",
                _ => "npm-cli.js",
            };
            let cli = tool
                .entrypoints
                .keys()
                .find(|path| path.file_name().is_some_and(|name| name == entry))
                .context("Toolchains did not verify the executable JavaScript entry point")?;
            let mut command = Command::new(self.program("node")?);
            command.arg(cli);
            return Ok(command);
        }
        Ok(Command::new(self.program(requested)?))
    }

    pub fn provenance(&self, candidate: Option<&str>) -> Result<Value> {
        if let Some(digest) = candidate {
            return Ok(json!({
                "sourceMode": "remote-candidate",
                "candidateManifestSha256": digest,
                "resolved": self,
                "activatedPathSha256": format!("{:x}", Sha256::digest(self.path()?.as_encoded_bytes())),
            }));
        }
        let mut git = self.command("git")?;
        self.apply(&mut git)?;
        crate::process::isolate_git(&mut git);
        let revision = crate::process::capture(git.current_dir(&self.repository).args([
            "rev-parse",
            "--verify",
            "HEAD",
        ]))?;
        let mut git = self.command("git")?;
        self.apply(&mut git)?;
        crate::process::isolate_git(&mut git);
        let changes = crate::process::capture(git.current_dir(&self.repository).args([
            "status",
            "--porcelain",
            "--untracked-files=normal",
        ]))?;
        if let Some(expected) = self.inputs.get("git-head") {
            ensure!(
                revision.trim() == expected,
                "Checkout HEAD changed after resolving Toolchains"
            );
        }
        let path = self.path()?;
        Ok(json!({
            "revision": revision.trim(),
            "sourceMode": "working-tree",
            "workingTreeDirty": !changes.trim().is_empty(),
            "resolved": self,
            "activatedPathSha256": format!("{:x}", Sha256::digest(path.as_encoded_bytes())),
        }))
    }
}

pub(crate) fn resolve_for(
    repository: &Path,
    tools: &[&str],
    verification: bool,
) -> Result<Environment> {
    let mut request = json!({"action":"resolve","repository":repository});
    if !tools.is_empty() {
        request["additional_tools"] = json!(tools);
    }
    if verification {
        request["verification"] = true.into();
    }
    resolve_request(repository, request)
}

fn resolve_request(repository: &Path, request: Value) -> Result<Environment> {
    let environment: Environment = serde_json::from_value(rpc(request.clone(), true)?)?;
    ensure!(
        environment.repository.canonicalize()? == repository.canonicalize()?,
        "Toolchains resolved a different repository"
    );
    ensure!(
        environment.schema == 1,
        "Unsupported Toolchains environment"
    );
    ensure!(
        environment.missing.is_empty(),
        "Unresolved tools: {}",
        environment
            .missing
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    );
    ensure!(
        request["revision"].as_str() == environment.revision.as_deref()
            && request["verification"].as_bool().unwrap_or(false) == environment.verification,
        "Toolchains resolved a different source or workload"
    );
    if let Some(tools) = request["additional_tools"].as_array() {
        for requested in tools.iter().filter_map(Value::as_str) {
            environment.tool(requested)?;
        }
    }
    for tool in &environment.tools {
        ensure!(
            tool.executable.is_absolute() && crate::build::sha(&tool.executable)? == tool.sha256,
            "Resolved {} executable changed. Refresh the environment.",
            tool.tool
        );
        for (entry, expected) in &tool.entrypoints {
            ensure!(
                entry.is_absolute() && crate::build::sha(entry)? == *expected,
                "Resolved {} entry point changed",
                tool.tool
            );
        }
    }
    Ok(environment)
}
