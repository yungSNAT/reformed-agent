use std::fs;
use std::fs::File;
use std::io;

use tempfile::tempdir;

use super::*;

#[test]
fn recovery_record_publish_create_and_write_errors_surface_structured_diagnostics() {
    let home = tempdir().expect("create tempdir");
    let target = home.path().join("recovery.marker");

    let created = create_new_owner_only_text(&target, "turn-1".to_owned())
        .expect("creating fresh recovery marker must succeed");
    assert!(
        created.same_record(&created),
        "live recovery record must match itself"
    );

    let duplicate_err = create_new_owner_only_text(&target, "turn-2".to_owned())
        .expect_err("second create on existing marker must fail");
    assert!(
        matches!(&duplicate_err, ConfigError::ParseError(msg) if msg.contains("publish recovery record failed for")),
        "expected structured publish error, got: {duplicate_err:?}"
    );

    let existing_temp = home.path().join(".preexisting.tmp");
    fs::write(&existing_temp, b"keep-me").expect("seed preexisting temp file");
    let create_err = create_staged_temp(&existing_temp, &target)
        .expect_err("creating temp over preexisting file must fail");
    assert!(
        matches!(&create_err, ConfigError::ParseError(msg) if msg.contains("create recovery record failed for")),
        "expected structured create error, got: {create_err:?}"
    );
    assert_eq!(
        fs::read(&existing_temp).expect("preexisting temp file must stay intact"),
        b"keep-me"
    );

    let mut readonly_handle = File::open(&existing_temp).expect("open read-only file handle");
    let write_err = stage_recovery_bytes(&mut readonly_handle, &target, b"turn-3")
        .expect_err("writing to read-only handle must fail");
    assert!(
        matches!(&write_err, ConfigError::ParseError(msg) if msg.contains("write recovery record failed for")),
        "expected structured write error, got: {write_err:?}"
    );

    let enospc = io::Error::new(io::ErrorKind::StorageFull, "no blocks left");
    let disk_full = durable_record_error("write recovery record", &target, &enospc);
    assert!(
        matches!(&disk_full, ConfigError::ParseError(msg) if msg.contains("disk full") && msg.contains("write recovery record")),
        "expected explicit disk full cause, got: {disk_full:?}"
    );
}
