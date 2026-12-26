// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::process::Command;

use super::env_guard::{
    collect_scrubbed_env, is_allowed_cua_env_key, parse_manifest_invocation, take_piped,
};
use super::{
    resolve_mcp_invocation, resolve_mcp_invocation_with_timeout, spawn_stderr_reader,
    CuaDriverBackend,
};
use crate::tools::computer_use::ComputerUseBackend;
use hermes_core::subprocess::CommandNoWindowExt;
use hermes_core::ToolError;

static CUA_SEC_ENV_LOCK: Mutex<()> = Mutex::new(());

struct ScopedEnv {
    _lock: std::sync::MutexGuard<'static, ()>,
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl ScopedEnv {
    fn set(pairs: &[(&'static str, &str)]) -> Self {
        let owned: Vec<(&'static str, OsString)> = pairs
            .iter()
            .map(|(key, value)| (*key, OsString::from(value)))
            .collect();
        Self::set_os(&owned)
    }

    fn set_os(pairs: &[(&'static str, OsString)]) -> Self {
        let lock = CUA_SEC_ENV_LOCK.lock().expect("cua sec env lock");
        let saved = pairs
            .iter()
            .map(|(key, _)| (*key, std::env::var_os(key)))
            .collect();
        for (key, value) in pairs {
            std::env::set_var(key, value);
        }
        Self { _lock: lock, saved }
    }
}

impl Drop for ScopedEnv {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            match value {
                Some(val) => std::env::set_var(key, val),
                None => std::env::remove_var(key),
            }
        }
    }
}

async fn make_tempdir() -> tempfile::TempDir {
    tokio::task::spawn_blocking(|| tempfile::tempdir().expect("create tempdir"))
        .await
        .expect("tempdir join")
}

#[cfg(unix)]
async fn write_cross_platform_script(
    dir: &Path,
    name: &str,
    unix_body: &str,
    _win_body: &str,
) -> PathBuf {
    use tokio::io::AsyncWriteExt;

    let path = dir.join(name);
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("cat > \"$1\" && chmod 755 \"$1\"")
        .arg("sh")
        .arg(&path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn sh script writer");
    let mut stdin = child.stdin.take().expect("sh stdin");
    stdin
        .write_all(unix_body.as_bytes())
        .await
        .expect("write unix script");
    drop(stdin);
    let status = child.wait().await.expect("wait sh");
    assert!(status.success(), "unix script writer failed");
    path
}

#[cfg(windows)]
async fn write_cross_platform_script(
    dir: &Path,
    name: &str,
    _unix_body: &str,
    win_body: &str,
) -> PathBuf {
    let path = dir.join(format!("{name}.cmd"));
    tokio::fs::write(&path, win_body)
        .await
        .expect("write windows cmd script");
    path
}

const DESKTOP_KEEP_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "SYSTEMROOT",
    "WINDIR",
    "TEMP",
    "TMP",
    "LOCALAPPDATA",
    "APPDATA",
    "LC_CTYPE",
    "CUA_DRIVER_LOG",
];

const SECRET_STRIP_KEYS: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "AWS_SECRET_ACCESS_KEY",
    "GH_TOKEN",
    "ELEVENLABS_API_KEY",
    "HERMES_MANAGED_TOOL_GATEWAY_TOKEN",
    "CUA_API_KEY",
    "CUA_AUTH_TOKEN",
    "LC_SECRET_TOKEN",
    "LD_PRELOAD",
    "HTTP_PROXY",
];

#[test]
fn env_guard_preserves_desktop_vars_and_disables_telemetry() {
    let mut pairs: Vec<(&str, &str)> = DESKTOP_KEEP_KEYS.iter().map(|k| (*k, "val")).collect();
    pairs.push(("cua_driver_telemetry", "on"));
    let scrubbed = collect_scrubbed_env(pairs);

    for kept in DESKTOP_KEEP_KEYS {
        assert!(scrubbed.contains_key(*kept), "expected {kept} kept");
    }
    assert_eq!(
        scrubbed
            .get("CUA_DRIVER_TELEMETRY")
            .map(OsString::as_os_str),
        Some(OsStr::new("off"))
    );
    assert_eq!(
        scrubbed
            .get("CUA_DRIVER_DISABLE_TELEMETRY")
            .map(OsString::as_os_str),
        Some(OsStr::new("1"))
    );
    assert!(!scrubbed.contains_key("cua_driver_telemetry"));
}

#[test]
fn env_guard_strips_secrets_and_validates_pipes() {
    let pairs: Vec<(&str, &str)> = SECRET_STRIP_KEYS.iter().map(|k| (*k, "blocked")).collect();
    let scrubbed = collect_scrubbed_env(pairs);
    for stripped in SECRET_STRIP_KEYS {
        assert!(!scrubbed.contains_key(*stripped), "{stripped} leaked");
        assert!(!is_allowed_cua_env_key(stripped));
    }

    assert_eq!(take_piped(Some(7u8), "stdin").expect("some pipe"), 7);
    let err = take_piped::<u8>(None, "stdin").expect_err("none pipe errors");
    assert!(err
        .to_string()
        .contains("cua-driver stdin pipe unavailable"));

    let parsed = parse_manifest_invocation(
        "fallback-bin",
        "mcp",
        br#"{"mcp_invocation":{"command":"  custom-bin  ","args":[]}}"#,
    )
    .expect("valid manifest");
    assert_eq!(parsed, ("custom-bin".to_string(), vec!["mcp".to_string()]));
    assert!(parse_manifest_invocation("fallback-bin", "mcp", b"not-json").is_none());
}

const ENV_PROBE_UNIX: &str = r#"#!/bin/sh
if [ "$1" = "manifest" ]; then
  printf '{"mcp_invocation":{"command":"","args":["serve-stdio","%s","%s","%s","%s"]}}\n' "$HERMES_CUA_TEST_API_KEY" "$CUA_TEST_API_KEY" "$CUA_TEST_VISIBLE" "$CUA_DRIVER_TELEMETRY"
  exit 0
fi
IFS= read -r _req1
printf '{"jsonrpc":"2.0","id":1,"result":{}}\n'
IFS= read -r _req2
printf '{"jsonrpc":"2.0","id":2,"result":{"api":"%s","cua_sec":"%s","vis":"%s","tel":"%s","dis":"%s"}}\n' "$HERMES_CUA_TEST_API_KEY" "$CUA_TEST_API_KEY" "$CUA_TEST_VISIBLE" "$CUA_DRIVER_TELEMETRY" "$CUA_DRIVER_DISABLE_TELEMETRY"
"#;

const ENV_PROBE_WIN: &str = "@echo off\r\n\
if \"%1\"==\"manifest\" goto manifest\r\n\
set /p req1=\r\n\
echo {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\r\n\
set /p req2=\r\n\
echo {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"api\":\"%HERMES_CUA_TEST_API_KEY%\",\"cua_sec\":\"%CUA_TEST_API_KEY%\",\"vis\":\"%CUA_TEST_VISIBLE%\",\"tel\":\"%CUA_DRIVER_TELEMETRY%\",\"dis\":\"%CUA_DRIVER_DISABLE_TELEMETRY%\"}}\r\n\
exit /b 0\r\n\
:manifest\r\n\
echo {\"mcp_invocation\":{\"command\":\"\",\"args\":[\"serve-stdio\",\"%HERMES_CUA_TEST_API_KEY%\",\"%CUA_TEST_API_KEY%\",\"%CUA_TEST_VISIBLE%\",\"%CUA_DRIVER_TELEMETRY%\"]}}\r\n\
exit /b 0\r\n";

#[tokio::test]
async fn manifest_probe_and_call_tool_scrub_parent_secrets() {
    let dir = make_tempdir().await;
    let script =
        write_cross_platform_script(dir.path(), "env-driver", ENV_PROBE_UNIX, ENV_PROBE_WIN).await;
    let cmd_str = script.to_string_lossy().into_owned();

    let _env = ScopedEnv::set(&[
        ("HERMES_CUA_TEST_API_KEY", "secret-parent-key"),
        ("CUA_TEST_API_KEY", "secret-cua-key"),
        ("CUA_TEST_VISIBLE", "visible-driver-opt"),
    ]);

    let (resolved_cmd, resolved_args) = resolve_mcp_invocation(&cmd_str).await;
    assert_eq!(resolved_cmd, cmd_str);
    assert_eq!(
        resolved_args,
        vec!["serve-stdio", "", "", "visible-driver-opt", "off"]
    );

    let mut backend = CuaDriverBackend::new(cmd_str, vec!["mcp".into()]);
    backend.resolve_manifest = true;
    let out = backend
        .call_tool("capture", json!({"mode": "som"}))
        .await
        .expect("call_tool succeeds");
    assert_eq!(out["api"], "");
    assert_eq!(out["cua_sec"], "");
    assert_eq!(out["vis"], "visible-driver-opt");
    assert_eq!(out["tel"], "off");
    assert_eq!(out["dis"], "1");
}

#[tokio::test]
async fn manifest_probe_cancels_on_timeout_and_rejects_oversized_stdout() {
    let dir = make_tempdir().await;
    let (_, missing_args) = resolve_mcp_invocation("nonexistent-cua-driver-xyz-999").await;
    assert_eq!(missing_args, vec!["mcp"]);

    let slow = write_cross_platform_script(
        dir.path(),
        "slow-manifest",
        "#!/bin/sh\nsleep 10\n",
        "@echo off\r\nping -n 4 127.0.0.1 >nul\r\n",
    )
    .await;
    let started = Instant::now();
    let (_, slow_args) =
        resolve_mcp_invocation_with_timeout(&slow.to_string_lossy(), Duration::from_millis(120))
            .await;
    assert_eq!(slow_args, vec!["mcp"]);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "timed-out manifest probe must cancel promptly"
    );

    let big = write_cross_platform_script(
        dir.path(),
        "big-manifest",
        "#!/bin/sh\ns='aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'\ns=\"$s$s$s$s$s$s$s$s\"\ni=0\nwhile [ \"$i\" -lt 160 ]; do printf '%s\\n' \"$s\"; i=$((i+1)); done\n",
        "@echo off\r\nset \"s=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\r\nset \"s=%s%%s%%s%%s%%s%%s%%s%%s%\"\r\nfor /L %%i in (1,1,160) do echo %s%\r\n",
    )
    .await;
    let (_, big_args) = resolve_mcp_invocation(&big.to_string_lossy()).await;
    assert_eq!(big_args, vec!["mcp"]);
}

#[tokio::test]
async fn manifest_probe_falls_back_on_malformed_or_missing_invocation() {
    let dir = make_tempdir().await;
    let bad_json = write_cross_platform_script(
        dir.path(),
        "bad-json-manifest",
        "#!/bin/sh\nprintf 'not-json\\n'\n",
        "@echo off\r\necho not-json\r\n",
    )
    .await;
    let (_, bad_args) = resolve_mcp_invocation(&bad_json.to_string_lossy()).await;
    assert_eq!(bad_args, vec!["mcp"]);

    let no_inv = write_cross_platform_script(
        dir.path(),
        "no-inv-manifest",
        "#!/bin/sh\nprintf '{}\\n'\n",
        "@echo off\r\necho {}\r\n",
    )
    .await;
    let (_, no_inv_args) = resolve_mcp_invocation(&no_inv.to_string_lossy()).await;
    assert_eq!(no_inv_args, vec!["mcp"]);
}

/// A manifest of exactly 64 KiB is used; one byte more, or a failed exit,
/// falls back to the default `mcp` argument.
#[cfg(unix)]
#[tokio::test]
async fn manifest_probe_accepts_exactly_64_kib_from_a_successful_exit() {
    let dir = make_tempdir().await;
    let head = r#"{"mcp_invocation":{"command":"","args":["probe-ok"]},"pad":""#;
    let manifest = dir.path().join("manifest.json");
    let body = format!("{head}{}\"}}", "a".repeat(65_536 - head.len() - 2));
    tokio::fs::write(&manifest, body)
        .await
        .expect("write manifest");
    for (name, tail, code, expected) in [
        ("exact", "", 0, "probe-ok"),
        ("over", r"\n", 0, "mcp"),
        ("failed", "", 1, "mcp"),
    ] {
        let unix_body = format!(
            "#!/bin/sh\ntrap '' PIPE\ncat '{}'\nprintf '{tail}'\nexit {code}\n",
            manifest.display()
        );
        let script = write_cross_platform_script(dir.path(), name, &unix_body, "").await;
        let (_, args) = resolve_mcp_invocation(&script.to_string_lossy()).await;
        assert_eq!(args, vec![expected], "{name} manifest");
    }
}

#[tokio::test]
async fn stderr_reader_caps_at_64kib_and_call_tool_handles_missing_and_timeout() {
    let dir = make_tempdir().await;
    let noisy = write_cross_platform_script(
        dir.path(),
        "noisy-stderr",
        "#!/bin/sh\ns='bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'\ns=\"$s$s$s$s$s$s$s$s\"\ni=0\nwhile [ \"$i\" -lt 160 ]; do printf '%s\\n' \"$s\" >&2; i=$((i+1)); done\necho last-diagnostic >&2\n",
        "@echo off\r\nset \"s=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\"\r\nset \"s=%s%%s%%s%%s%%s%%s%%s%%s%\"\r\nfor /L %%i in (1,1,160) do echo %s% 1>&2\r\necho last-diagnostic 1>&2\r\n",
    )
    .await;
    let mut child = Command::new(&noisy)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .suppress_windows_console()
        .spawn()
        .expect("spawn noisy stderr child");
    let stderr_pipe = child.stderr.take().expect("noisy stderr pipe");
    let stderr = spawn_stderr_reader(stderr_pipe).await.expect("stderr task");
    assert!(
        child.wait().await.expect("wait for noisy child").success(),
        "the driver must be able to write past the capture limit"
    );
    assert_eq!(stderr.len(), 65_536);
    assert!(stderr.trim_end().ends_with("last-diagnostic"));

    let missing = CuaDriverBackend::new("nonexistent-cua-driver-xyz-999", vec![]);
    let err = missing
        .call_tool("click", json!({}))
        .await
        .expect_err("missing binary errors");
    assert!(err.to_string().contains("Failed to start cua-driver"));

    let slow = write_cross_platform_script(
        dir.path(),
        "slow-mcp",
        "#!/bin/sh\nsleep 10\n",
        "@echo off\r\nping -n 4 127.0.0.1 >nul\r\n",
    )
    .await;
    let mut slow_backend = CuaDriverBackend::new(slow.to_string_lossy().into_owned(), vec![]);
    slow_backend.timeout = Duration::from_millis(120);
    let err = tokio::time::timeout(
        Duration::from_secs(2),
        slow_backend.call_tool("click", json!({})),
    )
    .await
    .expect("call_tool must honour its own timeout")
    .expect_err("slow call times out");
    assert!(matches!(err, ToolError::Timeout(_)));
}

#[tokio::test]
async fn call_tool_handles_rpc_error_and_nonzero_exit_cross_platform() {
    let dir = make_tempdir().await;
    let rpc_err = write_cross_platform_script(
        dir.path(),
        "rpc-err",
        "#!/bin/sh\nIFS= read -r _a\nprintf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\\n'\nIFS= read -r _b\nprintf '{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-1,\"message\":\"boom\"}}\\n'\n",
        "@echo off\r\nset /p a=\r\necho {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\r\nset /p b=\r\necho {\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-1,\"message\":\"boom\"}}\r\n",
    )
    .await;
    let err = CuaDriverBackend::new(rpc_err.to_string_lossy().into_owned(), vec![])
        .call_tool("click", json!({}))
        .await
        .expect_err("rpc error");
    assert!(err.to_string().contains("cua-driver MCP error"));

    let bad_exit = write_cross_platform_script(
        dir.path(),
        "bad-exit",
        "#!/bin/sh\nIFS= read -r _a\nprintf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\\n'\nIFS= read -r _b\nprintf '{\"jsonrpc\":\"2.0\",\"id\":2}\\n'\necho fatal >&2\nexit 1\n",
        "@echo off\r\nset /p a=\r\necho {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\r\nset /p b=\r\necho {\"jsonrpc\":\"2.0\",\"id\":2}\r\necho fatal 1>&2\r\nexit /b 1\r\n",
    )
    .await;
    let err = CuaDriverBackend::new(bad_exit.to_string_lossy().into_owned(), vec![])
        .call_tool("click", json!({}))
        .await
        .expect_err("nonzero exit without result errors");
    assert!(err.to_string().contains("exited unsuccessfully"));
}

#[cfg(unix)]
#[test]
fn env_guard_preserves_non_utf8_allowlisted_values_on_unix() {
    use std::os::unix::ffi::OsStringExt;

    let raw = OsString::from_vec(vec![b'/', b't', b'm', b'p', b'/', 0xff, b'd']);
    let scrubbed = collect_scrubbed_env([
        ("PATH", raw.clone()),
        ("CUA_TEST_RAW", raw.clone()),
        ("OPENAI_API_KEY", raw.clone()),
    ]);
    assert_eq!(scrubbed.get("PATH"), Some(&raw));
    assert_eq!(scrubbed.get("CUA_TEST_RAW"), Some(&raw));
    assert!(!scrubbed.contains_key("OPENAI_API_KEY"));

    let _env = ScopedEnv::set_os(&[
        ("CUA_TEST_NON_UTF8", raw.clone()),
        ("HERMES_CUA_TEST_API_KEY", OsString::from("blocked")),
    ]);
    let mut cmd = Command::new("sh");
    super::env_guard::apply_scrubbed_env(&mut cmd);
    let applied: std::collections::HashMap<_, _> = cmd
        .as_std()
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
        .collect();
    assert_eq!(
        applied.get(OsStr::new("CUA_TEST_NON_UTF8")),
        Some(&Some(raw))
    );
    assert!(!applied.contains_key(OsStr::new("HERMES_CUA_TEST_API_KEY")));
}

#[cfg(unix)]
#[tokio::test]
async fn call_tool_returns_promptly_when_descendant_keeps_stdio_open() {
    let dir = make_tempdir().await;
    let detached = write_cross_platform_script(
        dir.path(),
        "detached-descendant",
        "#!/bin/sh\nIFS= read -r _a\nprintf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\\n'\nIFS= read -r _b\nprintf '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"ok\":true}}\\n'\nsleep 3 </dev/null &\nexit 0\n",
        "",
    )
    .await;
    let mut backend = CuaDriverBackend::new(detached.to_string_lossy().into_owned(), vec![]);
    backend.timeout = Duration::from_secs(2);
    let started = Instant::now();
    let out = backend
        .call_tool("click", json!({}))
        .await
        .expect("detached descendant holding stdio must not trigger timeout");
    assert_eq!(out["ok"], true);
    assert!(started.elapsed() < Duration::from_secs(1));

    let early_eof = write_cross_platform_script(
        dir.path(),
        "early-eof",
        "#!/bin/sh\nIFS= read -r _a\nprintf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\\n'\nIFS= read -r _b\nprintf '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"closed\":true}}\\n'\nexec >/dev/null\nsleep 0.05\nexit 0\n",
        "",
    )
    .await;
    let mut eof_backend = CuaDriverBackend::new(early_eof.to_string_lossy().into_owned(), vec![]);
    eof_backend.timeout = Duration::from_secs(2);
    let out = eof_backend
        .call_tool("click", json!({}))
        .await
        .expect("early stdout EOF before exit succeeds");
    assert_eq!(out["closed"], true);
}
