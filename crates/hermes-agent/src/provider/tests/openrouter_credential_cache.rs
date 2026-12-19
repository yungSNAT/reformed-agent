// Hex-shaped synthetic credentials, so a key copied into the hex cache key would show.
const OR_CACHE_KEY_A: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
const OR_CACHE_KEY_B: &str = "b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";

#[test]
fn openrouter_cache_key_is_scoped_by_credential_digest() {
    let url = "https://or.example.invalid/api/v1/chat/completions";
    let model = "openai/gpt-4o";
    let body = serde_json::json!({"model": model, "messages": [{"role": "user", "content": "hi"}]});
    let key = |api_key: &str| OpenRouterProvider::response_cache_key(url, api_key, model, &body);
    let (a, b, none) = (key(OR_CACHE_KEY_A), key(OR_CACHE_KEY_B), key(""));

    assert_eq!(key(OR_CACHE_KEY_A), a, "same credential must share a cache key");
    assert_eq!(key(""), none, "keyless requests must share a cache key");
    assert_ne!(a, b, "different credentials must not share a cache key");
    assert_ne!(a, none, "a keyed request must not share the keyless cache key");
    assert_ne!(b, none, "a keyed request must not share the keyless cache key");

    let mut expected = Sha256::new();
    for part in [url.as_bytes(), &Sha256::digest(OR_CACHE_KEY_A)[..], model.as_bytes()] {
        expected.update((part.len() as u64).to_be_bytes());
        expected.update(part);
        expected.update(b"\n");
    }
    expected.update(serde_json::to_vec(&body).unwrap());
    let a = a.expect("cache key");
    assert_eq!(a, format!("{:x}", expected.finalize()));
    for (cache_key, raw) in [(&a, OR_CACHE_KEY_A), (&b.unwrap(), OR_CACHE_KEY_B)] {
        assert!(!cache_key.contains(raw), "raw credential leaked into cache key");
    }
}

fn or_cache_reply(content: &str) -> wiremock::ResponseTemplate {
    wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "model": "openai/gpt-4o",
        "choices": [{
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop"
        }]
    }))
}

async fn mount_or_credential_replies(server: &wiremock::MockServer) {
    use wiremock::matchers::{header, method, path};
    use wiremock::Mock;

    for (raw, content) in [(OR_CACHE_KEY_A, "reply-a"), (OR_CACHE_KEY_B, "reply-b")] {
        Mock::given(method("POST"))
            .and(path("/api/v1/chat/completions"))
            .and(header("authorization", format!("Bearer {raw}").as_str()))
            .respond_with(or_cache_reply(content))
            .with_priority(1)
            .mount(server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/api/v1/chat/completions"))
        .respond_with(or_cache_reply("reply-keyless"))
        .mount(server)
        .await;
}

fn or_cache_provider(server: &wiremock::MockServer, api_key: &str) -> OpenRouterProvider {
    let mut provider = OpenRouterProvider::new(api_key);
    provider.inner = provider
        .inner
        .with_base_url(format!("{}/api/v1", server.uri()));
    provider.inner.client = Arc::new(Mutex::new(
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap(),
    ));
    provider
}

#[tokio::test]
async fn openrouter_cache_is_not_shared_across_credentials_at_one_endpoint() {
    let server = wiremock::MockServer::start().await;
    mount_or_credential_replies(&server).await;
    let provider = |api_key: &str| or_cache_provider(&server, api_key);
    let (p_a, p_b, p_none) = (
        provider(OR_CACHE_KEY_A),
        provider(OR_CACHE_KEY_B),
        provider(""),
    );
    let messages = [Message::user(format!("or-cred-{}", uuid::Uuid::new_v4()))];
    let cache = serde_json::json!({"response_cache": {"enabled": true, "ttl_secs": 120}});

    for (prov, expected, requests) in [
        (&p_a, "reply-a", 1),
        (&p_a, "reply-a", 1),
        (&p_b, "reply-b", 2),
        (&p_b, "reply-b", 2),
        (&p_none, "reply-keyless", 3),
        (&p_none, "reply-keyless", 3),
        (&p_a, "reply-a", 3),
    ] {
        let completion = prov
            .chat_completion(&messages, &[], None, None, None, Some(&cache))
            .await
            .unwrap();
        assert_eq!(completion.message.content.as_deref(), Some(expected));
        assert_eq!(server.received_requests().await.unwrap().len(), requests);
    }

    let stored = OPENROUTER_RESPONSE_CACHE.get().expect("cache populated");
    for cache_key in stored.lock_or_recover().entries.keys() {
        for raw in [OR_CACHE_KEY_A, OR_CACHE_KEY_B] {
            assert!(!cache_key.contains(raw), "raw credential stored in cache");
        }
    }
}
