// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

pub(super) async fn enter_isolated(
    child_env: &str,
    test_name: &str,
    configure: impl FnOnce(&mut tokio::process::Command),
) -> bool {
    if std::env::var(child_env).as_deref() == Ok(test_name) {
        return true;
    }

    let executable = std::env::current_dir()
        .unwrap()
        .join(std::env::args_os().next().expect("test executable"));
    let mut command = tokio::process::Command::new(executable);
    command
        .args(["--exact", test_name, "--color", "never"])
        .env_clear()
        .env(child_env, test_name)
        .kill_on_drop(true);
    for env in ["LLVM_PROFILE_FILE", "SystemRoot", "TMPDIR", "TMP", "TEMP"] {
        if let Some(value) = std::env::var_os(env) {
            command.env(env, value);
        }
    }
    configure(&mut command);
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), command.output())
        .await
        .expect("isolated fixture finishes")
        .expect("run isolated fixture");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains(&format!("test {test_name} ... ok")),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

#[tokio::test]
async fn configured_store_key_takes_precedence_over_the_local_key_file() {
    const CHILD: &str = "HERMES_TEST_CONFIGURED_STORE_KEY";
    const KEY: [u8; TOKEN_STORE_KEY_BYTES] = [17; TOKEN_STORE_KEY_BYTES];
    const TEST: &str =
        "tests::storage_contract_tests::configured_store_key_takes_precedence_over_the_local_key_file";
    let key = base64::engine::general_purpose::STANDARD.encode(KEY);
    if !enter_isolated(CHILD, TEST, |command| {
        command.env(TOKEN_STORE_KEY_ENV, format!(" {key} "));
    })
    .await
    {
        return;
    }

    let dir = tempdir().unwrap();
    let store = dir.path().join("synthetic-store.json");
    let path = store.with_extension("key");
    let file_key = base64::engine::general_purpose::STANDARD.encode([93; TOKEN_STORE_KEY_BYTES]);
    tokio::fs::write(&path, &file_key).await.unwrap();
    assert_eq!(store_key::load(&store, None).await.unwrap(), KEY);
    assert_eq!(tokio::fs::read_to_string(path).await.unwrap(), file_key);
}

#[tokio::test]
async fn configured_key_creates_the_store_directory_only_on_first_write() {
    const TEST: &str =
        "tests::storage_contract_tests::configured_key_creates_the_store_directory_only_on_first_write";
    let dir = tempdir().unwrap();
    if !enter_isolated("HERMES_TEST_FIRST_STORE_WRITE", TEST, |command| {
        let key = base64::engine::general_purpose::STANDARD.encode([17; TOKEN_STORE_KEY_BYTES]);
        command
            .current_dir(dir.path())
            .env(TOKEN_STORE_KEY_ENV, key);
    })
    .await
    {
        return;
    }

    for path in [
        Path::new("fresh/auth/tokens.json"),
        Path::new("tokens.json"),
    ] {
        let first = FileTokenStore::new(path).await.unwrap();
        let second = FileTokenStore::new(path).await.unwrap();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            assert!(!parent.exists());
        }
        assert!(!path.exists());
        tokio::try_join!(
            first.upsert(sample_credential("openai", "fixture-first-write")),
            second.upsert(sample_credential("anthropic", "fixture-second-write")),
        )
        .unwrap();
        assert!(!path.with_extension("key").exists());
        let raw = tokio::fs::read_to_string(path).await.unwrap();
        assert!(!raw.contains("fixture-first-write") && !raw.contains("fixture-second-write"));
        let reopened = FileTokenStore::new(path).await.unwrap();
        assert_eq!(
            reopened.get("openai").await.unwrap().access_token,
            "fixture-first-write"
        );
        assert_eq!(
            reopened.get("anthropic").await.unwrap().access_token,
            "fixture-second-write"
        );
    }
}

#[tokio::test]
async fn store_lock_preserves_a_file_in_place_of_the_directory() {
    let dir = tempdir().unwrap();
    let blocked = dir.path().join("auth");
    tokio::fs::write(&blocked, b"keep").await.unwrap();
    let error = lock_store_file(&blocked.join("tokens.json"))
        .await
        .unwrap_err();
    assert!(matches!(error, AgentError::Io(_)));
    assert_eq!(tokio::fs::read(blocked).await.unwrap(), b"keep");
}

fn store_lock_is_held(path: &Path) -> bool {
    let probe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("json.lock"))
        .unwrap();
    matches!(probe.try_lock(), Err(std::fs::TryLockError::WouldBlock))
}

#[tokio::test]
async fn a_cancelled_save_keeps_the_lock_until_it_publishes_the_saved_cache() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("tokens.json");
    let store = FileTokenStore::open(&path, None).await.unwrap();
    let reader = store.cache.read().await;
    let writer = store.clone();
    let save =
        tokio::spawn(async move { writer.upsert(sample_credential("saved", "fixture")).await });

    // Pause cache publication after the atomic write, then cancel the caller.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !tokio::fs::metadata(&path)
            .await
            .is_ok_and(|meta| meta.is_file())
        {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    save.abort();
    assert!(save.await.unwrap_err().is_cancelled());
    let held = store_lock_is_held(&path);
    drop(reader);
    let _lock = lock_store_file(&path).await.unwrap();
    assert!(held);
    assert_eq!(store.list_providers().await, ["saved"]);
}

