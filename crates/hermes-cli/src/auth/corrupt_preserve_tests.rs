use serde_json::json;
use std::fs;

use super::{clear_provider_auth_state_at, load_auth_store, save_provider_auth_state_at};

#[test]
fn corrupt_store_slots_use_the_actual_file_name_and_parent() {
    use std::path::Path;
    for path in ["custom.json", "profiles/active/login.json"] {
        let target = Path::new(path);
        let (parent, name, slots) = super::corrupt_preserve::slot_paths(target);
        let expected = if path == "custom.json" {
            Path::new(".")
        } else {
            Path::new("profiles/active")
        };
        assert_eq!(parent, expected);
        assert_eq!(name, target.file_name().unwrap().to_str().unwrap());
        assert_eq!(slots.len(), 8);
        assert_eq!(slots[0], expected.join(format!("{name}.corrupt")));
        for (i, slot) in slots.iter().enumerate().skip(1) {
            assert_eq!(*slot, expected.join(format!("{name}.corrupt.{i}")));
        }
    }
}

#[cfg(unix)]
#[test]
fn a_backup_slot_is_opened_without_following_links_or_blocking() {
    use super::corrupt_preserve::open_slot_no_follow;
    use rustix::fs::{fcntl_getfl, OFlags};
    use std::os::unix::fs::{symlink, PermissionsExt as _};

    let root = tempfile::tempdir().unwrap();
    let independent = root.path().join("copy");
    fs::write(&independent, b"example").unwrap();
    fs::set_permissions(&independent, fs::Permissions::from_mode(0o600)).unwrap();
    let link = root.path().join("slot");
    symlink(&independent, &link).unwrap();
    assert!(open_slot_no_follow(&link).unwrap().is_none());
    let file = open_slot_no_follow(&independent).unwrap().unwrap();
    assert!(fcntl_getfl(&file).unwrap().contains(OFlags::NONBLOCK));
}

#[test]
fn save_preserves_corrupt_or_non_object_store_and_rebuilds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("auth.json");

    fs::write(&path, b"{truncated-json").expect("seed corrupt json");
    let log = dir.path().join("warnings.log");
    let warnings = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(fs::File::create(&log).unwrap())
        .finish();
    let _keep_multi = tracing::Dispatch::new(tracing_subscriber::registry());
    tracing::subscriber::with_default(warnings, || {
        tracing::callsite::rebuild_interest_cache();
        save_provider_auth_state_at(&path, "openai", json!({"token": "fresh-1"})).expect("rebuild");
    });
    let warning = fs::read_to_string(log).unwrap();
    assert!(warning.contains("backup="));
    assert!(warning.contains(&dir.path().join("auth.json.corrupt").display().to_string()));
    assert!(!warning.contains("truncated-json") && !warning.contains("fresh-1"));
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
fn valid_object_with_malformed_or_duplicate_providers_is_refused_untouched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("auth.json");
    for original in [
        br#"{"version":1,"providers":["recoverable"]}"#.as_slice(),
        br#"{"providers":{"a":{"token":"one","token":"two"}}}"#.as_slice(),
        br#"{"providers":{"a":[{"name":"one","\u006eame":"two"}]}}"#.as_slice(),
        br#"{"version":1,"providers":{"a":{"token":"1"}},"providers":{"b":{"token":"2"}}}"#
            .as_slice(),
        br#"{"version":1,"providers":{"openai":{"token":"1"},"openai":{"token":"2"}}}"#.as_slice(),
    ] {
        fs::write(&path, original).expect("seed malformed section");
        let err = save_provider_auth_state_at(&path, "openai", json!({"token": "new"}))
            .expect_err("must refuse malformed or duplicate providers");
        assert!(err.to_string().contains("parse"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!dir.path().join("auth.json.corrupt").exists());
    }
}

#[test]
fn provider_updates_preserve_every_unknown_section() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.json");
    for pool in [
        json!({"peer": [{"name": "first", "options": {"priority": 2}}, {"name": "second"}]}),
        json!({}),
        json!(null),
        json!(42),
    ] {
        let suppressed = json!({"nous": ["device_code"]});
        let source = json!({
            "credential_pool": pool,
            "suppressed_sources": suppressed,
            "providers": {"peer": {"keep": true}},
        });
        fs::write(&path, source.to_string()).unwrap();
        save_provider_auth_state_at(&path, "current", json!({"new": true})).unwrap();
        let read =
            || serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap();
        let saved = read();
        assert_eq!(saved.get("credential_pool"), Some(&pool));
        assert_eq!(saved.get("suppressed_sources"), Some(&suppressed));
        assert_eq!(saved["providers"]["current"], json!({"new": true}));
        assert!(clear_provider_auth_state_at(&path, "current").unwrap());
        let cleared = read();
        assert_eq!(cleared.get("credential_pool"), Some(&pool));
        assert_eq!(cleared.get("suppressed_sources"), Some(&suppressed));
        assert_eq!(cleared["providers"], source["providers"]);
    }
}

