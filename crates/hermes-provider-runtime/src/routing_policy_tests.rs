use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

fn sample_candidate(
    requested: &str,
    runtime: &str,
    base_url: Option<&str>,
    model: &str,
    caps: RouteCapabilities,
) -> RouteCandidate {
    RouteCandidate {
        requested_provider: requested.into(),
        runtime_provider: runtime.into(),
        base_url: base_url.map(str::to_owned),
        model: model.into(),
        classification: RouteClassification {
            protocol: ProtocolFamily::ChatCompletions,
            auth: AuthFamily::ApiKey,
        },
        capabilities: caps,
        extra_body: None,
    }
}

fn full_verified_caps(is_free: bool) -> RouteCapabilities {
    RouteCapabilities {
        tools: Some(true),
        images: Some(true),
        reasoning: Some(true),
        structured_output: Some(true),
        is_free: Some(is_free),
        verified: true,
    }
}

#[test]
fn capability_match_never_authorizes_zdr_or_cloud_blocked_routes() {
    let openai = sample_candidate(
        "openai",
        "openai",
        Some("https://api.openai.com/v1"),
        "gpt-6",
        full_verified_caps(false),
    );
    let openrouter = sample_candidate(
        "openrouter",
        "openrouter",
        Some("https://openrouter.ai/api/v1"),
        "google/gemini-4",
        full_verified_caps(false),
    );
    let local_ollama = sample_candidate(
        "ollama",
        "ollama",
        Some("http://127.0.0.1:11434/v1"),
        "qwen3",
        full_verified_caps(true),
    );

    // ZDR blocks openai and loopback ollama, leaving only openrouter with locked extra_body.
    let res = authorize_and_filter_candidates(
        &[openai.clone(), openrouter.clone(), local_ollama.clone()],
        ZdrPolicy::Require,
        CloudEscalationPolicy::Allow,
        RequiredCapabilities {
            tools: true,
            reasoning: true,
            require_verified: true,
            ..Default::default()
        },
        &ProviderRoutingPolicy::default(),
    )
    .expect("openrouter satisfies ZDR");
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].candidate.runtime_provider, "openrouter");
    assert_eq!(res[0].zdr_adapter, Some(ZdrAdapter::OpenRouter));
    assert_eq!(
        res[0].locked_extra_body.as_ref().unwrap()["provider"]["zdr"],
        json!(true)
    );

    // CloudEscalation::Never blocks cloud openrouter/openai even with full capabilities.
    let local_only = authorize_and_filter_candidates(
        &[openai, openrouter, local_ollama],
        ZdrPolicy::Allow,
        CloudEscalationPolicy::Never,
        RequiredCapabilities::default(),
        &ProviderRoutingPolicy::default(),
    )
    .expect("loopback ollama allowed");
    assert_eq!(local_only.len(), 1);
    assert_eq!(local_only[0].candidate.runtime_provider, "ollama");
}

