// Security regression tests for bounded, symlink-safe suggestion store reads.

use super::*;

#[test]
fn load_rejects_oversized_suggestions_file() {
    let (store, _dir) = temp_store();
    std::fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
    let file = std::fs::File::create(store.path()).expect("create");
    file.set_len(MAX_SUGGESTIONS_FILE_BYTES + 1)
        .expect("set len");

    let err = store
        .load_suggestions()
        .expect_err("oversized suggestions file must fail");
    assert!(
        matches!(err, SuggestionError::Corrupted(ref message) if message.contains("exceeds")),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn load_rejects_live_symlinked_suggestions_file() {
    let (store, dir) = temp_store();
    let target = dir.path().join("outside.json");
    std::fs::write(&target, r#"{"suggestions":[]}"#).expect("write target");
    std::fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
    std::os::unix::fs::symlink(&target, store.path()).expect("symlink");

    let err = store
        .load_suggestions()
        .expect_err("live symlink must be rejected");
    assert!(
        matches!(err, SuggestionError::Corrupted(ref message) if message.contains("symlink")),
        "{err}"
    );
}

#[test]
fn load_rejects_directory_io_error_symlink_paths_and_stream_overflow() {
    let (store, dir) = temp_store();
    std::fs::create_dir_all(store.path()).expect("create directory at store path");
    let err = store
        .load_suggestions()
        .expect_err("directory must be rejected");
    assert!(
        matches!(err, SuggestionError::Corrupted(ref message) if message.contains("not a regular file")),
        "{err}"
    );

    let err = io::read_suggestions_bounded(std::path::Path::new("bad\0path"))
        .expect_err("NUL path must return io error");
    assert!(matches!(err, SuggestionError::Io(_)), "{err}");

    let existing = dir.path().join("existing.json");
    std::fs::write(&existing, r#"{"suggestions":[]}"#).expect("write existing");
    let meta = std::fs::symlink_metadata(&existing).expect("metadata");
    let err = io::read_suggestions_entry_for_test(&existing, &meta, true)
        .expect_err("live symlink entry must fail");
    assert!(
        matches!(err, SuggestionError::Corrupted(ref message) if message.contains("symlink")),
        "{err}"
    );
    let missing = dir.path().join("missing.json");
    let empty = io::read_suggestions_entry_for_test(&missing, &meta, true)
        .expect("dangling symlink entry reads as empty");
    assert!(empty.is_none());

    let err = io::read_bounded_utf8_for_test(std::io::Cursor::new(b"12345"), &existing, 4)
        .expect_err("stream over cap must fail");
    assert!(
        matches!(err, SuggestionError::Corrupted(ref message) if message.contains("exceeds")),
        "{err}"
    );
}
