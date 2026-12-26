// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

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
fn windows_flags_keep_existing_bits_and_reject_reparse_points() {
    let guarded = open_reparse_point(0x0200_0000);
    assert_eq!(guarded, 0x0220_0000);
    assert_eq!(open_reparse_point(guarded), guarded);
    assert!(!is_reparse_point(0x20));
    assert!(is_reparse_point(0x420));
}

#[cfg(unix)]
#[test]
fn bounded_reader_rejects_a_fifo_without_a_writer() {
    use crate::agent_import::fifo_fixture::{make_fifo, run_in_bounded_subprocess};

    run_in_bounded_subprocess(
        module_path!(),
        "bounded_reader_rejects_a_fifo_without_a_writer",
        || {
            let dir = tempfile::tempdir().expect("create tempdir");
            let fifo = dir.path().join("fifo");
            make_fifo(&fifo);
            let err = read_regular_file_bounded(&fifo, 4).expect_err("reject FIFO");
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        },
    );
}

#[cfg(unix)]
#[test]
fn no_follow_keeps_nonblocking_and_refuses_a_link_to_a_regular_file() {
    let guarded = no_follow(libc::O_NONBLOCK);
    assert_eq!(guarded, libc::O_NONBLOCK | libc::O_NOFOLLOW);
    assert_eq!(no_follow(guarded), guarded);
    let dir = tempfile::tempdir().expect("create tempdir");
    let file = dir.path().join("file");
    std::fs::write(&file, "text").expect("write file");
    let link = dir.path().join("link");
    make_test_link(&link, &file);
    assert!(read_regular_file_bounded(&link, 4).is_err());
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
    let directory = read_regular_file_bounded(&target, 64).expect_err("reject a directory");
    assert_eq!(directory.kind(), std::io::ErrorKind::InvalidInput);
    let link = dir.path().join("link-entry");
    make_test_link(&link, &target);
    assert!(is_leaf_symlink(&link));
    assert!(read_regular_file_bounded(&link, 64).is_err());
    assert!(!is_leaf_symlink(&exact));
    assert!(!is_leaf_symlink(&dir.path().join("missing-entry")));
}
