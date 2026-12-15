use serde_json::json;
use std::fs;

use super::corrupt_preserve::is_corrupt_auth_store_name;
use super::{clear_provider_auth_state_at, load_auth_store, save_provider_auth_state_at};

#[test]
fn corrupt_auth_store_names_recognise_backups_and_staging() {
    assert!(is_corrupt_auth_store_name("auth.json.corrupt"));
    assert!(is_corrupt_auth_store_name("auth.json.corrupt.1"));
    assert!(is_corrupt_auth_store_name("auth.json.corrupt.7"));
    assert!(is_corrupt_auth_store_name("auth.json.corrupt.tmp-42-0"));
    assert!(!is_corrupt_auth_store_name("auth.json"));
    assert!(!is_corrupt_auth_store_name("auth.json.corrupt.0"));
    assert!(!is_corrupt_auth_store_name("auth.json.corrupt.8"));
    assert!(!is_corrupt_auth_store_name("auth.json.corrupt.other"));
}

#[test]
fn save_preserves_corrupt_or_non_object_store_and_rebuilds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("auth.json");

    fs::write(&path, b"{truncated-json").expect("seed corrupt json");
    save_provider_auth_state_at(&path, "openai", json!({"token": "fresh-1"})).expect("rebuild");
    assert_eq!(
        fs::read(dir.path().join("auth.json.corrupt")).expect("backup 0"),
        b"{truncated-json"
    );
    let rebuilt = load_auth_store(&path).expect("rebuilt store readable");
    assert_eq!(rebuilt.providers["openai"]["token"], "fresh-1");

    // Non-object JSON and non-UTF-8 raw bytes use subsequent numbered slots.
    fs::write(&path, b"[1, 2, 3]").expect("seed array json");
    save_provider_auth_state_at(&path, "nous", json!({"token": "fresh-2"})).expect("rebuild");
    assert_eq!(
        fs::read(dir.path().join("auth.json.corrupt.1")).expect("backup 1"),
        b"[1, 2, 3]"
    );

    let binary = [0xff_u8, 0xfe, 0x00, b'{'];
    fs::write(&path, binary).expect("seed non-utf8");
    save_provider_auth_state_at(&path, "anthropic", json!({"token": "fresh-3"})).expect("rebuild");
    assert_eq!(
        fs::read(dir.path().join("auth.json.corrupt.2")).expect("backup 2"),
        binary
    );
}

#[test]
fn read_and_clear_never_rebuild_corrupt_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("auth.json");
    fs::write(&path, b"{broken").expect("seed corrupt");

    assert!(load_auth_store(&path).is_err());
    assert!(clear_provider_auth_state_at(&path, "openai").is_err());
    assert_eq!(fs::read(&path).unwrap(), b"{broken");
    assert!(!dir.path().join("auth.json.corrupt").exists());
}

#[test]
fn valid_object_with_malformed_providers_is_refused_untouched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("auth.json");
    let original = br#"{"version":1,"providers":["recoverable"]}"#;
    fs::write(&path, original).expect("seed malformed section");

    let err = save_provider_auth_state_at(&path, "openai", json!({"token": "new"}))
        .expect_err("must refuse malformed providers section");
    assert!(err.to_string().contains("parse"), "{err}");
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(!dir.path().join("auth.json.corrupt").exists());
}

#[test]
fn null_providers_and_utf8_bom_or_whitespace_load_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("auth.json");

    fs::write(&path, b"\xef\xbb\xbf   \n").expect("seed bom whitespace");
    save_provider_auth_state_at(&path, "openai", json!({"token": "t1"})).expect("save");
    assert!(!dir.path().join("auth.json.corrupt").exists());

    fs::write(&path, b"\xef\xbb\xbf{\"version\":1,\"providers\":null}").expect("seed null");
    save_provider_auth_state_at(&path, "nous", json!({"token": "t2"})).expect("save");
    let store = load_auth_store(&path).expect("reload");
    assert_eq!(store.providers["nous"]["token"], "t2");
    assert!(!dir.path().join("auth.json.corrupt").exists());
}

