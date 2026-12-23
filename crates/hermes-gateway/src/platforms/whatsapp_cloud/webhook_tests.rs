use serde_json::{json, Value};

use super::{fixture_adapter, sign_body};
use crate::platforms::whatsapp_cloud::webhook::{
    parse_webhook_messages, validate_graph_base_url, validate_media_url, validate_segment,
};
use crate::platforms::whatsapp_cloud::{DedupCache, MAX_WAMID_CACHE};

#[test]
fn signed_payload_accepts_three_mib_and_rejects_one_extra_byte() {
    let adapter = fixture_adapter("http://127.0.0.1:9".into());
    let mut body = b"{}".to_vec();
    body.resize(3 << 20, b' ');
    let sig = sign_body("hook-secret", &body);
    adapter
        .verify_and_parse_webhook(&body, Some(&sig))
        .expect("three MiB");
    body.push(b' ');
    let error = adapter
        .verify_and_parse_webhook(&body, Some(&sig))
        .expect_err("over limit");
    assert!(error.to_string().contains("exceeds maximum size"));
}

#[test]
fn segment_and_media_rules_distinguish_path_and_url_punctuation() {
    assert_eq!(
        validate_segment("a-b_c.1", "id").expect("identifier"),
        "a-b_c.1"
    );
    for url in [
        "https://user@media.example.test/photo.jpg",
        format!("https://:{}@media.example.test/photo.jpg", "pw").as_str(),
        "https://media.example.test/a\tb",
        "http://media.example.test/photo.jpg",
    ] {
        assert!(validate_media_url(url).is_err(), "{url:?}");
    }
}

#[test]
fn dedup_evicts_only_the_oldest_id() {
    let mut seen = DedupCache::default();
    for i in 0..=MAX_WAMID_CACHE {
        seen.remember(format!("w-{i}"));
    }
    assert_eq!(seen.set.len(), MAX_WAMID_CACHE);
    assert!(!seen.set.contains("w-0"));
    assert!(seen.set.contains("w-1"));
}

fn parse(message: Value) -> Option<(String, String)> {
    let payload = json!({"entry": [{"changes": [{"value": {"messages": [message]}}]}]});
    parse_webhook_messages(&payload, None, None)
        .pop()
        .map(|msg| (msg.user_id, msg.chat_id))
}

#[test]
fn group_messages_are_not_treated_as_direct_messages() {
    let message = |group: Value| {
        json!({
            "from": "1555001", "group_id": group, "type": "text", "text": {"body": "hi all"}
        })
    };
    assert_eq!(parse(message(json!("HBgLMTY1MDM4Nzk0MzkV"))), None);
    assert_eq!(parse(message(json!(7))), None);
    assert!(parse(message(Value::Null)).is_some());
}

#[test]
fn history_webhooks_are_not_treated_as_new_messages() {
    let payload = |field: &str| {
        json!({"entry": [{"id": "waba-1", "changes": [{"field": field, "value": {
            "messaging_product": "whatsapp",
            "metadata": {"phone_number_id": "100200"},
            "messages": [{
                "from": "1555001", "id": "wamid.old", "type": "image",
                "image": {"caption": "Old photo", "mime_type": "image/jpeg", "id": "24230790383178626"}
            }]
        }}]}]})
    };
    let count = |field| parse_webhook_messages(&payload(field), None, None).len();
    assert_eq!(count("history"), 0);
    assert_eq!(count("messages"), 1);
}

#[test]
fn senders_are_identified_by_number_or_business_scoped_id() {
    let message = |mut ids: Value| {
        ids["type"] = json!("text");
        ids["text"] = json!({"body": "hi"});
        ids
    };
    let ids = |user: &str, chat: &str| Some((user.to_owned(), chat.to_owned()));
    let scoped = "US.13491208655302741918";
    for number in ["1555001", "+1555001"] {
        let both = message(json!({"from": number, "from_user_id": scoped}));
        assert_eq!(parse(both), ids("1555001", "+1555001"));
    }
    for hidden in [
        json!({"from_user_id": scoped}),
        json!({"from": " ", "from_user_id": scoped}),
    ] {
        assert_eq!(parse(message(hidden)), ids(scoped, scoped));
    }
    assert_eq!(parse(message(json!({"id": "wamid.1"}))), None);
}

#[test]
fn access_token_goes_only_to_meta_or_a_local_server() {
    for good in [
        "https://graph.facebook.com",
        "https://graph.facebook.com/",
        "http://127.0.0.1:9000",
    ] {
        assert!(validate_graph_base_url(good).is_ok(), "{good:?}");
    }
    for bad in [
        "https://graph.example.test",
        "https://graph.facebook.com.example.test",
        "https://evilgraph.facebook.com",
        "https://graph.facebook.com:8443",
    ] {
        assert!(validate_graph_base_url(bad).is_err(), "{bad:?}");
    }
}
