use std::collections::HashMap;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

use super::*;
use crate::model_metadata::DEFAULT_FALLBACK_CONTEXT;

struct MockRoute {
    status: &'static str,
    body: Vec<u8>,
    delay: Option<Duration>,
    expect_auth: Option<&'static str>,
}

async fn spawn_mock_server(
    routes: HashMap<&'static str, MockRoute>,
    max_requests: usize,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback mock server");
    let addr = listener.local_addr().expect("mock server local_addr");
    tokio::spawn(async move {
        for _ in 0..max_requests {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let mut reader = BufReader::new(stream);
            let mut req_line = String::new();
            if reader.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                continue;
            }
            let path = req_line.split_whitespace().nth(1).unwrap_or("").to_string();
            let mut content_len = 0usize;
            let mut auth_header = None;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).await.unwrap_or(0) == 0 || header == "\r\n" {
                    break;
                }
                if let Some((k, v)) = header.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        content_len = v.trim().parse().unwrap_or(0);
                    } else if k.eq_ignore_ascii_case("authorization") {
                        auth_header = Some(v.trim().to_string());
                    }
                }
            }
            if content_len > 0 {
                let mut body = vec![0u8; content_len];
                let _ = reader.read_exact(&mut body).await;
            }
            let (status, body, delay) = match routes.get(path.as_str()) {
                Some(route) => {
                    if let Some(expected) = route.expect_auth {
                        assert_eq!(
                            auth_header.as_deref(),
                            Some(expected),
                            "auth header mismatch for {path}"
                        );
                    }
                    (route.status, route.body.as_slice(), route.delay)
                }
                None => ("404 Not Found", b"{}".as_slice(), None),
            };
            if let Some(pause) = delay {
                tokio::time::sleep(pause).await;
            }
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let stream = reader.get_mut();
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(body).await;
        }
    });
    format!("http://{addr}")
}

#[test]
fn validate_local_probe_url_accepts_loopback_and_private_and_rejects_remote_or_metadata() {
    for ok_url in [
        "http://127.0.0.1:8080/v1",
        "http://localhost:11434/v1",
        "http://[::1]:8080/v1",
        "https://192.168.1.50:8000/v1",
        "http://10.0.0.5:8080",
        "http://host.docker.internal:11434/v1",
    ] {
        assert!(
            validate_local_probe_url(ok_url).is_ok(),
            "expected permitted local URL: {ok_url}"
        );
    }

    for bad_url in [
        "not a url",
        "http://user:topsecret@bad host:8080/v1",
        "http://bad host:8080/v1",
        "ftp://127.0.0.1:8080",
        "http://user:topsecret@127.0.0.1:8080/v1",
        "http://user@127.0.0.1:8080/v1",
        "https://api.openai.com/v1",
        "http://169.254.169.254/latest/meta-data",
        "http://100.100.100.200/latest/meta-data",
        "http://[fe80::1]:8080/v1",
        "http://[fd00:ec2::254]/latest",
        "http://[::ffff:169.254.169.254]/latest",
        "http://[::ffff:100.100.100.200]/latest",
        "http://0.0.0.0:8080/v1",
        "http://[::]:8080/v1",
        "http://metadata.google.internal/v1",
        "http://metadata.goog/v1",
    ] {
        let err = validate_local_probe_url(bad_url).expect_err("must reject unsafe or remote URL");
        assert_eq!(err.kind, LocalProbeErrorKind::NotLocal, "{bad_url}");
        let rendered = err.to_string();
        assert!(rendered.contains("not_local"), "{rendered}");
        assert!(
            !rendered.contains("topsecret"),
            "error must not leak embedded credentials: {rendered}"
        );
    }
}

