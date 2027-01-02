// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#![cfg(windows)]

use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const ASSET_NAMES: &[&str] = &[
    "reformed-agent-windows-x86_64.zip",
    "hermes-windows-x86_64.zip",
    "reformed-agent-windows-aarch64.zip",
    "reformed-agent-windows-i686.zip",
];
const VERSION: &str = "v9.9.9";
const CLEARED_ENV: &str = "HERMES_VERSION HERMES_INSTALL_DIR INSTALL_DIR HERMES_HOME \
    REFORMED_AGENT_HOME HERMES_AGENT_ULTRA_HOME HERMES_REPO HERMES_RELEASE_BASE_URL \
    HERMES_NO_MODIFY_PATH HERMES_REQUIRE_SIGNATURE INSTALL_LEGACY_ALIAS RUN_SETUP_MODE";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn test_temp_root() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(|path| PathBuf::from(path).join("Temp"))
        .filter(|path| path.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

fn fixture_dir(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(test_temp_root())
        .expect("create fixture root")
}

fn output_text(output: &Output) -> String {
    format!(
        "status={:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn resolve_shell(name: &str) -> Option<PathBuf> {
    let output = Command::new("where").arg(name).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let path = PathBuf::from(stdout.lines().next()?.trim());
    path.is_file().then_some(path)
}

fn available_shells() -> Vec<PathBuf> {
    let shells: Vec<PathBuf> = ["pwsh", "powershell"]
        .into_iter()
        .filter_map(resolve_shell)
        .collect();
    assert!(
        !shells.is_empty(),
        "Windows PowerShell 5.1 or PowerShell 7 is required"
    );
    shells
}

fn current_user_sid() -> String {
    let output = Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .expect("run whoami /user");
    assert!(
        output.status.success(),
        "whoami failed: {}",
        output_text(&output)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text.lines().next().unwrap_or("");
    let sid = line
        .split(',')
        .nth(1)
        .unwrap_or("")
        .trim()
        .trim_matches('"');
    assert!(sid.starts_with("S-1-"), "unexpected SID: {line:?}");
    sid.to_string()
}

fn version_tool() -> PathBuf {
    let system_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    ["System32/tar.exe", "System32/curl.exe"]
        .into_iter()
        .map(|candidate| system_root.join(candidate))
        .find(|path| path.is_file())
        .expect("no System32 tar.exe or curl.exe for the staged executable")
}

struct LoopbackServer {
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoopbackServer {
    fn start(sums: Vec<u8>, zip: Vec<u8>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback server");
        let port = listener.local_addr().expect("read listener address").port();
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !stop_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => serve_request(stream, &sums, &zip),
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_request(mut stream: TcpStream, sums: &[u8], zip: &[u8]) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut request = Vec::new();
    let mut buf = [0u8; 1024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") && request.len() < 8192 {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => request.extend_from_slice(&buf[..read]),
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(_) => break,
        }
    }
    let request_text = String::from_utf8_lossy(&request);
    let target = request_text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("");
    let (status, body): (&str, &[u8]) = if target == "/SHA256SUMS" {
        ("200 OK", sums)
    } else if ASSET_NAMES.iter().any(|name| target == format!("/{name}")) {
        ("200 OK", zip)
    } else {
        ("404 Not Found", b"not found")
    };
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

/// A directory that can be created in and deleted through, but cannot be listed,
/// matching what a standard user gets from C:\Windows\TEMP.
struct RestrictedParent {
    path: PathBuf,
    sid: String,
    restored: bool,
}

impl RestrictedParent {
    fn new(root: &Path) -> Self {
        let path = root.join("restricted-temp");
        fs::create_dir(&path).expect("create restricted temp parent");
        let parent = Self {
            path,
            sid: current_user_sid(),
            restored: false,
        };
        let deny = format!("*{}:(RD)", parent.sid);
        parent.icacls(&["/deny", &deny]);
        parent
    }

    fn icacls(&self, args: &[&str]) {
        let output = Command::new("icacls")
            .arg(&self.path)
            .args(args)
            .output()
            .expect("run icacls");
        assert!(
            output.status.success(),
            "icacls failed: {}",
            output_text(&output)
        );
    }

    fn restore(&mut self) {
        if self.restored {
            return;
        }
        let remove = format!("*{}", self.sid);
        self.icacls(&["/remove:d", &remove]);
        self.restored = true;
    }

    fn entries(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.path)
            .expect("list restored restricted parent")
            .map(|entry| {
                entry
                    .expect("read dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }
}

impl Drop for RestrictedParent {
    fn drop(&mut self) {
        if !self.restored {
            let remove = format!("*{}", self.sid);
            let _ = Command::new("icacls")
                .arg(&self.path)
                .args(["/remove:d", &remove])
                .output();
            self.restored = true;
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn install_command(
    shell: &Path,
    base_url: &str,
    install_dir: &Path,
    home_dir: &Path,
    temp_dir: &Path,
) -> Command {
    let system_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let mut path_dirs = vec![system_root.join("System32"), system_root];
    if let Some(parent) = shell.parent() {
        path_dirs.push(parent.to_path_buf());
    }
    let mut command = Command::new(shell);
    command
        .current_dir(repo_root())
        .args(["-NoProfile", "-NonInteractive"])
        .args(["-ExecutionPolicy", "Bypass", "-File"])
        .arg(repo_root().join("scripts/install.ps1"))
        .args(["-Version", VERSION, "-ReleaseBaseUrl", base_url])
        .arg("-InstallDir")
        .arg(install_dir)
        .arg("-HermesHome")
        .arg(home_dir)
        .args(["-NoModifyPath", "-SkipSetup"])
        .env("TEMP", temp_dir)
        .env("TMP", temp_dir)
        .env(
            "PATH",
            std::env::join_paths(path_dirs).expect("join test PATH"),
        )
        .env_remove("PSModulePath");
    for name in CLEARED_ENV.split_whitespace() {
        command.env_remove(name);
    }
    command
}

fn run_installer(
    shell: &Path,
    base_url: &str,
    fixture_root: &Path,
    restricted_temp: &Path,
) -> (Output, PathBuf) {
    let install_dir = fixture_root.join("bin");
    let home_dir = fixture_root.join("home");
    let output = install_command(shell, base_url, &install_dir, &home_dir, restricted_temp)
        .output()
        .expect("run scripts/install.ps1");
    (output, install_dir)
}

fn prepare_payload(fixture_root: &Path, shell: &Path) -> (Vec<u8>, Vec<u8>) {
    let stage = fixture_root.join("stage");
    fs::create_dir(&stage).expect("create stage dir");
    fs::copy(version_tool(), stage.join("reformed.exe")).expect("stage reformed.exe");
    let zip_path = fixture_root.join("payload.zip");
    let output = Command::new(shell)
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(
            "Add-Type -AssemblyName System.IO.Compression.FileSystem; \
             [IO.Compression.ZipFile]::CreateFromDirectory($env:HERMES_TEST_STAGE, $env:HERMES_TEST_ZIP); \
             (Get-FileHash -LiteralPath $env:HERMES_TEST_ZIP -Algorithm SHA256).Hash.ToLowerInvariant()",
        )
        .env_remove("PSModulePath")
        .env("HERMES_TEST_STAGE", &stage)
        .env("HERMES_TEST_ZIP", &zip_path)
        .output()
        .expect("create release zip");
    assert!(
        output.status.success(),
        "zip creation failed: {}",
        output_text(&output)
    );
    let hash = String::from_utf8_lossy(&output.stdout)
        .trim()
        .to_lowercase();
    assert_eq!(hash.len(), 64, "unexpected hash output: {hash:?}");
    let sums = ASSET_NAMES
        .iter()
        .map(|name| format!("{hash}  {name}"))
        .collect::<Vec<_>>()
        .join("\n");
    let zip = fs::read(&zip_path).expect("read payload zip");
    (sums.into_bytes(), zip)
}

const REMOVE_TEMP_DIRECTORY_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
. $env:HERMES_TEST_INSTALL_PS1 -HermesHome $env:HERMES_TEST_HOME

$readOnlyCase = Join-Path $env:HERMES_TEST_ROOT 'readonly-case'
$nested = Join-Path $readOnlyCase 'nested'
New-Item -ItemType Directory -Path $nested | Out-Null
$readOnlyFile = Join-Path $nested 'read-only.txt'
[IO.File]::WriteAllText($readOnlyFile, 'read-only')
[IO.File]::SetAttributes($readOnlyFile, [IO.FileAttributes]::ReadOnly)
Remove-TempDirectory -Path $readOnlyCase
if ([IO.Directory]::Exists($readOnlyCase)) { throw 'Remove-TempDirectory left a read-only tree behind' }

$lockedCase = Join-Path $env:HERMES_TEST_ROOT 'locked-case'
$lockedFile = Join-Path $lockedCase 'locked.txt'
$removable = Join-Path $lockedCase 'removable'
New-Item -ItemType Directory -Path $lockedCase, $removable | Out-Null
[IO.File]::WriteAllText($lockedFile, 'locked')
[IO.File]::WriteAllText((Join-Path $removable 'nested.txt'), 'nested')
$lock = [IO.File]::Open($lockedFile, 'Open', 'ReadWrite', 'None')
try {
    Remove-TempDirectory -Path $lockedCase
    if (-not [IO.File]::Exists($lockedFile)) { throw 'Remove-TempDirectory removed a locked file' }
    if ([IO.Directory]::Exists($removable)) { throw 'Remove-TempDirectory kept an unlocked nested directory' }
} finally {
    $lock.Dispose()
}
Remove-TempDirectory -Path $lockedCase
if ([IO.Directory]::Exists($lockedCase)) { throw 'Remove-TempDirectory left a case behind after unlock' }
Write-Output 'REMOVE_TEMP_DIRECTORY_OK'
"#;

#[test]
fn powershell_installer_cleans_temp_directory_without_parent_list_access() {
    for shell in &available_shells() {
        let fixture = fixture_dir("hermes-install-cleanup-");
        let mut restricted = RestrictedParent::new(fixture.path());
        let (sums, zip) = prepare_payload(fixture.path(), shell);
        let server = LoopbackServer::start(sums, zip);
        let (output, install_dir) =
            run_installer(shell, &server.base_url(), fixture.path(), &restricted.path);
        assert!(
            output.status.success(),
            "{} failed to clean its temp directory: {}",
            shell.display(),
            output_text(&output)
        );
        assert!(
            output_text(&output).contains("Installed to"),
            "missing install confirmation: {}",
            output_text(&output)
        );
        assert!(
            install_dir.join("reformed.exe").is_file(),
            "installed binary missing: {}",
            output_text(&output)
        );
        restricted.restore();
        assert!(
            restricted.entries().is_empty(),
            "installer left entries in restricted TEMP: {:?} ({})",
            restricted.entries(),
            shell.display()
        );
        fs::remove_dir_all(&restricted.path).expect("remove restricted parent");
    }
}

#[test]
fn powershell_installer_keeps_original_error_when_cleaning_restricted_temp() {
    for shell in &available_shells() {
        let fixture = fixture_dir("hermes-install-cleanup-");
        let mut restricted = RestrictedParent::new(fixture.path());
        let (_sums, zip) = prepare_payload(fixture.path(), shell);
        let bad_sums = ASSET_NAMES
            .iter()
            .map(|name| format!("{}  {name}", "0".repeat(64)))
            .collect::<Vec<_>>()
            .join("\n");
        let server = LoopbackServer::start(bad_sums.into_bytes(), zip);
        let (output, _install_dir) =
            run_installer(shell, &server.base_url(), fixture.path(), &restricted.path);
        let text = output_text(&output);
        assert!(
            !output.status.success(),
            "mismatched SHA256SUMS must fail: {text}"
        );
        assert!(
            text.contains("Refusing to install") && text.contains("does not match SHA256SUMS"),
            "original install error was masked or missing: {text}"
        );
        assert!(
            !text.contains("Access is denied") && !text.contains("Win32Exception"),
            "temp cleanup error leaked into installer failure: {text}"
        );
        restricted.restore();
        assert!(
            restricted.entries().is_empty(),
            "failed installer left entries in restricted TEMP: {:?} ({})",
            restricted.entries(),
            shell.display()
        );
        fs::remove_dir_all(&restricted.path).expect("remove restricted parent");
    }
}

#[test]
fn remove_temp_directory_handles_read_only_and_locked_files() {
    for shell in &available_shells() {
        let fixture = fixture_dir("hermes-cleanup-helper-");
        let output = Command::new(shell)
            .args(["-NoProfile", "-NonInteractive"])
            .args(["-ExecutionPolicy", "Bypass", "-Command"])
            .arg(REMOVE_TEMP_DIRECTORY_SCRIPT)
            .env_remove("PSModulePath")
            .env(
                "HERMES_TEST_INSTALL_PS1",
                repo_root().join("scripts/install.ps1"),
            )
            .env("HERMES_TEST_HOME", fixture.path().join("home"))
            .env("HERMES_TEST_ROOT", fixture.path())
            .output()
            .expect("run Remove-TempDirectory checks");
        assert!(
            output.status.success(),
            "{} failed: {}",
            shell.display(),
            output_text(&output)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("REMOVE_TEMP_DIRECTORY_OK"),
            "missing marker from {}: {}",
            shell.display(),
            output_text(&output)
        );
    }
}
