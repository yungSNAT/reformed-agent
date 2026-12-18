use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::http_guard::{
    build_tts_http_client, build_tts_http_client_from_builder, redact_tts_error_text,
    validate_elevenlabs_voice, validate_tts_base_url, TtsHttpLimits,
};
use super::process_guard::{run_bounded_process, ProcessLimits};
use super::*;

const IO_WAIT: Duration = Duration::from_secs(5);

fn proc_lim(ms: u64, cap: usize) -> ProcessLimits {
    ProcessLimits {
        timeout: Duration::from_millis(ms),
        max_stderr_bytes: cap,
        max_stdout_bytes: cap,
    }
}

async fn drain_head(sock: &mut tokio::net::TcpStream) {
    let mut buf = [0u8; 2_048];
    let _ = tokio::time::timeout(IO_WAIT, sock.read(&mut buf)).await;
}

async fn spawn_reply(
    status: &str,
    headers: &str,
    body: &[u8],
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let mut reply = format!("HTTP/1.1 {status}\r\n{headers}Connection: close\r\n\r\n").into_bytes();
    reply.extend_from_slice(body);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let (mut sock, _) = tokio::time::timeout(IO_WAIT, listener.accept())
            .await
            .expect("accept timeout")
            .expect("accept");
        drain_head(&mut sock).await;
        let _ = tokio::time::timeout(IO_WAIT, sock.write_all(&reply)).await;
        let _ = sock.shutdown().await;
    });
    (addr, handle)
}

