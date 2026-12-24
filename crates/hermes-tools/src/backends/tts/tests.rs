use std::io::Cursor;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, ReadBuf};

use super::process_guard::{
    finalize_process_wait, format_bounded_stderr, map_command_error, map_piper_error,
    read_bounded_stream, write_optional_stdin, ProcessLimits, ProcessRunError,
};
use super::*;

#[test]
fn openai_audio_managed_endpoint_appends_audio_speech() {
    let cfg = ManagedToolGatewayConfig {
        vendor: "openai-audio".into(),
        gateway_origin: "https://openai-audio-gateway.example.com/".into(),
        nous_user_token: "tok-xyz".into(),
        managed_mode: true,
    };
    let (endpoint, bearer, transport) = MultiTtsBackend::openai_audio_managed_endpoint(&cfg);
    assert_eq!(
        endpoint,
        "https://openai-audio-gateway.example.com/audio/speech"
    );
    assert_eq!(bearer, "tok-xyz");
    assert_eq!(transport, "managed");
}

#[test]
fn command_provider_resolution_matches_upstream_contracts() {
    let cfg = json!({
        "providers": {
            "openai": {"type": "command", "command": "echo no"},
            "piper": {"type": "command", "command": "echo no"},
            "piper-cli": {"command": "piper-cli foo"},
            "broken": {"type": "command", "command": "   "}
        },
        "voxcpm": {"type": "command", "command": "voxcpm"}
    });

    assert!(resolve_command_provider_config("openai", &cfg).is_none());
    assert!(resolve_command_provider_config("piper", &cfg).is_none());
    assert!(resolve_command_provider_config("broken", &cfg).is_none());
    assert_eq!(
        resolve_command_provider_config("PIPER-CLI", &cfg)
            .expect("piper-cli command provider")
            .command,
        "piper-cli foo"
    );
    let names: Vec<_> = iter_command_providers(&cfg)
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, vec!["piper-cli".to_string(), "voxcpm".to_string()]);
}

#[test]
fn tts_max_text_length_is_provider_and_model_specific() {
    let cases = [
        (Some("OpenAI"), json!({}), 4_096),
        (Some("xai"), json!({}), 15_000),
        (Some("minimax"), json!({}), 10_000),
        (
            Some("elevenlabs"),
            json!({"elevenlabs": {"model_id": "eleven_flash_v2_5"}}),
            40_000,
        ),
        (
            Some("elevenlabs"),
            json!({"elevenlabs": {"model_id": "eleven_v3"}}),
            5_000,
        ),
        (
            Some("openai"),
            json!({"openai": {"max_text_length": 99}}),
            99,
        ),
        (
            Some("cmd"),
            json!({"providers": {"cmd": {"command": "cp {input_path} {output_path}"}}}),
            DEFAULT_COMMAND_TTS_MAX_TEXT_LENGTH,
        ),
        (None, json!({}), FALLBACK_MAX_TEXT_LENGTH),
    ];
    for (provider, cfg, expected) in cases {
        assert_eq!(resolve_max_text_length(provider, &cfg), expected);
    }
}

#[test]
fn command_template_rendering_quotes_placeholders_by_context() {
    let mut placeholders = BTreeMap::new();
    placeholders.insert("input_path", "/tmp/Jane Doe/in.txt".to_string());
    placeholders.insert("output_path", "/tmp/out; rm -rf /".to_string());
    placeholders.insert("voice", "$(whoami)".to_string());

    assert_eq!(shell_quote_context("tts '{output_path}'", 5), Some('\''));
    assert_eq!(shell_quote_context("tts \"{output_path}\"", 5), Some('"'));

    let rendered = render_command_tts_template(
        "tts --voice {voice} --in {input_path} --out {output_path} '{{literal}}'",
        &placeholders,
    );
    assert!(rendered.contains("'$(whoami)'"));
    assert!(rendered.contains("'/tmp/Jane Doe/in.txt'"));
    assert!(rendered.contains("'/tmp/out; rm -rf /'"));
    assert!(rendered.contains("'{literal}'"));

    let rendered = render_command_tts_template("tts --voice \"{voice}\"", &placeholders);
    assert!(rendered.contains("\"\\$(whoami)\""));
}

