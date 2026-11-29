//! `model.save_key` and `model.disconnect` under an administrator-pinned managed `.env`, which
//! always wins at start-up. Its own test binary: it sets `HERMES_MANAGED_DIR` for the whole
//! process.

mod model_support;

use std::sync::OnceLock;

use model_support::*;
use serde_json::{json, Value};

const MANAGED_KEY_ENV: &str = "DESKTOP_MODEL_MANAGED_KEYS_TEST_KEY";

/// Pins `MANAGED_KEY_ENV` in a managed `.env`, once for this process.
fn pin_managed_key() {
    static MANAGED: OnceLock<tempfile::TempDir> = OnceLock::new();
    MANAGED.get_or_init(|| {
        let managed = tempfile::tempdir().unwrap();
        std::fs::write(
            managed.path().join(".env"),
            format!("{MANAGED_KEY_ENV}=managed-key\n"),
        )
        .unwrap();
        // SAFETY: each test calls this first, before its runtime starts any thread; a second
        // test waits here until it is set.
        unsafe { std::env::set_var("HERMES_MANAGED_DIR", managed.path()) }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        managed
    });
}

/// Starts a gateway whose `xiaomi` provider reads `MANAGED_KEY_ENV`, which the home `.env` sets
/// and the managed `.env` pins; sends `method` for `xiaomi`; answers the reply, the home `.env`
/// after it and the keys 2 turns sent, one before and one after.
fn after_managed(method: &'static str, params: Value) -> (Value, String, Vec<String>) {
    pin_managed_key();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let yaml = format!(
            "model: \"xiaomi:m\"\nllm_providers:\n  xiaomi:\n    base_url: BASE_URL\n    \
             api_key_env: {MANAGED_KEY_ENV}\n"
        );
        let (home, mut client, seen) =
            start_home(&yaml, &format!("{MANAGED_KEY_ENV}=home-key\n")).await;
        let session = client.create().await;
        client.turn(&session).await;
        let reply = client.call(3, method, params).await;
        client.turn(&session).await;
        (reply, env_lines(home.path()), auth_sent(&seen))
    })
}

fn assert_refused_and_unchanged((reply, env, sent): (Value, String, Vec<String>)) {
    assert_eq!(code(&reply), 4003, "{reply}");
    let message = reply["error"]["message"].as_str().unwrap();
    assert!(message.contains("managed"), "{reply}");
    assert_eq!(env, format!("{MANAGED_KEY_ENV}=home-key\n"));
    assert_eq!(sent, ["Bearer managed-key", "Bearer managed-key"]);
}

#[test]
fn a_save_never_overrides_the_administrator_pinned_env() {
    let params = json!({"slug": SAVED, "api_key": "user-key"});
    assert_refused_and_unchanged(after_managed("model.save_key", params));
}

#[test]
fn a_disconnect_never_removes_an_administrator_pinned_key() {
    let params = json!({"slug": SAVED});
    assert_refused_and_unchanged(after_managed("model.disconnect", params));
}
