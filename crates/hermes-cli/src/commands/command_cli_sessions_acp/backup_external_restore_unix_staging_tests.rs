use super::confined_fs::{ConfinedFsError, RestoredFileId, RestoredFileMeta};
use rustix::fs::{Mode, OFlags, CWD};
use std::ffi::OsStr;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use tempfile::tempdir;

fn open_dir_ro(path: &Path) -> std::os::fd::OwnedFd {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    rustix::fs::openat(CWD, path, flags, Mode::empty()).unwrap()
}

#[test]
fn s19_unix_rejects_nonprivate_stage_dir_before_reading_payload() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("s19");
    let nonprivate = dir.join("public-stage");
    std::fs::create_dir_all(&nonprivate).unwrap();
    std::fs::set_permissions(&nonprivate, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (parent_fd, stage_fd) = (open_dir_ro(&dir), open_dir_ro(&nonprivate));
    let mut payload = std::io::Cursor::new(b"secret-payload");
    let err = super::confined_fs::publish_in_opened_stage_dir(
        &stage_fd,
        OsStr::new("p-secret"),
        &parent_fd,
        OsStr::new("secret.txt"),
        &mut payload,
        RestoredFileMeta::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ConfinedFsError::Extract(_)));
    assert_eq!(
        payload.position(),
        0,
        "payload bytes must not be read into a non-private stage dir"
    );
    assert!(!dir.join("secret.txt").exists());
    assert!(!nonprivate.join("p-secret").exists());
}

#[test]
fn s20_unix_absent_leaf_collision_rejects_without_mutating_competing_symlink() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("s20");
    let private = dir.join("private-stage");
    std::fs::create_dir_all(&private).unwrap();
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();

    let outside = tmp.path().join("outside-untouched.txt");
    std::fs::write(&outside, b"outside-untouched").unwrap();
    let competing = dir.join("competing-link");
    std::os::unix::fs::symlink(&outside, &competing).unwrap();

    let staged = private.join("p-ok");
    std::fs::write(&staged, b"payload").unwrap();
    let st = std::fs::metadata(&staged).unwrap();
    let staged_id = RestoredFileId {
        volume: st.dev(),
        file_id: u128::from(st.ino()),
    };
    let (parent_fd, stage_fd) = (open_dir_ro(&dir), open_dir_ro(&private));
    let err = super::confined_fs::publish_verified_stage_entry(
        &stage_fd,
        OsStr::new("p-ok"),
        &parent_fd,
        OsStr::new("competing-link"),
        &staged_id,
        false,
    )
    .unwrap_err();
    assert!(matches!(err, ConfinedFsError::Extract(_)));
    assert!(std::fs::symlink_metadata(&competing)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::read_link(&competing).unwrap(), outside);
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "outside-untouched"
    );
}
