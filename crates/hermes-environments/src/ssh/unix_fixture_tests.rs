use std::path::Path;

use super::tests::{isolated_ssh_fixture, remote_shell_backend};
use super::{AgentError, SshBackend, TerminalBackend};

const REPORT_RESULTS_SSH: &str = r#"#!/bin/sh
pty=$1
for argument do command=$argument; done
case "$command" in
    *"cd '/fixture work' && nohup \"\$SHELL\" -c fixture-command >/dev/null 2>&1 &")
        [ "$pty" = '-t' ] || exit 80
        printf 'café and more'
        printf 'warning' >&2
        exit 3
        ;;
    *"nohup \"\$SHELL\" -c 'echo \"it'\\''s\"; echo done' >/dev/null 2>&1 &") ;;
    "sed -n '2,3p' docs/notes.txt") printf 'second\nthird\n' ;;
    "cat missing.txt") printf 'fixture path missing' >&2; exit 1 ;;
    "mkdir -p docs") : > "$HOME/fixture-directory" ;;
    "sh -c "*docs/notes.txt*)
        [ -f "$HOME/fixture-directory" ] || exit 82
        /bin/mkdir -p "$HOME/docs"
        cd "$HOME" && PATH=/usr/bin:/bin exec /bin/sh -c "$command"
        ;;
    "test -e docs/notes.txt") [ -f "$HOME/docs/notes.txt" ] ;;
    "test -e missing.txt") : > "$HOME/fixture-missing-check"; exit 1 ;;
    *) printf 'Unexpected arguments: %s\n' "$*" >&2; exit 81 ;;
esac
"#;

const SHELL_CHECK_SSH: &str = r#"#!/bin/sh
for argument do command=$argument; done
case $command in
    # An empty `SHELL` stands for an unset one: bash, as `/bin/sh`, sets that.
    *empty-shell*) SHELL= PATH=/usr/bin:/bin exec /bin/sh -c "$command" ;;
    *bad-shell*) SHELL=/nonexistent PATH=/usr/bin:/bin exec /bin/sh -c "$command" ;;
    *) SHELL=/bin/sh PATH=/usr/bin:/bin exec /bin/sh -c "$command" ;;
esac
"#;

async fn seed_file(base: &Path, rel: &str, data: &str) {
    tokio::fs::write(base.join(rel), data)
        .await
        .expect("seed fixture file");
}

async fn assert_read_eq(
    backend: &SshBackend,
    path: &str,
    offset: Option<u64>,
    limit: Option<u64>,
    expected: &str,
) {
    let actual = backend
        .read_file(path, offset, limit)
        .await
        .expect("read remote file");
    assert_eq!(actual, expected, "read mismatch for {path}");
}

async fn assert_shell_char_and_dash_paths(backend: &SshBackend, remote: &Path) {
    seed_file(remote, "notes(1).txt", "kept").await;
    seed_file(remote, "a;b", "").await;
    assert_read_eq(backend, "notes(1).txt", None, None, "kept").await;
    assert!(backend.file_exists("a;b").await.expect("exists a;b"));
    assert!(!backend
        .file_exists("a;touch pwned")
        .await
        .expect("exists injection"));

    seed_file(remote, "1,5p", "x").await;
    seed_file(remote, "-e1e touch pwned", "line\n").await;
    assert_read_eq(backend, "-e1e touch pwned", Some(0), Some(5), "line\n").await;

    seed_file(remote, "victim", "keep").await;
    tokio::fs::create_dir(remote.join("-e1w."))
        .await
        .expect("mkdir -e1w.");
    seed_file(remote, "-e1w./victim", "w\n").await;
    assert_read_eq(backend, "-e1w./victim", Some(0), Some(7), "w\n").await;
    assert_eq!(
        tokio::fs::read(remote.join("victim"))
            .await
            .expect("read victim"),
        b"keep"
    );
}

async fn assert_dash_workdir_and_offsets(backend: &SshBackend, remote: &Path) {
    seed_file(remote, "-", "dash").await;
    assert_read_eq(backend, "-", None, None, "dash").await;

    tokio::fs::create_dir(remote.join("-P"))
        .await
        .expect("mkdir -P");
    let output = backend
        .execute_command("pwd", None, Some("-P"), false, false)
        .await
        .expect("pwd -P");
    assert_eq!(output.stdout, format!("{}\n", remote.join("-P").display()));

    seed_file(remote, "lines.txt", "a\nb\nc\n").await;
    assert_read_eq(backend, "lines.txt", Some(1), None, "b\nc\n").await;
}

