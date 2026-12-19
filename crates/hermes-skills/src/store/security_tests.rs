//! Focused security regression tests for `FileSkillStore`.

use tempfile::tempdir;
use tokio::fs;

use super::{FileSkillStore, SkillError, SkillStore};

#[tokio::test]
async fn oversized_skill_file_fails_load_and_list_cleanly() {
    let root = tempdir().expect("tempdir");
    let store = FileSkillStore::new(root.path().to_path_buf());
    let skill_dir = root.path().join("giant");
    fs::create_dir_all(&skill_dir).await.expect("create dir");
    let header = b"---\nname: giant\n---\n";
    let mut bytes = Vec::with_capacity(crate::store::MAX_SKILL_META_BYTES + header.len() + 1);
    bytes.extend_from_slice(header);
    bytes.resize(crate::store::MAX_SKILL_META_BYTES + 1, b'x');
    fs::write(skill_dir.join("SKILL.md"), bytes)
        .await
        .expect("write giant skill");

    assert!(matches!(
        store.load("giant").await,
        Err(SkillError::Io(msg)) if msg.contains("maximum size")
    ));
    assert!(matches!(
        store.list().await,
        Err(SkillError::Io(msg)) if msg.contains("maximum size")
    ));
}

#[tokio::test]
async fn run_blocking_io_reports_worker_panic_as_io_error() {
    let err = super::run_blocking_io::<(), _>("worker failed", || panic!("boom"))
        .await
        .expect_err("panic must map to SkillError::Io");
    assert!(matches!(err, SkillError::Io(msg) if msg.contains("worker failed")));
}

#[cfg(windows)]
#[tokio::test]
async fn save_and_contained_check_refuse_windows_junction_skill_file() {
    let root = tempdir().expect("root tempdir");
    let outside = tempdir().expect("outside tempdir");
    let skill_dir = root.path().join("junction-skill");
    fs::create_dir_all(&skill_dir).await.expect("create dir");
    let link = skill_dir.join("SKILL.md");
    let status = std::process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(&link)
        .arg(outside.path())
        .stdout(std::process::Stdio::null())
        .status()
        .expect("mklink /J");
    assert!(status.success(), "mklink /J failed");

    let store = FileSkillStore::new(root.path().to_path_buf());
    let skill = hermes_core::types::Skill {
        name: "junction-skill".to_string(),
        content: "should not overwrite".to_string(),
        category: None,
        description: None,
    };
    assert!(matches!(
        store.save(&skill).await,
        Err(SkillError::GuardViolation(msg)) if msg.contains("symlink")
    ));
    let canonical_root = fs::canonicalize(root.path()).await.expect("canonical root");
    assert_eq!(
        super::contained_skill_file(&skill_dir, &canonical_root)
            .await
            .expect("contained check"),
        None
    );
}

#[cfg(unix)]
async fn assert_save_refuses_symlink(target: &std::path::Path, name: &str, content: &str) {
    let root = tempdir().expect("root tempdir");
    let skill_dir = root.path().join(name);
    fs::create_dir_all(&skill_dir).await.expect("create dir");
    std::os::unix::fs::symlink(target, skill_dir.join("SKILL.md")).expect("symlink");

    let store = FileSkillStore::new(root.path().to_path_buf());
    let skill = hermes_core::types::Skill {
        name: name.to_string(),
        content: content.to_string(),
        category: None,
        description: None,
    };

    assert!(matches!(
        store.save(&skill).await,
        Err(SkillError::GuardViolation(msg)) if msg.contains("symlink")
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn save_refuses_existing_symlink_skill_file_and_keeps_target() {
    let outside = tempdir().expect("outside tempdir");
    let target = outside.path().join("target.txt");
    fs::write(&target, "original").await.expect("write target");

    assert_save_refuses_symlink(&target, "linked", "overwrite").await;
    assert_eq!(
        fs::read_to_string(&target).await.expect("read target"),
        "original"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn save_refuses_dangling_symlink_skill_file_without_creating_target() {
    let outside = tempdir().expect("outside tempdir");
    let target = outside.path().join("missing-target.txt");

    assert_save_refuses_symlink(&target, "dangling", "should not create").await;
    assert!(!target.exists());
}
