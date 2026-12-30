// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::fs;
use std::path::Path;

use super::command;

#[tokio::test]
async fn import_asks_only_when_it_replaces_files() {
    let sandbox = tempfile::tempdir().expect("create sandbox");
    let root = sandbox.path();
    let home = root.join("hermes");
    let config = home.join("config.yaml");
    fs::create_dir(&home).expect("create home");
    fs::write(&config, "model: archived\n").expect("write archived configuration");
    command(root, &["backup", "backup.tar.gz"], 0).await;
    fs::write(&config, "model: live\n").expect("write live configuration");

    let refused = command(root, &["import", "backup.tar.gz"], 1).await;
    assert!(refused.contains("before it replaced anything"), "{refused}");
    assert_eq!(
        fs::read_to_string(&config).expect("read unchanged configuration"),
        "model: live\n"
    );

    let forced = command(root, &["import", "backup.tar.gz", "--force"], 0).await;
    assert!(forced.contains("before-import-"), "{forced}");
    assert_eq!(
        fs::read_to_string(&config).expect("read imported configuration"),
        "model: archived\n"
    );

    fs::remove_dir_all(&home).expect("remove test home");
    fs::create_dir(&home).expect("recreate empty home");
    fs::write(home.join(".env"), "").expect("create empty settings file");
    let added = command(root, &["import", "backup.tar.gz"], 0).await;
    assert!(!added.contains("before-import"), "{added}");
    assert_eq!(
        fs::read_to_string(&config).expect("read restored configuration"),
        "model: archived\n"
    );
}

#[tokio::test]
async fn the_command_an_import_prints_puts_the_files_back_in_the_same_home() {
    let sandbox = tempfile::tempdir().expect("create sandbox");
    let root = sandbox.path();
    let (default, other) = (root.join("hermes"), root.join("other"));
    let write = |home: &Path, text: &str| {
        fs::write(home.join("config.yaml"), text).expect("write test configuration")
    };
    let read = |home: &Path| {
        fs::read_to_string(home.join("config.yaml")).expect("read test configuration")
    };
    fs::create_dir(&default).expect("create default home");
    fs::create_dir(&other).expect("create other home");
    write(&default, "model: archived\n");
    command(root, &["backup", "backup.tar.gz"], 0).await;
    write(&default, "model: default\n");
    write(&other, "model: live\n");

    let other_home = other.to_str().expect("test path is UTF-8");
    let import = ["--config-dir", other_home, "import", "backup.tar.gz", "-y"];
    let told = command(root, &import, 0).await;
    assert_eq!(read(&other), "model: archived\n");

    let printed = told
        .lines()
        .find_map(|line| line.strip_prefix("  reformed "))
        .expect("a command that puts the files back");
    let args: Vec<&str> = printed
        .split(' ')
        .map(|word| word.trim_matches(['"', '\'']))
        .collect();
    command(root, &args, 0).await;
    assert_eq!(read(&other), "model: live\n");
    assert_eq!(read(&default), "model: default\n");
}
