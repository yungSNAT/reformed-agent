// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::net::TcpListener;
use std::path::Path;
use std::time::Duration;

async fn assert_startup_error(address: &str, expected: &str) {
    let sandbox = tempfile::tempdir().unwrap();
    assert_startup_error_in(sandbox.path(), sandbox.path(), address, expected).await;
}

async fn assert_startup_error_in(sandbox: &Path, folder: &Path, address: &str, expected: &str) {
    let managed = sandbox.join("managed");
    std::fs::create_dir(&managed).unwrap();
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_hermes-http"));
    command
        .env_clear()
        .env("HOME", sandbox)
        .env("USERPROFILE", sandbox)
        .env("HERMES_HOME", sandbox.join("hermes"))
        .env("HERMES_MANAGED_DIR", managed)
        .env("HERMES_HTTP_ADDR", address)
        .current_dir(folder)
        .kill_on_drop(true);
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env(
            "LLVM_PROFILE_FILE",
            std::env::current_dir().unwrap().join(profile),
        );
    }
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", system_root);
    }

    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .expect("HTTP startup timed out")
        .expect("run HTTP server");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains(expected), "{stderr}");
}

#[tokio::test]
async fn server_reports_a_port_that_is_already_bound() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let bind_error = TcpListener::bind(address).unwrap_err().to_string();
    assert_startup_error(&address.to_string(), &bind_error).await;
}

#[tokio::test]
async fn server_reports_an_invalid_listen_address() {
    assert_startup_error("not-a-socket-address", "invalid HERMES_HTTP_ADDR").await;
}

#[tokio::test]
async fn server_does_not_start_in_a_worktree_that_is_being_removed() {
    let sandbox = tempfile::tempdir().unwrap();
    let tree = sandbox.path().join("tree");
    let admin = sandbox.path().join("repo/.git/worktrees/tree");
    std::fs::create_dir(&tree).unwrap();
    std::fs::create_dir_all(&admin).unwrap();
    let gitfile = tree.join(".git");
    std::fs::write(&gitfile, format!("gitdir: {}\n", admin.display())).unwrap();
    std::fs::write(admin.join("gitdir"), format!("{}\n", gitfile.display())).unwrap();
    let mark = std::fs::File::create(admin.join("hermes-worktree")).unwrap();
    mark.try_lock().unwrap();
    let expected = "this worktree is being removed";
    assert_startup_error_in(sandbox.path(), &tree, "127.0.0.1:0", expected).await;
}
