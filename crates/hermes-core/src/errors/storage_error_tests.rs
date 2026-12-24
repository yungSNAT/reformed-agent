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
fn raw_unix_os_error_classifier_isolates_unix_codes() {
    use StorageFailureKind::*;
    for (code, expected) in [
        (UNIX_ENOSPC, Some(DiskFull)),
        (UNIX_EDQUOT, Some(DiskFull)),
        (UNIX_EROFS, Some(ReadOnly)),
        (UNIX_EIO, Some(Unavailable)),
        (UNIX_ENXIO, Some(Unavailable)),
        (WINDOWS_ERROR_HANDLE_DISK_FULL, None),
        (WINDOWS_ERROR_DISK_FULL, None),
        (WINDOWS_ERROR_DISK_QUOTA_EXCEEDED, None),
        (2, None),
    ] {
        assert_eq!(classify_unix_os_error(code), expected, "unix {code}");
    }
}

#[test]
fn raw_windows_os_error_classifier_isolates_windows_codes() {
    use StorageFailureKind::*;
    for (code, expected) in [
        (WINDOWS_ERROR_HANDLE_DISK_FULL, Some(DiskFull)),
        (WINDOWS_ERROR_DISK_FULL, Some(DiskFull)),
        (WINDOWS_ERROR_DISK_QUOTA_EXCEEDED, Some(DiskFull)),
        (WINDOWS_ERROR_WRITE_PROTECT, Some(ReadOnly)),
        (WINDOWS_ERROR_SHARING_VIOLATION, Some(Locked)),
        (WINDOWS_ERROR_LOCK_VIOLATION, Some(Locked)),
        (WINDOWS_ERROR_NOT_READY, Some(Unavailable)),
        (WINDOWS_ERROR_IO_DEVICE, Some(Unavailable)),
        (UNIX_ENOSPC, None),
        (UNIX_EDQUOT, None),
        (UNIX_EROFS, None),
        (UNIX_EIO, None),
        (UNIX_ENXIO, None),
        (2, None),
    ] {
        assert_eq!(classify_windows_os_error(code), expected, "win {code}");
    }
}

#[test]
fn classify_io_error_detects_platform_codes() {
    use StorageFailureKind::*;
    #[cfg(unix)]
    let os_cases = [
        (libc::ENOSPC, Some(DiskFull)),
        (libc::EDQUOT, Some(DiskFull)),
        (libc::EROFS, Some(ReadOnly)),
        (libc::EIO, Some(Unavailable)),
        (libc::ENXIO, Some(Unavailable)),
        (libc::ENOENT, None),
    ];
    #[cfg(windows)]
    let os_cases = [
        (WINDOWS_ERROR_HANDLE_DISK_FULL, Some(DiskFull)),
        (WINDOWS_ERROR_DISK_FULL, Some(DiskFull)),
        (WINDOWS_ERROR_DISK_QUOTA_EXCEEDED, Some(DiskFull)),
        (WINDOWS_ERROR_WRITE_PROTECT, Some(ReadOnly)),
        (WINDOWS_ERROR_SHARING_VIOLATION, Some(Locked)),
        (WINDOWS_ERROR_LOCK_VIOLATION, Some(Locked)),
        (WINDOWS_ERROR_NOT_READY, Some(Unavailable)),
        (WINDOWS_ERROR_IO_DEVICE, Some(Unavailable)),
        (2, None),
    ];
    #[cfg(not(any(unix, windows)))]
    let os_cases: [(i32, Option<StorageFailureKind>); 0] = [];
    for (code, expected) in os_cases {
        #[cfg(unix)]
        assert_eq!(classify_unix_os_error(code), expected);
        assert_eq!(
            classify_io_error(&io::Error::from_raw_os_error(code)),
            expected,
            "os code {code}"
        );
    }
}

#[test]
fn classify_io_error_detects_error_kinds_and_skips_non_storage_fallback() {
    for (kind, msg, expected) in [
        (
            io::ErrorKind::QuotaExceeded,
            "opaque",
            Some(StorageFailureKind::DiskFull),
        ),
        (
            io::ErrorKind::StorageFull,
            "opaque",
            Some(StorageFailureKind::DiskFull),
        ),
        (
            io::ErrorKind::ReadOnlyFilesystem,
            "opaque",
            Some(StorageFailureKind::ReadOnly),
        ),
        (
            io::ErrorKind::Other,
            "SQLITE_BUSY: database is locked",
            Some(StorageFailureKind::Locked),
        ),
        (io::ErrorKind::PermissionDenied, "permission denied", None),
        (
            io::ErrorKind::NotFound,
            "/tmp/test_erofs/config.yaml: not found",
            None,
        ),
        (
            io::ErrorKind::AlreadyExists,
            "disk_full target already exists",
            None,
        ),
        (
            io::ErrorKind::InvalidInput,
            "check_disk_full: invalid input",
            None,
        ),
    ] {
        let err = io::Error::new(kind, msg);
        assert_eq!(classify_io_error(&err), expected, "kind={kind:?} msg={msg}");
    }
}

#[test]
fn classify_error_text_matches_disk_full_phrases_and_precedence() {
    for text in [
        "No space left on device",
        "No space left on disk",
        "Disk full",
        "There is not enough space on the disk.",
        "Disk quota exceeded",
        "Disc quota exceeded",
        "The requested file operation failed because the storage quota was exceeded.",
        "SQLITE_FULL: database error",
        "write failed: ENOSPC",
        "quota violation (EDQUOT)",
        "database or disk is full",
        "DISK_FULL on volume",
        "unsuccessfully retried; disk is full",
        "disk i/o error: database or disk is full",
    ] {
        assert_eq!(
            classify_error_text(text),
            Some(StorageFailureKind::DiskFull),
            "expected DiskFull for {text}"
        );
    }
}

#[test]
fn classify_error_text_matches_read_only_locked_and_unavailable() {
    let cases = [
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
        assert_eq!(classify_error_text(text), Some(expected), "text: {text}");
    }
}

#[test]
fn classify_error_text_rejects_false_positive_fullness_and_unrelated_errors() {
    let non_storage_cases = [
        "",
        "   \t\n ",
        "buffer is full",
        "queue is full",
        "no space in queue",
        "disk writer queue is full",
        "channel is full",
        "ring buffer full while flushing",
        "invalid config: no spaces allowed",
        "/mnt/aerofs/config.yaml: not found",
        "/tmp/test_erofs/config.yaml: not found",
        "check_disk_full: invalid input",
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
