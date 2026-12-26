// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::fs;

#[path = "support/snapshot_fixtures.rs"]
mod fixtures;

use fixtures::*;

#[tokio::test]
async fn snapshot_rejects_duplicate_files_before_publishing() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);
    let archive = home.path().join("duplicate.tar.gz");
    let skills = home.path().join("skills");
    fs::create_dir_all(&skills).unwrap();
    let existing = skills.join("entry");
    fs::write(&existing, b"original").unwrap();
    build_tar_gz(&archive, |tar| {
        add_file(tar, b"skills/entry", b"first");
        add_file(tar, b"skills/entry", b"second");
    });
    assert_snapshot_err("import", Some(&archive), "Failed to extract archive").await;
    assert_eq!(fs::read(existing).unwrap(), b"original");
}

#[tokio::test]
async fn snapshot_import_rejects_traversal_sibling_and_malformed_paths() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), false);

    let bad_paths: &[&[u8]] = &[
        b"../.env",
        b"skills/../../.env",
        b"config.yaml",
        b".env",
        b"auth.json",
        b"/etc/passwd",
        b"/skills/abs.md",
        b"./skills/dot/SKILL.md",
        b"skills/./dot/SKILL.md",
        b"skills\\..\\escape.txt",
        b"skills/C:drive",
        b"skills/bad\x00nul",
        b"skills/bad\nctrl",
        b"skills/NUL",
        b"skills/COM1.txt",
        b"skills/trailing/",
        b"skills",
        b"skills/bad\xffutf8",
    ];
    for (idx, &raw_name) in bad_paths.iter().enumerate() {
        let archive = home.path().join(format!("bad-path-{idx}.tar.gz"));
        build_tar_gz(&archive, |tar| {
            add_file(tar, b"skills/innocent/SKILL.md", b"ok");
            add_file(tar, raw_name, b"pwn");
        });
        assert_snapshot_err("import", Some(&archive), "Failed to extract archive").await;
        assert!(!path_exists_raw(&home.path().join("skills")), "case {idx}");
        assert!(!path_exists_raw(&home.path().join("config.yaml")));
        assert!(!path_exists_raw(&home.path().join(".env")));
    }
}

#[tokio::test]
async fn snapshot_import_rejects_symlink_hardlink_special_and_archive_conflict() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), false);

    let cases: &[(&[u8], tar::EntryType, Option<&str>)] = &[
        (b"skills/sym", tar::EntryType::Symlink, Some("/etc/passwd")),
        (
            b"skills/hard",
            tar::EntryType::Link,
            Some("skills/innocent/SKILL.md"),
        ),
        (b"skills/pipe", tar::EntryType::Fifo, None),
        (b"skills/chr", tar::EntryType::Char, None),
    ];
    for (idx, &(name, kind, target)) in cases.iter().enumerate() {
        let archive = home.path().join(format!("special-{idx}.tar.gz"));
        build_tar_gz(&archive, |tar| {
            add_file(tar, b"skills/innocent/SKILL.md", b"ok");
            append_raw_entry(tar, name, kind, b"", target);
        });
        assert_snapshot_err("import", Some(&archive), "Failed to extract archive").await;
        assert!(!path_exists_raw(&home.path().join("skills")));
    }

    let conflict = home.path().join("conflict.tar.gz");
    build_tar_gz(&conflict, |tar| {
        add_file(tar, b"skills/clash", b"file");
        add_file(tar, b"skills/clash/sub.md", b"sub");
    });
    assert_snapshot_err("import", Some(&conflict), "Failed to extract archive").await;
}

