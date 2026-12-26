// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Tests for snapshot manifest size, SHA-256 digest and SQLite header integrity checks.

use std::collections::VecDeque;

use super::tests::{created_id, read_row, sqlite_with_row, write};
use super::*;
use tempfile::tempdir;

#[test]
fn restore_refuses_empty_truncated_and_different_size_snapshot_databases() {
    let tmp = tempdir().unwrap();
    let home = &fs::canonicalize(tmp.path()).unwrap();
    write(&home.join("config.yaml"), "model: original\n");
    drop(sqlite_with_row(&home.join("sessions.db"), "live-data"));
    let id = created_id(&snapshot(home, &["create"]));
    let snap = home.join(SNAPSHOTS).join(&id);
    let manifest = read_manifest(&snap).unwrap();
    assert_eq!(manifest.hashes.len(), 2);
    assert!(manifest
        .hashes
        .values()
        .all(|h| integrity::is_valid_sha256_hex(h)));

    write(&home.join("config.yaml"), "model: live\n");
    let live = Connection::open(home.join("sessions.db")).unwrap();
    live.execute("UPDATE t SET v = 'current'", []).unwrap();
    drop(live);

    // 1. Truncating a snapshot database to 0 bytes is rejected before modifying home.
    let saved_db = fs::read(snap.join("sessions.db")).unwrap();
    fs::write(snap.join("sessions.db"), b"").unwrap();
    let err = restore(home, &id).unwrap_err();
    assert!(
        err.contains("is not a sound database") && err.contains("empty or truncated"),
        "{err}"
    );
    assert_eq!(read_row(&home.join("sessions.db")), "current");

    // 2. Forging manifest size to 0 and clearing hashes still rejects a 0-byte .db.
    let mut forged = manifest.clone();
    forged.files.insert("sessions.db".to_string(), 0);
    forged.hashes.clear();
    fs::write(snap.join(MANIFEST), serde_json::to_vec(&forged).unwrap()).unwrap();
    let err = restore(home, &id).unwrap_err();
    assert!(
        err.contains("is not a sound database") && err.contains("empty or truncated"),
        "{err}"
    );
    assert_eq!(read_row(&home.join("sessions.db")), "current");

    // 3. Restoring original snapshot bytes succeeds.
    fs::write(snap.join("sessions.db"), &saved_db).unwrap();
    fs::write(snap.join(MANIFEST), serde_json::to_vec(&manifest).unwrap()).unwrap();
    assert!(restore(home, &id).is_ok());
    assert_eq!(read_row(&home.join("sessions.db")), "live-data");
}

#[test]
fn restore_refuses_swapped_valid_sqlite_databases_by_size_and_digest() {
    let tmp = tempdir().unwrap();
    let home = &fs::canonicalize(tmp.path()).unwrap();
    drop(sqlite_with_row(&home.join("sessions.db"), "original!"));
    let id = created_id(&snapshot(home, &["create"]));
    let snap = home.join(SNAPSHOTS).join(&id);
    let manifest = read_manifest(&snap).unwrap();
    let saved_len = fs::metadata(snap.join("sessions.db")).unwrap().len();

    let live = Connection::open(home.join("sessions.db")).unwrap();
    live.execute("UPDATE t SET v = 'current!!'", []).unwrap();
    drop(live);

    // Same-size different valid SQLite DB fails SHA-256 digest check.
    let other_dir = tempdir().unwrap();
    drop(sqlite_with_row(
        &other_dir.path().join("other.db"),
        "swapped!!",
    ));
    let clean = other_dir.path().join("clean.db");
    copy_one(&other_dir.path().join("other.db"), &clean, true).unwrap();
    let swapped_bytes = fs::read(&clean).unwrap();
    assert_eq!(swapped_bytes.len() as u64, saved_len);
    fs::write(snap.join("sessions.db"), &swapped_bytes).unwrap();
    assert!(restore(home, &id)
        .unwrap_err()
        .contains("SHA-256 digest mismatch"));
    assert_eq!(read_row(&home.join("sessions.db")), "current!!");

    // Different-size valid SQLite DB fails legacy size check even when hashes are absent.
    let bigger_raw = other_dir.path().join("bigger.db");
    let conn = sqlite_with_row(&bigger_raw, "bigger");
    conn.execute_batch("CREATE TABLE t2(a TEXT); CREATE TABLE t3(b TEXT);")
        .unwrap();
    drop(conn);
    let bigger_clean = other_dir.path().join("bigger_clean.db");
    copy_one(&bigger_raw, &bigger_clean, true).unwrap();
    let mut legacy = manifest;
    legacy.hashes.clear();
    fs::write(snap.join(MANIFEST), serde_json::to_vec(&legacy).unwrap()).unwrap();
    fs::write(snap.join("sessions.db"), fs::read(&bigger_clean).unwrap()).unwrap();
    assert!(restore(home, &id).unwrap_err().contains("size mismatch"));
    assert_eq!(read_row(&home.join("sessions.db")), "current!!");
}

