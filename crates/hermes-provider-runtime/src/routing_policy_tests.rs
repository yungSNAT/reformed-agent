use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::json;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const OPENAI_URL: &str = "https://api.openai.com/v1";
const OPENROUTER_URL: &str = "https://openrouter.ai/api/v1";
const COMMAND_CODE_URL: &str = "https://api.commandcode.ai/v1";
const OLLAMA_URL: &str = "http://127.0.0.1:11434/v1";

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

fn openai_cand(base_url: &str) -> RouteCandidate {
    sample_candidate(
        "openai",
        "openai",
        Some(base_url),
        "gpt-6",
        full_verified_caps(false),
    )
}

fn openrouter_cand(model: &str) -> RouteCandidate {
    sample_candidate(
        "openrouter",
        "openrouter",
        Some(OPENROUTER_URL),
        model,
        full_verified_caps(false),
    )
}

fn command_code_cand(model: &str) -> RouteCandidate {
    sample_candidate(
        "command-code",
        "command-code",
        Some(COMMAND_CODE_URL),
        model,
        full_verified_caps(false),
    )
}

fn ollama_cand(base_url: &str) -> RouteCandidate {
    sample_candidate(
        "ollama",
        "ollama",
        Some(base_url),
        "qwen3",
        full_verified_caps(true),
    )
}

fn authorized_route(candidate: RouteCandidate) -> AuthorizedRoute {
    AuthorizedRoute {
        candidate,
        zdr_adapter: None,
        locked_extra_body: None,
    }
}

fn retry_policy<'a>(
    zdr_policy: ZdrPolicy,
    cloud_policy: CloudEscalationPolicy,
    initial_effort: Option<&'a str>,
    wire_permitted_efforts: &'a [&'a str],
) -> DispatchRetryPolicy<'a> {
    DispatchRetryPolicy {
        zdr_policy,
        cloud_policy,
        initial_effort,
        wire_permitted_efforts,
        reasoning_optional: true,
    }
}

