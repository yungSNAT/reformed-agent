//! SSH terminal backend – executes commands on a remote host via SSH.

use async_trait::async_trait;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::Command as TokioCommand;

use hermes_core::{subprocess::CommandNoWindowExt, AgentError, CommandOutput, TerminalBackend};

/// A [`TerminalBackend`] that runs commands on a remote machine via SSH.
pub struct SshBackend {
    /// Remote hostname or IP address.
    host: String,
    /// SSH port (default: 22).
    port: u16,
    /// Username for SSH authentication.
    username: Option<String>,
    /// Path to the private key file.
    key_path: Option<String>,
    /// Default timeout in seconds.
    default_timeout: u64,
    /// Maximum output size in bytes.
    max_output_size: usize,
}

impl SshBackend {
    /// Create a new SSH backend.
    pub fn new(
        host: String,
        port: u16,
        username: Option<String>,
        key_path: Option<String>,
        default_timeout: u64,
        max_output_size: usize,
    ) -> Self {
        Self {
            host,
            port,
            username,
            key_path,
            default_timeout,
            max_output_size,
        }
    }

    /// Build the base SSH command arguments (host, port, identity, etc.).
    fn build_ssh_args(&self) -> Vec<String> {
        let mut args = vec![
            "-o".to_string(),
            "StrictHostKeyChecking=no".to_string(),
            "-o".to_string(),
            "BatchMode=yes".to_string(), // Non-interactive
            "-o".to_string(),
            "ConnectTimeout=10".to_string(),
        ];

        if self.port != 22 {
            args.push("-p".to_string());
            args.push(self.port.to_string());
        }

        if let Some(ref key) = self.key_path {
            args.push("-i".to_string());
            args.push(key.clone());
        }

        // Build the destination string
        let destination = if let Some(ref user) = self.username {
            format!("{}@{}", user, self.host)
        } else {
            self.host.clone()
        };
        args.push(destination);

        args
    }

    fn truncate_output(&self, s: String) -> String {
        if s.len() > self.max_output_size {
            s[..s.floor_char_boundary(self.max_output_size)].to_string()
        } else {
            s
        }
    }

    fn ssh_command(&self, args: &[String]) -> TokioCommand {
        let mut command = TokioCommand::new("ssh");
        command.args(args).stdin(Stdio::null());
        command.suppress_windows_console();
        command
    }
}

