// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use tempfile::tempdir;

const ERROR_SHARING_VIOLATION: i32 = 32;

/// Yields `data`, running `hook` once before the first byte is staged.
struct HookReader<F: FnOnce()> {
    hook: Option<F>,
    data: &'static [u8],
}

impl<F: FnOnce()> Read for HookReader<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(hook) = self.hook.take() {
            hook();
        }
        self.data.read(buf)
    }
}

fn dacl_of(path: &Path) -> String {
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL)
        .open(path)
        .unwrap();
    acl::dacl_sddl(capture_existing_dacl(&file).unwrap().sd).unwrap()
}

fn only_temp_file(root: &Path) -> PathBuf {
    let temps: Vec<PathBuf> = std::fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains(".hermes-restore-"))
        .collect();
    assert_eq!(temps.len(), 1, "{temps:?}");
    temps.into_iter().next().unwrap()
}

fn write(root: &Path, rel: &str) -> Result<WrittenFileOutcome, ConfinedFsError> {
    write_confined_file(
        root,
        Path::new(rel),
        &mut &b"data"[..],
        RestoredFileMeta::default(),
    )
}

#[test]
fn relative_roots_directory_leaves_and_invalid_names_are_refused() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("dir")).unwrap();

    assert!(matches!(
        write(Path::new("relative"), "file.txt"),
        Err(ConfinedFsError::CreateDir(e)) if e.kind() == ErrorKind::InvalidInput
    ));
    let err = write(&root, "dir").unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("not a regular file")),
        "{err:?}"
    );
    let err = write(&root, "bad*name").unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("inspect existing leaf failed")),
        "{err:?}"
    );
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
}

#[test]
fn temp_creation_and_rename_failures_are_reported() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::write(root.join("plain.txt"), b"plain").unwrap();
    std::fs::create_dir(root.join("occupied")).unwrap();

    // A file handle cannot serve as the parent directory of a relative create.
    let not_dir = File::open(root.join("plain.txt")).unwrap();
    assert!(matches!(
        require_directory(&not_dir),
        Err(ConfinedFsError::CreateDir(err)) if err.kind() == ErrorKind::AlreadyExists
    ));
    let err = create_sibling_temp_file(&not_dir).unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("create temp file failed")),
        "{err:?}"
    );

    // A rename never replaces a directory.
    let parent = ensure_confined_dir(&root, Path::new("")).unwrap();
    let tmp_file = create_sibling_temp_file(&parent).unwrap();
    let err = rename_handle_in_same_dir(&parent, &tmp_file, OsStr::new("occupied")).unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("rename temp file failed")),
        "{err:?}"
    );
    // Nor does a rename for an absent leaf replace a file.
    let err = rename_handle_in_same_dir(&parent, &tmp_file, OsStr::new("plain.txt")).unwrap_err();
    mark_delete_on_close(&tmp_file).unwrap();
    drop(tmp_file);
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("rename temp file failed")),
        "{err:?}"
    );
    assert!(root.join("occupied").is_dir());
    assert_eq!(std::fs::read(root.join("plain.txt")).unwrap(), b"plain");
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
}

fn assert_restore_refused(root: &Path, mut reader: impl Read) {
    let meta = RestoredFileMeta::default();
    let err = write_confined_file(root, Path::new("new.txt"), &mut reader, meta).unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("rename temp file failed")),
        "{err:?}"
    );
}

fn check_changed_destination(replace: bool) {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let target = root.join("old.txt");
    let moved = root.join("moved.txt");
    std::fs::write(&target, b"original").unwrap();
    let mut reader = HookReader {
        hook: Some(|| {
            std::fs::rename(&target, &moved).unwrap();
            if replace {
                std::fs::write(&target, b"replacement").unwrap();
            }
        }),
        data: b"restored",
    };
    let meta = RestoredFileMeta::default();
    let err = write_confined_file(&root, Path::new("old.txt"), &mut reader, meta).unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("identity changed")),
        "{err:?}"
    );
    assert_eq!(std::fs::read(moved).unwrap(), b"original");
    if replace {
        assert_eq!(std::fs::read(target).unwrap(), b"replacement");
    } else {
        assert!(!target.exists());
    }
    assert_eq!(
        std::fs::read_dir(root).unwrap().count(),
        1 + usize::from(replace)
    );
}

#[test]
fn checked_leaf_cannot_be_moved_before_it_is_saved() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let parent = ensure_confined_dir(&root, Path::new("")).unwrap();
    let leaf = OsStr::new("original.txt");
    let target = root.join(leaf);
    std::fs::write(&target, b"original").unwrap();
    let checked = inspect_existing_leaf(&parent, leaf, true).unwrap().unwrap();
    let moved = root.join("moved.txt");
    let err = std::fs::rename(&target, &moved).unwrap_err();
    assert_eq!(err.raw_os_error(), Some(ERROR_SHARING_VIOLATION));
    drop(checked);
    std::fs::rename(&target, &moved).unwrap();
    assert_eq!(std::fs::read(moved).unwrap(), b"original");
}

