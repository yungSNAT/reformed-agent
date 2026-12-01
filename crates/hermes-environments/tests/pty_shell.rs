//! PTY mode runs its command under `sh -c`, as standard mode does, whatever
//! `$SHELL` is (fish rejects POSIX `x=1`), and reports the command's exit
//! status. This file changes `SHELL`, so it holds one test.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;

use hermes_core::TerminalBackend;
use hermes_environments::LocalBackend;

const PROBE: &str = r#"x=1; echo "x=$x shell=[$SHELL]"; exit 3"#;

fn probe_line(stdout: &str) -> &str {
    stdout
        .lines()
        .map(str::trim_end)
        .find(|line| line.starts_with("x=1 "))
        .unwrap_or_else(|| panic!("no probe line in {stdout:?}"))
}

struct ShellGuard(Option<std::ffi::OsString>);

impl Drop for ShellGuard {
    fn drop(&mut self) {
        match &self.0 {
            Some(shell) => std::env::set_var("SHELL", shell),
            None => std::env::remove_var("SHELL"),
        }
    }
}

#[tokio::test]
async fn pty_commands_run_under_sh_and_keep_their_exit_status() {
    let dir = tempfile::tempdir().unwrap();
    // Stands in for fish as the login shell, so the test needs no fish.
    let fish = dir.path().join("fish");
    std::fs::write(
        &fish,
        "#!/bin/sh\necho \"fish: Unsupported use of '='\" >&2\nexit 127\n",
    )
    .unwrap();
    std::fs::set_permissions(&fish, std::fs::Permissions::from_mode(0o755)).unwrap();
    let backend = LocalBackend::new_with_shell_init(120, 1_048_576, Vec::new(), false, Vec::new());
    let _restore_shell = ShellGuard(std::env::var_os("SHELL"));

    for shell in [Some(fish.as_os_str()), None] {
        match shell {
            Some(shell) => std::env::set_var("SHELL", shell),
            None => std::env::remove_var("SHELL"),
        }
        let standard = backend
            .execute_command(PROBE, Some(30), None, false, false)
            .await
            .unwrap();
        assert_eq!(standard.exit_code, 3, "{standard:?}");
        let expected = probe_line(&standard.stdout);

        let pty = backend
            .execute_command(PROBE, Some(30), None, false, true)
            .await
            .unwrap();
        assert_eq!(pty.exit_code, 3, "SHELL={shell:?}: {pty:?}");
        assert_eq!(probe_line(&pty.stdout), expected, "SHELL={shell:?}");

        let with_stdin = backend
            .execute_command_with_stdin(PROBE, Some(30), None, false, true, Some("\n"))
            .await
            .unwrap();
        assert_eq!(with_stdin.exit_code, 3, "SHELL={shell:?}: {with_stdin:?}");
        assert_eq!(probe_line(&with_stdin.stdout), expected, "SHELL={shell:?}");

        let started = backend
            .execute_command(PROBE, Some(30), None, true, true)
            .await
            .unwrap();
        let started: serde_json::Value = serde_json::from_str(&started.stdout).unwrap();
        let waited = backend
            .wait_process(started["session_id"].as_str().unwrap(), Some(30))
            .await
            .unwrap();
        assert_eq!(waited["exit_code"], 3, "SHELL={shell:?}: {waited}");
        assert_eq!(
            probe_line(waited["output"].as_str().unwrap()),
            expected,
            "SHELL={shell:?}"
        );
    }
}
