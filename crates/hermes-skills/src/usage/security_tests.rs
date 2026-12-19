//! Focused security regression tests for skill usage and lockfile confinement.

use std::fs;

use tempfile::tempdir;

use super::hub_installed_names;
use crate::store::read_regular_file_bounded_no_follow;

#[test]
fn hub_installed_names_ignores_traversal_and_absolute_install_paths() {
    let root = tempdir().expect("tempdir");
    let skills = root.path().join("skills");
    let outside = root.path().join("outside");
    fs::create_dir_all(skills.join(".hub")).expect("create hub dir");
    fs::create_dir_all(&outside).expect("create outside dir");
    fs::write(
        outside.join("SKILL.md"),
        "---\nname: escaped-skill\n---\n# outside\n",
    )
    .expect("write outside skill");
    let abs = outside.to_string_lossy().replace('\\', "/");
    let lock_json =
        format!(r#"{{"installed":[{{"install_path":"../outside"}},{{"install_path":"{abs}"}}]}}"#);
    fs::write(skills.join(".hub").join("lock.json"), lock_json).expect("write lock.json");

    let names = hub_installed_names(&skills);
    assert!(!names.contains("outside"));
    assert!(!names.contains("escaped-skill"));
}

#[test]
fn bounded_reader_rejects_oversized_and_directory_paths() {
    let dir = tempdir().expect("tempdir");
    let big = dir.path().join("big.md");
    fs::write(&big, vec![b'a'; 65]).expect("write big file");
    assert!(read_regular_file_bounded_no_follow(&big, 64).is_err());
    assert!(read_regular_file_bounded_no_follow(dir.path(), 64).is_err());
    let ok = dir.path().join("ok.md");
    fs::write(&ok, b"ok").expect("write ok file");
    assert_eq!(
        read_regular_file_bounded_no_follow(&ok, 64).expect("read ok file"),
        "ok"
    );
}

#[cfg(unix)]
#[test]
fn bounded_reader_rejects_symlink() {
    let dir = tempdir().expect("tempdir");
    let target = dir.path().join("target.md");
    let link = dir.path().join("link.md");
    fs::write(&target, b"secret").expect("write target");
    std::os::unix::fs::symlink(&target, &link).expect("create symlink");
    assert!(read_regular_file_bounded_no_follow(&link, 64).is_err());
}