async fn save_expired_credentials(manager: &AuthManager) {
    let mut expired = sample_credential("refresh-fixture", "expired-placeholder");
    expired.expires_at = Some("2000-01-01T00:00:00Z".parse().unwrap());
    assert!(expired.is_expired(0));
    let mut without_refresh = expired.clone();
    without_refresh.provider = "no-refresh-fixture".into();
    without_refresh.refresh_token = None;
    manager.save_credential(without_refresh).await.unwrap();
    assert!(manager
        .get_access_token("no-refresh-fixture")
        .await
        .unwrap()
        .is_none());

    manager.save_credential(expired).await.unwrap();
    assert!(matches!(
        manager.get_access_token("refresh-fixture").await,
        Err(AgentError::AuthFailed(message)) if message.contains("no refresh handler")
    ));
}

#[tokio::test]
async fn auth_manager_refreshes_an_expired_credential_and_persists_the_result() {
    let dir = tempdir().expect("isolated credential store");
    let path = dir.path().join("synthetic-credentials.json");
    let fixture_key = [17; TOKEN_STORE_KEY_BYTES];
    super::store_key_tests::write_key_file(&path, &fixture_key);
    let store = FileTokenStore::new(&path).await.unwrap();
    let manager = AuthManager::new(store);
    assert!(manager.get_access_token("absent").await.unwrap().is_none());
    save_expired_credentials(&manager).await;

    manager
        .register_refresh_handler(
            "refresh-fixture",
            Arc::new(|provider, refresh| {
                Box::pin(async move {
                    assert_eq!(provider, "refresh-fixture");
                    assert_eq!(refresh, "refresh-token");
                    Ok(sample_credential(&provider, "refreshed-placeholder"))
                })
            }),
        )
        .await;
    assert_eq!(
        manager
            .get_access_token("refresh-fixture")
            .await
            .unwrap()
            .as_deref(),
        Some("refreshed-placeholder")
    );
    let (persisted, format) = load_token_cache(&path, &fixture_key).await.unwrap();
    assert!(matches!(format, CacheFormat::Sealed));
    let restored = &persisted["refresh-fixture"];
    assert_eq!(restored.access_token, "refreshed-placeholder");
    assert!(!restored.is_expired(30));
    assert_eq!(
        manager
            .get_access_token("refresh-fixture")
            .await
            .unwrap()
            .as_deref(),
        Some("refreshed-placeholder")
    );
}

#[tokio::test]
async fn stored_credentials_distinguish_empty_and_malformed_inputs() {
    let dir = tempdir().expect("isolated credential store");
    let path = dir.path().join("synthetic-credentials.json");
    let fixture_key = [5; TOKEN_STORE_KEY_BYTES];
    tokio::fs::write(&path, b" \n").await.unwrap();
    let (cache, format) = load_token_cache(&path, &fixture_key).await.unwrap();
    assert!(cache.is_empty());
    assert!(matches!(format, CacheFormat::Empty(_)));

    tokio::fs::write(&path, b"{broken").await.unwrap();
    assert!(matches!(
        load_token_cache(&path, &fixture_key).await,
        Err(AgentError::Config(_))
    ));
    assert!(matches!(
        load_token_cache(dir.path(), &fixture_key).await,
        Err(AgentError::Io(_))
    ));
}

#[tokio::test]
async fn malformed_envelopes_and_wrong_keys_are_rejected() {
    let dir = tempdir().expect("isolated credential store");
    let path = dir.path().join("synthetic-credentials.json");
    let fixture_key = [5; TOKEN_STORE_KEY_BYTES];
    let base = encrypt_token_cache(&fixture_key, &HashMap::new()).unwrap();
    let mut unknown_version = base.clone();
    unknown_version.version = TOKEN_STORE_ENVELOPE_VERSION + 1;
    let mut bad_nonce = base.clone();
    bad_nonce.nonce_b64 = "$".into();
    let mut short_nonce = base.clone();
    short_nonce.nonce_b64 = "AA==".into();
    let mut bad_payload = base.clone();
    bad_payload.ciphertext_b64 = "$".into();
    for (envelope, expected) in [
        (unknown_version, "unsupported token store envelope version"),
        (bad_nonce, "invalid token store nonce"),
        (short_nonce, "invalid token store nonce length"),
        (bad_payload, "invalid token store payload"),
    ] {
        tokio::fs::write(&path, serde_json::to_vec(&envelope).unwrap())
            .await
            .unwrap();
        assert!(
            matches!(
                load_token_cache(&path, &fixture_key).await,
                Err(AgentError::Config(message)) if message.contains(expected)
            ),
            "{expected}"
        );
    }
    tokio::fs::write(&path, serde_json::to_vec(&base).unwrap())
        .await
        .unwrap();
    assert!(matches!(
        load_token_cache(&path, &[9; TOKEN_STORE_KEY_BYTES]).await,
        Err(AgentError::AuthFailed(message)) if message == "failed to decrypt token store"
    ));
    assert!(matches!(
        decode_store_key("AAAA"),
        Err(AgentError::Config(message)) if message.contains("must decode to exactly")
    ));
}
