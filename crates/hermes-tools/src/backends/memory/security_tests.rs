// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[test]
fn read_file_sync_rejects_oversized_and_non_regular_files() {
    let temp = tempfile::tempdir().expect("tempdir");
    let backend = FileMemoryBackend::with_dir(temp.path().to_path_buf());
    let oversized = temp.path().join("MEMORY.md");
    std::fs::write(&oversized, vec![b'a'; 2 * 1024 * 1024]).unwrap();
    assert_eq!(
        backend.read_file_sync(&oversized).unwrap().len(),
        2 * 1024 * 1024
    );
    std::fs::write(&oversized, vec![b'a'; io::MAX_MEMORY_FILE_BYTES + 1]).expect("write big");
    let err = backend
        .read_file_sync(&oversized)
        .expect_err("oversized memory file must fail");
    assert!(err.to_string().contains("maximum allowed size"), "{err}");

    let dir_mem = temp.path().join("USER.md");
    std::fs::create_dir(&dir_mem).expect("mkdir");
    let dir_err = backend
        .read_file_sync(&dir_mem)
        .expect_err("directory memory file must fail");
    assert!(dir_err.to_string().contains("Failed to read"), "{dir_err}");
}

#[test]
fn drift_backup_refuses_non_regular_target_and_non_dir_parent() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mem_path = temp.path().join("MEMORY.md");

    let dir_bak = temp.path().join("MEMORY.md.bak.dir");
    std::fs::create_dir(&dir_bak).expect("mkdir bak");
    let dir_err = io::write_drift_backup_sync(&mem_path, &dir_bak, "drift")
        .expect_err("directory backup target must fail");
    assert!(dir_err.to_string().contains("failed to save backup"));

    let file_parent = temp.path().join("not-a-dir");
    std::fs::write(&file_parent, "x").expect("write file parent");
    let parent_err =
        io::write_drift_backup_sync(&mem_path, &file_parent.join("MEMORY.md.bak.1"), "drift")
            .expect_err("non-dir parent must fail");
    assert!(parent_err.to_string().contains("not a directory"));

    let protected = dirs::home_dir()
        .expect("home dir")
        .join(".ssh")
        .join("authorized_keys");
    let link_err = io::check_memory_link_target(&mem_path, &protected)
        .expect_err("protected link target must be denied");
    assert!(link_err.to_string().contains("Write denied"), "{link_err}");
}

#[cfg(unix)]
#[test]
fn drift_backup_refuses_symlink_and_writes_owner_only_permissions() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let temp = tempfile::tempdir().expect("tempdir");
    let mem_path = temp.path().join("MEMORY.md");
    let outside = temp.path().join("outside.txt");
    std::fs::write(&outside, "keep").expect("write outside");

    let link_bak = temp.path().join("MEMORY.md.bak.link");
    symlink(&outside, &link_bak).expect("symlink bak");
    let err = io::write_drift_backup_sync(&mem_path, &link_bak, "drift")
        .expect_err("symlinked backup must fail");
    assert!(err.to_string().contains("symlink"), "{err}");
    assert_eq!(std::fs::read_to_string(&outside).expect("outside"), "keep");

    let real_memories = temp.path().join("real-memories");
    std::fs::create_dir(&real_memories).expect("mkdir real memories");
    let linked_memories = temp.path().join("memories");
    symlink(&real_memories, &linked_memories).expect("symlink memories");
    io::write_drift_backup_sync(
        &linked_memories.join("MEMORY.md"),
        &linked_memories.join("MEMORY.md.bak.1"),
        "linked drift",
    )
    .expect("backup through a linked memories folder");
    assert_eq!(
        std::fs::read_to_string(real_memories.join("MEMORY.md.bak.1")).expect("read bak"),
        "linked drift"
    );

    let owner_bak = temp.path().join("MEMORY.md.bak.ok");
    io::write_drift_backup_sync(&mem_path, &owner_bak, "private drift")
        .expect("write owner-only backup");
    let mode = std::fs::metadata(&owner_bak)
        .expect("stat bak")
        .permissions()
        .mode();
    assert_eq!(mode & 0o700, 0o600);
    assert_eq!(mode & 0o077, 0);
    assert_eq!(
        std::fs::read_to_string(&owner_bak).expect("read bak"),
        "private drift"
    );

    let ro_dir = temp.path().join("ro");
    std::fs::create_dir(&ro_dir).expect("mkdir ro");
    std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o500)).expect("ro");
    assert!(io::write_drift_backup_sync(&mem_path, &ro_dir.join("bak"), "drift").is_err());
    std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o700)).expect("rw");
}
