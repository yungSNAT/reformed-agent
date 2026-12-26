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

fn resolve_trusted_program(program: &str, tool_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = tool_dir {
        return dir.join(program);
    }
    TRUSTED_BIN_DIRS
        .iter()
        .map(|dir| Path::new(dir).join(program))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from(program))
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

fn parse_four_ids(line: &str, label: &str) -> Result<[u32; 4], String> {
    let mut parts = line.split_whitespace();
    if parts.next() != Some(label) {
        return Err(format!(
            "failed to determine current uid: malformed {label} line"
        ));
    }
    let mut ids = [0u32; 4];
    for slot in &mut ids {
        let raw = parts
            .next()
            .ok_or_else(|| format!("failed to determine current uid: incomplete {label} line"))?;
        *slot = raw
            .parse::<u32>()
            .map_err(|_| format!("failed to determine current uid: invalid {label} entry"))?;
    }
    Ok(ids)
}

fn parse_proc_self_euid(status: &str) -> Result<u32, String> {
    let uid_line = status
        .lines()
        .find(|line| line.starts_with("Uid:"))
        .ok_or_else(|| "failed to determine current uid: missing Uid line".to_string())?;
    let [ruid, euid, suid, _fsuid] = parse_four_ids(uid_line, "Uid:")?;
    if euid != 0 && (ruid == 0 || suid == 0) {
        return Err("refusing mixed-privilege startup with root ruid/suid".to_string());
    }
    if let Some(gid_line) = status.lines().find(|line| line.starts_with("Gid:")) {
        let [_rgid, egid, _sgid, _fsgid] = parse_four_ids(gid_line, "Gid:")?;
        if euid != 0 && egid == 0 {
            return Err("refusing mixed-privilege startup with root egid".to_string());
        }
    }
    Ok(euid)
}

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