#[test]
fn a_destination_replaced_after_the_final_check_is_preserved() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("nested");
    std::fs::create_dir(&root).unwrap();
    let parent = ensure_confined_dir(&root, Path::new("")).unwrap();
    let leaf = OsStr::new("old.txt");
    let target = root.join(leaf);
    std::fs::write(&target, b"original").unwrap();
    let staged = create_sibling_temp_file(&parent).unwrap();
    let original = inspect_existing_leaf(&parent, leaf, false)
        .unwrap()
        .unwrap();
    let saved = save_existing_leaf(&parent, leaf, &original, &staged).unwrap();
    assert_eq!(file_identity_from_handle(&saved.file).unwrap(), original.id);
    std::fs::write(&target, b"competitor").unwrap();
    let err = publish_staged(&parent, &staged, leaf, Some(&saved), &target).unwrap_err();
    let ConfinedFsError::Extract(err) = err else {
        panic!("expected a recovery path")
    };
    let recovery = root.join(saved.name);
    assert!(err.to_string().contains(&format!("{recovery:?}")));
    assert!(err.to_string().contains(&format!("{target:?}")));
    assert_eq!(std::fs::read(target).unwrap(), b"competitor");
    drop(saved.file);
    drop(staged);
    assert_eq!(std::fs::read(recovery).unwrap(), b"original");
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 2);
}

fn set_read_only(path: &Path) {
    let mut permissions = path.metadata().unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(path, permissions).unwrap();
}

#[test]
fn failed_publication_restores_the_original_name_and_read_only_attribute() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let parent = ensure_confined_dir(&root, Path::new("")).unwrap();
    let leaf = OsStr::new("old.txt");
    let target = root.join(leaf);
    std::fs::write(&target, b"original").unwrap();
    set_read_only(&target);
    let original = inspect_existing_leaf(&parent, leaf, false)
        .unwrap()
        .unwrap();
    let staged = create_sibling_temp_file(&parent).unwrap();
    let saved = save_existing_leaf(&parent, leaf, &original, &staged).unwrap();
    mark_delete_on_close(&staged).unwrap();
    drop(staged);
    // The inspection handle lacks DELETE access, so publishing it must fail.
    let err = publish_staged(&parent, &original.file, leaf, Some(&saved), &target).unwrap_err();
    assert!(
        matches!(err, ConfinedFsError::Extract(err) if err.to_string().contains("rename temp file failed"))
    );
    drop(saved);
    assert!(target.metadata().unwrap().permissions().readonly());
    assert_eq!(std::fs::read(target).unwrap(), b"original");
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
}

#[test]
fn cleanup_failure_reports_both_paths_and_keeps_the_published_file() {
    use std::io::Write;

    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let parent = ensure_confined_dir(&root, Path::new("")).unwrap();
    let target = root.join("old.txt");
    let recovery = root.join("saved.original");
    std::fs::write(&recovery, b"original").unwrap();
    // A read handle cannot mark the saved file for deletion.
    let saved = SavedLeaf {
        file: File::open(&recovery).unwrap(),
        name: "saved.original".to_string(),
    };
    let mut staged = create_sibling_temp_file(&parent).unwrap();
    staged.write_all(b"restored").unwrap();
    let err = publish_staged(
        &parent,
        &staged,
        OsStr::new("old.txt"),
        Some(&saved),
        &target,
    )
    .unwrap_err();
    let ConfinedFsError::Extract(err) = err else {
        panic!("expected a cleanup error")
    };
    assert!(err.to_string().contains(&format!("{recovery:?}")));
    assert!(err.to_string().contains(&format!("{target:?}")));
    drop(staged);
    assert_eq!(std::fs::read(target).unwrap(), b"restored");
    assert_eq!(std::fs::read(recovery).unwrap(), b"original");
}

#[test]
fn replacement_reports_the_original_identity_and_removes_the_saved_file() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let old = write(&root, "old.txt").unwrap();
    let new = write(&root, "old.txt").unwrap();
    assert_eq!(new.previous_id, Some(old.current_id.clone()));
    assert_ne!(new.current_id, old.current_id);
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
}

