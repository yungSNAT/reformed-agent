use super::*;

#[test]
fn test_ssh_args_construction() {
    let backend = SshBackend::new(
        "example.com".to_string(),
        22,
        Some("user".to_string()),
        Some("/home/user/.ssh/id_rsa".to_string()),
        120,
        1_048_576,
    );

    let args = backend.build_ssh_args();
    assert!(args.contains(&"-i".to_string()));
    assert!(args.contains(&"/home/user/.ssh/id_rsa".to_string()));
    assert!(args.contains(&"user@example.com".to_string()));
    // `--` keeps a host that begins with `-` from being read as an option.
    assert_eq!(args[args.len() - 2..], ["--", "user@example.com"]);
    // A changed host key of a type already recorded is refused; a host or key type never seen is trusted.
    let checking: Vec<_> = args
        .iter()
        .filter(|arg| arg.starts_with("StrictHostKeyChecking="))
        .collect();
    assert_eq!(checking, ["StrictHostKeyChecking=accept-new"]);
}

#[test]
fn test_ssh_args_custom_port() {
    let backend = SshBackend::new("example.com".to_string(), 2222, None, None, 120, 1_048_576);

    let args = backend.build_ssh_args();
    assert!(args.contains(&"-p".to_string()));
    assert!(args.contains(&"2222".to_string()));
    assert!(args.contains(&"example.com".to_string()));
}

#[cfg(unix)]
pub(super) fn unix_permissions(mode: u32) -> std::fs::Permissions {
    use std::os::unix::fs::PermissionsExt;
    std::fs::Permissions::from_mode(mode)
}

#[cfg(unix)]
async fn prepare_ssh_fixture_dir(ssh_script: &str) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().expect("fixture tempdir");
    let fixture = tokio::fs::canonicalize(root.path())
        .await
        .expect("canonicalize fixture");
    let ssh = fixture.join("ssh");
    tokio::fs::write(&ssh, ssh_script)
        .await
        .expect("write ssh fixture");
    tokio::fs::set_permissions(&ssh, unix_permissions(0o700))
        .await
        .expect("chmod ssh fixture");
    (root, fixture)
}

/// Re-runs libtest `test` in a child whose cleared environment has `HOME`,
/// `PATH` and the working directory set to a temporary folder holding
/// `ssh_script` as `ssh`. Returns `None` in the parent once the child has
/// passed, and the folder in the child.
#[cfg(unix)]
pub(super) async fn isolated_ssh_fixture(test: &str, ssh_script: &str) -> Option<PathBuf> {
    use std::time::Duration;

    const CHILD: &str = "HERMES_SSH_BACKEND_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let directory = std::env::current_dir().expect("child current_dir");
        assert_eq!(
            std::env::var_os("PATH").as_deref(),
            Some(directory.as_os_str())
        );
        return Some(directory);
    }
    let (_root, fixture) = prepare_ssh_fixture_dir(ssh_script).await;
    let exe = std::env::current_exe().expect("current_exe"); // nosemgrep: rust.lang.security.current-exe.current-exe
    let mut child = TokioCommand::new(exe);
    child
        .env_clear()
        .env("HOME", &fixture)
        .env("PATH", &fixture)
        .env(CHILD, "1")
        .current_dir(&fixture)
        .kill_on_drop(true)
        .args(["--exact", test, "--color", "never"]);
    if let Some(path) = std::env::var_os("LLVM_PROFILE_FILE") {
        let abs = std::path::absolute(path).expect("absolute LLVM_PROFILE_FILE");
        child.env("LLVM_PROFILE_FILE", abs);
    }
    let output = tokio::time::timeout(Duration::from_secs(12), child.output())
        .await
        .expect("isolated SSH fixture deadline")
        .expect("run isolated child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed; 0 failed"),
        "isolated SSH fixture exited {}\n{stdout}\n{stderr}",
        output.status
    );
    None
}

