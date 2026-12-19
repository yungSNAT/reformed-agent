use std::io;
use std::path::Path;

use super::*;

#[test]
fn storage_failure_kind_identifiers_and_summaries_match_contract() {
    let expected = [
        (StorageFailureKind::DiskFull, "disk_full", "disk full"),
        (
            StorageFailureKind::ReadOnly,
            "read_only",
            "read-only filesystem",
        ),
        (StorageFailureKind::Locked, "locked", "storage locked"),
        (
            StorageFailureKind::Unavailable,
            "unavailable",
            "storage unavailable",
        ),
    ];
    assert_eq!(
        StorageFailureKind::ALL.len(),
        expected.len(),
        "ALL must list every StorageFailureKind variant"
    );
    for (idx, (kind, wire, summary)) in expected.into_iter().enumerate() {
        assert_eq!(StorageFailureKind::ALL[idx], kind);
        assert_eq!(kind.as_str(), wire);
        assert_eq!(kind.to_string(), wire);
        assert_eq!(kind.summary(), summary);
        let json = serde_json::to_string(&kind).expect("serialize StorageFailureKind");
        assert_eq!(json, format!("\"{wire}\""));
        let roundtrip: StorageFailureKind =
            serde_json::from_str(&json).expect("deserialize StorageFailureKind");
        assert_eq!(roundtrip, kind);
    }
}

#[test]
fn raw_os_error_classifiers_handle_unix_and_windows_codes_without_cross_platform_bleed() {
    let unix_cases = [
        (UNIX_ENOSPC, Some(StorageFailureKind::DiskFull)),
        (UNIX_EDQUOT, Some(StorageFailureKind::DiskFull)),
        (UNIX_EROFS, Some(StorageFailureKind::ReadOnly)),
        (WINDOWS_ERROR_HANDLE_DISK_FULL, None),
        (WINDOWS_ERROR_DISK_FULL, None),
        (WINDOWS_ERROR_DISK_QUOTA_EXCEEDED, None),
        (2, None),
    ];
    for (code, expected) in unix_cases {
        assert_eq!(
            classify_unix_os_error(code),
            expected,
            "unix code {code} classification mismatch"
        );
    }

    let windows_cases = [
        (
            WINDOWS_ERROR_HANDLE_DISK_FULL,
            Some(StorageFailureKind::DiskFull),
        ),
        (WINDOWS_ERROR_DISK_FULL, Some(StorageFailureKind::DiskFull)),
        (
            WINDOWS_ERROR_DISK_QUOTA_EXCEEDED,
            Some(StorageFailureKind::DiskFull),
        ),
        (UNIX_ENOSPC, None),
        (UNIX_EDQUOT, None),
        (UNIX_EROFS, None),
        (2, None),
    ];
    for (code, expected) in windows_cases {
        assert_eq!(
            classify_windows_os_error(code),
            expected,
            "windows code {code} classification mismatch"
        );
    }
}

#[test]
fn classify_io_error_detects_platform_codes_error_kinds_and_text_fallbacks() {
    #[cfg(unix)]
    let os_cases = [
        (libc::ENOSPC, Some(StorageFailureKind::DiskFull)),
        (libc::EDQUOT, Some(StorageFailureKind::DiskFull)),
        (libc::EROFS, Some(StorageFailureKind::ReadOnly)),
        (libc::ENOENT, None),
    ];
    #[cfg(windows)]
    let os_cases = [
        (
            WINDOWS_ERROR_HANDLE_DISK_FULL,
            Some(StorageFailureKind::DiskFull),
        ),
        (WINDOWS_ERROR_DISK_FULL, Some(StorageFailureKind::DiskFull)),
        (
            WINDOWS_ERROR_DISK_QUOTA_EXCEEDED,
            Some(StorageFailureKind::DiskFull),
        ),
        (2, None),
    ];
    for (code, expected) in os_cases {
        let err = io::Error::from_raw_os_error(code);
        assert_eq!(
            classify_io_error(&err),
            expected,
            "platform raw OS error {code} mismatch"
        );
    }

    let storage_full = io::Error::new(io::ErrorKind::StorageFull, "opaque write failure");
    assert_eq!(
        classify_io_error(&storage_full),
        Some(StorageFailureKind::DiskFull)
    );
    let read_only = io::Error::new(io::ErrorKind::ReadOnlyFilesystem, "opaque ro failure");
    assert_eq!(
        classify_io_error(&read_only),
        Some(StorageFailureKind::ReadOnly)
    );
    let locked = io::Error::other("SQLITE_BUSY: database is locked");
    assert_eq!(classify_io_error(&locked), Some(StorageFailureKind::Locked));
    let unrelated = io::Error::new(io::ErrorKind::PermissionDenied, "permission denied");
    assert_eq!(classify_io_error(&unrelated), None);
}