#[async_trait]
impl TerminalBackend for SshBackend {
    async fn execute_command(
        &self,
        command: &str,
        timeout: Option<u64>,
        workdir: Option<&str>,
        background: bool,
        pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        let timeout_secs = timeout.unwrap_or(self.default_timeout);

        let mut ssh_args = self.build_ssh_args();

        // Build the remote command
        let mut remote_command = String::new();
        if let Some(dir) = workdir {
            remote_command.push_str(&format!("cd {} && ", shlex_quote_local(dir)));
        }

        if background {
            // Run in background on the remote machine using nohup
            remote_command.push_str(&format!("nohup {} >/dev/null 2>&1 &", command));
        } else {
            remote_command.push_str(command);
        }

        ssh_args.push(remote_command);

        if pty {
            // Insert -t flag for PTY allocation
            ssh_args.insert(0, "-t".to_string());
        }

        let result = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), async {
            let output = self
                .ssh_command(&ssh_args)
                .output()
                .await
                .map_err(|e| AgentError::Io(format!("Failed to execute SSH command: {}", e)))?;

            let stdout = self.truncate_output(String::from_utf8_lossy(&output.stdout).to_string());
            let stderr = self.truncate_output(String::from_utf8_lossy(&output.stderr).to_string());

            Ok(CommandOutput {
                exit_code: output.status.code().unwrap_or(-1),
                stdout,
                stderr,
            })
        })
        .await;

        match result {
            Ok(Ok(output)) => Ok(output),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(AgentError::Timeout(format!(
                "SSH command timed out after {} seconds",
                timeout_secs
            ))),
        }
    }

    async fn read_file(
        &self,
        path: &str,
        offset: Option<u64>,
        limit: Option<u64>,
    ) -> Result<String, AgentError> {
        // Build a remote command to read the file with offset/limit
        let remote_cmd = if offset.is_some() || limit.is_some() {
            let start = offset.unwrap_or(0) + 1; // sed is 1-indexed
            if let Some(lim) = limit {
                format!(
                    "sed -n '{},{}p' {}",
                    start,
                    start + lim - 1,
                    shlex_quote_local(path)
                )
            } else {
                format!("sed -n '{},\\$p' {}", start, shlex_quote_local(path))
            }
        } else {
            format!("cat {}", shlex_quote_local(path))
        };

        let mut ssh_args = self.build_ssh_args();
        ssh_args.push(remote_cmd);

        let timeout_secs = self.default_timeout;
        let result = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), async {
            let output = self
                .ssh_command(&ssh_args)
                .output()
                .await
                .map_err(|e| AgentError::Io(format!("Failed to read file via SSH: {}", e)))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(AgentError::Io(format!(
                    "Failed to read file '{}': {}",
                    path, stderr
                )));
            }

            Ok(String::from_utf8_lossy(&output.stdout).to_string())
        })
        .await;

        match result {
            Ok(Ok(content)) => Ok(content),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(AgentError::Timeout(format!(
                "SSH read_file timed out after {} seconds",
                timeout_secs
            ))),
        }
    }

    async fn write_file(&self, path: &str, content: &str) -> Result<(), AgentError> {
        // Ensure parent directory exists
        let parent_dir = std::path::Path::new(path)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();

        if !parent_dir.is_empty() {
            let mkdir_cmd = format!("mkdir -p {}", shlex_quote_local(&parent_dir));
            let mut ssh_args = self.build_ssh_args();
            ssh_args.push(mkdir_cmd);

            let mkdir_output = self.ssh_command(&ssh_args).output().await.map_err(|e| {
                AgentError::Io(format!("Failed to create parent dir via SSH: {}", e))
            })?;

            if !mkdir_output.status.success() {
                let stderr = String::from_utf8_lossy(&mkdir_output.stderr);
                return Err(AgentError::Io(format!(
                    "Failed to create parent directory '{}': {}",
                    parent_dir, stderr
                )));
            }
        }

        // Send the content on stdin, so the remote shell never parses it.
        let mut ssh_args = self.build_ssh_args();
        ssh_args.push(format!("cat > {}", shlex_quote_local(path)));

        let mut command = self.ssh_command(&ssh_args);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = async {
            let mut child = command.spawn()?;
            let mut stdin = child.stdin.take().expect("stdin is piped");
            let (written, output) = tokio::join!(
                // Dropping stdin after the write sends end of input.
                async move { stdin.write_all(content.as_bytes()).await },
                child.wait_with_output()
            );
            let output = output?;
            // The exit status is the completion check: remote `cat` exits 0
            // only after end of input. A failed remote reports its stderr
            // below; a write error is still a failure after exit 0.
            if output.status.success() {
                written?;
            }
            Ok::<_, std::io::Error>(output)
        }
        .await
        .map_err(|e| AgentError::Io(format!("Failed to write file via SSH: {}", e)))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(AgentError::Io(format!(
                "Failed to write file '{}': {}",
                path, stderr
            )));
        }

        Ok(())
    }

    async fn file_exists(&self, path: &str) -> Result<bool, AgentError> {
        let test_cmd = format!("test -e {}", shlex_quote_local(path));
        let mut ssh_args = self.build_ssh_args();
        ssh_args.push(test_cmd);

        let output = self
            .ssh_command(&ssh_args)
            .output()
            .await
            .map_err(|e| AgentError::Io(format!("Failed to check file via SSH: {}", e)))?;

        Ok(output.status.success())
    }
}

/// Quotes an argument for a POSIX remote shell, as Python's `shlex.quote` does.
fn shlex_quote_local(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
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
    }

    #[test]
    fn test_ssh_args_custom_port() {
        let backend = SshBackend::new("example.com".to_string(), 2222, None, None, 120, 1_048_576);

        let args = backend.build_ssh_args();
        assert!(args.contains(&"-p".to_string()));
        assert!(args.contains(&"2222".to_string()));
        assert!(args.contains(&"example.com".to_string()));
    }

    /// Re-runs libtest `test` in a child whose cleared environment has `HOME`,
    /// `PATH` and the working directory set to a temporary folder holding
    /// `ssh_script` as `ssh`. Returns `None` in the parent once the child has
    /// passed, and the folder in the child.
    #[cfg(unix)]
    async fn isolated_ssh_fixture(test: &str, ssh_script: &str) -> Option<std::path::PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;

        const CHILD: &str = "HERMES_SSH_BACKEND_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let directory = std::env::current_dir().unwrap();
            assert_eq!(
                std::env::var_os("PATH").as_deref(),
                Some(directory.as_os_str())
            );
            return Some(directory);
        }
        let root = tempfile::tempdir().unwrap();
        let fixture = root.path().canonicalize().unwrap();
        let ssh = fixture.join("ssh");
        std::fs::write(&ssh, ssh_script).unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut child = TokioCommand::new(std::env::current_exe().unwrap()); // nosemgrep: rust.lang.security.current-exe.current-exe
        child
            .env_clear()
            .env("HOME", &fixture)
            .env("PATH", &fixture)
            .env(CHILD, "1")
            .current_dir(&fixture)
            .kill_on_drop(true)
            .args(["--exact", test, "--color", "never"]);
        if let Some(path) = std::env::var_os("LLVM_PROFILE_FILE") {
            // The child runs in the fixture folder, which is deleted afterwards.
            child.env("LLVM_PROFILE_FILE", std::path::absolute(path).unwrap());
        }
        let output = tokio::time::timeout(Duration::from_secs(12), child.output())
            .await
            .expect("isolated SSH fixture deadline")
            .unwrap();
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
    /// `$HOME/remote`, as sshd hands it to a POSIX login shell.
    #[cfg(unix)]
    const REMOTE_SHELL_SSH: &str = r#"#!/bin/sh
