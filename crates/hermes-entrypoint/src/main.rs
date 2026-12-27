// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Container entrypoint binary replacing shell logic in `docker/entrypoint.sh`.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unimplemented,
        clippy::todo,
        clippy::unreachable
    )
)]

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read as _;
#[cfg(any(target_os = "linux", test))]
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const MAX_CAPTURE_BYTES: u64 = 1024;

#[derive(Debug, PartialEq, Eq)]
struct EntryConfig {
    app_home: PathBuf,
    target_uid: u32,
    target_gid: u32,
    explicit_non_default_uid: bool,
}

/// `${NAME:-default}`: unset or empty gives the default; anything else must be
/// ASCII digits (no sign, padding or whitespace) that fit a u32.
fn parse_id(name: &str, raw: Option<&OsStr>, default: u32) -> Result<u32, String> {
    let Some(raw) = raw.filter(|v| !v.is_empty()) else {
        return Ok(default);
    };
    let text = raw
        .to_str()
        .ok_or_else(|| format!("invalid numeric {name}: not UTF-8"))?;
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid numeric {name}: {text:?}"));
    }
    let parsed = text
        .parse::<u32>()
        .map_err(|_| format!("invalid numeric {name}: {text:?}"))?;
    if parsed == 0 || parsed == u32::MAX {
        return Err(format!("{name} must be between 1 and {}", u32::MAX - 1));
    }
    Ok(parsed)
}

fn build_config(
    home: Option<&OsStr>,
    uid: Option<&OsStr>,
    gid: Option<&OsStr>,
) -> Result<EntryConfig, String> {
    // Preserve exact non-empty HERMES_HOME bytes (whitespace and non-UTF-8 paths).
    let app_home = match home {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from("/data"),
    };
    let target_uid = parse_id("HERMES_UID", uid, 10_000)?;
    let target_gid = parse_id("HERMES_GID", gid, target_uid)?;
    let explicit_non_default_uid = uid.is_some_and(|v| !v.is_empty() && v != "10000");
    Ok(EntryConfig {
        app_home,
        target_uid,
        target_gid,
        explicit_non_default_uid,
    })
}

fn config_from_env() -> Result<EntryConfig, String> {
    let home = env::var_os("HERMES_HOME");
    let uid = env::var_os("HERMES_UID");
    let gid = env::var_os("HERMES_GID");
    build_config(home.as_deref(), uid.as_deref(), gid.as_deref())
}

const TRUSTED_BIN_DIRS: &[&str] = &["/usr/sbin", "/usr/bin", "/sbin", "/bin"];

/// A program missing from the trusted directories keeps an absolute path, so
/// running it fails. A `PATH` search as root could find a stand-in for `gosu`.
fn resolve_trusted_program(program: &str, tool_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = tool_dir {
        return dir.join(program);
    }
    TRUSTED_BIN_DIRS
        .iter()
        .map(|dir| Path::new(dir).join(program))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| Path::new("/usr/bin").join(program))
}

fn tool_command(program: &str, tool_dir: Option<&Path>) -> Command {
    Command::new(resolve_trusted_program(program, tool_dir))
}

