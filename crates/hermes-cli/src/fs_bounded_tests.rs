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
    assert!(is_leaf_symlink(&link));
    assert!(read_regular_file_bounded(&link, 64).is_err());
    assert!(!is_leaf_symlink(&exact));
    assert!(!is_leaf_symlink(&dir.path().join("missing-entry")));
}
