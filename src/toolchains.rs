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
        Cli::new("inventory").arg(repo()),
        Cli::new("diagnose").arg(repo()),
        Cli::new("resolve")
            .arg(repo().required(true))
            .arg(Arg::new("revision").long("revision")),
        Cli::new("preview")
            .arg(repo().required(true))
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
        Cli::new("exec").arg(repo().required(true)).arg(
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
        Ok(json!({"repository": repository()?.context("Select a repository")?}))
    };
    let id = || *opts.get_one::<u64>("job-id").unwrap();
    let preview = || opts.get_one::<String>("preview-id");
    let start = !matches!(action, "status" | "stop");
    let request = match action {
        "start" => json!({"action":"status"}),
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
            let mut request = json!({"action":action, "repository":repository()?});
            if let Some(revision) = opts.get_one::<String>("revision") {
                request["revision"] = json!(revision);
            }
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
            let environment = resolve(&repo)?;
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
            let mut command = executable.map_or_else(
                || Command::new(program),
                |tool| Command::new(&tool.executable),
            );
            command.current_dir(repo).args(argv);
            environment.apply(&mut command)?;
            return Ok(Outcome::Process(command.status()?));
        }
        _ => json!({"action":action}),
    };
    Ok(Outcome::Report(rpc(request, start)?))
}

fn executable() -> Result<PathBuf> {
    let name = format!("cirnet-toolchains{}", env::consts::EXE_SUFFIX);
    if let Some(path) = env::var_os("CIRNET_TOOLCHAINS_EXE").map(PathBuf::from) {
        ensure!(
            path.is_absolute() && path.is_file(),
            "CIRNET_TOOLCHAINS_EXE must point to an existing absolute executable"
        );
        return Ok(path);
    }
    let nearby = env::current_exe()?.with_file_name(&name);
    if nearby.is_file() {
        return Ok(nearby);
    }
    if let Some(root) = env::var_os("CIRNET_TOOLCHAINS_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("LOCALAPPDATA").map(|path| PathBuf::from(path).join("CIRNETLAB/Toolchains"))
        })
        .filter(|path| path.is_absolute())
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
    env::var_os("PATH")
        .into_iter()
        .flat_map(|path| env::split_paths(&path).collect::<Vec<_>>())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&name))
        .find(|file| file.is_file())
        .context(
            "Toolchains client unavailable. Run Toolchains Setup.ps1 or set CIRNET_TOOLCHAINS_EXE.",
        )
}

fn rpc(request: Value, start: bool) -> Result<Value> {
    let mut command = Command::new(executable()?);
    command
        .arg("request")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if start {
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
        command.env("PATH", self.path()?).envs(&self.variables);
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
        if requested == "npm.cmd" {
            let npm = self.tool(requested)?;
            let cli = npm
                .entrypoints
                .keys()
                .find(|path| path.file_name().is_some_and(|name| name == "npm-cli.js"))
                .context("Toolchains did not verify npm's executable JavaScript entry point")?;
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

pub(crate) fn resolve(repository: &Path) -> Result<Environment> {
    resolve_for(repository, &[])
}

pub(crate) fn resolve_for(repository: &Path, tools: &[&str]) -> Result<Environment> {
    let mut request = json!({"action":"resolve","repository":repository});
    if !tools.is_empty() {
        request["additional_tools"] = json!(tools);
    }
    let environment: Environment = serde_json::from_value(rpc(request, true)?)?;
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
    for requested in tools {
        environment.tool(requested)?;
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
