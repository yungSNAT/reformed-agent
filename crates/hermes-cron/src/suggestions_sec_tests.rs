// Security regression tests for bounded suggestion store reads.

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

#[test]
fn load_accepts_stores_well_under_and_at_the_limit() {
    let limit = usize::try_from(MAX_SUGGESTIONS_FILE_BYTES).expect("limit fits usize");
    for size in [1_500_000, limit] {
        let (store, _dir) = temp_store();
        std::fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
        let mut raw = r#"{"suggestions":[]}"#.to_string();
        raw.push_str(&" ".repeat(size - raw.len()));
        std::fs::write(store.path(), raw).expect("write store");

        let records = store
            .load_suggestions()
            .unwrap_or_else(|err| panic!("a {size}-byte store loads: {err}"));
        assert!(records.is_empty());
    }
}

/// Tightens the permissions of one path.
#[cfg(unix)]
type Secure = fn(&std::path::Path) -> std::io::Result<()>;

#[cfg(unix)]
#[test]
fn secure_dir_and_secure_file_make_paths_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let folder = dir.path().join("folder");
    std::fs::create_dir(&folder).expect("mkdir");
    let file = dir.path().join("file.json");
    std::fs::write(&file, "{}").expect("write");
    let cases: [(&std::path::Path, u32, u32, Secure); 2] = [
        (&folder, 0o755, 0o700, io::secure_dir),
        (&file, 0o644, 0o600, io::secure_file),
    ];
    for (path, loose, expected, secure) in cases {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(loose)).expect("loosen");
        secure(path).expect("secure");
        let mode = std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, expected, "{}", path.display());
    }
}

#[cfg(unix)]
#[test]
fn load_follows_a_symlinked_store_after_saving_through_it() {
    let (store, dir) = temp_store();
    let target = dir.path().join("dotfiles").join("suggestions.json");
    std::fs::create_dir_all(target.parent().expect("parent")).expect("mkdir target");
    std::fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
    std::os::unix::fs::symlink(&target, store.path()).expect("symlink");

    let seeded = store.seed_catalog_suggestions().expect("seed through link");
    let pending = store.list_pending().expect("load through live link");
    assert_eq!(pending.len(), seeded.len());
    assert!(store.path().is_symlink(), "the store link was replaced");
}

#[cfg(unix)]
#[test]
fn load_checks_the_link_target_and_rejects_a_link_loop() {
    let (store, dir) = temp_store();
    let target = dir.path().join("outside.json");
    std::fs::File::create(&target)
        .expect("create target")
        .set_len(MAX_SUGGESTIONS_FILE_BYTES + 1)
        .expect("set len");
    std::fs::create_dir_all(store.path().parent().expect("parent")).expect("mkdir");
    std::os::unix::fs::symlink(&target, store.path()).expect("symlink");
    let err = store
        .load_suggestions()
        .expect_err("oversized link target must fail");
    assert!(
        matches!(err, SuggestionError::Corrupted(ref message) if message.contains("exceeds")),
        "{err}"
    );

    let first = dir.path().join("loop-a.json");
    let second = dir.path().join("loop-b.json");
    std::os::unix::fs::symlink(&second, &first).expect("symlink a");
    std::os::unix::fs::symlink(&first, &second).expect("symlink b");
    let err = io::read_suggestions_bounded(&first).expect_err("link loop must fail");
    assert!(
        matches!(err, SuggestionError::Corrupted(ref message) if message.contains("not a regular file")),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn opened_handle_must_be_the_checked_regular_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let checked = dir.path().join("checked.json");
    let swapped = dir.path().join("swapped.json");
    std::fs::write(&checked, "{}").expect("write checked");
    std::fs::write(&swapped, "{}").expect("write swapped");
    let meta = std::fs::symlink_metadata(&checked).expect("metadata");

    let file = std::fs::File::open(&swapped).expect("open swapped");
    let err = io::read_opened_bounded(&checked, &meta, file)
        .expect_err("a different file must be rejected");
    assert!(
        matches!(err, SuggestionError::Corrupted(ref message) if message.contains("changed during open")),
        "{err}"
    );

    let folder = std::fs::File::open(dir.path()).expect("open folder");
    let err = io::read_opened_bounded(&checked, &meta, folder)
        .expect_err("a folder handle must be rejected");
    assert!(
        matches!(err, SuggestionError::Corrupted(ref message) if message.contains("not a regular file")),
        "{err}"
    );

    let link = dir.path().join("raced-link.json");
    std::os::unix::fs::symlink(&checked, &link).expect("symlink");
    let err = io::read_regular_bounded(&link, &meta)
        .expect_err("open_regular_file_no_follow must refuse a symlink swap");
    assert!(matches!(err, SuggestionError::Corrupted(_)), "{err}");

    let file = std::fs::File::open(&checked).expect("open checked");
    let raw = io::read_opened_bounded(&checked, &meta, file).expect("same file reads");
    assert_eq!(raw, "{}");
}

#[test]
fn load_rejects_directory_io_error_and_stream_overflow() {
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

    let missing = dir.path().join("missing.json");
    assert!(io::read_suggestions_bounded(&missing)
        .expect("missing store reads as empty")
        .is_none());

    let source = dir.path().join("source.json");
    let raw = io::read_bounded_utf8(std::io::Cursor::new(b"1234"), &source, 4)
        .expect("stream at cap reads");
    assert_eq!(raw, "1234");
    let err = io::read_bounded_utf8(std::io::Cursor::new(b"12345"), &source, 4)
        .expect_err("stream over cap must fail");
    assert!(
        matches!(err, SuggestionError::Corrupted(ref message) if message.contains("exceeds")),
        "{err}"
    );
}
