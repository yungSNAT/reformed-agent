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
    let routes = Arc::new(routes);
    tokio::spawn(async move {
        for _ in 0..max_requests {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let routes = Arc::clone(&routes);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stream);
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                    return;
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
                            let auth_ok = if expected.is_empty() {
                                auth_header.is_none()
                            } else {
                                auth_header.as_deref() == Some(expected)
                            };
                            if !auth_ok {
                                ("401 Unauthorized", b"{}".to_vec(), None)
                            } else {
                                (route.status, route.body.clone(), route.delay)
                            }
                        } else {
                            (route.status, route.body.clone(), route.delay)
                        }
                    }
                    None => ("404 Not Found", b"{}".to_vec(), None),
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
                let _ = stream.write_all(&body).await;
            });
        }
    });
    format!("http://{addr}")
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
    assert!(!probed.model_matched);

    let mut matched_routes = HashMap::new();
    matched_routes.insert(
        "/props",
        MockRoute {
            status: "200 OK",
            body: br#"{"n_ctx": 32768, "model_alias": "local-gguf"}"#.to_vec(),
            delay: None,
            expect_auth: Some("Bearer test-key"),
        },
    );
    let matched_base = spawn_mock_server(matched_routes, 1).await;
    let matched = prober
        .probe(
            &format!("{matched_base}/v1"),
            "llama-cpp:local-gguf",
            Some("test-key"),
        )
        .await
        .expect("matching props probe succeeds");
    assert_eq!(matched.context_length, 32_768);
    assert!(matched.model_matched);

    let mut anonymous_routes = HashMap::new();
    anonymous_routes.insert(
        "/props",
        MockRoute {
            status: "200 OK",
            body: br#"{"n_ctx": 8192}"#.to_vec(),
            delay: None,
            expect_auth: None,
        },
    );
    let anonymous_base = spawn_mock_server(anonymous_routes, 1).await;
    let anonymous = prober
        .probe(&anonymous_base, "llama-cpp:local-gguf", None)
        .await
        .expect("anonymous props probe succeeds");
    assert_eq!(anonymous.context_length, 8_192);
    assert_eq!(anonymous.model_id, None);
    assert!(!anonymous.model_matched);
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
    assert!(probed.model_matched);

    let mut fallback_routes = HashMap::new();
    fallback_routes.insert(
        "/v1/models",
        MockRoute {
            status: "200 OK",
            body: br#"{"data":[{"id":"loaded-other","max_model_len":16384}]}"#.to_vec(),
            delay: None,
            expect_auth: None,
        },
    );
    let fallback_base = spawn_mock_server(fallback_routes, 2).await;
    let fallback_probed = prober
        .probe(&format!("{fallback_base}/v1"), "vllm:requested-model", None)
        .await
        .expect("single-entry fallback succeeds");
    assert_eq!(fallback_probed.context_length, 16_384);
    assert!(!fallback_probed.model_matched);

    let mut ollama_routes = HashMap::new();
    ollama_routes.insert(
        "/api/show",
        MockRoute {
            status: "200 OK",
            body: br#"{"model_info":{"llama.context_length":65536}}"#.to_vec(),
            delay: None,
            expect_auth: Some("Bearer ollama-key"),
        },
    );
    let ollama_base = spawn_mock_server(ollama_routes, 3).await;
    let ollama_probed = prober
        .probe(
            &format!("{ollama_base}/v1"),
            "ollama-local:custom-local",
            Some("ollama-key"),
        )
        .await
        .expect("ollama /api/show probe succeeds");
    assert_eq!(ollama_probed.context_length, 65_536);
    assert_eq!(ollama_probed.source, LocalProbeSource::OllamaShow);
    assert!(ollama_probed.model_matched);
}