#[tokio::test]
async fn command_provider_writes_output_and_reports_voice_compatibility() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let output = tmp.path().join("croft manor & clip %!.ogg");
    #[cfg(windows)]
    let command = "esentutl.exe /y {input_path} /d {output_path} /o";
    #[cfg(not(windows))]
    let command = "cp {input_path} {output_path}";
    let backend = MultiTtsBackend::with_tts_config(json!({
        "provider": "copy-tts",
        "providers": {
            "copy-tts": {
                "type": "command",
                "command": command,
                "output_format": "ogg",
                "voice_compatible": true
            }
        }
    }));

    let out = backend
        .synthesize(
            "hello command",
            Some("voice-a"),
            None,
            Some(output.to_str().expect("utf8 output path")),
            Some(1.2),
        )
        .await
        .expect("command provider synthesize");
    let data: Value = serde_json::from_str(&out).expect("json output");
    assert_eq!(data["provider"], "copy-tts");
    assert_eq!(data["transport"], "command");
    assert_eq!(data["voice_compatible"], true);
    assert!(data["media_tag"]
        .as_str()
        .expect("media_tag string")
        .starts_with("[[audio_as_voice]]"));
    assert_eq!(
        tokio::fs::read_to_string(&output)
            .await
            .expect("read command output"),
        "hello command"
    );
}

#[cfg(windows)]
#[test]
fn windows_command_keeps_substitutions_in_one_argument() {
    let value = r#"a voice "& echo %PATH% !X!""#;
    let placeholders = BTreeMap::from([("voice", value.to_owned())]);
    let command =
        command_tts_process("tts --voice='{voice}'", &placeholders).expect("windows command");
    assert_eq!(command.as_std().get_program(), "tts.exe");
    let expected = format!("--voice={value}");
    assert_eq!(
        command.as_std().get_args().collect::<Vec<_>>(),
        [expected.as_str()]
    );
    for template in ["cmd /c echo {voice}", "tts.bat {voice}", "tts < {voice}"] {
        assert!(
            command_tts_process(template, &placeholders).is_err(),
            "{template}"
        );
    }
}

#[cfg(windows)]
#[tokio::test]
async fn command_provider_reports_a_missing_executable() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let output = tmp.path().join("clip.ogg");
    let executable = tmp.path().join("missing.exe");
    let backend = MultiTtsBackend::with_tts_config(json!({
        "provider": "missing-tts",
        "providers": {"missing-tts": {
            "command": format!("'{}' {{input_path}} {{output_path}}", executable.display()),
            "output_format": "ogg"
        }}
    }));
    let error = backend
        .synthesize("synthetic speech", None, None, output.to_str(), None)
        .await
        .expect_err("missing executable must error");
    assert!(error.to_string().contains("failed to start"), "{error}");
    assert!(!output.exists());
}

#[test]
fn tts_speed_prefers_provider_then_global_and_clamps() {
    let cfg = json!({"speed": 1.5, "openai": {"speed": 10.0}});
    assert_eq!(tts_speed_for_provider("openai", &cfg, None), Some(4.0));
    assert_eq!(tts_speed_for_provider("piper", &cfg, None), Some(1.5));
    assert_eq!(
        tts_speed_for_provider("openai", &cfg, Some(0.1)),
        Some(0.25)
    );
    for bad in ["inf", "0", "-5"] {
        assert_eq!(
            command_tts_timeout(&json!({"timeout_seconds": bad})),
            Duration::from_secs(DEFAULT_COMMAND_TTS_TIMEOUT_SECONDS),
            "{bad}"
        );
    }
    assert_eq!(
        command_tts_timeout(&json!({"timeout_seconds": 99_999})),
        Duration::from_secs(3_600)
    );
    let cap_cfg = json!({"openai": {"max_text_length": 3}});
    assert_eq!(truncate_tts_text("abcdef", "openai", &cap_cfg), "abc");
    assert!(matches!(
        truncate_tts_text("abc", "openai", &cap_cfg),
        Cow::Borrowed("abc")
    ));
}

async fn synth_err(provider: &str) -> String {
    MultiTtsBackend::new()
        .synthesize("hello", None, Some(provider), None, None)
        .await
        .expect_err(provider)
        .to_string()
}

fn test_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
}

#[test]
fn tts_provider_resolution_treats_null_and_missing_as_default() {
    assert_eq!(
        resolve_tts_provider_name(None, &json!({"provider": null}), false),
        "openai"
    );
    assert_eq!(
        resolve_tts_provider_name(None, &json!({}), true),
        "elevenlabs"
    );
    assert_eq!(
        resolve_tts_provider_name(Some(" OPENAI "), &json!({"provider": "piper"}), true),
        "openai"
    );
    assert_eq!(
        resolve_tts_provider_name(None, &json!({"provider": " PIPER "}), false),
        "piper"
    );
}

#[tokio::test]
async fn test_edge_tts_returns_migration_error() {
    let msg = synth_err("edge_tts").await;
    assert!(msg.contains("not supported") || msg.contains("zero-Python"));
    assert!(msg.contains("openai") || msg.contains("elevenlabs"));
}