fn run_quiet_status(program: &str, args: &[&OsStr], tool_dir: Option<&Path>) -> bool {
    tool_command(program, tool_dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn run_ignore_str(program: &str, args: &[&str], tool_dir: Option<&Path>) {
    let os_args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let _ = run_quiet_status(program, &os_args, tool_dir);
}

fn capture_u32(program: &str, args: &[&OsStr], tool_dir: Option<&Path>) -> Option<u32> {
    let mut child = tool_command(program, tool_dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut buf = Vec::new();
    let read_ok = child
        .stdout
        .take()?
        .take(MAX_CAPTURE_BYTES + 1)
        .read_to_end(&mut buf)
        .is_ok();
    let status = child.wait().ok()?;
    if !read_ok || buf.len() as u64 > MAX_CAPTURE_BYTES || !status.success() {
        return None;
    }
    String::from_utf8(buf).ok()?.trim().parse::<u32>().ok()
}

/// The entries after `label` on its line.
#[cfg(any(target_os = "linux", test))]
fn status_entries<'a>(
    status: &'a str,
    label: &str,
) -> Result<std::str::SplitWhitespace<'a>, String> {
    status
        .lines()
        .map(str::split_whitespace)
        .find_map(|mut parts| (parts.next() == Some(label)).then_some(parts))
        .ok_or_else(|| format!("failed to determine current ids: missing {label} line"))
}

/// The real, effective, saved and filesystem IDs on the `label` line.
#[cfg(any(target_os = "linux", test))]
fn parse_four_ids(status: &str, label: &str) -> Result<[u32; 4], String> {
    let mut parts = status_entries(status, label)?;
    let mut ids = [0u32; 4];
    for slot in &mut ids {
        let raw = parts
            .next()
            .ok_or_else(|| format!("failed to determine current ids: incomplete {label} line"))?;
        *slot = raw
            .parse::<u32>()
            .map_err(|_| format!("failed to determine current ids: invalid {label} entry"))?;
    }
    Ok(ids)
}

#[cfg(any(target_os = "linux", test))]
fn parse_proc_self_euid(status: &str) -> Result<u32, String> {
    let [ruid, euid, suid, _fsuid] = parse_four_ids(status, "Uid:")?;
    let [rgid, egid, sgid, _fsgid] = parse_four_ids(status, "Gid:")?;
    if euid != 0 && (ruid == 0 || suid == 0) {
        return Err("refusing mixed-privilege startup with root ruid/suid".to_string());
    }
    if euid != 0 && (rgid == 0 || egid == 0 || sgid == 0) {
        return Err(
            "refusing to start in the root group; set both ids, for example --user 1000:1000"
                .to_string(),
        );
    }
    // An entry that is not a number counts as the root group.
    if euid != 0 && status_entries(status, "Groups:")?.any(|gid| gid.parse::<NonZeroU32>().is_err())
    {
        return Err(
            "refusing to start with root as a supplementary group; remove --group-add 0"
                .to_string(),
        );
    }
    Ok(euid)
}

#[cfg(any(target_os = "linux", test))]
fn read_euid_from(path: &Path) -> Result<u32, String> {
    let status =
        fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    parse_proc_self_euid(&status)
}

fn current_euid() -> Result<u32, String> {
    #[cfg(target_os = "linux")]
    {
        read_euid_from(Path::new("/proc/self/status"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        capture_u32("id", &[OsStr::new("-u")], None)
            .ok_or_else(|| "failed to determine current uid".to_string())
    }
}

fn dir_owner_uid(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(path).ok().map(|m| m.uid())
    }
    #[cfg(not(unix))]
    {
        capture_u32(
            "stat",
            &[OsStr::new("-c"), OsStr::new("%u"), path.as_os_str()],
            None,
        )
    }
}

fn should_chown(explicit_non_default_uid: bool, owner_uid: Option<u32>, actual_uid: u32) -> bool {
    explicit_non_default_uid || owner_uid.unwrap_or(0) != actual_uid
}

fn reconcile_hermes_identity(
    cfg: &EntryConfig,
    tool_dir: Option<&Path>,
) -> Result<(u32, u32), String> {
    let uid_str = cfg.target_uid.to_string();
    let gid_str = cfg.target_gid.to_string();
    if !run_quiet_status(
        "getent",
        &[OsStr::new("group"), OsStr::new("hermes")],
        tool_dir,
    ) {
        run_ignore_str("groupadd", &["-o", "-g", &gid_str, "hermes"], tool_dir);
    }
    if !run_quiet_status("id", &[OsStr::new("-u"), OsStr::new("hermes")], tool_dir) {
        run_ignore_str(
            "useradd",
            &[
                "-m", "-o", "-u", &uid_str, "-g", &gid_str, "-s", "/bin/sh", "hermes",
            ],
            tool_dir,
        );
    }
    if capture_u32("id", &[OsStr::new("-g"), OsStr::new("hermes")], tool_dir)
        != Some(cfg.target_gid)
    {
        run_ignore_str("groupmod", &["-o", "-g", &gid_str, "hermes"], tool_dir);
    }
    if capture_u32("id", &[OsStr::new("-u"), OsStr::new("hermes")], tool_dir)
        != Some(cfg.target_uid)
    {
        run_ignore_str(
            "usermod",
            &["-o", "-u", &uid_str, "-g", &gid_str, "hermes"],
            tool_dir,
        );
    }
    let actual_uid = capture_u32("id", &[OsStr::new("-u"), OsStr::new("hermes")], tool_dir)
        .ok_or_else(|| "failed to determine uid for user 'hermes'".to_string())?;
    let actual_gid = capture_u32("id", &[OsStr::new("-g"), OsStr::new("hermes")], tool_dir)
        .ok_or_else(|| "failed to determine gid for user 'hermes'".to_string())?;
    if actual_uid == 0 || actual_gid == 0 {
        return Err(format!(
            "refusing to run as root identity {actual_uid}:{actual_gid}"
        ));
    }
    if actual_uid != cfg.target_uid || actual_gid != cfg.target_gid {
        return Err(format!(
            "resolved identity {actual_uid}:{actual_gid} does not match requested {}:{}",
            cfg.target_uid, cfg.target_gid
        ));
    }
    Ok((actual_uid, actual_gid))
}

/// The shell's `exec` status when the program cannot run: 127 when it is not
/// found, 126 when it is found but cannot be executed.
fn exec_failure_code(err: &std::io::Error) -> u8 {
    if err.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

#[cfg(unix)]
fn exec_command(program: &OsString, args: &[OsString]) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let err = Command::new(program).args(args).exec();
    eprintln!(
        "hermes-entrypoint: exec: {}: {err}",
        program.to_string_lossy()
    );
    ExitCode::from(exec_failure_code(&err))
}

#[cfg(not(unix))]
fn exec_command(program: &OsString, args: &[OsString]) -> ExitCode {
    match Command::new(program).args(args).status() {
        Ok(status) => ExitCode::from(u8::try_from(status.code().unwrap_or(1)).unwrap_or(1)),
        Err(err) => {
            eprintln!(
                "hermes-entrypoint: exec: {}: {err}",
                program.to_string_lossy()
            );
            ExitCode::from(exec_failure_code(&err))
        }
    }
}

/// Creates the home directory if it is missing. Only its owner can open it, whatever the
/// umask. Missing parents keep the umask's mode, so the agent can still reach its home.
fn create_home(path: &Path) -> Result<(), String> {
    let failed = |e| format!("failed to create {}: {e}", path.display());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(failed)?;
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(failed)
}

fn prepare_command_for(
    argv: &[OsString],
    cfg: &EntryConfig,
    euid: u32,
    tool_dir: Option<&Path>,
) -> Result<Option<(OsString, Vec<OsString>)>, String> {
    if euid == 0 {
        let (actual_uid, actual_gid) = reconcile_hermes_identity(cfg, tool_dir)?;
        create_home(&cfg.app_home)?;
        if should_chown(
            cfg.explicit_non_default_uid,
            dir_owner_uid(&cfg.app_home),
            actual_uid,
        ) {
            let owner = OsString::from(format!("{actual_uid}:{actual_gid}"));
            let _ = run_quiet_status(
                "chown",
                &[
                    OsStr::new("-RP"),
                    OsStr::new("--"),
                    owner.as_os_str(),
                    cfg.app_home.as_os_str(),
                ],
                tool_dir,
            );
        }
        let gosu = resolve_trusted_program("gosu", tool_dir).into_os_string();
        let mut gosu_args = vec![OsString::from(format!("{actual_uid}:{actual_gid}"))];
        gosu_args.extend(argv.iter().cloned());
        return Ok(Some((gosu, gosu_args)));
    }

    create_home(&cfg.app_home)?;
    Ok(argv
        .split_first()
        .map(|(program, rest)| (program.clone(), rest.to_vec())))
}

/// The program and arguments to exec; `None` when not root and no command was
/// given (the shell's bare `exec` then exits 0).
fn prepare_command(argv: &[OsString]) -> Result<Option<(OsString, Vec<OsString>)>, String> {
    let cfg = config_from_env()?;
    let euid = current_euid()?;
    prepare_command_for(argv, &cfg, euid, None)
}

fn main() -> ExitCode {
    let argv: Vec<OsString> = env::args_os().skip(1).collect();
    match prepare_command(&argv) {
        Ok(Some((program, args))) => exec_command(&program, &args),
        Ok(None) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("hermes-entrypoint: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