for argument do command=$argument; done
[ "$command" = 'cat > early-exit.txt' ] && exit 0
[ "$command" = 'cat > stalled.txt' ] && exec sleep 3
cd "$HOME/remote" || exit 90
PATH=/usr/bin:/bin exec /bin/sh -c "$command"
"#;

    #[cfg(unix)]
    async fn remote_shell_backend(test: &str) -> Option<(SshBackend, std::path::PathBuf)> {
        let remote = isolated_ssh_fixture(test, REMOTE_SHELL_SSH)
            .await?
            .join("remote");
        std::fs::create_dir(&remote).unwrap();
        let backend = SshBackend::new("fixture.invalid".to_owned(), 22, None, None, 5, 1 << 20);
        Some((backend, remote))
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn write_file_sends_content_byte_for_byte() {
        let Some((backend, remote)) =
            remote_shell_backend("ssh::tests::write_file_sends_content_byte_for_byte").await
        else {
            return;
        };
        for (path, content) in [
            ("apostrophe.txt", "it's"),
            ("marker.txt", "x\nHERMES_EOF\ntouch pwned"),
            ("empty.txt", ""),
            ("newline.txt", "line\n"),
            ("dir (1);x/it's & more.txt", "nested"),
            ("-d/option.txt", "not an option"),
        ] {
            backend.write_file(path, content).await.unwrap();
            assert_eq!(
                std::fs::read(remote.join(path)).unwrap(),
                content.as_bytes()
            );
        }
        assert!(!remote.join("pwned").exists());

        // A remote `cat` that cannot write exits non-zero and its stderr is reported.
        std::fs::create_dir(remote.join("occupied")).unwrap();
        let failure = backend.write_file("occupied", "x").await.unwrap_err();
        assert!(
            matches!(&failure, AgentError::Io(message) if message.starts_with("Failed to write file 'occupied': ")),
            "{failure}"
        );

        // A remote that exits 0 before taking all the content has not written it.
        let failure = backend
            .write_file("early-exit.txt", &"x".repeat(4 << 20))
            .await
            .unwrap_err();
        assert!(
            matches!(&failure, AgentError::Io(message) if message.starts_with("Failed to write file via SSH: ") && message.contains("Broken pipe")),
            "{failure}"
        );

        // A remote that neither reads nor exits is stopped at the default timeout.
        let impatient = SshBackend::new("fixture.invalid".to_owned(), 22, None, None, 1, 1 << 20);
        let failure = impatient.write_file("stalled.txt", "x").await.unwrap_err();
        assert!(
            matches!(&failure, AgentError::Timeout(message) if message == "SSH write_file timed out after 1 seconds"),
            "{failure}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn background_command_discards_output_under_posix_sh() {
        let Some((backend, _)) =
            remote_shell_backend("ssh::tests::background_command_discards_output_under_posix_sh")
                .await
        else {
            return;
        };
        let output = backend
            .execute_command(
                "sh -c 'echo leaked; echo leaked >&2'",
                None,
                None,
                true,
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            (
                output.exit_code,
                output.stdout.as_str(),
                output.stderr.as_str()
            ),
            (0, "", "")
        );

        // The whole compound command goes to the background, not only its last part.
        let output = backend
            .execute_command("sleep 100; echo done", None, None, true, false)
            .await
            .unwrap();
        assert_eq!(
            (
                output.exit_code,
                output.stdout.as_str(),
                output.stderr.as_str()
            ),
            (0, "", "")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn remote_paths_with_shell_characters_stay_one_argument() {
        let Some((backend, remote)) = remote_shell_backend(
            "ssh::tests::remote_paths_with_shell_characters_stay_one_argument",
        )
        .await
        else {
            return;
        };
        std::fs::write(remote.join("notes(1).txt"), "kept").unwrap();
        std::fs::write(remote.join("a;b"), "").unwrap();
        assert_eq!(
            backend.read_file("notes(1).txt", None, None).await.unwrap(),
            "kept"
        );
        assert!(backend.file_exists("a;b").await.unwrap());
        assert!(!backend.file_exists("a;touch pwned").await.unwrap());
        assert!(!remote.join("pwned").exists());

        // A path that begins with `-` is a file, never an option.
        std::fs::write(remote.join("1,5p"), "x").unwrap();
        std::fs::write(remote.join("-e1e touch pwned"), "line\n").unwrap();
        assert_eq!(
            backend
                .read_file("-e1e touch pwned", Some(0), Some(5))
                .await
                .unwrap(),
            "line\n"
        );
        assert!(!remote.join("pwned").exists());
        std::fs::write(remote.join("victim"), "keep").unwrap();
        std::fs::create_dir(remote.join("-e1w.")).unwrap();
        std::fs::write(remote.join("-e1w./victim"), "w\n").unwrap();
        assert_eq!(
            backend
                .read_file("-e1w./victim", Some(0), Some(7))
                .await
                .unwrap(),
            "w\n"
        );
        assert_eq!(std::fs::read(remote.join("victim")).unwrap(), b"keep");
        std::fs::write(remote.join("-"), "dash").unwrap();
        assert_eq!(backend.read_file("-", None, None).await.unwrap(), "dash");
        std::fs::create_dir(remote.join("-P")).unwrap();
        let output = backend
            .execute_command("pwd", None, Some("-P"), false, false)
            .await
            .unwrap();
        assert_eq!(output.stdout, format!("{}\n", remote.join("-P").display()));

        // An offset with no limit reads to the last line.
        std::fs::write(remote.join("lines.txt"), "a\nb\nc\n").unwrap();
        assert_eq!(
            backend.read_file("lines.txt", Some(1), None).await.unwrap(),
            "b\nc\n"
        );

        // A leading `~` or `~/` is the remote home folder; `~user` and `a~b` stay literal.
        let home = remote.parent().unwrap();
        std::fs::write(home.join("notes.txt"), "home").unwrap();
        std::fs::create_dir(home.join("project")).unwrap();
        assert_eq!(
            backend.read_file("~/notes.txt", None, None).await.unwrap(),
            "home"
        );
        for (workdir, expected) in [
            ("~", home.to_path_buf()),
            ("~/project", home.join("project")),
        ] {
            let output = backend
                .execute_command("pwd", None, Some(workdir), false, false)
                .await
                .unwrap();
            assert_eq!(
                output.stdout,
                format!("{}\n", expected.display()),
                "{workdir}"
            );
        }
        std::fs::create_dir(remote.join("~user")).unwrap();
        std::fs::write(remote.join("~user/x"), "literal").unwrap();
        std::fs::write(remote.join("a~b"), "tilde").unwrap();
        assert_eq!(
            backend.read_file("~user/x", None, None).await.unwrap(),
            "literal"
        );
        assert_eq!(backend.read_file("a~b", None, None).await.unwrap(), "tilde");

        // A path holding NUL cannot reach the remote shell at all.
        assert!(backend
            .read_file("a\0;touch pwned", None, None)
            .await
            .is_err());
        assert!(!remote.join("pwned").exists());
    }

    #[cfg(unix)]
    #[test]
    fn shlex_quote_local_round_trips_through_each_shell() {
        let root = tempfile::tempdir().unwrap();
        // `*`, `?` and `[g]` would expand to these files.
        std::fs::write(root.path().join("glob-match"), "").unwrap();
        std::fs::write(root.path().join("g"), "").unwrap();
        let home = root.path().to_str().unwrap();
        let mut rows: Vec<(&str, String)> = [
            ";",
            "&",
            "|",
            "(",
            ")",
            "<",
            ">",
            "*",
            "?",
            "[g]",
            "{a,b}",
            "#",
            "$",
            "`",
            "\"",
            "!",
            "=ls",
            " ",
            "\t",
            "\n",
            "'",
            "",
            "\\",
            r"a\\b",
            r"\' ; touch pwned ; echo \",
            "café",
            "a~b",
            "~user/x",
            "~-",
            "notes(1).txt",
            "a;b",
            "a@%+:,./-_b",
        ]
        .into_iter()
        .map(|word| (word, word.to_owned()))
        .collect();
        rows.extend([
            ("~", home.to_owned()),
            ("~/notes.txt", format!("{home}/notes.txt")),
            ("-", "./-".to_owned()),
            ("-e1e touch pwned", "./-e1e touch pwned".to_owned()),
        ]);
        // The remote login shell is assumed POSIX; zsh and fish run too where installed.
        let shells: [&[&str]; 3] = [&["sh"], &["zsh", "-f"], &["fish", "--no-config"]];
        for shell in shells {
            let run = |script: &str| {
                std::process::Command::new(shell[0])
                    .args(&shell[1..])
                    .arg("-c")
                    .arg(script)
                    .current_dir(root.path())
                    .env("HOME", root.path())
                    .output()
            };
            if !run("true").is_ok_and(|output| output.status.success()) {
                continue; // Not installed here.
            }
            for (word, expected) in &rows {
                let quoted = shlex_quote_local(word);
                let output = run(format!("printf '[%s]' {quoted}").as_str()).unwrap();
                assert_eq!(
                    (
                        output.status.success(),
                        String::from_utf8_lossy(&output.stdout).into_owned()
                    ),
                    (true, format!("[{expected}]")),
                    "{shell:?}: {word:?} quoted as {quoted}"
                );
            }
            assert!(!root.path().join("pwned").exists(), "{shell:?}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ssh_backend_reports_command_and_file_results() {
        let Some(directory) = isolated_ssh_fixture(
            "ssh::tests::ssh_backend_reports_command_and_file_results",
            r#"#!/bin/sh
pty=$1
for argument do command=$argument; done
case "$command" in
    "cd '/fixture work' && nohup sh -c fixture-command >/dev/null 2>&1 &")
        [ "$pty" = '-t' ] || exit 80
        printf 'café and more'
        printf 'warning' >&2
        exit 3
        ;;
    "sed -n '2,3p' docs/notes.txt") printf 'second\nthird\n' ;;
    "cat missing.txt") printf 'fixture path missing' >&2; exit 1 ;;
    "mkdir -p docs") : > "$HOME/fixture-directory" ;;
    "cat > docs/notes.txt")
        [ -f "$HOME/fixture-directory" ] || exit 82
        /bin/cat > "$HOME/fixture-file"
        ;;
    "test -e docs/notes.txt") [ -f "$HOME/fixture-file" ] ;;
    "test -e missing.txt") : > "$HOME/fixture-missing-check"; exit 1 ;;
    *) printf 'Unexpected arguments: %s\n' "$*" >&2; exit 81 ;;
