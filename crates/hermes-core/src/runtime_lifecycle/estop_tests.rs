use std::fs;
#[cfg(windows)]
use std::fs::OpenOptions;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use tempfile::tempdir;

use super::*;

fn assert_unsafe_path_blocks_all(marker: &EstopMarker) {
    assert!(matches!(
        marker.status(),
        EstopStatus::CorruptFailClosed { .. }
    ));
    assert!(matches!(
        marker.check_execution_allowed(),
        Err(EstopError::CorruptFailClosed { .. })
    ));
    assert!(matches!(
        marker.engage("ops", "blocked"),
        Err(EstopError::UnsafePath(_))
    ));
    assert!(matches!(marker.clear(), Err(EstopError::UnsafePath(_))));
}

#[test]
fn engage_status_check_and_clear_roundtrip_without_temp_leftovers() {
    let dir = tempdir().expect("tempdir");
    let home = dir.path().join("hermes-home");
    let marker = EstopMarker::for_hermes_home(&home);
    assert_eq!(marker.home_dir(), home.as_path());
    assert_eq!(marker.path(), home.join(ESTOP_FILENAME).as_path());
    assert_eq!(marker.status(), EstopStatus::Clear);
    assert!(marker.status().is_clear() && !marker.status().is_blocking());
    assert_eq!(marker.check_execution_allowed(), Ok(()));
    assert_eq!(marker.clear(), Ok(false));

    let engaged = marker
        .engage("  operator-1  ", "  incident triage  ")
        .expect("engage estop");
    assert_eq!(engaged.version, ESTOP_SCHEMA_VERSION);
    assert!(engaged.engaged_at_ms > 0);
    assert_eq!(
        (engaged.actor.as_str(), engaged.reason.as_str()),
        ("operator-1", "incident triage")
    );

    let status = marker.status();
    assert_eq!(status, EstopStatus::Engaged(engaged.clone()));
    assert!(!status.is_clear() && status.is_blocking());
    assert_eq!(
        marker.check_execution_allowed(),
        Err(EstopError::Engaged {
            engaged_at_ms: engaged.engaged_at_ms,
            actor: "operator-1".to_owned(),
            reason: "incident triage".to_owned(),
        })
    );

    let leftover_tmp = fs::read_dir(&home)
        .expect("read home dir")
        .filter_map(Result::ok)
        .any(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"));
    assert!(!leftover_tmp, "temp files must not remain after commit");
    assert_eq!(marker.clear(), Ok(true));
    assert_eq!(marker.status(), EstopStatus::Clear);
    assert_eq!(marker.clear(), Ok(false));
}

#[test]
fn engage_at_rejects_invalid_inputs() {
    let dir = tempdir().expect("tempdir");
    let marker = EstopMarker::for_hermes_home(dir.path());
    let long_actor = "a".repeat(MAX_ESTOP_ACTOR_CHARS + 1);
    let long_reason = "r".repeat(MAX_ESTOP_REASON_CHARS + 1);
    let cases = [
        ("ops", "halt", 0u64, "engaged_at_ms"),
        ("   ", "halt", 10, "actor"),
        ("ops\n", "halt", 10, "actor"),
        (long_actor.as_str(), "halt", 10, "actor"),
        ("ops", "\t  ", 10, "reason"),
        ("ops", "bad\x1breason", 10, "reason"),
        ("ops", long_reason.as_str(), 10, "reason"),
    ];
    for (actor, reason, ts, expected_field) in cases {
        let err = marker
            .engage_at(actor, reason, ts)
            .expect_err("invalid input must fail");
        assert!(
            matches!(err, EstopError::InvalidInput { field, .. } if field == expected_field),
            "unexpected error for {expected_field}: {err:?}"
        );
    }
}

#[test]
fn engage_at_accepts_max_bounds_and_overwrites_existing_marker_atomically() {
    let dir = tempdir().expect("tempdir");
    let marker = EstopMarker::for_hermes_home(dir.path());
    let max_actor = "a".repeat(MAX_ESTOP_ACTOR_CHARS);
    let max_reason = "r".repeat(MAX_ESTOP_REASON_CHARS);
    let first = marker
        .engage_at(&max_actor, &max_reason, 1_700_000_000_001)
        .expect("exact max lengths accepted");
    assert_eq!(marker.status(), EstopStatus::Engaged(first));

    let second = marker
        .engage_at("ops-2", "updated halt", 1_700_000_000_002)
        .expect("atomic overwrite succeeds");
    assert_eq!(marker.status(), EstopStatus::Engaged(second));
}

#[test]
fn status_accepts_legacy_v1_and_fails_closed_on_corrupt_json() {
    let dir = tempdir().expect("tempdir");
    let marker = EstopMarker::for_hermes_home(dir.path());
    fs::write(
        marker.path(),
        r#"{"engaged_at_ms":1700000000123,"actor":"legacy","reason":"manual stop"}"#,
    )
    .expect("write legacy json");
    assert_eq!(
        marker.status(),
        EstopStatus::Engaged(EstopState {
            version: ESTOP_SCHEMA_VERSION,
            engaged_at_ms: 1_700_000_000_123,
            actor: "legacy".to_owned(),
            reason: "manual stop".to_owned(),
        })
    );

    let corrupt_payloads = [
        "{not-json",
        r#"{"version":99,"engaged_at_ms":10,"actor":"ops","reason":"halt"}"#,
        r#"{"version":1,"engaged_at_ms":0,"actor":"ops","reason":"halt"}"#,
        r#"{"version":1,"engaged_at_ms":10,"actor":"  ","reason":"halt"}"#,
        r#"{"version":1,"engaged_at_ms":10,"actor":"ops","reason":""}"#,
        r#"{"version":1,"engaged_at_ms":10,"actor":"ops\u0007","reason":"halt"}"#,
    ];
    for payload in corrupt_payloads {
        fs::write(marker.path(), payload).expect("write corrupt payload");
        let status = marker.status();
        assert!(matches!(status, EstopStatus::CorruptFailClosed { .. }));
        assert!(status.is_blocking());
        assert!(matches!(
            marker.check_execution_allowed(),
            Err(EstopError::CorruptFailClosed { .. })
        ));
    }
}

#[test]
fn status_enforces_16kib_bound_and_rejects_directory_marker() {
    let dir = tempdir().expect("tempdir");
    let marker = EstopMarker::for_hermes_home(dir.path());
    let base = br#"{"version":1,"engaged_at_ms":42,"actor":"ops","reason":"bound"}"#;
    let mut exact = base.to_vec();
    exact.resize(MAX_ESTOP_FILE_BYTES as usize, b' ');
    fs::write(marker.path(), &exact).expect("write exact 16 KiB");
    assert!(matches!(marker.status(), EstopStatus::Engaged(_)));

    let mut oversized = exact;
    oversized.push(b' ');
    fs::write(marker.path(), &oversized).expect("write oversized marker");
    assert!(matches!(
        marker.status(),
        EstopStatus::CorruptFailClosed { ref reason } if reason.contains("16384")
    ));
    assert_eq!(marker.clear(), Ok(true));
    assert_eq!(marker.status(), EstopStatus::Clear);

    fs::create_dir(marker.path()).expect("create dir at marker");
    assert_unsafe_path_blocks_all(&marker);
}

#[test]
fn unsafe_parent_paths_fail_closed() {
    assert_unsafe_path_blocks_all(&EstopMarker::for_hermes_home(""));

    let nul_marker = EstopMarker::for_hermes_home("bad\0home");
    assert!(matches!(
        nul_marker.status(),
        EstopStatus::CorruptFailClosed { .. }
    ));
    assert!(matches!(
        nul_marker.engage("ops", "halt"),
        Err(EstopError::Io(_))
    ));
    assert!(matches!(
        verify_marker_target_safe(Path::new("bad\0estop.json")),
        Err(EstopError::Io(_))
    ));

    let dir = tempdir().expect("tempdir");
    let blocking_file = dir.path().join("not-a-dir");
    fs::write(&blocking_file, b"file").expect("write blocking file");
    assert_unsafe_path_blocks_all(&EstopMarker::for_hermes_home(&blocking_file));

    let nested = EstopMarker::for_hermes_home(blocking_file.join("child"));
    assert!(matches!(
        nested.engage("ops", "halt"),
        Err(EstopError::Io(_))
    ));
}

#[test]
fn bounded_helpers_and_blocking_mappers_fail_closed() {
    let dir = tempdir().expect("tempdir");
    assert!(check_bounded_len(MAX_ESTOP_FILE_BYTES as usize).is_ok());
    assert!(check_bounded_len((MAX_ESTOP_FILE_BYTES as usize) + 1).is_err());
    let dir_meta = fs::metadata(dir.path()).expect("dir metadata");
    assert!(validate_opened_marker_meta(&dir_meta).is_err());

    for attrs in [0, 0x0010, 0x0080] {
        assert!(!has_reparse_point_attr(attrs));
        assert!(has_reparse_point_attr(attrs | 0x0400));
    }
    assert!(matches!(
        status_from_blocking(Err("cancelled".to_owned())),
        EstopStatus::CorruptFailClosed { ref reason } if reason.contains("cancelled")
    ));
    assert!(matches!(
        flatten_blocking_result::<()>(Err("panicked".to_owned())),
        Err(EstopError::Io(ref msg)) if msg.contains("panicked")
    ));
}

#[tokio::test]
async fn async_wrappers_roundtrip_on_blocking_pool() {
    let dir = tempdir().expect("tempdir");
    let marker = EstopMarker::for_hermes_home(dir.path());
    assert_eq!(marker.status_async().await, EstopStatus::Clear);
    assert_eq!(marker.check_execution_allowed_async().await, Ok(()));

    let state = marker
        .engage_async("async-ops", "maintenance window")
        .await
        .expect("engage_async");
    assert_eq!(state.actor, "async-ops");
    assert_eq!(marker.status_async().await, EstopStatus::Engaged(state));
    assert!(matches!(
        marker.check_execution_allowed_async().await,
        Err(EstopError::Engaged { actor, .. }) if actor == "async-ops"
    ));
    assert_eq!(marker.clear_async().await, Ok(true));
    assert_eq!(marker.check_execution_allowed_async().await, Ok(()));
}

#[cfg(unix)]
#[test]
fn unix_enforces_owner_only_mode_and_ro_cleanup() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let marker = EstopMarker::for_hermes_home(&home);
    marker.engage("unix-ops", "lockdown").expect("engage");
    let mode = fs::metadata(marker.path())
        .expect("marker metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    marker.clear().expect("clear");

    let ro_home = dir.path().join("ro-home");
    fs::create_dir(&ro_home).expect("create ro home");
    fs::set_permissions(&ro_home, fs::Permissions::from_mode(0o500)).expect("chmod 0500");
    let _ = EstopMarker::for_hermes_home(&ro_home).engage("ops", "ro-fail");
    fs::set_permissions(&ro_home, fs::Permissions::from_mode(0o700)).expect("restore 0700");
}

#[cfg(unix)]
#[test]
fn unix_rejects_marker_and_parent_symlinks_without_clobbering() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().expect("tempdir");
    let home = dir.path().join("home");
    fs::create_dir(&home).expect("create home");
    let marker = EstopMarker::for_hermes_home(&home);
    let victim = dir.path().join("victim.txt");
    fs::write(&victim, b"untouched").expect("write victim");
    symlink(&victim, marker.path()).expect("symlink marker");
    assert_unsafe_path_blocks_all(&marker);
    assert_eq!(fs::read(&victim).expect("read victim"), b"untouched");

    let real_dir = dir.path().join("real-home");
    fs::create_dir(&real_dir).expect("create real home");
    let link_home = dir.path().join("link-home");
    symlink(&real_dir, &link_home).expect("symlink home");
    assert_unsafe_path_blocks_all(&EstopMarker::for_hermes_home(&link_home));
    assert!(!real_dir.join(ESTOP_FILENAME).exists());
}

