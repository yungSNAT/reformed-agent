use super::*;

#[cfg(unix)]
pub(crate) fn make_test_link(link: &Path, target: &Path) {
    std::os::unix::fs::symlink(target, link).expect("create unix symlink");
}

#[cfg(windows)]
pub(crate) fn make_test_link(link: &Path, target: &Path) {
    let comspec = std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());
    let output = std::process::Command::new(comspec)
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("run mklink /J");
    assert!(output.status.success(), "mklink /J failed: {output:?}");
}

#[test]
fn generate_shared_secret_produces_distinct_nonzero_csprng_hex() {
    let first = generate_shared_secret();
    let second = generate_shared_secret();
    assert_eq!(first.len(), 64);
    assert_eq!(second.len(), 64);
    assert_ne!(first, second);
    assert!(first
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    assert!(second
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    assert_ne!(first, "0".repeat(64));
}

#[test]
fn save_writes_owner_only_and_rejects_leaf_symlink() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let store_path = dir.path().join("pairing.json");
    let store = PairingStore::new(store_path.clone());
    store.save(&[]).expect("save empty pairing store");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&store_path)
            .expect("stat pairing.json")
            .permissions()
            .mode();
        assert_eq!(mode & 0o177, 0, "group/other/exec bits must be 0: {mode:o}");
        assert_eq!(mode & 0o600, 0o600, "owner rw bits must be set: {mode:o}");
    }

    let target_dir = dir.path().join("target-dir");
    std::fs::create_dir(&target_dir).expect("create link target dir");
    let link_path = dir.path().join("linked-pairing.json");
    make_test_link(&link_path, &target_dir);
    assert!(is_leaf_symlink(&link_path));

    let err = PairingStore::new(link_path)
        .save(&[])
        .expect_err("saving through symlink must fail");
    assert!(err.contains("Refusing to write through symlink"), "{err}");
}

#[test]
fn load_enforces_size_limit_regular_file_and_missing_defaults() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let missing = PairingStore::new(dir.path().join("absent.json"));
    assert!(missing
        .load()
        .expect("missing store loads empty")
        .is_empty());

    let oversized = dir.path().join("huge.json");
    std::fs::write(&oversized, vec![b' '; MAX_PAIRING_STORE_BYTES + 1])
        .expect("write oversized file");
    let huge_err = PairingStore::new(oversized)
        .load()
        .expect_err("oversized pairing store must fail");
    assert!(huge_err.contains("exceeds maximum size"), "{huge_err}");

    let subdir = dir.path().join("not-a-file");
    std::fs::create_dir(&subdir).expect("create subdir");
    let dir_err = PairingStore::new(subdir)
        .load()
        .expect_err("directory pairing store must fail");
    assert!(dir_err.contains("non-regular file"), "{dir_err}");

    let bad_json = dir.path().join("corrupt.json");
    std::fs::write(&bad_json, "{not json").expect("write corrupt json");
    let parse_err = PairingStore::new(bad_json)
        .load()
        .expect_err("corrupt json must fail");
    assert!(parse_err.contains("Failed to parse"), "{parse_err}");
}

#[test]
fn bounded_reader_checks_exact_limit_utf8_and_links() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let exact = dir.path().join("exact.txt");
    std::fs::write(&exact, "abcd").expect("write exact file");
    assert_eq!(
        read_regular_file_bounded_utf8(&exact, 4).expect("exact limit should succeed"),
        "abcd"
    );
    let over_err = read_regular_file_bounded(&exact, 3).expect_err("over limit should fail");
    assert_eq!(over_err.kind(), std::io::ErrorKind::InvalidData);

    let bad_utf8 = dir.path().join("binary.bin");
    std::fs::write(&bad_utf8, [0xff_u8, 0xfe]).expect("write binary bytes");
    let utf8_err =
        read_regular_file_bounded_utf8(&bad_utf8, 16).expect_err("invalid UTF-8 must fail");
    assert_eq!(utf8_err.kind(), std::io::ErrorKind::InvalidData);

    let target = dir.path().join("link-target");
    std::fs::create_dir(&target).expect("create target dir");
    let link = dir.path().join("link-entry");
    make_test_link(&link, &target);
    assert!(read_regular_file_bounded(&link, 64).is_err());
    assert!(!is_leaf_symlink(&exact));
    assert!(!is_leaf_symlink(&dir.path().join("missing-entry")));
}
