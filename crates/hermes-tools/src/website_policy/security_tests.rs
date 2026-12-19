use super::*;
use hermes_config::managed_gateway::test_lock;

#[test]
fn policy_loader_rejects_oversized_or_non_regular_config_and_shared_files() {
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

    let huge_shared = tmp.path().join("huge-blocklist.txt");
    std::fs::write(&huge_shared, vec![b'a'; io::MAX_POLICY_FILE_BYTES + 1])
        .expect("write huge shared");
    let dir_shared = tmp.path().join("dir-blocklist");
    std::fs::create_dir(&dir_shared).expect("mkdir shared");
    let cfg = tmp.path().join("config.yaml");
    std::fs::write(
        &cfg,
        format!(
            "security:\n  website_blocklist:\n    enabled: true\n    domains:\n      - kept.example\n    shared_files:\n      - {}\n      - {}\n",
            huge_shared.display(),
            dir_shared.display()
        ),
    )
    .expect("write cfg");
    let policy = load_website_blocklist(Some(&cfg)).expect("load skips bad shared files");
    assert!(policy.enabled);
    assert_eq!(
        policy.rules,
        vec![WebsiteBlockRule {
            pattern: "kept.example".into()
        }]
    );
}

#[cfg(unix)]
#[test]
fn policy_loader_refuses_symlink_config_and_skips_symlink_or_fifo_shared_file() {
    use std::os::unix::fs::symlink;
    let _env = test_lock::lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let real_cfg = tmp.path().join("real.yaml");
    std::fs::write(
        &real_cfg,
        "security:\n  website_blocklist:\n    enabled: true\n",
    )
    .expect("write real cfg");
    let link_cfg = tmp.path().join("link.yaml");
    symlink(&real_cfg, &link_cfg).expect("symlink cfg");
    assert!(load_website_blocklist(Some(&link_cfg)).is_err());

    let real_shared = tmp.path().join("real.txt");
    std::fs::write(&real_shared, "ignored.example\n").expect("write real shared");
    let link_shared = tmp.path().join("link.txt");
    symlink(&real_shared, &link_shared).expect("symlink shared");
    let fifo_shared = tmp.path().join("shared.fifo");
    let mkfifo_ok = std::process::Command::new("mkfifo")
        .arg(&fifo_shared)
        .status()
        .expect("mkfifo")
        .success();
    assert!(mkfifo_ok, "mkfifo failed");
    let cfg = tmp.path().join("policy.yaml");
    std::fs::write(
        &cfg,
        format!(
            "security:\n  website_blocklist:\n    enabled: true\n    shared_files:\n      - {}\n      - {}\n",
            link_shared.display(),
            fifo_shared.display()
        ),
    )
    .expect("write cfg");
    let policy = load_website_blocklist(Some(&cfg)).expect("skips symlink and fifo");
    assert!(policy.rules.is_empty());
}
