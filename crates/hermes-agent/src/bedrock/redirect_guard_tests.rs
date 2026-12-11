use super::*;
use crate::provider::CROSS_ORIGIN_REDIRECT_ERR_LOWER;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct EnvGuard(Vec<(&'static str, Option<String>)>);

impl EnvGuard {
    fn apply(vars: &[(&'static str, Option<&str>)]) -> Self {
        let saved = vars
            .iter()
            .map(|(key, value)| {
                let prev = std::env::var(key).ok();
                set_env_var(key, *value);
                (*key, prev)
            })
            .collect();
        Self(saved)
    }
}

fn set_env_var(key: &str, value: Option<&str>) {
    match value {
        Some(val) => std::env::set_var(key, val),
        None => std::env::remove_var(key),
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            set_env_var(key, value.as_deref());
        }
    }
}

fn sigv4_env_guard() -> EnvGuard {
    EnvGuard::apply(&[
        ("AWS_BEARER_TOKEN_BEDROCK", None),
        ("AWS_ACCESS_KEY_ID", Some("sentinel-access-key")),
        ("AWS_SECRET_ACCESS_KEY", Some("sentinel-secret-key")),
        ("AWS_SESSION_TOKEN", Some("sentinel-session-token")),
    ])
}

fn bedrock_ok_body() -> Value {
    json!({
        "output": {
            "message": {
                "role": "assistant",
                "content": [{"text": "ok"}]
            }
        },
        "stopReason": "end_turn",
        "usage": {"inputTokens": 2, "outputTokens": 1}
    })
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn bedrock_converse_and_clone_refuse_cross_origin_redirect_with_zero_foreign_requests() {
    let _lock = super::tests::bedrock_env_lock().lock().await;
    let _env = sigv4_env_guard();

    let first = MockServer::start().await;
    let second = MockServer::start().await;
    Mock::given(method("POST"))
        .and(header("x-amz-security-token", "sentinel-session-token"))
        .respond_with(
            ResponseTemplate::new(307)
                .insert_header("location", format!("{}/converse", second.uri())),
        )
        .mount(&first)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(bedrock_ok_body()))
        .mount(&second)
        .await;

    let provider = BedrockProvider::new()
        .with_region("us-east-1")
        .with_base_url(first.uri());
    let cloned = provider.clone();

    for candidate in [&provider, &cloned] {
        let err = candidate
            .chat_completion(
                &[Message::user("sentinel-prompt")],
                &[],
                None,
                None,
                None,
                None,
            )
            .await
            .expect_err("cross-origin Bedrock redirect must fail closed");
        let msg = err.to_string().to_ascii_lowercase();
        assert!(msg.contains(CROSS_ORIGIN_REDIRECT_ERR_LOWER), "{err}");
    }
    assert_eq!(first.received_requests().await.expect("first").len(), 2);
    assert!(second.received_requests().await.expect("second").is_empty());
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn bedrock_same_origin_307_redirect_succeeds() {
    let _lock = super::tests::bedrock_env_lock().lock().await;
    let _env = EnvGuard::apply(&[("AWS_BEARER_TOKEN_BEDROCK", Some("sentinel-bedrock-bearer"))]);

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(
            "/model/anthropic.claude-3-5-sonnet-20241022-v2%3A0/converse",
        ))
        .respond_with(
            ResponseTemplate::new(307)
                .insert_header("location", format!("{}/forwarded/converse", server.uri())),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/forwarded/converse"))
        .and(header("authorization", "Bearer sentinel-bedrock-bearer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(bedrock_ok_body()))
        .mount(&server)
        .await;

    let provider = BedrockProvider::new()
        .with_region("us-east-1")
        .with_base_url(server.uri());
    let resp = provider
        .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
        .await
        .expect("same-origin Bedrock redirect succeeds");
    assert_eq!(resp.message.content.as_deref(), Some("ok"));
    assert_eq!(server.received_requests().await.expect("requests").len(), 2);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn bedrock_stream_and_catalog_refuse_cross_origin_redirect() {
    let _lock = super::tests::bedrock_env_lock().lock().await;
    let _env = sigv4_env_guard();

    let first = MockServer::start().await;
    let second = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(308)
                .insert_header("location", format!("{}/stream", second.uri())),
        )
        .mount(&first)
        .await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(307)
                .insert_header("location", format!("{}/foundation-models", second.uri())),
        )
        .mount(&first)
        .await;

    let provider = BedrockProvider::new()
        .with_region("us-east-1")
        .with_base_url(first.uri());
    let mut stream =
        provider.chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None);
    let err = stream
        .next()
        .await
        .expect("stream yields refusal")
        .expect_err("Bedrock stream cross-origin redirect must fail closed");
    assert!(
        err.to_string()
            .to_ascii_lowercase()
            .contains(CROSS_ORIGIN_REDIRECT_ERR_LOWER),
        "{err}"
    );

    let auth = BedrockAuth::SigV4(AwsCredentials {
        access_key_id: "sentinel-access-key".to_string(),
        secret_access_key: "sentinel-secret-key".to_string(),
        session_token: Some("sentinel-session-token".to_string()),
    });
    let ids = discover_bedrock_model_ids_from_base(&first.uri(), "us-east-1", Some(&auth)).await;
    assert!(ids.is_empty());
    assert!(second.received_requests().await.expect("second").is_empty());
}
