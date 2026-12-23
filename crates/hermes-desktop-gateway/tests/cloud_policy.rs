//! The profile's cloud rule in chats: with `safety.cloud_escalation: never`, no prompt goes to a
//! provider that is not known to be local. `mock` stands in for the cloud. The rule refuses it as
//! an unknown name, and with the rule off its calls reach the scripted model and nothing else.
//! `openrouter` cannot stand in: it ignores `base_url` and would call the real service.

mod model_support;

use model_support::*;
use serde_json::json;

const CLOUD_MODEL: &str = "model: 'mock:m'
llm_providers:
  mock:
    base_url: BASE_URL
    api_key: made-up
";

/// Runs a chat turn, a one-shot call and the set-up check, and answers the reason word, the
/// models that were called and the one-shot reply.
async fn asked(client: &mut Client, seen: &Seen) -> (String, Vec<String>, String) {
    let session = client.create().await;
    client.turn(&session).await;
    let params = json!({"instructions": "a", "input": "b"});
    let oneshot = client.call(3, "llm.oneshot", params).await;
    let state = client.call(4, "setup.status", json!({})).await;
    let reason = state["result"]["reason"].as_str().unwrap().to_owned();
    // A one-shot call sends the name with its provider in front, and any call may be tried again.
    let mut models: Vec<String> = seen
        .lock()
        .unwrap()
        .drain(..)
        .map(|(model, _)| model.rsplit(':').next().unwrap_or_default().to_owned())
        .collect();
    models.dedup();
    (reason, models, oneshot.to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_profile_without_the_cloud_sends_nothing_to_a_cloud_provider() {
    let (home, mut client, seen) = start_home(CLOUD_MODEL, "").await;
    let (reason, models, reply) = asked(&mut client, &seen).await;
    assert_eq!(reason, "ready");
    assert_eq!(models, ["m"], "{reply}");

    // The rule counts at once, without a restart, and so does a file that cannot be read.
    let path = home.path().join("config.yaml");
    let config = std::fs::read_to_string(&path).unwrap();
    for (rule, expected) in [
        ("safety:\n  cloud_escalation: never\n", "cloud_blocked"),
        ("safety:\n  cloud_escalation: ask\n", "cloud_blocked"),
        ("safety:\n  cloud_escalation: 7\n", "policy_unreadable"),
        ("safety: [unclosed\n", "policy_unreadable"),
    ] {
        std::fs::write(&path, format!("{config}{rule}")).unwrap();
        let (reason, models, reply) = asked(&mut client, &seen).await;
        assert!(models.is_empty(), "{rule}: {models:?}");
        assert!(reply.contains("so nothing was sent"), "{rule}: {reply}");
        assert_eq!(reason, expected, "{rule}");
    }

    std::fs::write(
        &path,
        format!("{config}safety:\n  cloud_escalation: allow\n"),
    )
    .unwrap();
    assert_eq!(asked(&mut client, &seen).await.1, ["m"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_local_model_answers_and_no_other_route_is_taken() {
    // A short prompt goes to the cheap model when there is one.
    let yaml = "model: 'ollama:local'
llm_providers:
  ollama:
    base_url: BASE_URL
  mock:
    base_url: BASE_URL
    api_key: made-up
smart_model_routing:
  enabled: true
  cheap_model:
    provider: mock
    model: cheap
";
    let (home, mut client, seen) = start_home(yaml, "").await;
    let (_, models, reply) = asked(&mut client, &seen).await;
    assert_eq!(models, ["cheap", "local"], "{reply}");

    let rule = format!("{yaml}safety:\n  cloud_escalation: never\n");
    std::fs::write(home.path().join("config.yaml"), rule).unwrap();
    let (reason, models, reply) = asked(&mut client, &seen).await;
    assert_eq!(reason, "ready");
    assert_eq!(models, ["local"], "{reply}");
}
