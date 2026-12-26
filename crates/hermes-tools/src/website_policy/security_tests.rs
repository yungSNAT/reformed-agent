// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use hermes_config::managed_gateway::test_lock;

fn blocklist_config(dir: &Path, shared: &[&Path]) -> std::path::PathBuf {
    let cfg = dir.join("policy.yaml");
    let entries: String = shared
        .iter()
        .map(|p| format!("      - {}\n", p.display()))
        .collect();
    std::fs::write(
        &cfg,
        format!(
            "security:\n  website_blocklist:\n    enabled: true\n    domains:\n      - kept.example\n    shared_files:\n{entries}"
        ),
    )
    .expect("write cfg");
    cfg
}

#[test]
fn policy_loader_rejects_oversized_or_non_regular_config() {
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().expect("tempdir");

    let big_cfg = tmp.path().join("huge.yaml");
    std::fs::write(&big_cfg, vec![b' '; io::MAX_POLICY_FILE_BYTES + 1]).expect("write big cfg");
    let cfg_err =
        load_website_blocklist(Some(&big_cfg)).expect_err("oversized config YAML must fail");
    assert!(cfg_err.to_string().contains("Failed to read config YAML"));

    let dir_cfg = tmp.path().join("dir.yaml");
    std::fs::create_dir(&dir_cfg).expect("mkdir cfg");
    assert!(load_website_blocklist(Some(&dir_cfg)).is_err());
}

#[test]
fn oversized_or_non_regular_shared_list_fails_the_policy_closed() {
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().expect("tempdir");

    // A list exactly at the cap still loads.
    let at_cap = tmp.path().join("at-cap.txt");
    let mut body = b"capped.example\n".to_vec();
    body.resize(io::MAX_SHARED_LIST_BYTES, b' ');
    std::fs::write(&at_cap, body).expect("write at-cap list");
    let policy = load_website_blocklist(Some(&blocklist_config(tmp.path(), &[at_cap.as_path()])))
        .expect("list at the cap loads");
    assert!(policy.rules.contains(&WebsiteBlockRule {
        pattern: "capped.example".into()
    }));

    let huge = tmp.path().join("huge-blocklist.txt");
    std::fs::File::create(&huge)
        .and_then(|f| f.set_len(io::MAX_SHARED_LIST_BYTES as u64 + 1))
        .expect("size huge list");
    let err = load_website_access_policy(Some(&blocklist_config(tmp.path(), &[huge.as_path()])))
        .expect_err("oversized shared list must fail");
    assert!(err.to_string().contains("website_blocklist.shared_files"));

    let dir_shared = tmp.path().join("dir-blocklist");
    std::fs::create_dir(&dir_shared).expect("mkdir shared");
    assert!(
        load_website_blocklist(Some(&blocklist_config(tmp.path(), &[dir_shared.as_path()])))
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn symlinked_config_and_shared_list_apply_their_rules() {
    use std::os::unix::fs::symlink;
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().expect("tempdir");

    let real_shared = tmp.path().join("real.txt");
    std::fs::write(&real_shared, "linked.example\n").expect("write real shared");
    let link_shared = tmp.path().join("link.txt");
    symlink(&real_shared, &link_shared).expect("symlink shared");

    let real_cfg = blocklist_config(tmp.path(), &[link_shared.as_path()]);
    let link_cfg = tmp.path().join("config.yaml");
    symlink(&real_cfg, &link_cfg).expect("symlink cfg");

    let policy = load_website_access_policy(Some(&link_cfg)).expect("linked config loads");
    let blocked = check_website_access_policy("https://kept.example/", &policy)
        .expect("config domain blocks");
    assert_eq!(blocked.rule, "kept.example");
    let blocked = check_website_access_policy("https://linked.example/", &policy)
        .expect("linked shared list domain blocks");
    assert_eq!(blocked.rule, "linked.example");
}

#[cfg(unix)]
#[test]
fn fifo_shared_list_fails_the_policy_closed() {
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let fifo_shared = tmp.path().join("shared.fifo");
    let mkfifo_ok = std::process::Command::new("mkfifo")
        .arg(&fifo_shared)
        .status()
        .expect("mkfifo")
        .success();
    assert!(mkfifo_ok, "mkfifo failed");
    assert!(load_website_blocklist(Some(&blocklist_config(
        tmp.path(),
        &[fifo_shared.as_path()]
    )))
    .is_err());
}
