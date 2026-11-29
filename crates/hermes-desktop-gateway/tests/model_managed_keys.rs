//! `model.save_key` and `model.disconnect` under an administrator-pinned managed `.env`, which
//! always wins at start-up. Its own test binary: it sets `HERMES_MANAGED_DIR` for the whole
//! process.

mod model_support;

use std::sync::OnceLock;

use model_support::*;
use serde_json::{json, Value};

/// Pinned; one per test, as each start-up sets its variable to the home `.env`'s value and then
/// the pinned one, and a turn of another test may read it between the 2.
const MANAGED_KEY_ENV: &str = "DESKTOP_MODEL_MANAGED_KEYS_TEST_KEY";
const MANAGED_DISCONNECT_KEY_ENV: &str = "DESKTOP_MODEL_MANAGED_DISCONNECT_TEST_KEY";
/// Pinned by the managed `.env` to text that names `OTHER_KEY_ENV` (a `.env` value is never
/// expanded); `config.yaml`'s `${...}` of one expands to that text and no further.
const REF_KEY_ENV: &str = "DESKTOP_MODEL_MANAGED_REF_TEST_KEY";
const DOLLAR_KEY_ENV: &str = "DESKTOP_MODEL_MANAGED_DOLLAR_TEST_KEY";
const NESTED_KEY_ENV: &str = "DESKTOP_MODEL_MANAGED_NESTED_TEST_KEY";
/// Not pinned; the home `.env` sets it.
const OTHER_KEY_ENV: &str = "DESKTOP_MODEL_MANAGED_OTHER_TEST_KEY";

/// Pins the 2 managed keys and the 3 that name `OTHER_KEY_ENV` in a managed `.env`, once for
/// this process.
fn pin_managed_key() {
    static MANAGED: OnceLock<tempfile::TempDir> = OnceLock::new();
    MANAGED.get_or_init(|| {
        let managed = tempfile::tempdir().unwrap();
        std::fs::write(
            managed.path().join(".env"),
            format!(
                "{MANAGED_KEY_ENV}=managed-key\n{MANAGED_DISCONNECT_KEY_ENV}=managed-key\n\
                 {REF_KEY_ENV}=${{{OTHER_KEY_ENV}}}\n\
                 {DOLLAR_KEY_ENV}=$${{{OTHER_KEY_ENV}}}\n{NESTED_KEY_ENV}=${{${{{OTHER_KEY_ENV}}}}}\n"
            ),
        )
        .unwrap();
        // SAFETY: each test calls this first, before its runtime starts any thread; a second
        // test waits here until it is set.
        unsafe { std::env::set_var("HERMES_MANAGED_DIR", managed.path()) }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        managed
    });
}

/// Starts a gateway whose `xiaomi` provider reads `var`, which the home `.env` sets and the
/// managed `.env` pins; sends `method` for `xiaomi`; asserts it is refused as the managed
/// `.env`'s, the home `.env` is unchanged and 2 turns, one before and one after, sent the
/// pinned key.
fn assert_refused_and_unchanged(var: &str, method: &'static str, params: Value) {
    pin_managed_key();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let yaml = format!(
            "model: \"xiaomi:m\"\nllm_providers:\n  xiaomi:\n    base_url: BASE_URL\n    \
             api_key_env: {var}\n"
        );
        let home_env = format!("{var}=home-key\n");
        let (home, mut client, seen) = start_home(&yaml, &home_env).await;
        let session = client.create().await;
        client.turn(&session).await;
        let reply = client.call(3, method, params).await;
        client.turn(&session).await;
        assert_eq!(code(&reply), 4003, "{reply}");
        let message = reply["error"]["message"].as_str().unwrap();
        assert!(message.contains("managed"), "{reply}");
        assert_eq!(env_lines(home.path()), home_env);
        assert_eq!(
            auth_sent(&seen),
            ["Bearer managed-key", "Bearer managed-key"]
        );
    });
}

#[test]
fn a_save_never_overrides_the_administrator_pinned_env() {
    let params = json!({"slug": SAVED, "api_key": "user-key"});
    assert_refused_and_unchanged(MANAGED_KEY_ENV, "model.save_key", params);
}

#[test]
fn a_disconnect_never_removes_an_administrator_pinned_key() {
    let params = json!({"slug": SAVED});
    assert_refused_and_unchanged(MANAGED_DISCONNECT_KEY_ENV, "model.disconnect", params);
}

/// Starts a gateway whose `xiaomi` provider's `api_key` is `${pinned}`, with `OTHER_KEY_ENV` in
/// the home `.env`; sends a save and then a disconnect for `xiaomi`; asserts both are refused as
/// the managed `.env`'s and the home `.env` is unchanged. No turn: the key is not a usable one.
fn assert_pin_holds_through_reference(pinned: &str) {
    pin_managed_key();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let yaml = format!(
            "model: \"xiaomi:m\"\nllm_providers:\n  xiaomi:\n    base_url: BASE_URL\n    \
             api_key: \"${{{pinned}}}\"\n"
        );
        let home_env = format!("{OTHER_KEY_ENV}=home-key\n");
        let (home, mut client, _) = start_home(&yaml, &home_env).await;
        let save = json!({"slug": SAVED, "api_key": "user-key"});
        for (id, method, params) in [
            (3, "model.save_key", save),
            (4, "model.disconnect", json!({"slug": SAVED})),
        ] {
            let reply = client.call(id, method, params).await;
            assert_eq!(code(&reply), 4003, "{pinned}, {method}: {reply}");
            let message = reply["error"]["message"].as_str().unwrap();
            assert!(message.contains(pinned), "{pinned}, {method}: {reply}");
            assert_eq!(env_lines(home.path()), home_env, "{pinned}, {method}");
        }
    });
}

#[test]
fn a_pinned_value_naming_another_variable_still_pins_the_key() {
    assert_pin_holds_through_reference(REF_KEY_ENV);
}

#[test]
fn a_pinned_value_with_a_dollar_before_a_reference_still_pins_the_key() {
    assert_pin_holds_through_reference(DOLLAR_KEY_ENV);
}

#[test]
fn a_pinned_value_with_a_nested_reference_still_pins_the_key() {
    assert_pin_holds_through_reference(NESTED_KEY_ENV);
}