/// An `ssh` that runs the remote command with a real `/bin/sh` in
/// `$HOME/remote`, as sshd hands it to a POSIX login shell, with `SHELL`
/// set to that shell, as sshd sets it.
#[cfg(unix)]
pub(super) const REMOTE_SHELL_SSH: &str = r#"#!/bin/sh
for argument do command=$argument; done
case $command in
    *early-exit.txt*) exit 0 ;;
    *stalled.txt*) /bin/sleep 2; : > "$HOME/survived"; exit 0 ;;
esac
cd "$HOME/remote" || exit 90
case $command in
    # Only the first 3 bytes arrive, as when the connection drops.
    *cut-short.txt*)
        /usr/bin/head -c 3 | SHELL=/bin/sh PATH=/usr/bin:/bin /bin/sh -c "$command"
        exit
        ;;
esac
SHELL=/bin/sh PATH=/usr/bin:/bin exec /bin/sh -c "$command"
"#;

#[cfg(unix)]
pub(super) async fn remote_shell_backend(test: &str) -> Option<(SshBackend, PathBuf)> {
    let remote = isolated_ssh_fixture(test, REMOTE_SHELL_SSH)
        .await?
        .join("remote");
    tokio::fs::create_dir(&remote)
        .await
        .expect("create remote dir");
    let backend = SshBackend::new("fixture.invalid".to_owned(), 22, None, None, 5, 1 << 20);
    Some((backend, remote))
}

#[cfg(unix)]
async fn assert_write_io_err(backend: &SshBackend, path: &str, content: &str, expected: &str) {
    let failure = backend
        .write_file(path, content)
        .await
        .expect_err("write_file must fail");
    assert!(
        matches!(&failure, AgentError::Io(message) if message.starts_with(expected)),
        "{path}: expected prefix {expected:?}, got {failure}"
    );
}

#[cfg(unix)]
async fn assert_write_file_round_trips(backend: &SshBackend, remote: &Path) {
    for (path, content) in [
        ("apostrophe.txt", "it's"),
        ("marker.txt", "x\nHERMES_EOF\ntouch pwned"),
        ("empty.txt", ""),
        ("newline.txt", "line\n"),
        ("dir (1);x/it's & more.txt", "nested"),
        ("-d/option.txt", "not an option"),
    ] {
        backend
            .write_file(path, content)
            .await
            .expect("write_file succeeds");
        assert_eq!(
            tokio::fs::read(remote.join(path))
                .await
                .expect("read written remote file"),
            content.as_bytes()
        );
    }
    assert!(!tokio::fs::try_exists(remote.join("pwned"))
        .await
        .expect("check pwned absent"));
}

#[cfg(unix)]
async fn assert_write_file_parent_and_occupied_errors(backend: &SshBackend, remote: &Path) {
    tokio::fs::write(remote.join("blocker"), "")
        .await
        .expect("seed blocker file");
    assert_write_io_err(
        backend,
        "blocker/x.txt",
        "x",
        "Failed to create parent directory 'blocker': ",
    )
    .await;
    assert_write_io_err(
        backend,
        "a\0b/c.txt",
        "x",
        "Failed to create parent dir via SSH: ",
    )
    .await;

    tokio::fs::create_dir(remote.join("occupied"))
        .await
        .expect("create occupied dir");
    assert_write_io_err(
        backend,
        "occupied",
        "x",
        "Failed to write file 'occupied': ",
    )
    .await;
    assert!(tokio::fs::metadata(remote.join("occupied"))
        .await
        .expect("stat occupied")
        .is_dir());
}

#[cfg(unix)]
async fn list_tmp_entries(remote: &Path) -> Vec<String> {
    let mut entries = tokio::fs::read_dir(remote).await.expect("read remote dir");
    let mut left = Vec::new();
    while let Some(entry) = entries.next_entry().await.expect("next remote entry") {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".hermes-tmp.") {
            left.push(name);
        }
    }
    left
}

