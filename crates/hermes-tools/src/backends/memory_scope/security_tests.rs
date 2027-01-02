// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

struct FailingReader;

impl Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("simulated read failure"))
    }
}

#[test]
fn bounded_read_helpers_enforce_cap_utf8_and_error_propagation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let file = tmp.path().join("note.txt");
    std::fs::write(&file, "hello").expect("write note");
    assert_eq!(
        read_regular_string_nofollow_bounded(&file, 5)
            .expect("exact limit")
            .as_deref(),
        Some("hello")
    );
    let over =
        read_regular_string_nofollow_bounded(&file, 4).expect_err("oversized read must fail");
    assert!(over.to_string().contains("maximum allowed size"), "{over}");

    let folder = read_regular_string_nofollow_bounded(tmp.path(), 16)
        .expect_err("a folder must be refused before it is opened");
    assert!(
        folder.to_string().contains("Path is not a regular file"),
        "{folder}"
    );

    let bad_utf8 = tmp.path().join("bad.bin");
    std::fs::write(&bad_utf8, [0xffu8, 0xfeu8]).expect("write bad utf8");
    assert!(read_regular_string_nofollow_bounded(&bad_utf8, 16).is_err());

    let io_fail =
        read_bounded_bytes(FailingReader, &file, 16).expect_err("reader error must propagate");
    assert!(io_fail.to_string().contains("simulated read failure"));
    assert!(
        map_open_error(&file, std::io::Error::from(std::io::ErrorKind::NotFound))
            .expect("not found")
            .is_none()
    );
    assert!(map_open_error(
        &file,
        std::io::Error::from(std::io::ErrorKind::PermissionDenied)
    )
    .is_err());

    let invalid_err = read_regular_file_nofollow(Path::new("bad\0name"))
        .expect_err("embedded nul path must fail metadata inspection");
    assert!(invalid_err.to_string().contains("Failed to inspect"));
}

#[cfg(windows)]
#[test]
fn windows_junction_is_refused_as_symlink() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let target = tmp.path().join("target_dir");
    std::fs::create_dir(&target).expect("mkdir target");
    let junction = tmp.path().join("junction_link");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&target)
        .status()
        .expect("mklink");
    assert!(status.success(), "mklink /J failed: {status}");
    let err = read_regular_file_nofollow(&junction).expect_err("junction must be refused");
    assert!(err.to_string().contains("symlink"), "{err}");
    let _ = std::fs::remove_dir(&junction);
}

#[test]
fn provenance_key_uses_256_bit_csprng_and_rejects_corrupt_or_oversized_files() {
    let dir_a = tempfile::tempdir().expect("dir_a");
    let dir_b = tempfile::tempdir().expect("dir_b");
    let key_a = ProvenanceKey::load_or_create(dir_a.path()).expect("key_a");
    let key_b = ProvenanceKey::load_or_create(dir_b.path()).expect("key_b");
    let raw_a = std::fs::read(dir_a.path().join(PROVENANCE_KEY_FILE)).expect("raw_a");
    assert_eq!(raw_a.len(), 32);
    assert_ne!(raw_a, [0u8; 32]);
    assert_ne!(key_a.key_id(), key_b.key_id());
    let reload_a = ProvenanceKey::load_or_create(dir_a.path()).expect("reload_a");
    assert_eq!(reload_a.key_id(), key_a.key_id());
    assert_eq!(
        reload_a.hmac_sha256_hex(b"probe"),
        key_a.hmac_sha256_hex(b"probe")
    );

    let short_dir = tempfile::tempdir().expect("short_dir");
    let short_path = short_dir.path().join(PROVENANCE_KEY_FILE);
    std::fs::write(&short_path, b"too-short").expect("write short");
    let short_err = ProvenanceKey::load_or_create(short_dir.path())
        .err()
        .expect("corrupt length must fail");
    assert!(short_err.to_string().contains("Corrupt provenance key"));
    assert!(
        short_err.to_string().contains("delete or move it"),
        "{short_err}"
    );
    assert_eq!(std::fs::read(&short_path).expect("preserved"), b"too-short");

    let huge_dir = tempfile::tempdir().expect("huge_dir");
    let huge_path = huge_dir.path().join(PROVENANCE_KEY_FILE);
    std::fs::write(&huge_path, vec![0x5au8; 65]).expect("write huge");
    let huge_err = ProvenanceKey::load_or_create(huge_dir.path())
        .err()
        .expect("oversized key must fail");
    assert!(huge_err.to_string().contains("maximum allowed size"));
    assert_eq!(std::fs::read(&huge_path).expect("preserved").len(), 65);
}

#[cfg(unix)]
#[test]
fn provenance_key_preserves_key_on_permission_denied_and_rejects_symlink() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let tmp = tempfile::tempdir().expect("tempdir");
    let created = ProvenanceKey::load_or_create(tmp.path()).expect("create key");
    let key_path = tmp.path().join(PROVENANCE_KEY_FILE);
    let original = std::fs::read(&key_path).expect("read original key");

    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o000)).expect("chmod 000");
    let err = ProvenanceKey::load_or_create(tmp.path())
        .err()
        .expect("unreadable key must fail");
    assert!(err.to_string().contains("Failed to open"), "{err}");
    std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).expect("chmod 600");
    assert_eq!(
        std::fs::read(&key_path).expect("read preserved key"),
        original
    );
    let reloaded = ProvenanceKey::load_or_create(tmp.path()).expect("reload key");
    assert_eq!(reloaded.key_id(), created.key_id());

    let link_dir = tempfile::tempdir().expect("link dir");
    let outside = tmp.path().join("outside.key");
    std::fs::write(&outside, [0x42u8; 32]).expect("write outside");
    symlink(&outside, link_dir.path().join(PROVENANCE_KEY_FILE)).expect("symlink key");
    let sym_err = ProvenanceKey::load_or_create(link_dir.path())
        .err()
        .expect("symlinked key must fail");
    assert!(sym_err.to_string().contains("symlink"), "{sym_err}");
    assert_eq!(std::fs::read(&outside).expect("outside"), [0x42u8; 32]);
}

#[test]
fn provenance_key_creation_is_serialised_across_threads() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().to_path_buf();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let dir = dir.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            ProvenanceKey::load_or_create(&dir).map(|key| key.key_id().to_owned())
        }));
    }
    let ids = handles
        .into_iter()
        .map(|handle| handle.join().expect("key thread").expect("key"))
        .collect::<Vec<_>>();
    assert!(
        ids.iter().all(|id| id == &ids[0]),
        "concurrent key creation returned different keys: {ids:?}"
    );
    let reloaded = ProvenanceKey::load_or_create(&dir).expect("reload key");
    assert_eq!(reloaded.key_id(), ids[0]);
}
