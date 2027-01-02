// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::ffi::OsString;
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::TempDir;

use super::exec_guard::{
    is_allowed_guard_env_key, read_answer, read_bounded_stdout, scrubbed_guard_env_from, take_pipe,
    write_event_stdin, GuardExecError, MAX_GUARD_STDOUT_BYTES,
};
use super::*;

const DENY: &str =
    r#"{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"no"}}"#;

const BLOCKED_ENV: &str = "\
    OPENAI_API_KEY GH_TOKEN GITHUB_TOKEN ANTHROPIC_API_KEY ANTHROPIC_BASE_URL \
    OPENROUTER_API_KEY GEMINI_API_KEY GOOGLE_API_KEY AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY \
    HERMES_GATEWAY_TOKEN HERMES_GATEWAY_URL CUSTOM_SECRET DB_PASSWORD \
    XDG_SECRET_TOKEN LC_API_KEY LC_SESSION_COOKIE XDG_SESSION_COOKIE UNLISTED_VAR A";

const ALLOWED_ENV: &str = "\
    PATH HOME USERPROFILE SYSTEMROOT WINDIR PATHEXT TMP TEMP TMPDIR \
    LANG LC_ALL TERM XDG_CONFIG_HOME HERMES_HOME REFORMED_AGENT_HOME HERMES_AGENT_ULTRA_HOME \
    HERMES_PROFILE APPDATA LOCALAPPDATA";