#[test]
fn bounded_eight_slots_reuse_identical_copy_and_refuse_ninth() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("auth.json");
    let names = [
        "auth.json.corrupt",
        "auth.json.corrupt.1",
        "auth.json.corrupt.2",
        "auth.json.corrupt.3",
        "auth.json.corrupt.4",
        "auth.json.corrupt.5",
        "auth.json.corrupt.6",
        "auth.json.corrupt.7",
    ];
    for (idx, name) in names.iter().enumerate() {
        let bytes = [b'{', idx as u8];
        fs::write(&path, bytes).expect("seed slot");
        save_provider_auth_state_at(&path, "openai", json!({"slot": idx})).expect("preserve");
        assert_eq!(fs::read(dir.path().join(name)).unwrap(), bytes);
    }

    fs::write(&path, b"{ninth-corrupt").expect("seed ninth");
    let err = save_provider_auth_state_at(&path, "openai", json!({"slot": 9}))
        .expect_err("all 8 slots occupied");
    assert!(
        err.to_string()
            .contains("all 8 corrupt auth backup slots are occupied"),
        "{err}"
    );
    assert_eq!(fs::read(&path).unwrap(), b"{ninth-corrupt");

    // Repeating an already-preserved corruption succeeds by reusing that slot.
    fs::write(&path, [b'{', 2]).expect("seed duplicate");
    save_provider_auth_state_at(&path, "openai", json!({"slot": 10})).expect("reuse slot");
    let store = load_auth_store(&path).expect("rebuilt");
    assert_eq!(store.providers["openai"]["slot"], 10);
}

#[test]
fn directory_occupying_slot_is_skipped_and_unreadable_store_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("auth.json");
    fs::create_dir(dir.path().join("auth.json.corrupt")).expect("dir occupies slot 0");
    fs::write(&path, b"{corrupt").expect("seed corrupt");

    save_provider_auth_state_at(&path, "openai", json!({"token": "ok"})).expect("skips dir slot");
    assert_eq!(
        fs::read(dir.path().join("auth.json.corrupt.1")).unwrap(),
        b"{corrupt"
    );

    let dir_store = dir.path().join("store-is-dir");
    fs::create_dir(&dir_store).expect("dir store");
    let err = save_provider_auth_state_at(&dir_store, "openai", json!({"token": "nope"}))
        .expect_err("directory store fails io");
    assert!(err.to_string().contains("read "), "{err}");

    // Equal-length different corrupt payload occupies next slot, and staging collision retries.
    let same_len_dir = tempfile::tempdir().expect("tempdir");
    let same_len_path = same_len_dir.path().join("auth.json");
    save_provider_auth_state_at(&same_len_path, "first", json!({"ok": true})).expect("fresh file");
    fs::write(&same_len_path, b"{aaaa").expect("seed first");
    save_provider_auth_state_at(&same_len_path, "p1", json!({"ok": true})).expect("slot 0");
    let next_attempt =
        super::corrupt_preserve::PRESERVE_ATTEMPT.load(std::sync::atomic::Ordering::Relaxed);
    let collision = same_len_dir.path().join(format!(
        "auth.json.corrupt.tmp-{}-{next_attempt}",
        std::process::id()
    ));
    fs::write(&collision, b"busy").expect("seed staging collision");
    fs::write(&same_len_path, b"{bbbb").expect("seed equal-len second");
    save_provider_auth_state_at(&same_len_path, "p2", json!({"ok": true})).expect("slot 1");
    assert_eq!(
        fs::read(same_len_dir.path().join("auth.json.corrupt.1")).unwrap(),
        b"{bbbb"
    );

    // Missing parent directory and file-as-parent surface errors cleanly.
    let missing_parent = same_len_dir.path().join("no-such-dir").join("auth.json");
    assert!(super::corrupt_preserve::preserve_corrupt_bytes(&missing_parent, b"{x").is_err());
    let file_parent = same_len_dir.path().join("not-a-dir");
    fs::write(&file_parent, b"file").expect("seed file parent");
    assert!(
        super::corrupt_preserve::preserve_corrupt_bytes(&file_parent.join("auth.json"), b"{x")
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn unix_skips_non_private_slot_and_sets_0600_on_backups() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("auth.json");
    let payload = b"{unix-corrupt";
    let slot0 = dir.path().join("auth.json.corrupt");
    fs::write(&slot0, payload).expect("seed non-private slot0");
    fs::set_permissions(&slot0, fs::Permissions::from_mode(0o644)).expect("chmod 644");

    fs::write(&path, payload).expect("seed auth");
    save_provider_auth_state_at(&path, "openai", json!({"token": "ok"})).expect("preserve");

    let slot1 = dir.path().join("auth.json.corrupt.1");
    assert_eq!(fs::read(&slot1).unwrap(), payload);
    assert_eq!(
        fs::metadata(&slot0).unwrap().permissions().mode() & 0o7777,
        0o644
    );
    assert_eq!(
        fs::metadata(&slot1).unwrap().permissions().mode() & 0o7777,
        0o600
    );

    let file_parent = dir.path().join("not-a-dir");
    fs::write(&file_parent, b"file").expect("seed file parent");
    assert!(
        super::corrupt_preserve::load_auth_store_for_save(&file_parent.join("auth.json")).is_err()
    );
}