async fn spawn_trap() -> (SocketAddr, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("trap");
    let addr = listener.local_addr().expect("trap addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let h_ref = Arc::clone(&hits);
    let task = tokio::spawn(async move {
        if listener.accept().await.is_ok() {
            h_ref.fetch_add(1, Ordering::SeqCst);
        }
    });
    (addr, hits, task)
}

fn elevenlabs_at(
    addr: SocketAddr,
    key: &str,
    ms: u64,
    err: usize,
    audio: usize,
) -> MultiTtsBackend {
    MultiTtsBackend {
        elevenlabs_key: Some(key.into()),
        elevenlabs_base_url: format!("http://{addr}/v1"),
        ..MultiTtsBackend::new()
    }
    .with_http_limits(TtsHttpLimits {
        connect_timeout: Duration::from_millis(ms.max(400)),
        request_timeout: Duration::from_millis(ms),
        max_error_bytes: err,
        max_audio_bytes: audio,
    })
}

async fn get_raw_reply(status: &str, headers: &str, body: &[u8]) -> reqwest::Response {
    let (addr, h) = spawn_reply(status, headers, body).await;
    let c = build_tts_http_client(true, IO_WAIT, IO_WAIT).expect("client");
    let r = c.get(format!("http://{addr}/r")).send().await.expect("get");
    let _ = h.await;
    r
}

#[test]
fn url_guard_enforces_https_canonical_loopback_and_rejects_smuggling() {
    let ok = "https://api.openai.com/v1=0 https://api.elevenlabs.io/v1=0 \
        https://127.0.0.1:8443/v1=1 https://[::1]:8443/v1=1 https://localhost:8443/v1=1 \
        http://127.0.0.1:8080/v1=1 http://[::1]:8080/v1=1 http://localhost:8080/v1=1 \
        http://LOCALHOST:8080/v1=1";
    for item in ok.split(' ') {
        let (url, flag) = item.split_once('=').expect("pair");
        assert_eq!(validate_tts_base_url(url, "TTS").expect(url).1, flag == "1");
    }
    let bad = "|not-a-url|ftp://127.0.0.1/v1|file:///etc/passwd|http://api.openai.com/v1|\
        http://192.168.1.5:8080/v1|http://0.0.0.0:8080/v1|http://[::2]:8080/v1|\
        http://127.0.0.2:8080/v1|http://127.1:8080/v1|http://0x7f000001:8080/v1|\
        http://2130706433:8080/v1|http://[0:0:0:0:0:0:0:1]:8080/v1|\
        http://[::ffff:127.0.0.1]:8080/v1|http://sub.localhost:8080/v1|\
        http://localhost.:8080/v1|https://127.0.0.2:8443/v1|https://sub.localhost:8443/v1|\
        http:///v1|http://:8080/v1|http://[::1/v1|http://local%68ost:8080/v1|\
        http://127.0.0.1:99999/v1|https://api.openai.com/v1?x=1|https://api.openai.com/v1#frag|\
        \thttps://api.openai.com/v1|https://api.openai.com/v1\n| https://api.openai.com/v1|\
        https://api.openai.com/v 1|https://api.openai.com\\v1";
    for item in bad.split('|') {
        assert!(validate_tts_base_url(item, "TTS").is_err(), "{item:?}");
    }
    for item in [
        format!("{}://{}{}{}{}127.0.0.1:8080/v1", "http", "u", ':', "p", '@'),
        format!("{}://{}api.openai.com/v1", "https", '@'),
        format!("{}://{}{}api.openai.com/v1", "https", ':', '@'),
    ] {
        assert!(validate_tts_base_url(&item, "TTS").is_err(), "{item:?}");
    }
}

#[test]
fn voice_segment_redaction_and_client_builder_errors_are_enforced() {
    assert_eq!(
        validate_elevenlabs_voice("21m00Tcm4TlvDq8ikWAM").expect("ok"),
        "21m00Tcm4TlvDq8ikWAM"
    );
    for bad in "|.|..|a..b|a/b|../models|a\\b|v?k=1|v#f|v%2f1|a b|v\n|v\0".split('|') {
        assert!(validate_elevenlabs_voice(bad).is_err(), "{bad:?}");
    }
    let ua_err = build_tts_http_client_from_builder(Client::builder().user_agent("\r\n"))
        .expect_err("bad ua");
    assert!(ua_err.contains("Failed to build TTS HTTP client"));

    let raw = "café Authorization: Bearer secret123, xi-api-key: 'key456', \
        authorization: Basic b64tok, Bearer lone789, authorization failed, Authorization: , Bearer ";
    let red = redact_tts_error_text(raw, Some("raw-secret"));
    for leaked in ["secret123", "key456", "b64tok", "lone789"] {
        assert!(!red.contains(leaked), "leaked {leaked}");
    }
    assert!(red.contains("authorization failed") && red.contains("café"));
    assert_eq!(
        redact_tts_error_text("raw-secret x", Some("raw-secret")),
        "[REDACTED] x"
    );
    assert_eq!(redact_tts_error_text("plain", None), "plain");
}

fn run_rt<F: std::future::Future<Output = ()>>(fut: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt")
        .block_on(fut);
}

#[tokio::test]
async fn http_redirect_voice_injection_and_error_redaction_are_blocked() {
    let (trap, hits, stop) = spawn_trap().await;
    let loc = format!("Location: http://{trap}/steal\r\n");
    let (addr, h1) = spawn_reply("302 Found", &loc, b"moved").await;
    let b = elevenlabs_at(addr, "el-secret-tok", 2_000, 96, 16);
    let err = b.elevenlabs_tts("hi", "v", None).await.expect_err("302");
    assert!(err.to_string().contains("redirect blocked (302 Found)"));
    let _ = h1.await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    stop.abort();
    assert!(matches!(
        b.elevenlabs_tts("hi", "../models", None).await,
        Err(ToolError::InvalidParams(_))
    ));
    let body = format!(
        "Authorization: Bearer tok-a xi-api-key: el-secret-tok {}",
        "x".repeat(200)
    );
    let (eaddr, h2) = spawn_reply("500 Internal Server Error", "", body.as_bytes()).await;
    let msg = elevenlabs_at(eaddr, "el-secret-tok", 2_000, 96, 16)
        .elevenlabs_tts("hi", "v", None)
        .await
        .expect_err("500")
        .to_string();
    assert!(msg.contains("...[truncated]") && !msg.contains("tok-a") && !msg.contains("el-secret"));
    let _ = h2.await;
}

#[tokio::test]
async fn http_audio_caps_timeout_and_client_setup_errors_are_enforced() {
    for (hdr, body) in [
        ("Content-Length: 9999\r\n", b"".as_slice()),
        (
            "Transfer-Encoding: chunked\r\n",
            b"14\r\n01234567890123456789\r\n0\r\n\r\n",
        ),
    ] {
        let (addr, h) = spawn_reply("200 OK", hdr, body).await;
        let err = elevenlabs_at(addr, "k", 400, 64, 16)
            .elevenlabs_tts("hi", "v", None)
            .await
            .expect_err("cap");
        assert!(err.to_string().contains("exceeded maximum size of 16"));
        let _ = h.await;
    }
    let mut b = MultiTtsBackend::new();
    b.remote_client = Err("r".into());
    b.loopback_client = Err("l".into());
    b.elevenlabs_key = None;
    assert!(b.select_http_client(false).is_err() && b.select_http_client(true).is_err());
    assert!(b.elevenlabs_tts("hi", "v", None).await.is_err());
    b.elevenlabs_key = Some("k".into());
    b.elevenlabs_base_url = "http://api.elevenlabs.io/v1".into();
    assert!(b.elevenlabs_tts("hi", "v", None).await.is_err());
}

#[tokio::test]
async fn http_timeout_uses_without_url_and_save_handles_io_errors() {
    let stalled = TcpListener::bind("127.0.0.1:0").await.expect("stall");
    let addr = stalled.local_addr().expect("addr");
    let task = tokio::spawn(async move {
        if let Ok(Ok((mut s, _))) = tokio::time::timeout(IO_WAIT, stalled.accept()).await {
            drain_head(&mut s).await;
            tokio::time::sleep(IO_WAIT).await;
        }
    });
    let msg = elevenlabs_at(addr, "k", 120, 64, 16)
        .elevenlabs_tts("hi", "v", None)
        .await
        .expect_err("timeout")
        .to_string();
    assert!(msg.contains("ElevenLabs API failed:") && !msg.contains(&addr.to_string()));
    task.abort();

    let resp = get_raw_reply("200 OK", "Content-Length: 3\r\n", b"mp3").await;
    let (saved, len) = save_tts_audio_response(resp, None, "Direct")
        .await
        .expect("ok");
    assert_eq!(len, 3);
    let _ = tokio::fs::remove_file(saved).await;
    let dir = std::env::temp_dir();
    for (hdr, body) in [
        ("Content-Length: 20\r\n", b"short".as_slice()),
        ("Content-Length: 2\r\n", b"ok".as_slice()),
    ] {
        let resp = get_raw_reply("200 OK", hdr, body).await;
        assert!(save_tts_audio_response(resp, dir.to_str(), "Direct")
            .await
            .is_err());
    }
}

async fn verify_openai_proxy_and_urls(out: &Path) {
    let (proxy, hits, stop) = spawn_trap().await;
    let purl = format!("http://{proxy}");
    for k in "HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy".split(' ') {
        std::env::set_var(k, &purl);
    }
    std::env::set_var("NO_PROXY", "");
    for k in "HERMES_ENABLE_NOUS_MANAGED_TOOLS VOICE_TOOLS_OPENAI_KEY HERMES_OPENAI_API_KEY OPENAI_API_KEY".split(' ') {
        std::env::remove_var(k);
    }
    let mut b = MultiTtsBackend::new();
    assert!(b.openai_tts("hi", "alloy", None, None).await.is_err());
    b.tts_config = json!({"use_gateway": true});
    assert!(b.openai_tts("hi", "alloy", None, None).await.is_err());
    b.tts_config = Value::Null;

    std::env::set_var("OPENAI_API_KEY", "sk-direct-secret");
    let (srv, h) = spawn_reply("200 OK", "Content-Length: 5\r\n", b"audio").await;
    b.openai_base_url = format!("http://localhost:{}", srv.port());
    let ok = b
        .openai_tts("hi", "alloy", out.to_str(), Some(1.1))
        .await
        .expect("ok");
    assert!(ok.contains("\"bytes\":5"));
    let _ = h.await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    stop.abort();

    b.openai_base_url = "http://api.openai.com/v1".into();
    assert!(b.openai_tts("hi", "alloy", None, None).await.is_err());
    std::env::set_var("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1");
    std::env::set_var("TOOL_GATEWAY_USER_TOKEN", "gw-tok");
    std::env::set_var("OPENAI_AUDIO_GATEWAY_URL", "http://remote.example.com/");
    assert!(b.openai_tts("hi", "alloy", None, None).await.is_err());
}

#[test]
fn loopback_bypasses_proxy_and_openai_validates_endpoints() {
    if crate::test_env::run_isolated_test(
        module_path!(),
        "loopback_bypasses_proxy_and_openai_validates_endpoints",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    run_rt(verify_openai_proxy_and_urls(&tmp.path().join("speech.mp3")));
}

#[test]
fn subprocess_env_scrubbing_timeouts_and_pipe_caps_work_end_to_end() {
    if crate::test_env::run_isolated_test(
        module_path!(),
        "subprocess_env_scrubbing_timeouts_and_pipe_caps_work_end_to_end",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    for kv in "OPENAI_API_KEY=secret-openai-999 GH_TOKEN=secret-gh-999 PIPER_SPEAKER=7 PIPER_MODEL=env-model".split(' ') {
        let (k, v) = kv.split_once('=').expect("kv");
        std::env::set_var(k, v);
    }
    std::env::set_var("PIPER_CONFIG", "   ");
    run_rt(async {
        verify_command_hardening(tmp.path()).await;
        verify_stdout_pipe_cap().await;
        verify_piper_hardening(tmp.path()).await;
    });
}

#[cfg(unix)]
const CMD_TEMPLATES: [&str; 5] = [
    "printf '%s:%s:%s' \"$OPENAI_API_KEY\" \"$GH_TOKEN\" \"$PIPER_SPEAKER\" > {output_path}",
    "head -c 256 /dev/zero | tr '\\0' 'e' >&2; exit 2",
    "sleep 10",
    ": > {output_path}",
    ":",
];

#[cfg(windows)]
const CMD_TEMPLATES: [&str; 5] = [
    "powershell.exe -NoProfile -NonInteractive -Command \"[IO.File]::WriteAllText('{output_path}', ($env:OPENAI_API_KEY + ':' + $env:GH_TOKEN + ':' + $env:PIPER_SPEAKER))\"",
    "powershell.exe -NoProfile -NonInteractive -Command \"[Console]::Error.Write('e' * 256); exit 2\"",
    "ping.exe -n 20 127.0.0.1",
    "powershell.exe -NoProfile -NonInteractive -Command \"[IO.File]::WriteAllBytes('{output_path}', @())\"",
    "powershell.exe -NoProfile -NonInteractive -Command \"exit 0\"",
];

async fn verify_command_hardening(dir: &Path) {
    let [env_c, err_c, hang_c, empty_c, miss_c] = CMD_TEMPLATES;
    let backend = MultiTtsBackend::with_tts_config(json!({ "providers": {
        "env-c": {"command": env_c, "output_format": "ogg", "model": "demo"},
        "err-c": {"command": err_c, "output_format": "ogg"},
        "hang-c": {"command": hang_c, "timeout_seconds": 0.15},
        "empty-c": {"command": empty_c, "output_format": "ogg"},
        "miss-c": {"command": miss_c, "output_format": "ogg"}
    }}))
    .with_process_limits(proc_lim(5_000, 32));
    let out = dir.join("env.ogg");
    let ok = backend
        .synthesize("hi", None, Some("env-c"), out.to_str(), None)
        .await
        .expect("env");
    assert!(ok.contains("[[audio]]"));
    assert_eq!(tokio::fs::read_to_string(&out).await.expect("out"), "::7");
    for (prov, path, needle) in [
        ("err-c", None, "...[truncated]"),
        ("hang-c", None, "timed out"),
        ("empty-c", Some(dir.join("e.ogg")), "produced no output"),
        ("miss-c", Some(dir.join("m.ogg")), "produced no output at"),
    ] {
        let p = path.as_deref().and_then(Path::to_str);
        let err = backend
            .synthesize("hi", None, Some(prov), p, None)
            .await
            .expect_err(prov);
        assert!(err.to_string().contains(needle), "{prov}: {err}");
    }
}

async fn verify_stdout_pipe_cap() {
    #[cfg(unix)]
    let (bin, args) = ("sh", ["-c", "printf '%0128d' 0"]);
    #[cfg(windows)]
    let (bin, args) = (
        "cmd.exe",
        ["/C", "echo 0123456789012345678901234567890123456789"],
    );
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let out = run_bounded_process(cmd, None, proc_lim(5_000, 16))
        .await
        .expect("stdout");
    assert!(out.stdout_truncated && out.stdout.len() == 16);
}

async fn assert_piper_cases(backend: &MultiTtsBackend, cases: &[(&str, Option<&str>, &str)]) {
    for &(text, model, needle) in cases {
        let err = backend
            .piper_tts(text, model, None)
            .await
            .expect_err(needle);
        assert!(err.to_string().contains(needle), "{needle}: {err}");
    }
}

#[cfg(unix)]
async fn verify_piper_hardening(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let script = dir.join("fake-piper.sh");
    let body = "#!/bin/sh\ncase \"$2\" in\n\
        env-model) cat >/dev/null; printf '%s:%s:%s' \"$OPENAI_API_KEY\" \"$GH_TOKEN\" \"$PIPER_SPEAKER\" > \"$4\" ;;\n\
        err) cat >/dev/null; head -c 128 /dev/zero | tr '\\0' 'z' >&2; exit 2 ;;\n\
        silent) cat >/dev/null; exit 3 ;;\nnoout) cat >/dev/null ;;\nhang) sleep 10 ;;\nesac\n";
    tokio::fs::write(&script, body).await.expect("write");
    tokio::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
        .await
        .expect("chmod");
    std::env::set_var("PIPER_BINARY", &script);
    let backend = MultiTtsBackend::new().with_process_limits(proc_lim(250, 24));
    let wav = dir.join("p.wav");
    assert!(backend
        .piper_tts("hi", None, wav.to_str())
        .await
        .expect("ok")
        .contains("\"piper\""));
    assert_eq!(tokio::fs::read_to_string(&wav).await.expect("wav"), "::7");
    assert_piper_cases(
        &backend,
        &[
            ("hi", Some("err"), "...[truncated]"),
            ("hi", Some("silent"), "piper exited with status"),
            ("hi", Some("noout"), "failed reading output"),
            ("hi", Some("hang"), "piper timed out"),
        ],
    )
    .await;
}

#[cfg(windows)]
async fn verify_piper_hardening(dir: &Path) {
    std::env::set_var("PIPER_BINARY", "cmd.exe");
    let backend = MultiTtsBackend::new().with_process_limits(proc_lim(5_000, 24));
    let wav = dir.join("p.wav");
    let ok_cmd = format!(
        "@echo off\r\nif defined OPENAI_API_KEY (echo LEAK>\"{}\") else (echo CLEAN:%PIPER_SPEAKER%>\"{}\")\r\nexit 0",
        wav.display(),
        wav.display()
    );
    assert!(backend
        .piper_tts(&ok_cmd, None, wav.to_str())
        .await
        .expect("ok")
        .contains("\"piper\""));
    assert!(tokio::fs::read_to_string(&wav)
        .await
        .expect("wav")
        .contains("CLEAN:7"));
    let flood = "@echo off\r\necho eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee 1>&2\r\nexit 2";
    assert_piper_cases(
        &backend,
        &[
            (flood, Some("m"), "...[truncated]"),
            ("@echo off\r\nexit 3", Some("m"), "piper exited with status"),
            ("@echo off\r\nexit 0", Some("m"), "failed reading output"),
        ],
    )
    .await;
    let short = MultiTtsBackend::new().with_process_limits(proc_lim(200, 24));
    assert_piper_cases(
        &short,
        &[(
            "@echo off\r\nping -n 20 127.0.0.1 >nul",
            Some("m"),
            "timed out",
        )],
    )
    .await;
    std::env::set_var("PIPER_BINARY", dir.join("missing-piper.exe"));
    assert_piper_cases(&backend, &[("hi", Some("m"), "Failed to start piper")]).await;
}