#[tokio::test]
async fn test_neutts_returns_migration_error() {
    let msg = synth_err("neutts").await;
    assert!(msg.contains("not supported") || msg.contains("zero-Python"));
}

#[tokio::test]
async fn test_unknown_provider_errors() {
    assert!(synth_err("bogus").await.contains("Unknown"));
}

#[test]
fn test_piper_requires_model_hint() {
    if crate::test_env::run_isolated_test(module_path!(), "test_piper_requires_model_hint") {
        return;
    }
    let _guard = EnvVarGuard::new("PIPER_MODEL");
    std::env::remove_var("PIPER_MODEL");
    assert!(test_rt()
        .block_on(synth_err("piper"))
        .contains("PIPER_MODEL"));
}

struct EnvVarGuard {
    key: &'static str,
    old: Option<String>,
}

impl EnvVarGuard {
    fn new(key: &'static str) -> Self {
        Self {
            key,
            old: std::env::var(key).ok(),
        }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(v) = &self.old {
            std::env::set_var(self.key, v);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

fn check_env_restore_and_invalid_json() {
    std::env::set_var("HERMES_TTS_TEST_RESTORE", "orig");
    {
        let _g = EnvVarGuard::new("HERMES_TTS_TEST_RESTORE");
        std::env::set_var("HERMES_TTS_TEST_RESTORE", "new");
    }
    assert_eq!(
        std::env::var("HERMES_TTS_TEST_RESTORE").as_deref(),
        Ok("orig")
    );
    std::env::remove_var("HERMES_TTS_TEST_RESTORE");

    let _g = EnvVarGuard::new("HERMES_TTS_CONFIG_JSON");
    std::env::set_var("HERMES_TTS_CONFIG_JSON", "{invalid");
    let _ = load_tts_config_from_env_or_file();
}

async fn check_managed_openai_closed_port_error(out: &Path) {
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = closed.local_addr().expect("local addr");
    drop(closed);
    let _e1 = EnvVarGuard::new("HERMES_ENABLE_NOUS_MANAGED_TOOLS");
    let _e2 = EnvVarGuard::new("TOOL_GATEWAY_USER_TOKEN");
    let _e3 = EnvVarGuard::new("OPENAI_AUDIO_GATEWAY_URL");
    std::env::set_var("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1");
    std::env::set_var("TOOL_GATEWAY_USER_TOKEN", "nous-tok");
    std::env::set_var("OPENAI_AUDIO_GATEWAY_URL", format!("http://{addr}/"));
    let err = MultiTtsBackend::new()
        .synthesize(
            "hello",
            None,
            Some("openai"),
            Some(out.to_str().expect("utf8 path")),
            None,
        )
        .await
        .expect_err("closed loopback gateway should fail");
    assert!(!err.to_string().is_empty());
}

#[cfg(unix)]
fn check_unix_piper_stdin_error(rt: &tokio::runtime::Runtime) {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().expect("tempdir");
    let fake_piper = tmp.path().join("fake-piper");
    std::fs::write(&fake_piper, "#!/bin/sh\nexit 0\n").expect("write fake piper");
    std::fs::set_permissions(&fake_piper, std::fs::Permissions::from_mode(0o700))
        .expect("chmod fake piper");
    let model = tmp.path().join("m.onnx");
    std::fs::write(&model, b"m").expect("write model");
    let _b = EnvVarGuard::new("PIPER_BINARY");
    let _m = EnvVarGuard::new("PIPER_MODEL");
    std::env::set_var("PIPER_BINARY", &fake_piper);
    std::env::set_var("PIPER_MODEL", &model);
    let big = "a".repeat(512 * 1024);
    let out = tmp.path().join("p.wav");
    let err = rt
        .block_on(MultiTtsBackend::new().piper_tts(
            &big,
            None,
            Some(out.to_str().expect("utf8 path")),
        ))
        .expect_err("early exit piper should fail stdin write");
    assert!(
        err.to_string().contains("Failed writing to piper stdin"),
        "{err}"
    );
}

#[test]
fn tts_invalid_json_managed_openai_piper_stdin_error_and_env_restore() {
    if crate::test_env::run_isolated_test(
        module_path!(),
        "tts_invalid_json_managed_openai_piper_stdin_error_and_env_restore",
    ) {
        return;
    }
    let _lock = hermes_config::managed_gateway::test_lock::lock();
    let rt = test_rt();
    check_env_restore_and_invalid_json();
    let closed_tmp = tempfile::tempdir().expect("tempdir");
    rt.block_on(check_managed_openai_closed_port_error(
        &closed_tmp.path().join("o.mp3"),
    ));
    #[cfg(unix)]
    check_unix_piper_stdin_error(&rt);
}

struct FailingReader;

impl AsyncRead for FailingReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(std::io::Error::other("broken pipe")))
    }
}