#[test]
fn url_builders_normalise_root_and_models_paths() {
    let v1 = Url::parse("http://127.0.0.1:8080/v1/").expect("valid URL");
    assert_eq!(server_root_url(&v1), "http://127.0.0.1:8080");
    assert_eq!(openai_models_url(&v1), "http://127.0.0.1:8080/v1/models");

    let bare = Url::parse("http://127.0.0.1:8080/").expect("valid URL");
    assert_eq!(server_root_url(&bare), "http://127.0.0.1:8080");
    assert_eq!(openai_models_url(&bare), "http://127.0.0.1:8080/v1/models");

    let prefixed = Url::parse("http://127.0.0.1:8080/llama/v1?x=1#frag").expect("valid URL");
    assert_eq!(server_root_url(&prefixed), "http://127.0.0.1:8080/llama");
    assert_eq!(
        openai_models_url(&prefixed),
        "http://127.0.0.1:8080/llama/v1/models"
    );
}

#[test]
fn parse_llama_cpp_props_handles_top_level_legacy_and_bounds() {
    let newer = r#"{"n_ctx": 16384, "model_alias": "qwen3-local"}"#;
    assert_eq!(
        parse_llama_cpp_props(newer),
        Some((16_384, Some("qwen3-local".to_string())))
    );

    let legacy = r#"{"default_generation_settings":{"n_ctx":8192},"model_path":"/models/m.gguf"}"#;
    assert_eq!(
        parse_llama_cpp_props(legacy),
        Some((8_192, Some("/models/m.gguf".to_string())))
    );

    // Top-level implausible n_ctx falls back to legacy nested setting.
    let fallback = r#"{"n_ctx": 0, "default_generation_settings":{"n_ctx":4096}}"#;
    assert_eq!(parse_llama_cpp_props(fallback), Some((4_096, None)));

    assert_eq!(
        parse_llama_cpp_props(r#"{"n_ctx": 1024}"#),
        Some((1_024, None))
    );
    assert_eq!(
        parse_llama_cpp_props(r#"{"n_ctx": 10000000}"#),
        Some((10_000_000, None))
    );
    assert_eq!(parse_llama_cpp_props(r#"{"n_ctx": 1023}"#), None);
    assert_eq!(parse_llama_cpp_props(r#"{"n_ctx": 10000001}"#), None);
    assert_eq!(parse_llama_cpp_props("not json"), None);
}

#[test]
fn parse_openai_models_matches_model_and_extracts_all_context_fields() {
    let multi = r#"{"data":[
        {"id":"first-model","max_model_len":8192},
        {"id":"second-model","context_length":32768},
        {"id":"third-model","meta":{"n_ctx_train":16384}},
        {"id":"fourth-model","loaded_context_length":24576}
    ]}"#;
    assert_eq!(
        parse_openai_models_context(multi, "vllm:first-model"),
        Some((8_192, Some("first-model".to_string())))
    );
    assert_eq!(
        parse_openai_models_context(multi, "SECOND-MODEL"),
        Some((32_768, Some("second-model".to_string())))
    );
    assert_eq!(
        parse_openai_models_context(multi, "llama-cpp:third-model"),
        Some((16_384, Some("third-model".to_string())))
    );
    assert_eq!(
        parse_openai_models_context(multi, "fourth-model"),
        Some((24_576, Some("fourth-model".to_string())))
    );
    // Multiple models with no match must not guess another model's window.
    assert_eq!(parse_openai_models_context(multi, "absent-model"), None);

    // Single loaded model falls back even when alias differs.
    let single = r#"{"models":[{"id":"loaded.gguf","n_ctx":12288}]}"#;
    assert_eq!(
        parse_openai_models_context(single, "local-gguf"),
        Some((12_288, Some("loaded.gguf".to_string())))
    );
    assert_eq!(parse_openai_models_context("{}", "m"), None);
}

#[test]
fn parse_ollama_show_prefers_runtime_num_ctx_over_model_info() {
    let with_override = r#"{
        "parameters": "temperature 0.7\nnum_ctx 16384\n",
        "model_info": {"llama.context_length": 131072}
    }"#;
    assert_eq!(parse_ollama_show_context(with_override), Some(16_384));

    let trained_only = r#"{
        "parameters": "num_ctx 512\n",
        "model_info": {"qwen2.context_length": 32768}
    }"#;
    assert_eq!(parse_ollama_show_context(trained_only), Some(32_768));

    let empty = r#"{"model_info": {"general.architecture": "llama"}}"#;
    assert_eq!(parse_ollama_show_context(empty), None);
    assert_eq!(parse_ollama_show_context("not json"), None);
}

#[test]
fn error_and_source_labels_and_key_normalisation_are_consistent() {
    assert_eq!(LocalProbeSource::LlamaCppProps.as_str(), "llama.cpp /props");
    assert_eq!(LocalProbeSource::OpenAiModels.as_str(), "OpenAI /v1/models");
    assert_eq!(LocalProbeSource::OllamaShow.as_str(), "Ollama /api/show");
    assert_eq!(LocalProbeErrorKind::NotLocal.as_str(), "not_local");
    assert_eq!(LocalProbeErrorKind::Timeout.as_str(), "timeout");
    assert_eq!(LocalProbeErrorKind::Unreachable.as_str(), "unreachable");
    assert_eq!(LocalProbeErrorKind::HttpStatus.as_str(), "http_status");
    assert_eq!(LocalProbeErrorKind::Decode.as_str(), "decode");
    assert_eq!(
        LocalProbeErrorKind::NoContextLength.as_str(),
        "no_context_length"
    );
    assert_eq!(normalize_api_key(None), None);
    assert_eq!(normalize_api_key(Some("   ")), None);
    assert_eq!(normalize_api_key(Some("local-no-key")), None);
    assert_eq!(normalize_api_key(Some(" secret ")), Some("secret"));
    assert_eq!(strip_provider_prefix("ollama-local:qwen3:8b"), "qwen3:8b");
    assert_eq!(
        strip_provider_prefix("llama-cpp:qwen2.5-coder:7b"),
        "qwen2.5-coder:7b"
    );
    // Ollama model tags with hyphens must not be misidentified as provider prefixes.
    assert_eq!(
        strip_provider_prefix("qwen2.5-coder:7b"),
        "qwen2.5-coder:7b"
    );
    assert_eq!(strip_provider_prefix("plain-model"), "plain-model");
}

#[tokio::test]
async fn prober_reads_llama_cpp_props_and_sends_bearer_auth() {
    let mut routes = HashMap::new();
    routes.insert(
        "/props",
        MockRoute {
            status: "200 OK",
            body: br#"{"n_ctx": 24576, "model_alias": "my-gguf"}"#.to_vec(),
            delay: None,
            expect_auth: Some("Bearer test-key"),
        },
    );
    let base = spawn_mock_server(routes, 1).await;
    let prober = LocalContextProber::new(Duration::from_secs(2));
    let probed = prober
        .probe(
            &format!("{base}/v1"),
            "llama-cpp:local-gguf",
            Some("test-key"),
        )
        .await
        .expect("props probe succeeds");
    assert_eq!(probed.context_length, 24_576);
    assert_eq!(probed.model_id.as_deref(), Some("my-gguf"));
    assert_eq!(probed.source, LocalProbeSource::LlamaCppProps);
}

#[tokio::test]
async fn prober_falls_back_to_openai_models_then_ollama_show() {
    let mut routes = HashMap::new();
    routes.insert(
        "/v1/models",
        MockRoute {
            status: "200 OK",
            body: br#"{"data":[{"id":"my-finetune","max_model_len":40960}]}"#.to_vec(),
            delay: None,
            expect_auth: None,
        },
    );
    let base = spawn_mock_server(routes, 2).await;
    let prober = LocalContextProber::default();
    let probed = prober
        .probe(&format!("{base}/v1"), "vllm:my-finetune", None)
        .await
        .expect("v1/models probe succeeds");
    assert_eq!(probed.context_length, 40_960);
    assert_eq!(probed.source, LocalProbeSource::OpenAiModels);

    let mut ollama_routes = HashMap::new();
    ollama_routes.insert(
        "/api/show",
        MockRoute {
            status: "200 OK",
            body: br#"{"model_info":{"llama.context_length":65536}}"#.to_vec(),
            delay: None,
            expect_auth: None,
        },
    );
    let ollama_base = spawn_mock_server(ollama_routes, 3).await;
    let ollama_probed = prober
        .probe(
            &format!("{ollama_base}/v1"),
            "ollama-local:custom-local",
            None,
        )
        .await
        .expect("ollama /api/show probe succeeds");
    assert_eq!(ollama_probed.context_length, 65_536);
    assert_eq!(ollama_probed.source, LocalProbeSource::OllamaShow);
}

#[tokio::test]
async fn prober_classifies_timeout_unreachable_http_status_decode_and_no_context() {
    // Redirect is treated as HttpStatus (redirects disabled).
    let mut redir_routes = HashMap::new();
    redir_routes.insert(
        "/props",
        MockRoute {
            status: "302 Found",
            body: Vec::new(),
            delay: None,
            expect_auth: None,
        },
    );
    let redir_base = spawn_mock_server(redir_routes, 3).await;
    let err = LocalContextProber::default()
        .probe(&redir_base, "", None)
        .await
        .expect_err("redirect / 404 must fail");
    assert_eq!(err.kind, LocalProbeErrorKind::HttpStatus);

    // Oversized body fails with Decode when later endpoint returns empty JSON.
    let mut big_routes = HashMap::new();
    big_routes.insert(
        "/props",
        MockRoute {
            status: "200 OK",
            body: vec![b'a'; MAX_PROBE_BODY_BYTES + 16],
            delay: None,
            expect_auth: None,
        },
    );
    big_routes.insert(
        "/v1/models",
        MockRoute {
            status: "200 OK",
            body: b"{}".to_vec(),
            delay: None,
            expect_auth: None,
        },
    );
    let big_base = spawn_mock_server(big_routes, 2).await;
    let big_err = LocalContextProber::default()
        .probe(&big_base, "", None)
        .await
        .expect_err("oversized body must fail");
    assert_eq!(big_err.kind, LocalProbeErrorKind::Decode);

    // Invalid UTF-8 on every endpoint surfaces Decode.
    let mut bad_utf8 = HashMap::new();
    bad_utf8.insert(
        "/props",
        MockRoute {
            status: "200 OK",
            body: vec![0xff, 0xfe],
            delay: None,
            expect_auth: None,
        },
    );
    bad_utf8.insert(
        "/v1/models",
        MockRoute {
            status: "200 OK",
            body: vec![0xff, 0xfe],
            delay: None,
            expect_auth: None,
        },
    );
    let utf8_base = spawn_mock_server(bad_utf8, 2).await;
    let utf8_err = LocalContextProber::default()
        .probe(&utf8_base, "", None)
        .await
        .expect_err("invalid UTF-8 must fail");
    assert_eq!(utf8_err.kind, LocalProbeErrorKind::Decode);

    // 200 OK JSON with no context metadata surfaces NoContextLength.
    let mut empty_routes = HashMap::new();
    empty_routes.insert(
        "/props",
        MockRoute {
            status: "200 OK",
            body: b"{}".to_vec(),
            delay: None,
            expect_auth: None,
        },
    );
    empty_routes.insert(
        "/v1/models",
        MockRoute {
            status: "200 OK",
            body: b"{}".to_vec(),
            delay: None,
            expect_auth: None,
        },
    );
    let empty_base = spawn_mock_server(empty_routes, 2).await;
    let empty_err = LocalContextProber::default()
        .probe(&empty_base, "", None)
        .await
        .expect_err("missing context length must fail");
    assert_eq!(empty_err.kind, LocalProbeErrorKind::NoContextLength);

    // Timeout short-circuits on first request.
    let mut slow_routes = HashMap::new();
    slow_routes.insert(
        "/props",
        MockRoute {
            status: "200 OK",
            body: br#"{"n_ctx":8192}"#.to_vec(),
            delay: Some(Duration::from_millis(300)),
            expect_auth: None,
        },
    );
    let slow_base = spawn_mock_server(slow_routes, 1).await;
    let timeout_err = LocalContextProber::new(Duration::from_millis(60))
        .probe(&slow_base, "m", None)
        .await
        .expect_err("slow server must time out");
    assert_eq!(timeout_err.kind, LocalProbeErrorKind::Timeout);

    // Timeout on /v1/models short-circuits before /api/show.
    let mut slow_models = HashMap::new();
    slow_models.insert(
        "/v1/models",
        MockRoute {
            status: "200 OK",
            body: br#"{"data":[{"id":"m","max_model_len":8192}]}"#.to_vec(),
            delay: Some(Duration::from_millis(300)),
            expect_auth: None,
        },
    );
    let slow_models_base = spawn_mock_server(slow_models, 2).await;
    let models_timeout = LocalContextProber::new(Duration::from_millis(60))
        .probe(&slow_models_base, "m", None)
        .await
        .expect_err("slow /v1/models must time out");
    assert_eq!(models_timeout.kind, LocalProbeErrorKind::Timeout);

    // Timeout on /api/show propagates Timeout error.
    let mut slow_ollama = HashMap::new();
    slow_ollama.insert(
        "/api/show",
        MockRoute {
            status: "200 OK",
            body: br#"{"model_info":{"llama.context_length":8192}}"#.to_vec(),
            delay: Some(Duration::from_millis(300)),
            expect_auth: None,
        },
    );
    let slow_ollama_base = spawn_mock_server(slow_ollama, 3).await;
    let ollama_timeout = LocalContextProber::new(Duration::from_millis(60))
        .probe(&slow_ollama_base, "m", None)
        .await
        .expect_err("slow /api/show must time out");
    assert_eq!(ollama_timeout.kind, LocalProbeErrorKind::Timeout);

    // Truncated body stream mid-response classifies as Unreachable.
    let trunc_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind truncated-body server");
    let trunc_addr = trunc_listener.local_addr().expect("truncated local_addr");
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = trunc_listener.accept().await {
            let mut buf = [0u8; 256];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n\r\n{\"n_ctx\":")
                .await;
        }
    });
    let trunc_err = LocalContextProber::default()
        .probe(&format!("http://{trunc_addr}"), "m", None)
        .await
        .expect_err("truncated response must fail");
    assert_eq!(trunc_err.kind, LocalProbeErrorKind::Unreachable);

    // Closed port reports Unreachable.
    let closed = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let closed_port = closed.local_addr().expect("ephemeral addr").port();
    drop(closed);
    let unreach_err = LocalContextProber::default()
        .probe(&format!("http://127.0.0.1:{closed_port}/v1"), "m", None)
        .await
        .expect_err("closed port must be unreachable");
    assert_eq!(unreach_err.kind, LocalProbeErrorKind::Unreachable);
}