#[tokio::test]
async fn snapshot_import_enforces_entry_and_decompression_bounds() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), false);

    let many = home.path().join("many.tar.gz");
    build_tar_gz(&many, |tar| {
        for idx in 0..2_001 {
            add_file(tar, format!("skills/f{idx}.txt").as_bytes(), b"");
        }
    });
    assert_snapshot_err("import", Some(&many), "Failed to extract archive").await;

    let big_entry = home.path().join("big-entry.tar.gz");
    build_tar_gz(&big_entry, |tar| {
        append_zero_file_entry(tar, b"skills/huge.bin", 10 * 1024 * 1024 + 1);
    });
    assert_snapshot_err("import", Some(&big_entry), "Failed to extract archive").await;

    let big_total = home.path().join("big-total.tar.gz");
    build_tar_gz(&big_total, |tar| {
        for idx in 0..7 {
            append_zero_file_entry(
                tar,
                format!("skills/p{idx}.bin").as_bytes(),
                10 * 1024 * 1024,
            );
        }
    });
    assert_snapshot_err("import", Some(&big_total), "Failed to extract archive").await;

    let bomb = home.path().join("gzip-bomb.tar.gz");
    write_longname_gzip_bomb(&bomb, 73 * 1024 * 1024);
    assert_snapshot_err("import", Some(&bomb), "Failed to extract archive").await;
    assert!(!path_exists_raw(&home.path().join("skills")));
}

#[tokio::test]
async fn snapshot_refuses_file_or_symlinked_skills_dir() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let outside = new_tempdir();
    let _env = EnvGuard::enter(home.path(), false);

    let archive = home.path().join("valid.tar.gz");
    build_tar_gz(&archive, |tar| {
        add_file(tar, b"skills/linked/SKILL.md", b"pwn")
    });
    let skills = home.path().join("skills");
    reset_skills_as_file(&skills, "not-a-dir");
    assert_snapshot_err(
        "export",
        Some(&home.path().join("o1.tar.gz")),
        "Failed to archive",
    )
    .await;
    assert_snapshot_err("import", Some(&archive), "Failed to create skills dir").await;

    replace_skills_with_link(&skills, outside.path());
    assert_snapshot_err(
        "export",
        Some(&home.path().join("o2.tar.gz")),
        "Failed to archive",
    )
    .await;
    assert_snapshot_err("import", Some(&archive), "Failed to create skills dir").await;
    assert!(!path_exists_raw(&outside.path().join("linked")));
}

#[tokio::test]
async fn snapshot_skips_nested_links_and_blocks_unsafe_destinations() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let outside = new_tempdir();
    let _env = EnvGuard::enter(home.path(), false);
    setup_nested_link_fixture(home.path(), outside.path());

    let exported = home.path().join("exported.tar.gz");
    run_snapshot(Some("export"), Some(path_str(&exported)))
        .await
        .expect("export skips nested links");
    let paths = list_tar_paths(&exported);
    assert!(
        paths.iter().any(|p| p == "skills/safe/SKILL.md"),
        "{paths:?}"
    );
    assert!(
        paths
            .iter()
            .all(|p| !p.contains("linked") && !p.contains("secret")),
        "{paths:?}"
    );

    let hit_link = home.path().join("hit-link.tar.gz");
    build_tar_gz(&hit_link, |tar| {
        append_raw_entry(tar, b"skills/linked/", tar::EntryType::Directory, b"", None);
        add_file(tar, b"skills/linked/pwn.md", b"pwn");
    });
    assert_snapshot_err("import", Some(&hit_link), "Failed to extract archive").await;
    assert!(!path_exists_raw(&outside.path().join("pwn.md")));

    let file_over_dir = home.path().join("file-over-dir.tar.gz");
    build_tar_gz(&file_over_dir, |tar| add_file(tar, b"skills/safe", b"x"));
    assert_snapshot_err("import", Some(&file_over_dir), "Failed to extract archive").await;

    let deep_out = home.path().join("deep.tar.gz");
    create_deep_nested_skills(&home.path().join("skills"), 34);
    assert_snapshot_err("export", Some(&deep_out), "Failed to archive").await;
    assert!(!path_exists_raw(&deep_out));
}
