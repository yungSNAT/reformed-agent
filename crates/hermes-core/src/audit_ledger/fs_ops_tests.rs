use super::*;

#[test]
fn effective_parent_and_durable_dir_creation_handle_relative_paths() {
    assert_eq!(effective_parent(Path::new("ledger.ndjson")), Path::new("."));
    assert_eq!(
        effective_parent(Path::new("sub/ledger.ndjson")),
        Path::new("sub")
    );
    assert!(sync_parent_dir(Path::new("ledger.ndjson")).is_ok());

    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("a").join("b").join("c");
    // Simulate interrupted prior creation (parent dirs exist already) and retry.
    fs::create_dir_all(dir.path().join("a").join("b")).unwrap();
    create_dir_all_durable(&nested).unwrap();
    assert!(nested.is_dir());
    // Retry on fully existing nested directory must also sync ancestors cleanly.
    create_dir_all_durable(&nested).unwrap();

    // Relative paths include `.` in the ancestor sync chain, and sync errors propagate.
    let mut synced = Vec::new();
    sync_existing_ancestors(Path::new("a/b/c"), |p| {
        synced.push(p.to_path_buf());
        Ok(())
    })
    .unwrap();
    assert_eq!(
        synced,
        vec![
            std::path::PathBuf::from("a/b/c"),
            std::path::PathBuf::from("a/b"),
            std::path::PathBuf::from("a"),
            std::path::PathBuf::from("."),
        ]
    );
    let mut dot_synced = Vec::new();
    sync_existing_ancestors(Path::new("."), |p| {
        dot_synced.push(p.to_path_buf());
        Ok(())
    })
    .unwrap();
    assert_eq!(dot_synced, vec![std::path::PathBuf::from(".")]);

    let mut before_err = Vec::new();
    let err = sync_existing_ancestors(Path::new("a/b/c"), |p| {
        before_err.push(p.to_path_buf());
        if p == Path::new("a") {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
        }
        Ok(())
    })
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(before_err.len(), 3);
}

#[cfg(unix)]
#[test]
fn unix_error_mapping_and_rename_cleanup_cover_fail_closed_paths() {
    assert_eq!(
        map_artifact_io_err(io::Error::from_raw_os_error(libc::ELOOP), "d").0,
        "artifact_symlink_prohibited"
    );
    assert_eq!(
        map_artifact_io_err(io::Error::from_raw_os_error(libc::ENOENT), "d").0,
        "artifact_missing"
    );
    assert_eq!(
        map_artifact_io_err(io::Error::from_raw_os_error(libc::ENOTDIR), "d").0,
        "artifact_not_regular_file"
    );
    assert_eq!(
        map_artifact_io_err(io::Error::from_raw_os_error(libc::EACCES), "d").0,
        "artifact_read_error"
    );
    assert!(c_name("bad\0name").is_err());

    let dir = tempfile::tempdir().unwrap();
    let digest = "a".repeat(64);
    let sha_dir = dir.path().join("artifacts").join("sha256");
    fs::create_dir_all(sha_dir.join(&digest)).unwrap();
    assert!(write_artifact_anchored(dir.path(), &digest, b"payload").is_err());
    let leftovers: Vec<_> = fs::read_dir(&sha_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "temp file must be unlinked on error");
}