#[tokio::test]
async fn prober_classifies_http_status_decode_and_no_context() {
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

    let mut exact_cap = br#"{"n_ctx":8192}"#.to_vec();
    exact_cap.resize(MAX_PROBE_BODY_BYTES, b' ');
    let mut exact_routes = HashMap::new();
    exact_routes.insert(
        "/props",
        MockRoute {
            status: "200 OK",
            body: exact_cap,
            delay: None,
            expect_auth: None,
        },
    );
    let exact_base = spawn_mock_server(exact_routes, 1).await;
    let exact_ok = LocalContextProber::default()
        .probe(&exact_base, "", None)
        .await
        .expect("body at exact cap succeeds");
    assert_eq!(exact_ok.context_length, 8_192);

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
    empty_routes.insert(
        "/api/show",
        MockRoute {
            status: "200 OK",
            body: b"{}".to_vec(),
            delay: None,
            expect_auth: None,
        },
    );
    let empty_base = spawn_mock_server(empty_routes, 3).await;
    let empty_err = LocalContextProber::default()
        .probe(&empty_base, "m", None)
        .await
        .expect_err("missing context length must fail");
    assert_eq!(empty_err.kind, LocalProbeErrorKind::NoContextLength);
}

#[tokio::test]
async fn prober_classifies_timeouts_truncated_bodies_and_unreachable_ports() {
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
    slow_routes.insert(
        "/v1/models",
        MockRoute {
            status: "200 OK",
            body: br#"{"data":[{"id":"m","max_model_len":8192}]}"#.to_vec(),
            delay: None,
            expect_auth: None,
        },
    );
    let slow_base = spawn_mock_server(slow_routes, 2).await;
    let timeout_err = LocalContextProber::new(Duration::from_millis(60))
        .probe(&slow_base, "m", None)
        .await
        .expect_err("slow /props must short-circuit without falling through to /v1/models");
    assert_eq!(timeout_err.kind, LocalProbeErrorKind::Timeout);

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
    slow_models.insert(
        "/api/show",
        MockRoute {
            status: "200 OK",
            body: br#"{"model_info":{"llama.context_length":65536}}"#.to_vec(),
            delay: None,
            expect_auth: None,
        },
    );
    let slow_models_base = spawn_mock_server(slow_models, 3).await;
    let models_timeout = LocalContextProber::new(Duration::from_millis(60))
        .probe(&slow_models_base, "m", None)
        .await
        .expect_err("slow /v1/models must short-circuit without falling through to /api/show");
    assert_eq!(models_timeout.kind, LocalProbeErrorKind::Timeout);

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

    // Cache partitions entries by authentication identity so an unauthenticated
    // 401 does not poison a subsequent authenticated lookup.
    let mut auth_routes = HashMap::new();
    auth_routes.insert(
        "/props",
        MockRoute {
            status: "200 OK",
            body: br#"{"n_ctx": 20480}"#.to_vec(),
            delay: None,
            expect_auth: Some("Bearer valid-local-key"),
        },
    );
    let auth_base = spawn_mock_server(auth_routes, 4).await;
    let auth_url = format!("{auth_base}/v1");
    assert_eq!(
        resolve_context_length_for_endpoint("auth-scoped-model", Some(&auth_url), None).await,
        DEFAULT_FALLBACK_CONTEXT
    );
    assert_eq!(
        resolve_context_length_for_endpoint(
            "auth-scoped-model",
            Some(&auth_url),
            Some("valid-local-key")
        )
        .await,
        20_480
    );
    assert_eq!(
        resolve_context_length_for_endpoint(
            "auth-scoped-model",
            Some(&auth_url),
            Some("valid-local-key")
        )
        .await,
        20_480
    );
}

#[tokio::test]
async fn local_dns_resolver_accepts_localhost_and_rejects_unresolvable_hosts() {
    let resolver = LocalOnlyDnsResolver;
    let localhost: Name = "localhost".parse().expect("valid DNS name");
    let addrs: Vec<SocketAddr> = resolver
        .resolve(localhost)
        .await
        .expect("localhost resolves to loopback")
        .collect();
    assert!(!addrs.is_empty());
    assert!(addrs.iter().all(|addr| is_permitted_local_ip(addr.ip())));

    let invalid: Name = "nonexistent.invalid".parse().expect("valid DNS name");
    assert!(resolver.resolve(invalid).await.is_err());
}

