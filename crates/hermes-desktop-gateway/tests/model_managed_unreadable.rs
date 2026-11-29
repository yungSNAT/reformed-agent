//! `model.save_key` and `model.disconnect` when the administrator's managed `.env` exists but
//! cannot be read: what it pins is unknown, so a change is refused. Its own test binary: it sets
//! `HERMES_MANAGED_DIR` for the whole process, and its one test changes that folder's `.env`
//! between cases.

mod model_support;

use std::path::Path;

use model_support::*;
use serde_json::{json, Value};

const KEY_ENV: &str = "DESKTOP_MODEL_MANAGED_UNREADABLE_TEST_KEY";

/// Starts a gateway whose `xiaomi` provider reads `KEY_ENV`, which the home `.env` sets; sends
/// `method` for `xiaomi`; answers the reply and the home `.env` after it.
fn after(runtime: &tokio::runtime::Runtime, method: &str, params: Value) -> (Value, String) {
    runtime.block_on(async {
        let yaml = format!(
            "model: \"xiaomi:m\"\nllm_providers:\n  xiaomi:\n    base_url: BASE_URL\n    \
             api_key_env: {KEY_ENV}\n"
        );
        let (home, mut client, _) = start_home(&yaml, &format!("{KEY_ENV}=home-key\n")).await;
        let reply = client.call(3, method, params).await;
        (reply, env_lines(home.path()))
    })
}

fn assert_both_refused(runtime: &tokio::runtime::Runtime, case: &str) {
    let save = json!({"slug": SAVED, "api_key": "user-key"});
    for (method, params) in [
        ("model.save_key", save),
        ("model.disconnect", json!({"slug": SAVED})),
    ] {
        let (reply, env) = after(runtime, method, params);
        assert_eq!(code(&reply), 4003, "{case}, {method}: {reply}");
        let message = reply["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("managed .env"),
            "{case}, {method}: {reply}"
        );
        assert_eq!(env, format!("{KEY_ENV}=home-key\n"), "{case}, {method}");
    }
}

fn reset(managed: &Path) {
    let env = managed.join(".env");
    if env.is_dir() {
        std::fs::remove_dir(&env).unwrap();
    } else if env.exists() {
        std::fs::remove_file(&env).unwrap();
    }
}

#[test]
fn a_managed_env_that_cannot_be_read_refuses_the_save_and_the_disconnect() {
    let managed = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this binary, before its runtime starts any thread.
    unsafe { std::env::set_var("HERMES_MANAGED_DIR", managed.path()) }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let env = managed.path().join(".env");

    // No managed `.env`: it pins nothing, and both go through as before.
    let save = json!({"slug": SAVED, "api_key": "user-key"});
    let (reply, home_env) = after(&runtime, "model.save_key", save);
    assert!(reply["error"].is_null(), "{reply}");
    assert_eq!(home_env, format!("{KEY_ENV}=user-key\n"));
    let (reply, home_env) = after(&runtime, "model.disconnect", json!({"slug": SAVED}));
    assert!(reply["error"].is_null(), "{reply}");
    assert!(!home_env.contains(KEY_ENV), "{home_env}");

    // A folder in its place.
    std::fs::create_dir(&env).unwrap();
    assert_both_refused(&runtime, "a folder");
    reset(managed.path());

    // Not UTF-8.
    std::fs::write(&env, b"OTHER=\xff\xfe\n").unwrap();
    assert_both_refused(&runtime, "not UTF-8");
    reset(managed.path());

    // No read permission (root reads it regardless, so the case is skipped there).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&env, "OTHER=value\n").unwrap();
        std::fs::set_permissions(&env, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&env).is_err() {
            assert_both_refused(&runtime, "no read permission");
        } else {
            eprintln!("skipped the no-read-permission case: this user reads any file");
        }
        reset(managed.path());
    }
}