#[cfg(windows)]
fn create_windows_junction(link: &Path, target: &Path) {
    use crate::subprocess::CommandNoWindowExt;

    let mut cmd = std::process::Command::new("cmd");
    cmd.args(["/C", "mklink", "/J"]).arg(link).arg(target);
    cmd.suppress_windows_console();
    let status = cmd.status().expect("spawn mklink /J");
    assert!(status.success(), "mklink /J must create test junction");
}

#[cfg(windows)]
#[test]
fn windows_rejects_reparse_junction_parent_and_marker() {
    let dir = tempdir().expect("tempdir");
    let real_home = dir.path().join("real-home");
    fs::create_dir(&real_home).expect("create real home");
    let junction_home = dir.path().join("junction-home");
    create_windows_junction(&junction_home, &real_home);
    assert_unsafe_path_blocks_all(&EstopMarker::for_hermes_home(&junction_home));
    assert!(!real_home.join(ESTOP_FILENAME).exists());

    let marker_home = dir.path().join("marker-junction-home");
    let marker_target = dir.path().join("marker-target");
    fs::create_dir(&marker_home).expect("create marker home");
    fs::create_dir(&marker_target).expect("create marker target");
    create_windows_junction(&marker_home.join(ESTOP_FILENAME), &marker_target);
    assert_unsafe_path_blocks_all(&EstopMarker::for_hermes_home(&marker_home));
}