#[test]
fn staging_respects_permissions_tightened_during_the_read() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let target = root.join("old.txt");
    std::fs::write(&target, b"original").unwrap();
    let initial = dacl_of(&target);
    let mut updated = String::new();
    let mut reader = HookReader {
        hook: Some(|| {
            let handle = OpenOptions::new()
                .access_mode(READ_CONTROL | WRITE_DAC)
                .open(&target)
                .unwrap();
            restrict_to_owner(&handle).unwrap();
            updated = dacl_of(&target);
        }),
        data: b"restored",
    };
    write_confined_file(
        &root,
        Path::new("old.txt"),
        &mut reader,
        RestoredFileMeta::default(),
    )
    .unwrap();
    assert_ne!(initial, updated);
    assert_eq!(dacl_of(&target), updated);
    assert_eq!(std::fs::read(target).unwrap(), b"restored");
}

#[test]
fn read_only_destination_is_replaced_without_changing_its_other_hard_link() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (target, linked) = (root.join("old.txt"), root.join("linked.txt"));
    std::fs::write(&target, b"original").unwrap();
    std::fs::hard_link(&target, &linked).unwrap();
    set_read_only(&target);
    write(&root, "old.txt").unwrap();
    assert_eq!(std::fs::read(target).unwrap(), b"data");
    assert!(linked.metadata().unwrap().permissions().readonly());
    assert_eq!(std::fs::read(linked).unwrap(), b"original");
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 2);
}

#[test]
fn a_destination_replaced_during_staging_is_preserved() {
    check_changed_destination(true);
}

#[test]
fn a_destination_removed_during_staging_is_not_recreated() {
    check_changed_destination(false);
}

#[test]
fn a_leaf_that_appears_after_inspection_is_never_replaced() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let competitor = root.join("new.txt");
    let create_file = || std::fs::write(&competitor, b"competing").unwrap();
    assert_restore_refused(
        &root,
        HookReader {
            hook: Some(create_file),
            data: b"restored",
        },
    );
    assert_eq!(std::fs::read(&competitor).unwrap(), b"competing");
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
}

#[test]
fn a_symlink_that_appears_after_inspection_is_never_replaced() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (outside, competitor) = (root.join("outside.txt"), root.join("new.txt"));
    std::fs::write(&outside, b"outside").unwrap();
    let pending = root.join("pending");
    if let Err(err) = std::os::windows::fs::symlink_file(&outside, &pending) {
        if err.raw_os_error() == Some(1314) {
            eprintln!("Skipping the symlink fixture without the Windows symlink privilege");
            return;
        }
        panic!("creating fixture symlink: {err}");
    }
    let create_link = || std::fs::rename(&pending, &competitor).unwrap();
    assert_restore_refused(
        &root,
        HookReader {
            hook: Some(create_link),
            data: b"restored",
        },
    );
    assert!(std::fs::symlink_metadata(&competitor)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::canonicalize(&competitor).unwrap(), outside);
    assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 2);
}

#[test]
fn the_temp_file_is_owner_only_and_unshared_while_bytes_are_written() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::write(root.join("natural.txt"), b"natural").unwrap();
    let mut reader = HookReader {
        hook: Some(|| {
            let temp = only_temp_file(&root);
            let temp_dacl = dacl_of(&temp);
            assert!(
                matches!(temp_dacl.as_str(), "D:P(A;;FA;;;OW)" | "D:PAI(A;;FA;;;OW)"),
                "{temp_dacl}"
            );
            let err = File::open(&temp).unwrap_err();
            assert_eq!(err.raw_os_error(), Some(ERROR_SHARING_VIOLATION), "{err:?}");
        }),
        data: b"restored",
    };
    let meta = RestoredFileMeta::default();
    write_confined_file(&root, Path::new("new.txt"), &mut reader, meta).unwrap();

    // Published, the file has the DACL the directory gives any new file.
    assert_eq!(std::fs::read(root.join("new.txt")).unwrap(), b"restored");
    let (natural, restored) = (
        dacl_of(&root.join("natural.txt")),
        dacl_of(&root.join("new.txt")),
    );
    assert!(!restored.starts_with("D:P"), "{restored}");
    assert_eq!(
        acl::dacl_aces_portion(&restored),
        acl::dacl_aces_portion(&natural)
    );
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
}

#[test]
fn a_device_without_a_file_identity_does_not_get_a_synthetic_id() {
    let device = File::open(r"\\.\NUL").unwrap();
    assert!(matches!(
        file_identity_from_handle(&device),
        Err(ConfinedFsError::Extract(err)) if err.raw_os_error().is_some()
    ));
}

#[test]
fn file_index_fallback_identifies_files_stably() {
    let tmp = tempdir().unwrap();
    let (a, b) = (tmp.path().join("a.txt"), tmp.path().join("b.txt"));
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();

    let id_a = file_index_from_handle(&File::open(&a).unwrap()).unwrap();
    assert_eq!(
        id_a,
        file_index_from_handle(&File::open(&a).unwrap()).unwrap()
    );
    assert_ne!(
        id_a,
        file_index_from_handle(&File::open(&b).unwrap()).unwrap()
    );
}