#[tokio::test]
async fn resolve_context_length_uses_probed_window_and_caches_and_falls_back() {
    // Unknown model without base_url or with remote URL uses static 256k fallback.
    assert_eq!(
        resolve_context_length_for_endpoint("unknown-local-model", None, None).await,
        DEFAULT_FALLBACK_CONTEXT
    );
    assert_eq!(
        resolve_context_length_for_endpoint(
            "unknown-local-model",
            Some("https://api.openai.com/v1"),
            None
        )
        .await,
        DEFAULT_FALLBACK_CONTEXT
    );

    // Unknown local model with live server returns probed window (not 256k fallback),
    // and second call hits the in-memory TTL cache even after the single-request server exits.
    let mut routes = HashMap::new();
    routes.insert(
        "/props",
        MockRoute {
            status: "200 OK",
            body: br#"{"n_ctx": 16384}"#.to_vec(),
            delay: None,
            expect_auth: None,
        },
    );
    let base = spawn_mock_server(routes, 1).await;
    let url = format!("{base}/v1");
    assert_eq!(
        resolve_context_length_for_endpoint("unknown-local-model", Some(&url), None).await,
        16_384
    );
    assert_eq!(
        resolve_context_length_for_endpoint("unknown-local-model", Some(&url), None).await,
        16_384
    );

    // Failed local probe falls back to DEFAULT_FALLBACK_CONTEXT and caches the miss.
    let empty_base = spawn_mock_server(HashMap::new(), 3).await;
    let empty_url = format!("{empty_base}/v1");
    assert_eq!(
        resolve_context_length_for_endpoint("unknown-local-miss", Some(&empty_url), None).await,
        DEFAULT_FALLBACK_CONTEXT
    );
    assert_eq!(
        resolve_context_length_for_endpoint("unknown-local-miss", Some(&empty_url), None).await,
        DEFAULT_FALLBACK_CONTEXT
    );
}