#[test]
fn clearing_a_provider_refuses_an_ambiguous_section() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auth.json");
    let source = r#"{"providers":{"current":{}},"credential_pool":{"peer":[],"peer":[{}]}}"#;
    fs::write(&path, source).unwrap();
    assert!(clear_provider_auth_state_at(&path, "current").is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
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

#[test]
fn hard_link_to_auth_store_is_never_reused_as_backup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("auth.json");
    let payload = b"{hardlink-corrupt";
    fs::write(&path, payload).expect("seed corrupt");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod 600");
    }
    let slot0 = dir.path().join("auth.json.corrupt");
    fs::hard_link(&path, &slot0).expect("hard link slot0 to auth.json");

    let preserved =
        super::corrupt_preserve::preserve_corrupt_bytes(&path, payload).expect("preserve");
    assert_eq!(preserved, dir.path().join("auth.json.corrupt.1"));
    assert_eq!(fs::read(&preserved).unwrap(), payload);

    // An independent multi-linked private file in slot0 is also skipped during save.
    let dir2 = tempfile::tempdir().expect("tempdir 2");
    let path2 = dir2.path().join("auth.json");
    let extra = dir2.path().join("other-link");
    fs::write(&extra, payload).expect("seed extra");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&extra, fs::Permissions::from_mode(0o600)).expect("chmod 600");
    }
    fs::hard_link(&extra, dir2.path().join("auth.json.corrupt")).expect("hard link slot0");
    fs::write(&path2, payload).expect("seed auth 2");
    save_provider_auth_state_at(&path2, "openai", json!({"token": "ok"})).expect("save skips");
    assert_eq!(
        fs::read(dir2.path().join("auth.json.corrupt.1")).unwrap(),
        payload
    );
}

#[cfg(windows)]
#[test]
fn windows_skips_non_private_slot_and_sets_owner_only_acl() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("auth.json");
    let payload = b"{win-corrupt";
    let slot0 = dir.path().join("auth.json.corrupt");
    // Plain write inherits the tempdir's non-protected DACL.
    fs::write(&slot0, payload).expect("seed non-private slot0");

    fs::write(&path, payload).expect("seed auth");
    save_provider_auth_state_at(&path, "openai", json!({"token": "ok"})).expect("preserve");

    let slot1 = dir.path().join("auth.json.corrupt.1");
    assert_eq!(fs::read(&slot1).unwrap(), payload);
    let opened = fs::File::open(&slot1).expect("open slot1");
    assert!(
        hermes_config::owner_only::is_file_owner_only(&opened).expect("check acl"),
        "preserved backup must carry the protected owner-only DACL"
    );
}