#[test]
fn restore_refuses_tampered_manifest_hashes_and_plain_file_size_drift() {
    let tmp = tempdir().unwrap();
    let home = &fs::canonicalize(tmp.path()).unwrap();
    write(&home.join("config.yaml"), "model: before\n");
    write(&home.join("todos.json"), "[]");
    let id = created_id(&snapshot(home, &["create"]));
    let snap = home.join(SNAPSHOTS).join(&id);
    let original_manifest = read_manifest(&snap).unwrap();
    write(&home.join("config.yaml"), "model: live\n");

    let mut missing = original_manifest.clone();
    missing.hashes.remove("config.yaml");
    fs::write(snap.join(MANIFEST), serde_json::to_vec(&missing).unwrap()).unwrap();
    assert!(restore(home, &id)
        .unwrap_err()
        .contains("missing SHA-256 digest in manifest"));

    let mut invalid = original_manifest.clone();
    invalid
        .hashes
        .insert("config.yaml".to_string(), "Z".repeat(64));
    fs::write(snap.join(MANIFEST), serde_json::to_vec(&invalid).unwrap()).unwrap();
    assert!(restore(home, &id)
        .unwrap_err()
        .contains("invalid SHA-256 digest in manifest"));

    let mut legacy = original_manifest.clone();
    legacy.hashes.clear();
    fs::write(snap.join(MANIFEST), serde_json::to_vec(&legacy).unwrap()).unwrap();
    write(&snap.join("config.yaml"), "model: short");
    assert!(restore(home, &id).unwrap_err().contains("size mismatch"));
    assert_eq!(
        fs::read_to_string(home.join("config.yaml")).unwrap(),
        "model: live\n"
    );

    write(&snap.join("config.yaml"), "model: before\n");
    assert!(restore(home, &id).is_ok());

    fs::write(
        snap.join(MANIFEST),
        serde_json::to_vec(&original_manifest).unwrap(),
    )
    .unwrap();
    write(&snap.join("config.yaml"), "model: TAMPER\n");
    assert!(restore(home, &id)
        .unwrap_err()
        .contains("SHA-256 digest mismatch"));
}

#[test]
fn integrity_helpers_reject_bad_headers_and_digests() {
    let tmp = tempdir().unwrap();
    let short = tmp.path().join("short.db");
    fs::write(&short, [0_u8; 99]).unwrap();
    assert!(integrity::verify_sqlite_file_header(&short)
        .unwrap_err()
        .contains("empty or truncated"));

    let bad_magic = tmp.path().join("bad_magic.db");
    fs::write(&bad_magic, [b'X'; 100]).unwrap();
    assert!(integrity::verify_sqlite_file_header(&bad_magic)
        .unwrap_err()
        .contains("missing SQLite database header"));

    let mut good_magic = [0_u8; 100];
    good_magic[..16].copy_from_slice(b"SQLite format 3\0");
    let valid_hdr = tmp.path().join("good_hdr.db");
    fs::write(&valid_hdr, good_magic).unwrap();
    assert!(integrity::verify_sqlite_file_header(&valid_hdr).is_ok());

    assert!(integrity::verify_sqlite_file_header(&tmp.path().join("missing.db")).is_err());
    assert!(integrity::verify_file_integrity(&tmp.path().join("missing.txt"), 0, None).is_err());

    assert!(integrity::is_valid_sha256_hex(
        &"0123456789abcdef".repeat(4)
    ));
    assert!(!integrity::is_valid_sha256_hex(&"a".repeat(63)));
    assert!(!integrity::is_valid_sha256_hex(&"a".repeat(65)));
    assert!(!integrity::is_valid_sha256_hex(&format!(
        "A{}",
        "0".repeat(63)
    )));
    assert!(!integrity::is_valid_sha256_hex(&format!(
        "g{}",
        "0".repeat(63)
    )));
}

#[test]
fn integrity_staging_and_no_follow_guards() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("src.txt");
    fs::write(&src, b"hello").unwrap();
    let wrong_size = tmp.path().join("staged_size.txt");
    assert!(integrity::copy_and_verify_staged(&src, &wrong_size, 4, None).is_err());
    assert!(!wrong_size.exists());

    let wrong_hash = tmp.path().join("staged_hash.txt");
    assert!(
        integrity::copy_and_verify_staged(&src, &wrong_hash, 5, Some(&"0".repeat(64))).is_err()
    );
    assert!(!wrong_hash.exists());

    let ok_dst = tmp.path().join("staged_ok.txt");
    let streamed = integrity::sha256_file(&src).unwrap();
    assert_eq!(streamed.size, 5);
    assert_eq!(
        streamed.sha256,
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
    assert!(integrity::copy_and_verify_staged(&src, &ok_dst, 5, Some(&streamed.sha256)).is_ok());
    assert_eq!(fs::read(&ok_dst).unwrap(), b"hello");

    let sub = tmp.path().join("subdir");
    fs::create_dir(&sub).unwrap();
    assert!(integrity::open_regular_no_follow(&sub).is_err());
    assert!(integrity::verify_file_integrity(&sub, 0, None)
        .unwrap_err()
        .contains("cannot open snapshot file"));

    #[cfg(unix)]
    {
        let link = tmp.path().join("link.txt");
        std::os::unix::fs::symlink(&src, &link).unwrap();
        assert!(integrity::open_regular_no_follow(&link).is_err());
    }
}