#[test]
fn capability_match_never_authorizes_zdr_blocked_routes() {
    let candidates = [
        openai_cand(OPENAI_URL),
        openrouter_cand("google/gemini-4"),
        ollama_cand(OLLAMA_URL),
    ];
    let res = authorize_and_filter_candidates(
        &candidates,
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
}

#[test]
fn capability_match_never_authorizes_cloud_blocked_routes() {
    let candidates = [
        openai_cand(OPENAI_URL),
        openrouter_cand("google/gemini-4"),
        ollama_cand(OLLAMA_URL),
    ];
    let local_only = authorize_and_filter_candidates(
        &candidates,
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
fn rejects_unverified_capabilities_and_formats_display_error() {
    let unverified = sample_candidate(
        "openrouter",
        "openrouter",
        Some(OPENROUTER_URL),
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
    assert!(err.to_string().contains("no authorised route matched"));
}

#[test]
fn required_capabilities_checks_explicit_false_and_unknown_fields() {
    let partial = RouteCapabilities {
        tools: Some(false),
        images: None,
        reasoning: Some(true),
        structured_output: Some(true),
        is_free: Some(false),
        verified: true,
    };
    let need_tools = RequiredCapabilities {
        tools: true,
        ..Default::default()
    };
    assert!(!need_tools.matches(&partial));
    let need_verified_images = RequiredCapabilities {
        images: true,
        require_verified: true,
        ..Default::default()
    };
    assert!(!need_verified_images.matches(&partial));
    let need_unverified_images = RequiredCapabilities {
        images: true,
        require_verified: false,
        ..Default::default()
    };
    assert!(need_unverified_images.matches(&partial));
}

#[test]
fn routing_rules_enforce_only_ignore_and_free_only() {
    let openai = [openai_cand(OPENAI_URL)];
    let cases = [
        (
            RoutingRule {
                only: vec!["openrouter".into()],
                ..Default::default()
            },
            "routing_policy.only",
        ),
        (
            RoutingRule {
                ignore: vec!["openai".into()],
                ..Default::default()
            },
            "routing_policy.ignore",
        ),
        (
            RoutingRule {
                free_only: true,
                ..Default::default()
            },
            "free_only",
        ),
    ];
    for (default_rule, expected) in cases {
        let policy = ProviderRoutingPolicy {
            default_rule,
            ..Default::default()
        };
        let err = authorize_and_filter_candidates(
            &openai,
            ZdrPolicy::Allow,
            CloudEscalationPolicy::Allow,
            RequiredCapabilities::default(),
            &policy,
        )
        .unwrap_err();
        assert!(err.to_string().contains(expected));
    }
}

#[test]
fn rejects_disallowed_zdr_extra_body_plugins() {
    let mut bad_zdr = openrouter_cand("google/gemini-4");
    bad_zdr.extra_body = Some(json!({"plugins": ["web"]}));
    let err = authorize_and_filter_candidates(
        &[bad_zdr],
        ZdrPolicy::Require,
        CloudEscalationPolicy::Allow,
        RequiredCapabilities::default(),
        &ProviderRoutingPolicy::default(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("plugins"));
}

fn mixed_model_override_policy() -> ProviderRoutingPolicy {
    let mut policy = ProviderRoutingPolicy::default();
    policy.model_overrides.insert(
        "google/gemini-4-0".into(),
        RoutingRule {
            only: vec!["openrouter".into(), "command-code".into()],
            ignore: vec!["openai".into()],
            order: vec!["command-code".into(), "openrouter".into()],
            free_only: false,
        },
    );
    policy.model_overrides.insert(
        "anthropic/claude-4".into(),
        RoutingRule {
            order: vec!["openrouter".into(), "command-code".into()],
            ..Default::default()
        },
    );
    policy
}

#[test]
fn mixed_model_candidates_sort_by_per_model_override_rules() {
    let mut gem_or_alias = openrouter_cand("openrouter/google/gemini-4.0");
    gem_or_alias.requested_provider = "or-alias".into();
    let candidates = [
        ollama_cand(OLLAMA_URL),
        command_code_cand("anthropic/claude-4"),
        gem_or_alias,
        command_code_cand("openrouter/google/gemini-4.0"),
        openrouter_cand("anthropic/claude-4"),
    ];
    let required = RequiredCapabilities {
        tools: true,
        images: true,
        reasoning: true,
        structured_output: true,
        require_verified: true,
    };
    let ordered = authorize_and_filter_candidates(
        &candidates,
        ZdrPolicy::Allow,
        CloudEscalationPolicy::Allow,
        required,
        &mixed_model_override_policy(),
    )
    .expect("mixed models sorted by per-model rule");
    let pairs: Vec<_> = ordered
        .iter()
        .map(|r| {
            (
                r.candidate.runtime_provider.as_str(),
                r.candidate.model.as_str(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("command-code", "openrouter/google/gemini-4.0"),
            ("openrouter", "anthropic/claude-4"),
            ("command-code", "anthropic/claude-4"),
            ("openrouter", "openrouter/google/gemini-4.0"),
            ("ollama", "qwen3"),
        ]
    );
}

#[test]
fn normalize_model_override_key_strips_openrouter_prefix_and_dots() {
    assert_eq!(
        normalize_model_override_key("openrouter/google/gemini-4.0"),
        "google/gemini-4-0"
    );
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

async fn dispatch_to_mock(
    route: &AuthorizedRoute,
    policy: DispatchRetryPolicy<'_>,
    addr: std::net::SocketAddr,
) -> (Result<String, AgentError>, usize) {
    let sends = Arc::new(AtomicUsize::new(0));
    let sends_ref = sends.clone();
    let res = dispatch_with_authorized_retry(route, policy, |effort, locked_body| {
        let sc = sends_ref.clone();
        let payload = json!({"effort": effort, "extra_body": locked_body}).to_string();
        async move {
            sc.fetch_add(1, Ordering::SeqCst);
            let (status, body) = post_json(addr, "/v1/chat/completions", &payload).await;
            if (200..300).contains(&status) {
                Ok(body)
            } else {
                Err(AgentError::LlmApi(body))
            }
        }
    })
    .await;
    (res, sends.load(Ordering::SeqCst))
}

#[tokio::test]
async fn wire_dispatch_blocks_zdr_and_cloud_escalation_with_zero_sends() {
    let server = MockServer::start().await;
    let addr = *server.address();
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .expect(0)
        .mount(&server)
        .await;

    let zdr_blocked = authorized_route(openai_cand(&server.uri()));
    let zdr_policy = retry_policy(
        ZdrPolicy::Require,
        CloudEscalationPolicy::Allow,
        Some("xhigh"),
        &["low", "high"],
    );
    let (res_zdr, sends_zdr) = dispatch_to_mock(&zdr_blocked, zdr_policy, addr).await;
    assert!(res_zdr.is_err());
    assert_eq!(sends_zdr, 0);

    let cloud_blocked = authorized_route(openrouter_cand("google/gemini-4"));
    let cloud_policy = retry_policy(
        ZdrPolicy::Allow,
        CloudEscalationPolicy::Never,
        Some("high"),
        &["low", "high"],
    );
    let (res_cloud, sends_cloud) = dispatch_to_mock(&cloud_blocked, cloud_policy, addr).await;
    assert!(res_cloud.is_err());
    assert_eq!(sends_cloud, 0);
    server.verify().await;
}

#[tokio::test]
async fn wire_dispatch_enforces_zdr_body_and_returns_ok_on_success() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_string_contains(r#""zdr":true"#))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .expect(1)
        .mount(&server)
        .await;

    let zdr_route = authorized_route(openrouter_cand("google/gemini-4"));
    let policy = retry_policy(
        ZdrPolicy::Require,
        CloudEscalationPolicy::Allow,
        Some("high"),
        &["low", "high"],
    );
    let (res, sends) = dispatch_to_mock(&zdr_route, policy, *server.address()).await;
    assert_eq!(res.expect("200 ok"), "ok");
    assert_eq!(sends, 1);
    server.verify().await;
}

#[tokio::test]
async fn wire_dispatch_malformed_error_does_not_retry() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(400).set_body_string("malformed error body"))
        .expect(1)
        .mount(&server)
        .await;

    let local_route = authorized_route(ollama_cand(&server.uri()));
    let policy = retry_policy(
        ZdrPolicy::Allow,
        CloudEscalationPolicy::Never,
        Some("xhigh"),
        &["low", "high"],
    );
    let (res, sends) = dispatch_to_mock(&local_route, policy, *server.address()).await;
    assert!(res.is_err());
    assert_eq!(sends, 1);
    server.verify().await;
}

#[tokio::test]
async fn wire_dispatch_vllm_refusal_caps_at_three_sends() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(400).set_body_string(r#"{"error":{"supported":["low","high"]}}"#),
        )
        .expect(3)
        .mount(&server)
        .await;

    let local_route = authorized_route(ollama_cand(&server.uri()));
    let policy = retry_policy(
        ZdrPolicy::Allow,
        CloudEscalationPolicy::Never,
        Some("xhigh"),
        &["low", "medium", "high"],
    );
    let (res, sends) = dispatch_to_mock(&local_route, policy, *server.address()).await;
    assert!(res.is_err());
    assert_eq!(sends, 3);
    server.verify().await;
}