fn prepare_command_for(
    argv: &[OsString],
    cfg: &EntryConfig,
    euid: u32,
    tool_dir: Option<&Path>,
) -> Result<Option<(OsString, Vec<OsString>)>, String> {
    if euid == 0 {
        let (actual_uid, actual_gid) = reconcile_hermes_identity(cfg, tool_dir)?;
        fs::create_dir_all(&cfg.app_home)
            .map_err(|e| format!("failed to create {}: {e}", cfg.app_home.display()))?;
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

    fs::create_dir_all(&cfg.app_home)
        .map_err(|e| format!("failed to create {}: {e}", cfg.app_home.display()))?;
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
mod tests {
    use super::{build_config, capture_u32, exec_failure_code, parse_proc_self_euid, should_chown};
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn defaults_and_overrides_match_entrypoint_contract() {
        let def = build_config(None, None, None).expect("default config");
        assert_eq!(def.app_home, PathBuf::from("/data"));
        assert_eq!(def.target_uid, 10_000);
        assert_eq!(def.target_gid, 10_000);
        assert!(!def.explicit_non_default_uid);

        let custom = build_config(
            Some(OsStr::new("/srv/hermes")),
            Some(OsStr::new("1001")),
            None,
        )
        .expect("custom uid");
        assert_eq!(custom.app_home, PathBuf::from("/srv/hermes"));
        assert_eq!(custom.target_uid, 1001);
        assert_eq!(custom.target_gid, 1001);
        assert!(custom.explicit_non_default_uid);

        let split_gid = build_config(
            Some(OsStr::new("")),
            Some(OsStr::new("10000")),
            Some(OsStr::new("2000")),
        )
        .expect("split gid");
        assert_eq!(split_gid.app_home, PathBuf::from("/data"));
        assert_eq!(split_gid.target_uid, 10_000);
        assert_eq!(split_gid.target_gid, 2000);
        assert!(!split_gid.explicit_non_default_uid);
    }

    #[test]
    fn preserves_non_empty_whitespace_home_and_rejects_bad_ids() {
        let ws = build_config(Some(OsStr::new(" /srv/hermes ")), None, None).expect("ws home");
        assert_eq!(ws.app_home, PathBuf::from(" /srv/hermes "));
        for bad in [
            "0",
            "000",
            "4294967295",
            "not-a-uid",
            "  ",
            " 1001 ",
            "+1000",
            "-1",
            "4294967296",
        ] {
            assert!(
                build_config(None, Some(OsStr::new(bad)), None).is_err(),
                "{bad:?}"
            );
        }
        assert!(build_config(None, Some(OsStr::new("1000")), Some(OsStr::new("0"))).is_err());
        assert!(build_config(None, Some(OsStr::new("1000")), Some(OsStr::new("bad-gid"))).is_err());
        let padded = build_config(None, Some(OsStr::new("010000")), None).expect("leading zero");
        assert_eq!(padded.target_uid, 10_000);
        assert!(
            padded.explicit_non_default_uid,
            "shell compares the text, not the number"
        );
    }

    #[test]
    fn exec_failures_use_the_shell_status() {
        use std::io::{Error, ErrorKind};
        assert_eq!(exec_failure_code(&Error::from(ErrorKind::NotFound)), 127);
        assert_eq!(
            exec_failure_code(&Error::from(ErrorKind::PermissionDenied)),
            126
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_ids_are_rejected_not_defaulted() {
        use std::os::unix::ffi::OsStrExt;
        let bad = OsStr::from_bytes(b"10\xff01");
        assert!(build_config(None, Some(bad), None).is_err());
        assert!(build_config(None, Some(OsStr::new("1000")), Some(bad)).is_err());
    }

    #[test]
    fn chown_predicate_matches_shell_branches() {
        assert!(should_chown(true, Some(10_000), 10_000));
        assert!(should_chown(false, Some(0), 10_000));
        assert!(should_chown(false, None, 10_000));
        assert!(!should_chown(false, Some(10_000), 10_000));
    }

    #[test]
    fn parses_proc_self_euid_and_fails_closed() {
        use super::read_euid_from;
        assert_eq!(
            parse_proc_self_euid("Name:\thermes\nUid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\n"),
            Ok(0)
        );
        assert_eq!(
            parse_proc_self_euid("Uid:\t1000\t1001\t1001\t1001\nGid:\t1000\t1000\t1000\t1000\n"),
            Ok(1001)
        );
        for bad in [
            "",
            "Name:\thermes\n",
            "Uid:extra\t1000\t1000\t1000\t1000\n",
            "Uid:\t1000\n",
            "Uid:\t1000\troot\t1000\t1000\n",
            "Uid:\t0\t1000\t1000\t1000\n",
            "Uid:\t1000\t1000\t0\t1000\n",
            "Uid:\t1000\t1000\t1000\t1000\nGid:\t1000\t0\t1000\t1000\n",
        ] {
            assert!(parse_proc_self_euid(bad).is_err(), "{bad:?}");
        }
        let missing = std::env::temp_dir().join(format!(
            "hermes-entrypoint-missing-status-{}",
            std::process::id()
        ));
        assert!(read_euid_from(&missing).is_err());
        let ok_file =
            std::env::temp_dir().join(format!("hermes-entrypoint-status-{}", std::process::id()));
        std::fs::write(&ok_file, "Uid:\t1201\t1201\t1201\t1201\n").expect("write fixture");
        assert_eq!(read_euid_from(&ok_file), Ok(1201));
        let _ = std::fs::remove_file(&ok_file);
    }

    #[cfg(unix)]
    struct TempFixture(PathBuf);

    #[cfg(unix)]
    impl TempFixture {
        fn new() -> Self {
            use std::os::unix::fs::DirBuilderExt;
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "hermes-entrypoint-unit-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&root)
                .expect("fixture dir");
            std::fs::create_dir(root.join("bin")).expect("bin dir");
            std::fs::create_dir(root.join("state")).expect("state dir");
            Self(root)
        }

        fn stub(&self, name: &str, body: &str) {
            use std::os::unix::fs::PermissionsExt;
            let p = self.0.join("bin").join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}")).expect("stub");
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        }
    }

    #[cfg(unix)]
    impl Drop for TempFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn root_reconcile_prepares_gosu_and_refuses_bad_identity() {
        use super::{prepare_command_for, EntryConfig};
        use std::ffi::OsString;
        use std::os::unix::fs::symlink;

        let fx = TempFixture::new();
        let (bin, state, home) = (fx.0.join("bin"), fx.0.join("state"), fx.0.join("home"));
        fx.stub(
            "id",
            "d=$(dirname \"$0\")/../state\ncase \"$*\" in\n  \"-u hermes\") [ -f \"$d/u\" ] && printf '1201\\n' ;;\n  \"-g hermes\") [ -f \"$d/g\" ] && printf '1301\\n' ;;\n  *) exit 1 ;;\nesac\n",
        );
        fx.stub("getent", "exit 2\n");
        fx.stub(
            "groupadd",
            "d=$(dirname \"$0\")/../state\nn=${0##*/}\nprintf '%s %s\\n' \"$n\" \"$*\" >> \"$d/calls\"\ncase \"$n\" in groupmod) : > \"$d/g\" ;; usermod) : > \"$d/u\" ;; esac\n",
        );
        for name in ["useradd", "groupmod", "usermod", "chown"] {
            symlink("groupadd", bin.join(name)).expect("alias");
        }
        let cfg = EntryConfig {
            app_home: home.clone(),
            target_uid: 1201,
            target_gid: 1301,
            explicit_non_default_uid: true,
        };
        let argv = vec![OsString::from("reformed"), OsString::from("gateway")];
        let cmd = prepare_command_for(&argv, &cfg, 0, Some(&bin)).expect("root prepare");
        assert_eq!(
            cmd,
            Some((
                bin.join("gosu").into_os_string(),
                vec![
                    OsString::from("1201:1301"),
                    argv[0].clone(),
                    argv[1].clone()
                ]
            ))
        );
        let calls = std::fs::read_to_string(state.join("calls")).expect("calls");
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            [
                "groupadd -o -g 1301 hermes",
                "useradd -m -o -u 1201 -g 1301 -s /bin/sh hermes",
                "groupmod -o -g 1301 hermes",
                "usermod -o -u 1201 -g 1301 hermes",
                &format!("chown -RP -- 1201:1301 {}", home.display()),
            ]
        );
        for (uid, gid, needle) in [
            (0, 1301, "refusing to run as root"),
            (1201, 0, "refusing to run as root"),
            (10_000, 1301, "does not match requested"),
        ] {
            fx.stub(
                "id",
                &format!("case \"$*\" in \"-u hermes\") printf '{uid}\\n' ;; \"-g hermes\") printf '{gid}\\n' ;; *) exit 1 ;; esac\n"),
            );
            let err = prepare_command_for(&argv, &cfg, 0, Some(&bin)).unwrap_err();
            assert!(err.contains(needle), "{uid}:{gid} -> {err}");
        }
    }

    #[test]
    fn missing_id_command_returns_none() {
        assert_eq!(
            capture_u32("__nonexistent_entrypoint_tool__", &[OsStr::new("-u")], None),
            None
        );
    }
}