#[tokio::test]
async fn process_guard_pipes_and_error_mapping() {
    assert_eq!(
        read_bounded_stream::<Cursor<&[u8]>>(None, 8).await,
        (vec![], false)
    );
    assert_eq!(
        read_bounded_stream(Some(Cursor::new(b"abc".as_slice())), 8).await,
        (b"abc".to_vec(), false)
    );
    assert_eq!(
        read_bounded_stream(Some(Cursor::new(b"abcdef".as_slice())), 4).await,
        (b"abcd".to_vec(), true)
    );
    assert_eq!(
        read_bounded_stream(Some(Cursor::new(b"abcd".as_slice())), 4).await,
        (b"abcd".to_vec(), false)
    );
    let stderr = vec![b'e'; 8 * 1024];
    let cap = ProcessLimits::default().max_stderr_bytes;
    assert_eq!(
        read_bounded_stream(Some(Cursor::new(stderr.as_slice())), cap).await,
        (stderr.clone(), false)
    );
    assert_eq!(
        read_bounded_stream(Some(FailingReader), 8).await,
        (vec![], false)
    );
    assert!(write_optional_stdin(None, Some(b"hi")).await.is_err());

    let ioe = || std::io::Error::other("boom");
    let empty = || (vec![], false);
    assert!(finalize_process_wait(Err(ioe()), empty(), Err(ioe())).is_err());
    assert!(finalize_process_wait(Ok(()), empty(), Err(ioe())).is_err());
    assert_eq!(format_bounded_stderr(b"  msg  ", false), "msg");
    assert_eq!(format_bounded_stderr(b"msg", true), "msg...[truncated]");
    assert_eq!(format_bounded_stderr(b"   ", true), "[truncated]");
    let makers: [fn() -> ProcessRunError; 4] = [
        || ProcessRunError::Spawn(std::io::Error::other("boom")),
        || ProcessRunError::StdinWrite(std::io::Error::other("boom")),
        || ProcessRunError::Wait(std::io::Error::other("boom")),
        || ProcessRunError::TimedOut(Duration::from_millis(200)),
    ];
    for maker in makers {
        assert!(!map_piper_error(maker(), "piper").to_string().is_empty());
        assert!(!map_command_error(maker(), "cmd").to_string().is_empty());
    }
}

#[tokio::test]
async fn command_input_result_mapper_covers_join_and_io_errors() {
    let task = tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(60)).await;
        Err(std::io::Error::other("unused"))
    });
    task.abort();
    let e1 = map_command_input_result(task.await).expect_err("join");
    assert!(e1.to_string().contains("prepare TTS command input"));
    let e2 = map_command_input_result(Ok(Err(std::io::Error::other("disk")))).expect_err("io");
    assert!(e2.to_string().contains("write TTS command input"));
}

#[tokio::test]
async fn a_two_mebibyte_reply_fits_under_the_audio_cap() {
    let server = wiremock::MockServer::start().await;
    let audio = vec![0_u8; 2 * 1024 * 1024];
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(audio.clone()))
        .mount(&server)
        .await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");
    let resp = client.get(server.uri()).send().await.expect("get");
    let (saved, len) = save_tts_audio_response(resp, None, "Direct")
        .await
        .expect("2 MiB is under the audio cap");
    assert_eq!(len, audio.len());
    let _ = tokio::fs::remove_file(saved).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_command_killed_by_a_signal_reports_exit_code_minus_one() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let output = tmp.path().join("clip.ogg");
    let backend = MultiTtsBackend::with_tts_config(json!({
        "provider": "killed-tts",
        "providers": {"killed-tts": {
            "type": "command",
            "command": "kill -9 $$",
            "output_format": "ogg"
        }}
    }));
    let error = backend
        .synthesize("synthetic speech", None, None, output.to_str(), None)
        .await
        .expect_err("a killed command must error");
    assert!(error.to_string().contains("exited with code -1"), "{error}");
}

#[test]
fn multi_tts_backend_initializes_http_clients_lazily() {
    let backend = MultiTtsBackend::new();
    assert!(backend.remote_client.get().is_none());
    assert!(backend.loopback_client.get().is_none());
    assert!(backend.select_http_client(false).is_ok());
    assert!(backend.remote_client.get().is_some());
    assert!(backend.loopback_client.get().is_none());
    assert!(backend.select_http_client(true).is_ok());
    assert!(backend.loopback_client.get().is_some());
}