#[test]
fn rejects_unverified_capabilities_empty_intersection_and_applies_model_overrides() {
    let unverified = sample_candidate(
        "openrouter",
        "openrouter",
        Some("https://openrouter.ai/api/v1"),
        "openrouter/google/gemini-4.0",
        RouteCapabilities {
            tools: None,
            images: Some(true),
            reasoning: Some(true),
            structured_output: Some(false),
            is_free: Some(false),
            verified: false,
        },
    );
    let err = authorize_and_filter_candidates(
        std::slice::from_ref(&unverified),
        ZdrPolicy::Allow,
        CloudEscalationPolicy::Allow,
        RequiredCapabilities {
            tools: true,
            require_verified: true,
            ..Default::default()
        },
        &ProviderRoutingPolicy::default(),
    )
    .unwrap_err();
    assert!(matches!(err, RoutingPolicyError::NoEligibleRoute { .. }));

    // Spelling-tolerant model override + ordering + ignore/only/free_only.
    let mut policy = ProviderRoutingPolicy::default();
    policy.model_overrides.insert(
        "google/gemini-4-0".into(),
        RoutingRule {
            only: vec!["openrouter".into(), "command-code".into()],
            ignore: vec!["openai".into()],
            order: vec!["command-code".into(), "openrouter".into()],
            require_parameters: true,
            free_only: false,
        },
    );
    assert_eq!(
        normalize_model_override_key("openrouter/google/gemini-4.0"),
        "google/gemini-4-0"
    );
    let or = sample_candidate(
        "openrouter",
        "openrouter",
        Some("https://openrouter.ai/api/v1"),
        "openrouter/google/gemini-4.0",
        full_verified_caps(false),
    );
    let cc = sample_candidate(
        "command-code",
        "command-code",
        Some("https://api.commandcode.ai/v1"),
        "openrouter/google/gemini-4.0",
        full_verified_caps(false),
    );
    let ordered = authorize_and_filter_candidates(
        &[or, cc],
        ZdrPolicy::Require,
        CloudEscalationPolicy::Allow,
        RequiredCapabilities {
            tools: true,
            images: true,
            reasoning: true,
            structured_output: true,
            require_verified: true,
        },
        &policy,
    )
    .expect("both ZDR routes ordered");
    assert_eq!(ordered[0].candidate.requested_provider, "command-code");
    assert_eq!(ordered[1].candidate.requested_provider, "openrouter");

    // free_only filters paid routes.
    let paid_only = ProviderRoutingPolicy {
        default_rule: RoutingRule {
            free_only: true,
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(authorize_and_filter_candidates(
        &[ordered[0].candidate.clone()],
        ZdrPolicy::Allow,
        CloudEscalationPolicy::Allow,
        RequiredCapabilities::default(),
        &paid_only,
    )
    .is_err());

    // ZDR invalid extra_body (plugins) is rejected fail-closed.
    let mut bad_zdr = ordered[1].candidate.clone();
    bad_zdr.extra_body = Some(json!({"plugins": ["web"]}));
    assert!(authorize_and_filter_candidates(
        &[bad_zdr],
        ZdrPolicy::Require,
        CloudEscalationPolicy::Allow,
        RequiredCapabilities::default(),
        &ProviderRoutingPolicy::default(),
    )
    .is_err());
}

async fn post_json(addr: std::net::SocketAddr, path: &str, body: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).await.unwrap();
    let (head, resp_body) = resp.split_once("\r\n\r\n").unwrap_or((&resp, ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (status, resp_body.to_owned())
}

#[tokio::test]
async fn wire_tests_blocked_routes_zero_sends_malformed_zero_retries_and_max_three_sends() {
    let server = MockServer::start().await;
    let addr = *server.address();

    // 1. Blocked ZDR route -> ZERO HTTP sends.
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .expect(0)
        .mount(&server)
        .await;
    let blocked_route = AuthorizedRoute {
        candidate: sample_candidate(
            "openai",
            "openai",
            Some(&server.uri()),
            "gpt-6",
            full_verified_caps(false),
        ),
        zdr_adapter: None,
        locked_extra_body: None,
    };
    let res: Result<String, AgentError> = dispatch_with_authorized_retry(
        &blocked_route,
        ZdrPolicy::Require,
        CloudEscalationPolicy::Allow,
        Some("xhigh"),
        &["low", "high"],
        true,
        |_, _| async move {
            let (_, body) = post_json(addr, "/v1/chat/completions", "{}").await;
            Ok(body)
        },
    )
    .await;
    assert!(res.is_err());

    // 2. Malformed 400 error -> ZERO retries (exactly 1 HTTP send).
    let server2 = MockServer::start().await;
    let addr2 = *server2.address();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(400).set_body_string("malformed error body"))
        .expect(1)
        .mount(&server2)
        .await;
    let local_route = AuthorizedRoute {
        candidate: sample_candidate(
            "ollama",
            "ollama",
            Some(&server2.uri()),
            "qwen3",
            full_verified_caps(true),
        ),
        zdr_adapter: None,
        locked_extra_body: None,
    };
    let res2: Result<String, AgentError> = dispatch_with_authorized_retry(
        &local_route,
        ZdrPolicy::Allow,
        CloudEscalationPolicy::Never,
        Some("xhigh"),
        &["low", "high"],
        true,
        |effort, _| {
            let payload = json!({"effort": effort}).to_string();
            async move {
                let (status, body) = post_json(addr2, "/v1/chat/completions", &payload).await;
                if (200..300).contains(&status) {
                    Ok(body)
                } else {
                    Err(AgentError::LlmApi(body))
                }
            }
        },
    )
    .await;
    assert!(res2.is_err());

    // 3. Repeated vLLM refusal with optional reasoning -> AT MOST 3 HTTP sends.
    let server3 = MockServer::start().await;
    let addr3 = *server3.address();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(400).set_body_string(r#"{"error":{"supported":["low","high"]}}"#),
        )
        .expect(3)
        .mount(&server3)
        .await;
    let local_route3 = AuthorizedRoute {
        candidate: sample_candidate(
            "ollama",
            "ollama",
            Some(&server3.uri()),
            "qwen3",
            full_verified_caps(true),
        ),
        zdr_adapter: None,
        locked_extra_body: None,
    };
    let seen_efforts = Arc::new(AtomicUsize::new(0));
    let seen_clone = seen_efforts.clone();
    let res3: Result<String, AgentError> = dispatch_with_authorized_retry(
        &local_route3,
        ZdrPolicy::Allow,
        CloudEscalationPolicy::Never,
        Some("xhigh"),
        &["low", "medium", "high"],
        true,
        |effort, _| {
            let sc = seen_clone.clone();
            let payload = json!({"effort": effort}).to_string();
            async move {
                sc.fetch_add(1, Ordering::SeqCst);
                let (status, body) = post_json(addr3, "/v1/chat/completions", &payload).await;
                if (200..300).contains(&status) {
                    Ok(body)
                } else {
                    Err(AgentError::LlmApi(body))
                }
            }
        },
    )
    .await;
    assert!(res3.is_err());
    assert_eq!(seen_efforts.load(Ordering::SeqCst), 3);
}