#[tokio::test]
async fn prober_withholds_bearer_auth_on_custom_reverse_proxy_root_routes() {
    let prober = LocalContextProber::default();

    // Under a custom path prefix (/proxy/v1), /proxy/props succeeds ONLY when no
    // bearer token is leaked onto the stripped route.
    let mut props_routes = HashMap::new();
    props_routes.insert(
        "/proxy/props",
        MockRoute {
            status: "200 OK",
            body: br#"{"n_ctx": 12288, "model_alias": "proxied-props"}"#.to_vec(),
            delay: None,
            expect_auth: Some(""),
        },
    );
    let props_base = spawn_mock_server(props_routes, 1).await;
    let props_probed = prober
        .probe(
            &format!("{props_base}/proxy/v1"),
            "llama-cpp:proxied-props",
            Some("proxy-secret"),
        )
        .await
        .expect("proxied /props succeeds only when bearer auth is withheld");
    assert_eq!(props_probed.context_length, 12_288);
    assert_eq!(props_probed.source, LocalProbeSource::LlamaCppProps);
    assert!(props_probed.model_matched);

    // Under a custom path prefix (/proxy/v1), the configured OpenAI endpoint
    // (/proxy/v1/models) still receives Bearer auth.
    let mut models_routes = HashMap::new();
    models_routes.insert(
        "/proxy/props",
        MockRoute {
            status: "404 Not Found",
            body: b"{}".to_vec(),
            delay: None,
            expect_auth: Some(""),
        },
    );
    models_routes.insert(
        "/proxy/v1/models",
        MockRoute {
            status: "200 OK",
            body: br#"{"data":[{"id":"proxied-model","context_length":32768}]}"#.to_vec(),
            delay: None,
            expect_auth: Some("Bearer proxy-secret"),
        },
    );
    let models_base = spawn_mock_server(models_routes, 2).await;
    let probed = prober
        .probe(
            &format!("{models_base}/proxy/v1"),
            "vllm:proxied-model",
            Some("proxy-secret"),
        )
        .await
        .expect("proxied /v1/models probe succeeds with auth");
    assert_eq!(probed.context_length, 32_768);
    assert_eq!(probed.source, LocalProbeSource::OpenAiModels);
    assert!(probed.model_matched);

    // Stripped /proxy/api/show also withholds bearer auth.
    let mut ollama_routes = HashMap::new();
    ollama_routes.insert(
        "/proxy/props",
        MockRoute {
            status: "404 Not Found",
            body: b"{}".to_vec(),
            delay: None,
            expect_auth: Some(""),
        },
    );
    ollama_routes.insert(
        "/proxy/v1/models",
        MockRoute {
            status: "404 Not Found",
            body: b"{}".to_vec(),
            delay: None,
            expect_auth: Some("Bearer proxy-secret"),
        },
    );
    ollama_routes.insert(
        "/proxy/api/show",
        MockRoute {
            status: "200 OK",
            body: br#"{"model_info":{"llama.context_length":16384}}"#.to_vec(),
            delay: None,
            expect_auth: Some(""),
        },
    );
    let ollama_base = spawn_mock_server(ollama_routes, 3).await;
    let ollama = prober
        .probe(
            &format!("{ollama_base}/proxy/v1"),
            "ollama:proxied-ollama",
            Some("proxy-secret"),
        )
        .await
        .expect("proxied /api/show succeeds without leaked bearer token");
    assert_eq!(ollama.context_length, 16_384);
    assert_eq!(ollama.source, LocalProbeSource::OllamaShow);
    assert!(ollama.model_matched);
}