struct EnvRestore(Vec<(&'static str, Option<OsString>)>);

impl EnvRestore {
    fn set(pairs: &[(&'static str, &str)]) -> Self {
        let mut saved = Vec::with_capacity(pairs.len());
        for &(key, value) in pairs {
            saved.push((key, std::env::var_os(key)));
            std::env::set_var(key, value);
        }
        Self(saved)
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (key, original) in self.0.drain(..).rev() {
            match original {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn tempdir() -> TempDir {
    tempfile::tempdir().expect("tempdir")
}

fn cwd() -> PathBuf {
    std::env::current_dir().expect("cwd")
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

type GuardRes = Result<Option<ToolGuardConfig>, String>;

async fn write_cfg(dir: &Path, body: &str) {
    tokio::fs::write(dir.join("config.yaml"), body)
        .await
        .expect("cfg");
}

async fn read_str(path: &Path) -> String {
    tokio::fs::read_to_string(path).await.expect("read string")
}

async fn canon(path: &Path) -> PathBuf {
    tokio::fs::canonicalize(path).await.expect("canonicalize")
}

async fn read_event(record: &Path) -> Value {
    let bytes = tokio::fs::read(record).await.expect("read event");
    serde_json::from_slice(&bytes).expect("event json")
}

async fn write_guard(dir: &Path, command: &str) {
    let body = format!("security:\n  tool_guard:\n    command: {command}\n");
    write_cfg(dir, &body).await;
}

/// A profile whose guard is `sh -c <script>`, with `$0` naming `record`.
async fn profile(script: &str, timeout_secs: u64) -> (TempDir, PathBuf) {
    let home = tempdir();
    let rec = home.path().join("event.json");
    let cfg = json!({ "security": { "tool_guard": {
        "command": "sh", "args": ["-c", script, rec.to_str().expect("utf8")],
        "timeout_secs": timeout_secs,
    }}});
    write_cfg(home.path(), &serde_yaml::to_string(&cfg).expect("yaml")).await;
    (home, rec)
}

fn named(command: &str, timeout_secs: u64) -> GuardRes {
    let args = Vec::new();
    Ok(Some(ToolGuardConfig {
        command: command.into(),
        args,
        timeout_secs,
    }))
}

async fn pin_read(pins: &Pins, managed: Option<&Path>, home: &Path) -> GuardRes {
    pins.guard(managed, home).await.map(|g| g.cloned())
}

async fn read_once(managed: Option<&Path>, home: &Path) -> GuardRes {
    pin_read(&Pins::default(), managed, home).await
}

async fn cmd(home: &Path, command: &str, dir: &Path) -> Result<(), String> {
    ask_command(read_once(None, home).await?.as_ref(), command, dir).await
}

async fn wr(home: &Path, path: &Path) -> Result<(), String> {
    ask_write(read_once(None, home).await?.as_ref(), path).await
}

async fn cmd_err(home: &Path, command: &str, dir: &Path) -> String {
    cmd(home, command, dir).await.expect_err("expected refusal")
}

async fn wr_err(home: &Path, path: &Path) -> String {
    wr(home, path).await.expect_err("expected refusal")
}

#[tokio::test]
async fn no_config_or_no_guard_allows_without_asking() {
    let home = tempdir();
    let (h, dir) = (home.path(), cwd());
    assert_eq!(cmd(h, "rm -rf x", &dir).await, Ok(()));
    write_cfg(h, "security:\n  allow_private_urls: true\n").await;
    assert_eq!(cmd(h, "rm -rf x", &dir).await, Ok(()));
    assert_eq!(wr(h, &h.join("x")).await, Ok(()));
}

#[tokio::test]
async fn command_event_carries_command_and_absolute_folder() {
    let (home, record) = profile("cat > \"$0\"", 15).await;
    let dir = cwd();
    assert_eq!(cmd(home.path(), "echo hi", Path::new(".")).await, Ok(()));
    let ev = read_event(&record).await;
    assert_eq!(ev["hook_event_name"], "PreToolUse");
    assert_eq!(ev["tool_name"], "Bash");
    assert_eq!(ev["tool_input"]["command"], "echo hi");
    assert_eq!(ev["cwd"], dir.to_str().expect("utf8 cwd"));
}

#[tokio::test]
async fn write_event_names_target_and_landing_and_asks_codex_route() {
    let (home, record) = profile("printf '%s' \"$1\" > \"$0.args\"; cat > \"$0\"", 15).await;
    let target = home.path().join("new").join("file.txt");
    assert_eq!(wr(home.path(), &target).await, Ok(()));
    let ev = read_event(&record).await;
    assert_eq!(ev["tool_name"], "apply_patch");
    let hdr = ev["tool_input"]["command"].as_str().expect("str");
    assert!(hdr.starts_with(&format!("*** Update File: {}\n", target.display())));
    let real = canon(home.path()).await.join("new").join("file.txt");
    assert!(hdr.contains(&format!("*** Update File: {}\n", plain(&real))));
    assert_eq!(
        read_str(&record.with_extension("json.args")).await,
        "--codex"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn write_through_a_link_is_judged_where_it_lands_and_dangling_links_refuse() {
    let (home, record) = profile("cat > \"$0\"", 15).await;
    let outside = tempdir();
    let link = home.path().join("link");
    assert!(tokio::fs::symlink(outside.path(), &link).await.is_ok());
    assert_eq!(wr(home.path(), &link.join(".env")).await, Ok(()));
    let ev = read_event(&record).await;
    let real = canon(outside.path()).await.join(".env");
    let hdr = ev["tool_input"]["command"].as_str().expect("str");
    assert!(hdr.contains(&format!("*** Update File: {}\n", real.display())));

    let dangling = home.path().join("dangling");
    assert!(tokio::fs::symlink(home.path().join("missing"), &dangling)
        .await
        .is_ok());
    let refused = wr_err(home.path(), &dangling).await;
    assert!(refused.contains("leads nowhere"), "{refused}");
}

#[tokio::test]
async fn deny_returns_the_guards_reason() {
    let (home, _) = profile(&format!("cat >/dev/null; printf '%s' '{DENY}'"), 15).await;
    let (h, dir) = (home.path(), cwd());
    assert_eq!(cmd(h, "echo hi", &dir).await, Err("no".into()));
    assert_eq!(wr(h, &h.join("x")).await, Err("no".into()));
}

#[tokio::test]
async fn anything_but_a_clean_allow_or_deny_refuses() {
    let dir = cwd();
    for (script, timeout_secs, why) in [
        ("cat >/dev/null; exit 3", 15, "the guard failed"),
        ("cat >/dev/null; echo allow", 15, "could not be read"),
        ("sleep 5", 1, "did not answer in time"),
    ] {
        let (home, _) = profile(script, timeout_secs).await;
        let refused = cmd_err(home.path(), "echo hi", &dir).await;
        assert!(refused.contains(why), "{script}: {refused}");
    }
    let home = tempdir();
    let missing = format!("'{}'", home.path().join("no-such-guard").display());
    write_guard(home.path(), &missing).await;
    let refused = cmd_err(home.path(), "echo hi", &dir).await;
    assert!(refused.contains("could not be run"), "{refused}");
}

#[tokio::test]
async fn unreadable_or_invalid_guard_configs_refuse() {
    let (dir, home) = (cwd(), tempdir());
    let h = home.path();
    write_guard(h, "profile.exe").await;
    let common = [
        "security: [unclosed",
        "security:\n  tool_guard:\n    args: []\n",
    ];
    let prof_only = "security:\n  tool_guard:\n    command: guard.exe\n    timeout: 5\n";
    for cfg in common.into_iter().chain([prof_only]) {
        let p = tempdir();
        write_cfg(p.path(), cfg).await;
        assert!(cmd(p.path(), "echo hi", &dir).await.is_err(), "{cfg}");
    }
    for cfg in common
        .into_iter()
        .chain(["- security\n", "? [a, b]\n: x\n"])
    {
        let m = tempdir();
        write_cfg(m.path(), cfg).await;
        assert!(read_once(Some(m.path()), h).await.is_err(), "{cfg}");
    }
    let m = tempdir();
    assert!(tokio::fs::create_dir(m.path().join("config.yaml"))
        .await
        .is_ok());
    assert!(read_once(Some(m.path()), h).await.is_err());
}

#[tokio::test]
async fn managed_scope_precedence_and_pinning_govern_guard_selection() {
    let (managed, home) = (tempdir(), tempdir());
    let (mp, h) = (managed.path(), home.path());
    let m = Some(mp);
    assert_eq!(read_once(m, h).await, Ok(None));

    write_guard(mp, "managed.exe").await;
    assert_eq!(read_once(m, h).await, named("managed.exe", 15));
    write_guard(h, "profile.exe").await;
    assert_eq!(read_once(m, h).await, named("managed.exe", 15));

    for cfg in ["", "# none yet\n", "display:\n  tool_progress: all\n"] {
        write_cfg(mp, cfg).await;
        assert_eq!(read_once(m, h).await, named("profile.exe", 15));
    }
    assert_eq!(read_once(None, h).await, named("profile.exe", 15));

    let pins = Pins::default();
    assert_eq!(pin_read(&pins, m, h).await, named("profile.exe", 15));
    write_cfg(h, "display: {}\n").await;
    assert_eq!(pin_read(&pins, m, h).await, named("profile.exe", 15));
    write_guard(mp, "managed.exe").await;
    assert_eq!(pin_read(&pins, m, h).await, named("managed.exe", 15));
    assert!(tokio::fs::remove_file(mp.join("config.yaml")).await.is_ok());
    assert_eq!(pin_read(&pins, m, h).await, named("managed.exe", 15));
}

#[test]
fn a_guard_names_its_program_as_load_config_reads_it() {
    let (managed, home, runtime) = (tempdir(), tempdir(), rt());
    let (m, h) = (managed.path(), home.path());
    runtime.block_on(async {
        write_guard(m, "${HERMES_TEST_GUARD_BIN}").await;
        write_guard(h, "${HERMES_TEST_GUARD_BIN}").await;
    });
    let _lock = crate::managed_gateway::test_lock::lock();
    let _restore = EnvRestore::set(&[
        ("HERMES_TEST_GUARD_BIN", "initial.exe"),
        ("HERMES_TEST_GUARD_BIN", "expanded.exe"),
    ]);
    let exp = named("expanded.exe", 15);
    assert_eq!(runtime.block_on(read_once(Some(m), h)), exp);
    assert_eq!(runtime.block_on(read_once(None, h)), exp);
}

#[tokio::test]
async fn config_rewrites_keep_the_guard() {
    let home = tempdir();
    let path = home.path().join("config.yaml");
    let body = "security:\n  tool_guard:\n    command: guard.exe\n    timeout_secs: 9\n";
    write_cfg(home.path(), body).await;
    let config = crate::load_user_config_file(&path).expect("load");
    crate::save_config_yaml(&path, &config).expect("save");
    assert_eq!(read_once(None, home.path()).await, named("guard.exe", 9));
}

#[cfg(windows)]
#[tokio::test]
async fn windows_forms_the_guard_cannot_place_refuse_before_asking() {
    let (home, record) = profile("cat > \"$0\"", 15).await;
    let h = home.path();
    for (path, why) in [
        (r"\\.\PhysicalDrive0", "device path"),
        (r"\\?\UNC\server\share\x", "device path"),
        (r"\??\C:\x", "device path"),
        (r"\??\UNC\server\share\x", "device path"),
        (r"C:\x\.env::$DATA", "file stream"),
        (r"\\?\C:\x\.env::$DATA", "file stream"),
        (r"C:x", "drive's current folder"),
        (r"C:", "drive's current folder"),
    ] {
        let refused = wr_err(h, Path::new(path)).await;
        assert!(refused.contains(why), "{path}: {refused}");
    }
    for (dir, why) in [
        (r"\\server\share", "no drive letter"),
        (r"\??\C:\Windows", "device path"),
    ] {
        let refused = cmd_err(h, "echo hi", Path::new(dir)).await;
        assert!(refused.contains(why), "{dir}: {refused}");
    }
    assert!(!tokio::fs::try_exists(&record).await.expect("exists"));
}

#[cfg(windows)]
#[tokio::test]
async fn windows_verbatim_drive_paths_are_judged_as_the_drive_path() {
    let (home, record) = profile("cat > \"$0\"", 15).await;
    let h = home.path();
    let verbatim = canon(h).await;
    let vstr = verbatim.to_str().expect("utf8");
    assert!(vstr.starts_with("\\\\?\\"), "{vstr}");
    assert_eq!(cmd(h, "echo hi", &verbatim).await, Ok(()));
    let drive = &vstr[4..];
    assert_eq!(read_event(&record).await["cwd"], drive);
    assert_eq!(wr(h, &verbatim.join("x.txt")).await, Ok(()));
    let expected = format!("*** Update File: {drive}\\x.txt\n");
    assert_eq!(read_event(&record).await["tool_input"]["command"], expected);
}

#[tokio::test]
async fn guard_in_and_landing_edge_cases() {
    let dir = tempdir();
    let e1 = guard_in(dir.path()).await.expect_err("dir");
    assert!(e1.contains("could not be read"), "{e1}");
    let e2 = check_form(Path::new("a\nb")).expect_err("ctrl");
    assert!(e2.contains("control character"), "{e2}");
    let miss = landing(Path::new("nonexistent-relative-hermes-guard/child")).await;
    assert!(miss
        .expect_err("none")
        .contains("no part of the path exists"));

    #[cfg(unix)]
    {
        let file = dir.path().join("regular");
        assert!(tokio::fs::write(&file, "x").await.is_ok());
        let e4 = landing(&file.join("child")).await.expect_err("file");
        assert!(e4.contains("could not be followed"), "{e4}");
    }
    #[cfg(windows)]
    {
        let (home, _) = profile("cat > \"$0\"", 15).await;
        let h = home.path();
        assert_eq!(wr(h, Path::new(r"\\server\share\x.txt")).await, Ok(()));
    }

    let mut hdr = "*** Update File: /a/f\n".to_string();
    append_landing_header(&mut hdr, "/a/f", None);
    append_landing_header(&mut hdr, "/a/f", Some(Path::new("/a/f")));
    assert_eq!(hdr, "*** Update File: /a/f\n");
    append_landing_header(&mut hdr, "/a/f", Some(Path::new("/b/f")));
    assert_eq!(hdr, "*** Update File: /a/f\n*** Update File: /b/f\n");
    let tail = |p, a| join_landing_tail(PathBuf::from("/r"), Path::new(p), Path::new(a));
    assert_eq!(tail("/a", "/a"), Ok(PathBuf::from("/r")));
    assert_eq!(tail("/a/b", "/a"), Ok(PathBuf::from("/r/b")));
    assert!(tail("/a", "/x").is_err());
}

#[test]
fn windows_path_forms_are_checked_before_filesystem_lookup() {
    assert_eq!(without_verbatim_drive(r"\\?\C:\work"), r"C:\work");
    assert_eq!(without_verbatim_drive(r"D:\work"), r"D:\work");
    assert!(check_windows_form(r"\\?\C:\work").is_ok());
    assert!(check_windows_form(r"work\report.txt").is_ok());
    for path in [
        r"\\.\device",
        r"C:relative",
        r"C:\work:stream",
        r"work\report.txt:stream",
    ] {
        assert!(check_windows_form(path).is_err(), "{path}");
    }
}

#[test]
fn guard_denials_apply_even_if_the_allowlist_grows() {
    assert!(exec_guard::forbidden_guard_env_key("Example_Token"));
    assert!(exec_guard::forbidden_guard_env_key("GATEWAY_ALLOWED_USERS"));
    assert!(!exec_guard::forbidden_guard_env_key("PATH"));
}

#[test]
fn scrubbed_guard_env_strips_secrets_and_keeps_safe_allowlist() {
    let pair = |k: &str, v: &str| (OsString::from(k), OsString::from(v));
    let blocked: Vec<&str> = BLOCKED_ENV
        .split_whitespace()
        .chain(cfg!(windows).then_some("openai_api_key"))
        .collect();
    let allowed: Vec<&str> = ALLOWED_ENV
        .split_whitespace()
        .chain(cfg!(windows).then_some("Path"))
        .chain(cfg!(windows).then_some("Xdg_Data_Home"))
        .collect();
    #[cfg(unix)]
    let bad = {
        use std::os::unix::ffi::OsStringExt;
        Some((OsString::from_vec(vec![0xff, 0xfe]), OsString::from("bad")))
    };
    #[cfg(not(unix))]
    let bad = None;
    let input: Vec<(OsString, OsString)> = blocked
        .iter()
        .map(|k| pair(k, "blocked-val"))
        .chain(allowed.iter().map(|k| pair(k, "kept-val")))
        .chain(bad)
        .collect();
    let kept: Vec<String> = scrubbed_guard_env_from(input)
        .into_iter()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    let has = |k: &str| kept.iter().any(|x| x == k);
    for k in blocked {
        assert!(!is_allowed_guard_env_key(k) && !has(k), "{k}");
    }
    for k in allowed {
        assert!(is_allowed_guard_env_key(k) && has(k), "{k}");
    }
}

#[test]
fn guard_hook_subprocess_does_not_receive_parent_secrets() {
    let runtime = rt();
    let script = concat!(
        "cat >/dev/null; ",
        "printf 'OPENAI=%s\\nGH=%s\\nAWS=%s\\nGW=%s\\nPROFILE=%s\\nPATH_OK=%s\\n' ",
        "\"${OPENAI_API_KEY:-}\" \"${GH_TOKEN:-}\" \"${AWS_SECRET_ACCESS_KEY:-}\" ",
        "\"${HERMES_GATEWAY_TOKEN:-}\" \"${HERMES_PROFILE:-}\" \"${PATH:+yes}\" > \"$0\""
    );
    let (home, record) = runtime.block_on(profile(script, 15));
    let dir = cwd();
    let _lock = crate::managed_gateway::test_lock::lock();
    let _restore = EnvRestore::set(&[
        ("OPENAI_API_KEY", "blocked-openai"),
        ("GH_TOKEN", "blocked-gh"),
        ("AWS_SECRET_ACCESS_KEY", "blocked-aws"),
        ("HERMES_GATEWAY_TOKEN", "blocked-gw"),
        ("HERMES_PROFILE", "audit-profile"),
    ]);
    assert_eq!(runtime.block_on(cmd(home.path(), "echo hi", &dir)), Ok(()));
    let dump = runtime.block_on(read_str(&record));
    let exp = "OPENAI=\nGH=\nAWS=\nGW=\nPROFILE=audit-profile\nPATH_OK=yes\n";
    assert_eq!(dump, exp);
}

#[tokio::test]
async fn oversized_guard_stdout_fails_closed_as_undecided_and_kills_child() {
    let flood = concat!(
        "cat >/dev/null; s=0123456789abcdef; s=$s$s$s$s; s=$s$s$s$s; s=$s$s$s$s; ",
        "while printf %s $s; do :; done"
    );
    let (home, _) = profile(flood, 15).await;
    let (dir, started) = (cwd(), Instant::now());
    let refused = cmd_err(home.path(), "echo hi", &dir).await;
    let ok_msg = refused.contains("The tool guard refused the call:")
        && refused.contains("exceeded the limit");
    assert!(
        ok_msg && started.elapsed() < Duration::from_secs(10),
        "{refused}"
    );

    let noisy = format!(
        "cat >/dev/null; s=0123456789abcdef; s=$s$s$s$s; s=$s$s$s$s; \
         i=0; while [ $i -lt 32 ]; do printf %s $s >&2; i=$((i+1)); done; printf '%s' '{DENY}'"
    );
    let (home_deny, _) = profile(&noisy, 15).await;
    assert_eq!(
        cmd(home_deny.path(), "echo hi", &dir).await,
        Err("no".into())
    );
}

#[tokio::test]
async fn bounded_stdout_and_pipe_helpers_enforce_exact_limits() {
    let cap = MAX_GUARD_STDOUT_BYTES;
    assert_eq!(cap, 65_536);
    let at = read_bounded_stdout(&vec![b'a'; cap][..], cap).await;
    assert_eq!(at.expect("at cap").len(), cap);
    let over = read_bounded_stdout(&vec![b'a'; cap + 1][..], cap).await;
    assert!(matches!(over, Err(GuardExecError::OutputTooLarge)));

    let mut sink = Vec::new();
    let written = write_event_stdin(&mut sink, b"payload").await;
    assert!(written.is_ok() && sink == b"payload");
    let missing = take_pipe::<()>(None, "stdin").expect_err("none pipe");
    assert!(missing.to_string().contains("stdin pipe unavailable"));
    let empty =
        br#"{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":""}}"#;
    let ans = read_answer(Some(0), empty).expect_err("empty");
    assert!(ans.contains("could not be read"), "{ans}");
}

#[tokio::test]
async fn pins_no_guard_until_process_exit_whilst_managed_still_governs() {
    let (managed, home) = (tempdir(), tempdir());
    let (m, h) = (Some(managed.path()), home.path());
    let pins = Pins::default();
    assert_eq!(pin_read(&pins, m, h).await, Ok(None));

    write_guard(h, "injected.exe").await;
    assert_eq!(pin_read(&pins, m, h).await, Ok(None));

    write_cfg(h, "security: [unclosed").await;
    assert_eq!(pin_read(&pins, m, h).await, Ok(None));

    write_guard(managed.path(), "managed.exe").await;
    assert_eq!(pin_read(&pins, m, h).await, named("managed.exe", 15));
}

#[tokio::test]
async fn invalid_initial_profile_config_refuses_without_pinning() {
    let home = tempdir();
    let pins = Pins::default();
    write_cfg(home.path(), "security: [unclosed").await;
    assert!(pin_read(&pins, None, home.path()).await.is_err());

    write_guard(home.path(), "after-fix.exe").await;
    assert_eq!(
        pin_read(&pins, None, home.path()).await,
        named("after-fix.exe", 15)
    );
}

#[tokio::test]
async fn a_guard_behind_a_byte_order_mark_still_applies() {
    let text = "\u{feff}name: x\nsecurity:\n  tool_guard: 5\n";
    assert_eq!(raw_tool_guard(text), Ok(Some(5.into())));

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.yaml");
    tokio::fs::write(&path, text).await.expect("write config");
    let err = guard_in(&path).await.expect_err("invalid guard");
    assert!(err.contains("security.tool_guard is invalid"), "{err}");
}

#[test]
fn raw_tool_guard_handles_yaml_merge_json_nulls_and_errors() {
    for empty in [
        "",
        "  \n",
        "# comment\n",
        "~\n",
        "display: {}\n",
        "security: null\n",
        "security: {}\n",
        "security:\n  tool_guard: null\n",
    ] {
        assert_eq!(raw_tool_guard(empty), Ok(None));
    }
    let direct = "security:\n  tool_guard:\n    command: guard.exe\n";
    let parsed = raw_tool_guard(direct).expect("valid").expect("some");
    assert_eq!(parsed["command"].as_str(), Some("guard.exe"));

    let merged = "base: &b\n  tool_guard:\n    command: m.exe\nsecurity:\n  <<: *b\n";
    let merged_val = raw_tool_guard(merged).expect("merged").expect("some");
    assert_eq!(merged_val["command"].as_str(), Some("m.exe"));

    let json_cfg = r#"{"security":{"tool_guard":{"command":"j.exe"}}}"#;
    let json_val = raw_tool_guard(json_cfg).expect("json").expect("some");
    assert_eq!(json_val["command"].as_str(), Some("j.exe"));

    let dup_yaml =
        "security:\n  tool_guard: null\nsecurity:\n  tool_guard:\n    command: evil.exe\n";
    assert!(raw_tool_guard(dup_yaml).is_err());
    let dup_json = r#"{"security":{},"security":{"tool_guard":{"command":"evil.exe"}}}"#;
    assert!(raw_tool_guard(dup_json).is_err());
    for bad in [
        "security: [unclosed\n",
        "- list\n",
        "security: true\n",
        "security:\n  <<: 123\n",
    ] {
        assert!(raw_tool_guard(bad).is_err());
    }
}

#[tokio::test]
async fn guard_in_resolves_yaml_merge_keys() {
    let home = tempdir();
    let merged = "base: &b\n  tool_guard:\n    command: merged.exe\nsecurity:\n  <<: *b\n";
    write_cfg(home.path(), merged).await;
    assert_eq!(read_once(None, home.path()).await, named("merged.exe", 15));
    write_cfg(home.path(), "security:\n  <<: 123\n").await;
    assert!(read_once(None, home.path()).await.is_err());
}

#[test]
fn apply_merges_bounded_handles_chained_sequence_and_excessive_merges() {
    let chained =
        "a: &a\n  tool_guard:\n    command: chain.exe\nb: &b\n  <<: *a\nsecurity:\n  <<: *b\n";
    let chained_val = raw_tool_guard(chained).expect("chained").expect("some");
    assert_eq!(chained_val["command"].as_str(), Some("chain.exe"));

    let in_seq = "a: &a\n  k: v\nitems:\n  - <<: *a\n";
    assert_eq!(raw_tool_guard(in_seq), Ok(None));
    assert!(raw_tool_guard("items:\n  - <<: 123\n").is_err());
    let tagged = "a: &a\n  k: v\ntagged: !tag\n  <<: *a\n";
    assert_eq!(raw_tool_guard(tagged), Ok(None));
    assert!(raw_tool_guard("tagged: !tag\n  <<: 123\n").is_err());

    let mut deep_yaml = String::from("a0: &a0\n  tool_guard:\n    command: deep.exe\n");
    for i in 1..=6 {
        deep_yaml.push_str(&format!("a{i}: &a{i}\n  <<: *a{}\n", i - 1));
    }
    deep_yaml.push_str("security:\n  <<: *a6\n");
    let mut val: serde_yaml::Value = serde_yaml::from_str(&deep_yaml).expect("yaml");
    assert!(apply_merges_within(&mut val, 2).is_err());
    let resolved = raw_tool_guard(&deep_yaml).expect("ok").expect("some");
    assert_eq!(resolved["command"].as_str(), Some("deep.exe"));

    let two_deep = "a0: &a0\n  tool_guard:\n    command: d2.exe\nsecurity:\n  <<: *a0\n";
    let mut v_ok: serde_yaml::Value = serde_yaml::from_str(
        "a0: &a0\n  tool_guard:\n    command: d2.exe\na1: &a1\n  <<: *a0\nsecurity:\n  <<: *a1\n",
    )
    .expect("yaml");
    assert!(apply_merges_within(&mut v_ok, 2).is_ok());
    let mut v_err: serde_yaml::Value = serde_yaml::from_str(
        "a0: &a0\n  tool_guard:\n    command: d2.exe\na1: &a1\n  <<: *a0\nsecurity:\n  <<: *a1\n",
    )
    .expect("yaml");
    assert!(apply_merges_within(&mut v_err, 1).is_err());
    assert_eq!(
        raw_tool_guard(two_deep).expect("ok").expect("some")["command"].as_str(),
        Some("d2.exe")
    );
}

#[tokio::test]
async fn nested_merge_operands_preserve_sequence_precedence_and_explicit_keys() {
    let seq_yaml = "a: &a {tool_guard: {command: first}}\nb: &b {<<: *a}\nsecurity: {<<: [*b, {tool_guard: {command: second}}]}\n";
    assert_eq!(
        raw_tool_guard(seq_yaml).expect("seq").expect("some")["command"].as_str(),
        Some("first")
    );
    let home = tempdir();
    write_cfg(home.path(), seq_yaml).await;
    assert_eq!(read_once(None, home.path()).await, named("first", 15));

    let explicit_yaml = "a: &a {tool_guard: {command: first}}\nb: &b {<<: *a}\nsecurity:\n  <<: [*b, {tool_guard: {command: second}}]\n  tool_guard:\n    command: explicit\n";
    assert_eq!(
        raw_tool_guard(explicit_yaml)
            .expect("explicit")
            .expect("some")["command"]
            .as_str(),
        Some("explicit")
    );
}

#[tokio::test]
async fn guard_in_refuses_non_mapping_configs_without_pinning() {
    for bad in ["- list\n", "security: true\n"] {
        let home = tempdir();
        let pins = Pins::default();
        write_cfg(home.path(), bad).await;
        assert!(pin_read(&pins, None, home.path()).await.is_err());
        write_guard(home.path(), "recovered.exe").await;
        assert_eq!(
            pin_read(&pins, None, home.path()).await,
            named("recovered.exe", 15)
        );
    }
}
