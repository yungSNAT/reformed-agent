//! `model.save_key` for a provider whose key start-up took from a variable other than its
//! first. Its own test binary: start-up sets `ARCEE_API_KEY` for the whole process.

mod model_support;

use model_support::*;
use serde_json::json;

#[tokio::test(flavor = "multi_thread")]
async fn a_key_start_up_took_from_a_providers_second_variable_is_saved_there() {
    // `arcee` reads `ARCEEAI_API_KEY`, then `ARCEE_API_KEY`; start-up copies the one set into
    // its `api_key`.
    for var in ["ARCEEAI_API_KEY", "HERMES_LLM_API_KEY"] {
        assert!(
            std::env::var_os(var).is_none(),
            "this test needs {var} unset"
        );
    }
    let yaml = "model: \"arcee:m\"\nllm_providers:\n  arcee:\n    base_url: BASE_URL\n";
    let (home, mut client, seen) = start_home(yaml, "ARCEE_API_KEY=start-key\n").await;
    let session = client.create().await;
    client.turn(&session).await;

    let reply = client
        .call(
            3,
            "model.save_key",
            json!({"slug": "arcee", "api_key": "saved-key"}),
        )
        .await;
    assert!(reply["error"].is_null(), "{reply}");
    assert_eq!(env_lines(home.path()), "ARCEE_API_KEY=saved-key\n");
    client.turn(&session).await;
    assert_eq!(auth_sent(&seen), ["Bearer start-key", "Bearer saved-key"]);
}