esac
"#,
        )
        .await
        else {
            return;
        };
        assert!(directory.join("ssh").is_file());
        let backend = SshBackend::new("fixture.invalid".to_owned(), 22, None, None, 2, 4);
        let output = backend
            .execute_command("fixture-command", None, Some("/fixture work"), true, true)
            .await
            .unwrap();
        assert_eq!(
            (
                output.exit_code,
                output.stdout.as_str(),
                output.stderr.as_str()
            ),
            (3, "caf", "warn")
        );
        assert_eq!(
            backend
                .read_file("docs/notes.txt", Some(1), Some(2))
                .await
                .unwrap(),
            "second\nthird\n"
        );
        let failure = backend
            .read_file("missing.txt", None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(failure, AgentError::Io(message) if message == "Failed to read file 'missing.txt': fixture path missing")
        );
        backend
            .write_file("docs/notes.txt", "Night heron")
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(directory.join("fixture-file")).unwrap(),
            b"Night heron"
        );
        assert!(backend.file_exists("docs/notes.txt").await.unwrap());
        assert!(!backend.file_exists("missing.txt").await.unwrap());
        assert!(directory.join("fixture-missing-check").is_file());
    }

    #[test]
    fn test_shlex_quote_local() {
        assert_eq!(shlex_quote_local("simple"), "simple");
        assert_eq!(shlex_quote_local(""), "''");
        assert_eq!(
            shlex_quote_local("/path/with spaces"),
            "'/path/with spaces'"
        );
        assert_eq!(shlex_quote_local("it's"), r"'it'\''s'");
        assert_eq!(shlex_quote_local(r"a\b"), r"'a'\\'b'");
        assert_eq!(shlex_quote_local("a=b"), "'a=b'");
        assert_eq!(shlex_quote_local("-e"), "./-e");
        assert_eq!(shlex_quote_local("~/a b"), "~/'a b'");
        assert_eq!(shlex_quote_local("~user"), "'~user'");
    }
}