#[test]
fn classify_error_text_matches_storage_causes_and_precedence() {
    let cases = [
        ("No space left on device", StorageFailureKind::DiskFull),
        (
            "There is not enough space on the disk.",
            StorageFailureKind::DiskFull,
        ),
        ("Disk quota exceeded", StorageFailureKind::DiskFull),
        ("Disc quota exceeded", StorageFailureKind::DiskFull),
        ("SQLITE_FULL: database error", StorageFailureKind::DiskFull),
        ("write failed: ENOSPC", StorageFailureKind::DiskFull),
        ("quota violation (EDQUOT)", StorageFailureKind::DiskFull),
        ("database or disk is full", StorageFailureKind::DiskFull),
        ("DISK_FULL on volume", StorageFailureKind::DiskFull),
        (
            "unsuccessfully retried; disk is full",
            StorageFailureKind::DiskFull,
        ),
        (
            "disk i/o error: database or disk is full",
            StorageFailureKind::DiskFull,
        ),
        ("Read-only file system", StorageFailureKind::ReadOnly),
        (
            "read-only filesystem or storage medium",
            StorageFailureKind::ReadOnly,
        ),
        (
            "attempt to write a readonly database",
            StorageFailureKind::ReadOnly,
        ),
        ("SQLITE_READONLY", StorageFailureKind::ReadOnly),
        ("mount failed with EROFS", StorageFailureKind::ReadOnly),
        ("database is locked", StorageFailureKind::Locked),
        ("database table is locked", StorageFailureKind::Locked),
        ("SQLITE_BUSY while committing", StorageFailureKind::Locked),
        ("disk I/O error", StorageFailureKind::Unavailable),
        ("Input/output error", StorageFailureKind::Unavailable),
        ("Device not configured", StorageFailureKind::Unavailable),
    ];
    for (text, expected) in cases {
        assert_eq!(
            classify_error_text(text),
            Some(expected),
            "expected {expected:?} for text: {text}"
        );
    }
}

#[test]
fn classify_error_text_rejects_false_positive_fullness_and_unrelated_errors() {
    let non_storage_cases = [
        "",
        "   \t\n ",
        "buffer is full",
        "queue is full",
        "channel is full",
        "ring buffer full while flushing",
        "invalid config: no spaces allowed",
        "/mnt/aerofs/config.yaml: not found",
        "zerofs mount failed",
        "xenospc handler error",
        "redquoted field value",
        "disk check completed unsuccessfully",
        "disk sync failed gracefully",
        "redisk operation fullstop",
        "connection reset by peer",
        "permission denied",
    ];
    for text in non_storage_cases {
        assert_eq!(
            classify_error_text(text),
            None,
            "false positive classification for text: {text:?}"
        );
    }
}

#[test]
fn format_durable_write_error_names_storage_cause_explicitly() {
    let path = Path::new("state/audit/ledger.ndjson");

    let disk_full = io::Error::new(io::ErrorKind::StorageFull, "os write failed");
    let formatted_full = format_durable_write_error("append ledger record", path, &disk_full);
    assert_eq!(
        formatted_full,
        format!(
            "append ledger record failed for {} (disk full): os write failed",
            path.display()
        )
    );

    let read_only = io::Error::new(io::ErrorKind::ReadOnlyFilesystem, "cannot modify");
    let formatted_ro = format_durable_write_error("write profile", path, &read_only);
    assert!(
        formatted_ro.contains("(read-only filesystem)"),
        "expected read-only summary, got: {formatted_ro}"
    );

    let locked = io::Error::other("database is locked");
    let formatted_locked = format_durable_write_error("commit checkpoint", path, &locked);
    assert!(
        formatted_locked.contains("(storage locked)"),
        "expected locked summary, got: {formatted_locked}"
    );

    let unavailable = io::Error::other("input/output error");
    let formatted_unavail = format_durable_write_error("sync artifact", path, &unavailable);
    assert!(
        formatted_unavail.contains("(storage unavailable)"),
        "expected unavailable summary, got: {formatted_unavail}"
    );

    let plain = io::Error::new(io::ErrorKind::PermissionDenied, "access denied");
    let formatted_plain = format_durable_write_error("write profile", path, &plain);
    assert_eq!(
        formatted_plain,
        format!("write profile failed for {}: access denied", path.display())
    );
    assert!(
        !formatted_plain.contains("disk full"),
        "unrelated I/O error must not claim disk full: {formatted_plain}"
    );
}
