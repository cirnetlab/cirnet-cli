# CIRNETLAB CLI

[English documentation](docs/en/index.md) · [Tài liệu tiếng Việt](docs/vi/index.md) · [Changelog](CHANGELOG.md)

**CIRNETLAB CLI (`cnl`)** manages Git repositories and local Toolchains environments on Windows x64, Ubuntu 26.04 LTS x64, and macOS ARM64. The complete CIRNETLAB system launcher requires Windows x64.

<p align="center">
  <img src="assets/menu_interface.png" alt="CIRNETLAB CLI" width="750" />
</p>

<details>
<summary>View Repository Manager</summary>

<p align="center">
  <img src="assets/menu_repository.png" alt="CIRNETLAB Repository Manager" width="750" />
</p>
</details>

<details>
<summary>View Terminal</summary>

<p align="center">
  <img src="assets/terminal.png" alt="Terminal" width="750" />
</p>
</details>

## 1. Install Tools

| Tool | Requirements |
| --- | --- |
| [Git](https://git-scm.com/downloads/win) | Clone and manage source code |
| [Rust & Cargo](https://rustup.rs/) | **1.99.1**, as specified in `rust-toolchain.toml` |
| [PowerShell](https://learn.microsoft.com/powershell/scripting/install/installing-powershell-on-windows) | **7.4+** (`pwsh`) |
| [Visual Studio 2022](https://visualstudio.microsoft.com/vs/older-downloads/) | **Desktop development with C++**, MSVC x64 and Windows SDK |
| [CMake](https://cmake.org/download/) | Remote native candidate tooling |
| [Node.js](https://nodejs.org/en/download) | **26.x**, including npm |

`cnl` **does not automatically install** the system toolchain. Cargo and npm automatically download the required dependencies during the build process. **Python `venv` is not required to run the Browser Interface**; Python is only used for certain specialized tests.

## 2. Open the CNL Command Line Interface

- In the `cirnet-cli` directory, enter the following commands:

```powershell
# Build CNL command
cargo build --release --locked
# Run CNL command
cargo run --release
```

## 3. Prepare the Source Code

Place **7 repositories at the same directory level** within a workspace directory.

```powershell
$workspace = "C:\CIRNETLAB"
New-Item -ItemType Directory -Force $workspace | Out-Null
Set-Location $workspace

$repos = @(
  "cirnet-cli", "cirnet-contracts", "cirnet-database",
  "cirnet-hardware", "cirnet-remote",
  "cirnet-interface", "cirnet-embedded-hardware"
)
foreach ($repo in $repos) {
  git clone "https://github.com/cirnetlab/$repo.git"
}
Set-Location .\cirnet-cli
```

GitHub access permissions are required for private repositories. If all 7 local directories already exist, skip the cloning step and open the `cirnet-cli` directory directly.

## 4. Build and Open the Browser Interface

From the `cirnet-cli` directory, set `$reviewedNhspiceDirectory` to the extracted Windows x64 NHSPICE package and `$reviewedNhspiceSha256` to the reviewed SHA-256 of its `manifest.json`. See [Remote's native candidate guide](https://github.com/cirnetlab/cirnet-remote/blob/master/docs/en/operations/native-candidate.md).

```powershell
# Check the toolchain
cnl doctor
# Verify the environment
cnl setup
# Build the program
cnl build --all --nhspice-package $reviewedNhspiceDirectory --nhspice-manifest-sha256 $reviewedNhspiceSha256
# Open the Browser Interface
cnl run --desktop interface --initialize-db
```

- `cargo install` installs `cnl.exe` (by default in `%USERPROFILE%\.cargo\bin`). If the `cnl` command is not yet recognized, reopen the terminal and check `PATH`.
- `cnl doctor` checks the toolchain; `cnl setup` verifies the environment.
- The system build uses the reviewed NHSPICE package and stores the native candidate **outside the Git checkout**.
- `--initialize-db` is only for the **initial SQLite creation** in a new profile. For subsequent runs, use `cnl run --desktop interface`.

| Mode | Command | Default URL |
| --- | --- | --- |
| Development (Vite, hot reload) | `cnl run --desktop interface` | http://127.0.0.1:5173 |
| Packaged (Rust Remote serves the built web interface) | `cnl run --desktop interface --mode packaged` | http://127.0.0.1:8000 |

The Vue/TypeScript interface belongs to `cirnet-interface`; the Rust REST/WebSocket backend belongs to `cirnet-remote`. Use `cnl stop` before switching modes within the same profile.

## 5. Common Commands

| Command | Function |
| --- | --- |
| `cargo build --release` | Build the program |
| `cargo run --release` | Run the program |
| `cnl build --all --nhspice-package <DIR> --nhspice-manifest-sha256 <SHA256>` | Build and package the native candidate |
| `cnl run --desktop interface` | Run the Browser interface |
| `cnl tui --lang vi` | Open the TUI in Vietnamese |
| `cnl repos` | Open the Multi-Repository Manager |
| `cnl status` | Check services |
| `cnl stop` | Stop the CLI-managed runtime session |
| `cnl verify` | Verify the native candidate |
| `cnl setup --browser` | Install Chromium for Playwright (optional) |