#[cfg(windows)]
#[test]
fn windows_fails_closed_on_unreadable_marker_and_dir_sync_error() {
    let dir = tempdir().expect("tempdir");
    let unreadable_home = dir.path().join("unreadable-home");
    let unreadable_marker = EstopMarker::for_hermes_home(&unreadable_home);
    unreadable_marker
        .engage("ops", "lock-read")
        .expect("engage before lock");
    let excl = OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(unreadable_marker.path())
        .expect("open marker exclusively");
    assert!(matches!(
        unreadable_marker.status(),
        EstopStatus::CorruptFailClosed { .. }
    ));
    drop(excl);
    assert!(matches!(
        unreadable_marker.status(),
        EstopStatus::Engaged(_)
    ));

    let locked_dir = dir.path().join("locked-home");
    fs::create_dir(&locked_dir).expect("create locked home");
    let lock_handle = OpenOptions::new()
        .read(true)
        .share_mode(0x06)
        .custom_flags(0x0200_0000)
        .open(&locked_dir)
        .expect("open directory without read share");
    let locked_marker = EstopMarker::for_hermes_home(&locked_dir);
    assert!(matches!(
        locked_marker.engage("ops", "sync-fail"),
        Err(EstopError::Io(_))
    ));
    drop(lock_handle);
    assert!(matches!(locked_marker.status(), EstopStatus::Engaged(_)));
    assert_eq!(locked_marker.clear(), Ok(true));
}