#[cfg(unix)]
#[test]
fn unix_skips_non_private_slot_and_sets_0600_on_backups() {
    use std::os::unix::fs::{symlink, PermissionsExt as _};

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("auth.json");
    let payload = b"{unix-corrupt";
    let slot0 = dir.path().join("auth.json.corrupt");
    fs::write(&slot0, payload).expect("seed non-private slot0");
    fs::set_permissions(&slot0, fs::Permissions::from_mode(0o644)).expect("chmod 644");
    let slot1 = dir.path().join("auth.json.corrupt.1");
    symlink(&path, &slot1).expect("seed symlink slot1");

    fs::write(&path, payload).expect("seed auth");
    save_provider_auth_state_at(&path, "openai", json!({"token": "ok"})).expect("preserve");

    // A privileged process may still read mode 000. In that case the slot
    // must be skipped as non-private rather than reused or overwritten.
    let check_blocked_slot = |auth: &std::path::Path, slot: &std::path::Path| {
        let original = fs::read(slot).unwrap();
        fs::set_permissions(slot, fs::Permissions::from_mode(0o000)).expect("chmod 000");
        let access = fs::File::open(slot);
        let result = super::corrupt_preserve::preserve_corrupt_bytes(auth, payload);
        fs::set_permissions(slot, fs::Permissions::from_mode(0o600)).expect("restore 600");
        let next = slot.with_extension("corrupt.1");
        match access {
            Ok(_) => {
                assert_eq!(result.unwrap(), next);
                assert_eq!(fs::read(next).unwrap(), payload);
            }
            Err(err) => {
                assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
                assert_eq!(result.unwrap_err().kind(), err.kind());
                assert!(!next.exists());
            }
        }
        assert_eq!(fs::read(slot).unwrap(), original);
    };
    let perm_dir = tempfile::tempdir().expect("perm tempdir");
    let perm_auth = perm_dir.path().join("auth.json");
    let perm_slot0 = perm_dir.path().join("auth.json.corrupt");
    fs::write(&perm_auth, payload).expect("seed auth");
    fs::write(&perm_slot0, payload).expect("seed slot0");
    check_blocked_slot(&perm_auth, &perm_slot0);

    let slot2 = dir.path().join("auth.json.corrupt.2");
    assert_eq!(fs::read(&slot2).unwrap(), payload);
    assert_eq!(
        fs::metadata(&slot0).unwrap().permissions().mode() & 0o7777,
        0o644
    );
    assert!(fs::symlink_metadata(&slot1)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(
        fs::metadata(&slot2).unwrap().permissions().mode() & 0o7777,
        0o600
    );

    let file_parent = dir.path().join("not-a-dir");
    fs::write(&file_parent, b"file").expect("seed file parent");
    assert!(
        super::corrupt_preserve::load_auth_store_for_save(&file_parent.join("auth.json")).is_err()
    );

    // The same rule applies to a slot containing a different backup.
    let dir_perm = tempfile::tempdir().expect("tempdir perm");
    let auth_perm = dir_perm.path().join("auth.json");
    fs::write(&auth_perm, payload).expect("seed auth");
    let blocked_slot = dir_perm.path().join("auth.json.corrupt");
    fs::write(&blocked_slot, b"previous backup").expect("seed blocked slot");
    check_blocked_slot(&auth_perm, &blocked_slot);
}

#[test]
fn corrupt_preserve_slot_matching_and_providers_visitor_edge_cases() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("auth.json");
    let payload = b"{edge-payload";
    fs::write(&target, payload).expect("write target");
    let target_id = hermes_config::file_identity_no_follow(&target);

    // Same file as target (links == 1, same_file == true) must NOT match.
    assert!(
        !super::corrupt_preserve::existing_slot_matches(&target, target_id, payload)
            .expect("same-file check")
    );

    // Directory at slot0 and different-length file at slot1 must NOT match.
    let slot_dir = dir.path().join("slot-dir");
    fs::create_dir(&slot_dir).expect("mkdir");
    assert!(
        !super::corrupt_preserve::existing_slot_matches(&slot_dir, target_id, payload)
            .expect("dir check")
    );
    let slot_short = dir.path().join("slot-short");
    fs::write(&slot_short, b"x").expect("write short");
    assert!(
        !super::corrupt_preserve::existing_slot_matches(&slot_short, target_id, payload)
            .expect("len check")
    );

    // Non-map providers field triggers UniqueProvidersVisitor::expecting message.
    let err = serde_json::from_str::<super::AuthStore>(r#"{"providers": 42}"#)
        .expect_err("non-map providers must fail");
    assert!(err.to_string().contains("a providers map or null"), "{err}");
    let duplicate = r#"{"providers":{"same":{},"s\u0061me":{}}}"#;
    let err = serde_json::from_str::<super::AuthStore>(duplicate)
        .expect_err("escaped names must not overwrite the first provider");
    assert!(err.to_string().contains("duplicate provider key"), "{err}");
}

#[test]
fn corrupt_rebuild_guard_refuses_to_overwrite_concurrent_replacement_or_edit() {
    for replace_file in [true, false] {
        let dir = tempfile::tempdir().expect("tempdir");
        let auth = dir.path().join("auth.json");
        fs::write(&auth, b"{corrupt").expect("seed corrupt");
        let (store, guard) =
            super::corrupt_preserve::load_auth_store_for_save(&auth).expect("load corrupt");
        assert!(store.providers.is_empty());
        let guard = guard.expect("corrupt rebuild must return a guard");

        let valid = br#"{"providers":{"peer":{"token":"keep"}}}"#;
        if replace_file {
            let tmp = dir.path().join("peer.tmp");
            fs::write(&tmp, valid).expect("write replacement");
            fs::rename(&tmp, &auth).expect("rename replacement");
        } else {
            fs::write(&auth, valid).expect("overwrite in place");
        }

        let err = guard
            .write_owner_only(br#"{"providers":{"stale":{}}}"#)
            .expect_err("must not overwrite concurrent valid credentials");
        assert!(err.to_string().contains("changed"), "{err}");
        assert_eq!(fs::read(&auth).expect("read preserved"), valid);
    }
}

#[test]
fn corrupt_rebuild_enforces_owner_only_permissions_on_rebuilt_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    let auth = dir.path().join("auth.json");
    fs::write(&auth, b"{corrupt").expect("seed corrupt");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&auth, fs::Permissions::from_mode(0o644)).expect("chmod 0644");
    }
    save_provider_auth_state_at(&auth, "openai", json!({"token": "rebuilt"}))
        .expect("rebuild store");
    let rebuilt = load_auth_store(&auth).expect("read rebuilt");
    assert_eq!(rebuilt.providers["openai"]["token"], "rebuilt");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&auth)
            .expect("stat rebuilt")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "rebuilt store must be owner-only");
    }
}