#[test]
fn stage_revalidates_database_soundness_on_the_staged_copy() {
    let tmp = tempdir().unwrap();
    let bogus_db = tmp.path().join("bogus.db");
    fs::write(&bogus_db, [b'X'; 100]).unwrap();
    let streamed = integrity::sha256_file(&bogus_db).unwrap();
    let item = put_back::RestoreItem {
        rel: "sessions.db".to_string(),
        shown: "sessions.db".to_string(),
        src: bogus_db,
        dst: tmp.path().join("home/sessions.db"),
        is_db: true,
        expected_size: streamed.size,
        expected_hash: Some(streamed.sha256),
    };
    let err = put_back::stage(&[item], &tmp.path().join("staging")).unwrap_err();
    assert!(
        err.contains("could not be staged") && err.contains("missing SQLite database header"),
        "{err}"
    );
}

struct ScriptedReader {
    steps: VecDeque<io::Result<Vec<u8>>>,
}

impl io::Read for ScriptedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.steps.pop_front() {
            None => Ok(0),
            Some(Ok(chunk)) => {
                let n = chunk.len().min(buf.len());
                buf[..n].copy_from_slice(&chunk[..n]);
                Ok(n)
            }
            Some(Err(err)) => Err(err),
        }
    }
}

#[test]
fn integrity_readers_retry_interrupted_and_surface_io_errors() {
    let tmp = tempdir().unwrap();
    let src = tmp.path().join("src.txt");
    fs::write(&src, b"hello").unwrap();
    let expected_sha = integrity::sha256_file(&src).unwrap().sha256;

    // Multi-chunk streaming with an Interrupted retry accumulates total size and SHA-256.
    let mut intr_stream = ScriptedReader {
        steps: VecDeque::from([
            Err(io::Error::new(io::ErrorKind::Interrupted, "retry")),
            Ok(b"hel".to_vec()),
            Ok(b"lo".to_vec()),
        ]),
    };
    let mut copied = Vec::new();
    let streamed = integrity::copy_stream_with_sha256(&mut intr_stream, &mut copied).unwrap();
    assert_eq!(
        (streamed.size, copied.as_slice(), streamed.sha256),
        (5, b"hello".as_slice(), expected_sha)
    );

    let mut err_stream = ScriptedReader {
        steps: VecDeque::from([Err(io::Error::other("disk boom"))]),
    };
    assert!(integrity::copy_stream_with_sha256(&mut err_stream, &mut Vec::new()).is_err());

    let mut good_magic = [0_u8; 100];
    good_magic[..16].copy_from_slice(b"SQLite format 3\0");
    let mut intr_hdr = ScriptedReader {
        steps: VecDeque::from([
            Err(io::Error::new(io::ErrorKind::Interrupted, "retry")),
            Ok(good_magic[..16].to_vec()),
            Ok(good_magic[16..].to_vec()),
        ]),
    };
    assert!(integrity::verify_sqlite_header_reader(&mut intr_hdr).is_ok());

    let mut err_hdr = ScriptedReader {
        steps: VecDeque::from([Err(io::Error::other("io fail"))]),
    };
    assert!(integrity::verify_sqlite_header_reader(&mut err_hdr)
        .unwrap_err()
        .contains("cannot read database header"));

    let mut err_hash = ScriptedReader {
        steps: VecDeque::from([Err(io::Error::other("hash io fail"))]),
    };
    assert!(
        integrity::verify_reader_integrity(&mut err_hash, 5, 5, Some(&"0".repeat(64)))
            .unwrap_err()
            .contains("cannot hash snapshot file")
    );
}

#[test]
fn snapshot_metadata_and_restore_reject_missing_src_or_directory_dst() {
    let tmp = tempdir().unwrap();
    let home = &fs::canonicalize(tmp.path()).unwrap();
    write(&home.join("config.yaml"), "model: v1\n");

    let unlabelled = created_id(&snapshot(home, &["create"]));
    assert_eq!(
        read_manifest(&home.join(SNAPSHOTS).join(&unlabelled))
            .unwrap()
            .label,
        None
    );

    let labelled = created_id(&snapshot(home, &["create", "before"]));
    let snap = home.join(SNAPSHOTS).join(&labelled);
    assert_eq!(
        read_manifest(&snap).unwrap().label.as_deref(),
        Some("before")
    );

    // Replacing destination file with a directory is refused before writing.
    fs::remove_file(home.join("config.yaml")).unwrap();
    fs::create_dir(home.join("config.yaml")).unwrap();
    assert!(restore(home, &labelled)
        .unwrap_err()
        .contains("is missing from the snapshot or is not a file in the home"));
    fs::remove_dir(home.join("config.yaml")).unwrap();

    // Removing a file listed in the manifest from the snapshot is also refused.
    fs::remove_file(snap.join("config.yaml")).unwrap();
    assert!(restore(home, &labelled)
        .unwrap_err()
        .contains("is missing from the snapshot or is not a file in the home"));
}