async fn assert_tilde_and_nul_paths(backend: &SshBackend, remote: &Path) {
    let home = remote.parent().expect("remote parent home");
    seed_file(home, "notes.txt", "home").await;
    tokio::fs::create_dir(home.join("project"))
        .await
        .expect("mkdir home project");
    assert_read_eq(backend, "~/notes.txt", None, None, "home").await;
    for (workdir, expected) in [
        ("~", home.to_path_buf()),
        ("~/project", home.join("project")),
    ] {
        let output = backend
            .execute_command("pwd", None, Some(workdir), false, false)
            .await
            .expect("pwd home workdir");
        assert_eq!(
            output.stdout,
            format!("{}\n", expected.display()),
            "{workdir}"
        );
    }

    tokio::fs::create_dir(remote.join("~user"))
        .await
        .expect("mkdir ~user");
    seed_file(remote, "~user/x", "literal").await;
    seed_file(remote, "a~b", "tilde").await;
    assert_read_eq(backend, "~user/x", None, None, "literal").await;
    assert_read_eq(backend, "a~b", None, None, "tilde").await;
    assert!(backend
        .read_file("a\0;touch pwned", None, None)
        .await
        .is_err());
    assert!(!tokio::fs::try_exists(remote.join("pwned"))
        .await
        .expect("check pwned absent"));
}

#[tokio::test]
async fn remote_paths_with_shell_characters_stay_one_argument() {
    let Some((backend, remote)) = remote_shell_backend(
        "ssh::unix_fixture_tests::remote_paths_with_shell_characters_stay_one_argument",
    )
    .await
    else {
        return;
    };
    assert_shell_char_and_dash_paths(&backend, &remote).await;
    assert_dash_workdir_and_offsets(&backend, &remote).await;
    assert_tilde_and_nul_paths(&backend, &remote).await;
}

async fn assert_reported_file_ops(backend: &SshBackend, directory: &Path) {
    assert_read_eq(
        backend,
        "docs/notes.txt",
        Some(1),
        Some(2),
        "second\nthird\n",
    )
    .await;
    let failure = backend
        .read_file("missing.txt", None, None)
        .await
        .expect_err("missing read fails");
    assert!(
        matches!(failure, AgentError::Io(message) if message == "Failed to read file 'missing.txt': fixture path missing")
    );
    backend
        .write_file("docs/notes.txt", "Night heron")
        .await
        .expect("write docs/notes.txt");
    assert_eq!(
        tokio::fs::read(directory.join("docs/notes.txt"))
            .await
            .expect("read written notes"),
        b"Night heron"
    );
    assert!(backend
        .file_exists("docs/notes.txt")
        .await
        .expect("notes exists"));
    assert!(!backend
        .file_exists("missing.txt")
        .await
        .expect("missing absent"));
    assert!(tokio::fs::metadata(directory.join("fixture-missing-check"))
        .await
        .expect("stat missing marker")
        .is_file());
}

#[tokio::test]
async fn ssh_backend_reports_command_and_file_results() {
    let Some(directory) = isolated_ssh_fixture(
        "ssh::unix_fixture_tests::ssh_backend_reports_command_and_file_results",
        REPORT_RESULTS_SSH,
    )
    .await
    else {
        return;
    };
    assert!(tokio::fs::metadata(directory.join("ssh"))
        .await
        .expect("stat ssh")
        .is_file());
    let backend = SshBackend::new("fixture.invalid".to_owned(), 22, None, None, 2, 4);
    let output = backend
        .execute_command("fixture-command", None, Some("/fixture work"), true, true)
        .await
        .expect("fixture command runs");
    assert_eq!(
        (
            output.exit_code,
            output.stdout.as_str(),
            output.stderr.as_str()
        ),
        (3, "caf", "warn")
    );
    let output = backend
        .execute_command("echo \"it's\"; echo done", None, None, true, false)
        .await
        .expect("quoted command runs");
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    assert_reported_file_ops(&backend, &directory).await;
}

#[tokio::test]
async fn background_launch_fails_when_the_remote_shell_cannot_run_it() {
    let Some(directory) = isolated_ssh_fixture(
        "ssh::unix_fixture_tests::background_launch_fails_when_the_remote_shell_cannot_run_it",
        SHELL_CHECK_SSH,
    )
    .await
    else {
        return;
    };
    let backend = SshBackend::new("fixture.invalid".to_owned(), 22, None, None, 5, 1 << 20);
    for marker in ["empty-shell", "bad-shell"] {
        let failure = backend
            .execute_command(&format!("touch {marker}"), None, None, true, false)
            .await
            .expect_err("broken shell fails");
        assert!(
            matches!(&failure, AgentError::Io(message) if message.starts_with("SSH background launch failed: ") && message.contains("$SHELL")),
            "{marker}: {failure}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !tokio::fs::try_exists(directory.join(marker))
                .await
                .expect("check marker absent"),
            "{marker} ran"
        );
    }

    let output = backend
        .execute_command("touch started", None, None, true, false)
        .await
        .expect("working shell starts");
    assert_eq!(output.exit_code, 0, "{}", output.stderr);
    for _ in 0..50 {
        if tokio::fs::try_exists(directory.join("started"))
            .await
            .expect("check started")
        {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the background job never ran");
}