#[cfg(unix)]
async fn assert_write_file_partial_transfer_and_mode(backend: &SshBackend, remote: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let failure = backend
        .write_file("early-exit.txt", &"x".repeat(4 << 20))
        .await
        .expect_err("early exit fails");
    assert!(
        matches!(&failure, AgentError::Io(message) if message.starts_with("Failed to write file via SSH: ") && message.contains("Broken pipe")),
        "{failure}"
    );

    tokio::fs::write(remote.join("cut-short.txt"), "old")
        .await
        .expect("seed cut-short");
    assert_write_io_err(
        backend,
        "cut-short.txt",
        "new content",
        "Failed to write file 'cut-short.txt': only part of the content arrived",
    )
    .await;
    assert_eq!(
        tokio::fs::read(remote.join("cut-short.txt"))
            .await
            .expect("read preserved cut-short"),
        b"old"
    );
    assert!(list_tmp_entries(remote).await.is_empty());

    let script = remote.join("script.sh");
    tokio::fs::write(&script, "old").await.expect("seed script");
    tokio::fs::set_permissions(&script, unix_permissions(0o751))
        .await
        .expect("chmod script");
    backend
        .write_file("script.sh", "new")
        .await
        .expect("replace script");
    assert_eq!(tokio::fs::read(&script).await.expect("read script"), b"new");
    let mode = tokio::fs::metadata(&script)
        .await
        .expect("stat script")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o751);
}

#[cfg(unix)]
async fn assert_write_file_and_exists_timeout(remote: &Path) {
    let impatient = SshBackend::new("fixture.invalid".to_owned(), 22, None, None, 1, 1 << 20);
    let failure = impatient
        .write_file("stalled.txt", "x")
        .await
        .expect_err("stalled write times out");
    assert!(
        matches!(&failure, AgentError::Timeout(message) if message == "SSH write_file timed out after 1 seconds"),
        "{failure}"
    );
    let failure = impatient
        .file_exists("stalled.txt")
        .await
        .expect_err("stalled file_exists times out");
    assert!(
        matches!(&failure, AgentError::Timeout(message) if message == "SSH file_exists timed out after 1 seconds"),
        "{failure}"
    );
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert!(!tokio::fs::try_exists(remote.join("../survived"))
        .await
        .expect("check survived absent"));
}

#[cfg(unix)]
#[tokio::test]
async fn write_file_sends_content_byte_for_byte() {
    let Some((backend, remote)) =
        remote_shell_backend("ssh::tests::write_file_sends_content_byte_for_byte").await
    else {
        return;
    };
    assert_write_file_round_trips(&backend, &remote).await;
    assert_write_file_parent_and_occupied_errors(&backend, &remote).await;
    assert_write_file_partial_transfer_and_mode(&backend, &remote).await;
    assert_write_file_and_exists_timeout(&remote).await;
}

#[cfg(unix)]
#[tokio::test]
async fn background_command_discards_output_under_posix_sh() {
    let Some((backend, remote)) =
        remote_shell_backend("ssh::tests::background_command_discards_output_under_posix_sh").await
    else {
        return;
    };
    for cmd in [
        "sh -c 'echo leaked; echo leaked >&2'",
        "sleep 100; echo done",
        "echo ran > ran.txt",
    ] {
        let output = backend
            .execute_command(cmd, None, None, true, false)
            .await
            .expect("background execute succeeds");
        assert_eq!(
            (
                output.exit_code,
                output.stdout.as_str(),
                output.stderr.as_str()
            ),
            (0, "", "")
        );
    }

    let ran = remote.join("ran.txt");
    let mut content = String::new();
    for _ in 0..50 {
        content = tokio::fs::read_to_string(&ran).await.unwrap_or_default();
        if content == "ran\n" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(
        content,
        "ran\n",
        "the background command did not write {} within 5 s",
        ran.display()
    );
}
