use std::fs;

use super::{
    read_and_fingerprint_skill_dir, read_and_fingerprint_skill_under_root, AdmissionError,
    MAX_SKILL_DIR_COUNT, MAX_SKILL_DIR_DEPTH, MAX_SKILL_TOTAL_ENTRIES,
};
use crate::guard::MAX_SINGLE_SKILL_FILE_BYTES;

#[test]
fn enforces_exact_depth_dir_count_total_entries_and_case_insensitive_git_rejection() {
    // Case-insensitive .GIT rejection.
    let git_dir = tempfile::tempdir().unwrap();
    fs::write(git_dir.path().join("SKILL.md"), "# ok\n").unwrap();
    fs::create_dir(git_dir.path().join(".GIT")).unwrap();
    assert!(matches!(
        read_and_fingerprint_skill_dir(git_dir.path()),
        Err(AdmissionError::UnsafeFile(_))
    ));

    // Exact depth limit (16) passes; depth limit + 1 (17) fails.
    let depth_ok = tempfile::tempdir().unwrap();
    let mut cur = depth_ok.path().to_path_buf();
    for i in 0..MAX_SKILL_DIR_DEPTH {
        cur = cur.join(format!("d{i}"));
    }
    fs::create_dir_all(&cur).unwrap();
    fs::write(cur.join("SKILL.md"), "# ok\n").unwrap();
    assert!(read_and_fingerprint_skill_dir(depth_ok.path()).is_ok());

    let too_deep = cur.join("d_extra");
    fs::create_dir(&too_deep).unwrap();
    assert!(matches!(
        read_and_fingerprint_skill_dir(depth_ok.path()),
        Err(AdmissionError::BudgetExceeded(_))
    ));

    // Exact dir count limit (64) passes; limit + 1 (65) fails.
    let dirs_ok = tempfile::tempdir().unwrap();
    fs::write(dirs_ok.path().join("SKILL.md"), "# ok\n").unwrap();
    for i in 0..MAX_SKILL_DIR_COUNT {
        fs::create_dir(dirs_ok.path().join(format!("sub{i:03}"))).unwrap();
    }
    assert!(read_and_fingerprint_skill_dir(dirs_ok.path()).is_ok());
    fs::create_dir(dirs_ok.path().join("sub_overflow")).unwrap();
    assert!(matches!(
        read_and_fingerprint_skill_dir(dirs_ok.path()),
        Err(AdmissionError::BudgetExceeded(_))
    ));

    // Total entries limit + 1 (257) fails during enumeration (before unbounded allocation).
    let entries_over = tempfile::tempdir().unwrap();
    for i in 0..=MAX_SKILL_TOTAL_ENTRIES {
        fs::write(entries_over.path().join(format!("f{i:03}.txt")), "x").unwrap();
    }
    assert!(matches!(
        read_and_fingerprint_skill_dir(entries_over.path()),
        Err(AdmissionError::BudgetExceeded(_))
    ));

    // Oversized file rejected by bounded read.
    let big_dir = tempfile::tempdir().unwrap();
    fs::write(
        big_dir.path().join("SKILL.md"),
        vec![b'a'; MAX_SINGLE_SKILL_FILE_BYTES + 1],
    )
    .unwrap();
    assert!(matches!(
        read_and_fingerprint_skill_dir(big_dir.path()),
        Err(AdmissionError::BudgetExceeded(_))
    ));

    // Anchored traversal under root succeeds for clean nested skill.
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("cat").join("demo")).unwrap();
    fs::write(
        root.path().join("cat").join("demo").join("SKILL.md"),
        "# ok\n",
    )
    .unwrap();
    let anchored =
        read_and_fingerprint_skill_under_root(root.path(), &["cat", "demo"]).expect("anchored");
    assert_eq!(anchored.file_bytes("SKILL.md"), Some(&b"# ok\n"[..]));
    assert_eq!(anchored.files().len(), 1);

    // Empty skill directory rejected.
    let empty_dir = tempfile::tempdir().unwrap();
    assert!(matches!(
        read_and_fingerprint_skill_dir(empty_dir.path()),
        Err(AdmissionError::InvalidInput(_))
    ));

    // Unsafe relative segments are rejected before any platform traversal.
    for bad_seg in [
        "", ".", "..", "/etc", "a/b", "a\\b", "C:foo", "x\0y", ".GIT", "con", "com1", "lpt1",
    ] {
        assert!(
            matches!(
                read_and_fingerprint_skill_under_root(root.path(), &[bad_seg]),
                Err(AdmissionError::UnsafeFile(_))
            ),
            "must reject segment {bad_seg:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn unix_anchored_traversal_rejects_symlinked_skill_or_category_ancestor() {
    use std::os::unix::fs::symlink;

    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("skills");
    let outside = base.path().join("outside");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("SKILL.md"), "# escaped\n").unwrap();

    symlink(&outside, root.join("linked")).unwrap();
    assert!(matches!(
        read_and_fingerprint_skill_under_root(&root, &["linked"]),
        Err(AdmissionError::UnsafeFile(_))
    ));
}

#[cfg(windows)]
#[test]
fn windows_handle_anchored_traversal_rejects_junction_reparse_point() {
    use std::process::Command;

    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("skills");
    let outside = base.path().join("outside");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("SKILL.md"), "# escaped\n").unwrap();

    let junction = root.join("linked");
    let status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junction.to_string_lossy(),
            &outside.to_string_lossy(),
        ])
        .status()
        .expect("mklink /J");
    assert!(status.success(), "mklink /J failed");

    assert!(matches!(
        read_and_fingerprint_skill_under_root(&root, &["linked"]),
        Err(AdmissionError::UnsafeFile(_))
    ));

    // Case-insensitive lookup matches normal Windows filesystem semantics and canonicalize_skill_id.
    fs::create_dir_all(root.join("MixedCase")).unwrap();
    fs::write(root.join("MixedCase").join("SKILL.md"), "# ok\n").unwrap();
    let ci_bundle =
        read_and_fingerprint_skill_under_root(&root, &["mixedcase"]).expect("case-insensitive");
    assert_eq!(ci_bundle.file_bytes("SKILL.md"), Some(&b"# ok\n"[..]));
}
