use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use hermes_core::{AgentError, CommandOutput, TerminalBackend};

use super::optout_tests::base_backend;
use super::sync::{
    sync_after_command_with, sync_before_command_with, sync_files_from_remote_with,
    sync_files_to_remote_with,
};
use super::SshAutoSyncSpec;
#[cfg(unix)]
use super::{SshBackend, SshOptions};
use crate::file_sync::SyncOutcome;

struct RecordingBackend {
    files: HashMap<String, String>,
    writes: Mutex<Vec<(String, String)>>,
    reads: Mutex<Vec<String>>,
}

impl RecordingBackend {
    fn new(files: HashMap<String, String>) -> Self {
        Self {
            files,
            writes: Mutex::new(Vec::new()),
            reads: Mutex::new(Vec::new()),
        }
    }

    fn writes(&self) -> Vec<(String, String)> {
        self.writes.lock().expect("writes lock").clone()
    }

    fn reads(&self) -> Vec<String> {
        self.reads.lock().expect("reads lock").clone()
    }
}

#[async_trait]
impl TerminalBackend for RecordingBackend {
    async fn execute_command(
        &self,
        _command: &str,
        _timeout: Option<u64>,
        _workdir: Option<&str>,
        _background: bool,
        _pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        Ok(CommandOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        })
    }

    async fn read_file(
        &self,
        path: &str,
        _offset: Option<u64>,
        _limit: Option<u64>,
    ) -> Result<String, AgentError> {
        self.reads.lock().expect("reads lock").push(path.to_owned());
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| AgentError::Io(format!("missing recording file: {path}")))
    }

    async fn write_file(&self, path: &str, content: &str) -> Result<(), AgentError> {
        self.writes
            .lock()
            .expect("writes lock")
            .push((path.to_owned(), content.to_owned()));
        Ok(())
    }

    async fn file_exists(&self, path: &str) -> Result<bool, AgentError> {
        Ok(self.files.contains_key(path))
    }
}

async fn write_fake_ssh_stub(dir: &Path, log_path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let script = dir.join("fake-ssh.cmd");
        let body = format!(
            "@echo off\r\necho call>>\"{}\"\r\necho remote-content\r\nexit /b 0\r\n",
            log_path.display()
        );
        tokio::fs::write(&script, body)
            .await
            .expect("write fake ssh cmd");
        script
    }
    #[cfg(unix)]
    {
        let script = dir.join("fake-ssh.sh");
        let quoted_log = crate::shell::quote(&log_path.to_string_lossy());
        let body = format!(
            "#!/bin/sh\nprintf 'call\\n' >> {quoted_log}\nprintf 'remote-content\\n'\nexit 0\n"
        );
        tokio::fs::write(&script, body)
            .await
            .expect("write fake ssh sh");
        tokio::fs::set_permissions(&script, super::tests::unix_permissions(0o700))
            .await
            .expect("chmod fake ssh sh");
        script
    }
}

async fn count_log_calls(log_path: &Path) -> usize {
    let text = tokio::fs::read_to_string(log_path)
        .await
        .unwrap_or_default();
    text.lines().filter(|line| !line.trim().is_empty()).count()
}

#[tokio::test]
async fn ssh_sync_helpers_skip_when_disabled_and_ignore_none_spec() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = RecordingBackend::new(HashMap::from([(
        "down.txt".to_string(),
        "download data".to_string(),
    )]));
    let spec = SshAutoSyncSpec::new(dir.path().to_path_buf())
        .with_upload_paths(vec![PathBuf::from("missing.txt")])
        .with_download_paths(vec![PathBuf::from("down.txt")]);

    assert_eq!(
        sync_before_command_with(true, None, &backend)
            .await
            .expect("none pre sync"),
        SyncOutcome::Synced { files: 0 }
    );
    assert_eq!(
        sync_after_command_with(true, None, &backend)
            .await
            .expect("none post sync"),
        SyncOutcome::Synced { files: 0 }
    );
    assert_eq!(
        sync_before_command_with(false, Some(&spec), &backend)
            .await
            .expect("disabled pre sync"),
        SyncOutcome::SkippedDisabled
    );
    assert_eq!(
        sync_after_command_with(false, Some(&spec), &backend)
            .await
            .expect("disabled post sync"),
        SyncOutcome::SkippedDisabled
    );
    assert!(backend.writes().is_empty());
    assert!(backend.reads().is_empty());
}

#[tokio::test]
async fn ssh_sync_helpers_transfer_files_when_enabled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let up = PathBuf::from("up.txt");
    tokio::fs::write(dir.path().join(&up), "upload data")
        .await
        .expect("seed upload file");
    let backend = RecordingBackend::new(HashMap::from([(
        "down.txt".to_string(),
        "download data".to_string(),
    )]));

    assert_eq!(
        sync_files_to_remote_with(true, dir.path(), &backend, std::slice::from_ref(&up))
            .await
            .expect("enabled upload"),
        SyncOutcome::Synced { files: 1 }
    );
    assert_eq!(
        sync_files_from_remote_with(true, dir.path(), &backend, &[PathBuf::from("down.txt")])
            .await
            .expect("enabled download"),
        SyncOutcome::Synced { files: 1 }
    );
    assert_eq!(
        backend.writes(),
        vec![("up.txt".into(), "upload data".into())]
    );
    assert_eq!(backend.reads(), vec!["down.txt"]);
    let downloaded = tokio::fs::read_to_string(dir.path().join("down.txt"))
        .await
        .expect("read downloaded file");
    assert_eq!(downloaded, "download data");
}

async fn setup_fake_ssh_workspace() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let log_path = dir.path().join("ssh-calls.log");
    let fake_ssh = write_fake_ssh_stub(dir.path(), &log_path).await;
    let workspace = dir.path().join("workspace");
    tokio::fs::create_dir(&workspace)
        .await
        .expect("create workspace");
    (dir, log_path, fake_ssh, workspace)
}

#[tokio::test]
async fn ssh_backend_execute_skips_auto_sync_when_ssh_sync_files_is_false() {
    let (_dir, log_path, fake_ssh, workspace) = setup_fake_ssh_workspace().await;
    let spec = SshAutoSyncSpec::new(workspace.clone())
        .with_upload_paths(vec![PathBuf::from("missing-upload.txt")])
        .with_download_paths(vec![PathBuf::from("out.txt")]);
    let backend = base_backend()
        .with_ssh_program(fake_ssh.to_string_lossy().into_owned())
        .with_auto_sync(spec)
        .with_sync_files(false);

    let out = backend
        .execute_command("echo hello", None, None, false, false)
        .await
        .expect("disabled sync skips missing upload and download");
    assert_eq!(out.exit_code, 0);
    assert_eq!(out.stdout.trim(), "remote-content");
    assert_eq!(count_log_calls(&log_path).await, 1);
    assert!(!tokio::fs::try_exists(workspace.join("out.txt"))
        .await
        .expect("check out.txt absent"));
    assert_eq!(
        backend
            .sync_files_to_remote(&workspace, &[PathBuf::from("missing-upload.txt")])
            .await
            .expect("explicit disabled upload skips"),
        SyncOutcome::SkippedDisabled
    );
    assert_eq!(
        backend
            .sync_files_from_remote(&workspace, &[PathBuf::from("out.txt")])
            .await
            .expect("explicit disabled download skips"),
        SyncOutcome::SkippedDisabled
    );
}

#[tokio::test]
async fn ssh_backend_file_sync_inherits_flag_and_enabled_upload_errors_before_ssh() {
    let (_dir, log_path, fake_ssh, workspace) = setup_fake_ssh_workspace().await;

    let disabled_arc = Arc::new(base_backend().with_sync_files(false));
    assert!(!disabled_arc.file_sync(workspace.clone()).sync_enabled());
    let enabled_arc = Arc::new(base_backend().with_sync_files(true));
    assert!(enabled_arc.file_sync(workspace.clone()).sync_enabled());

    let mut failing = base_backend()
        .with_ssh_program(fake_ssh.to_string_lossy().into_owned())
        .with_auto_sync(
            SshAutoSyncSpec::new(workspace).with_upload_paths(vec![PathBuf::from("missing.txt")]),
        )
        .with_sync_files(false);
    failing.set_sync_files(true);
    let err = failing
        .execute_command("echo hello", None, None, false, false)
        .await
        .expect_err("enabled sync fails on missing upload before ssh");
    assert!(err.to_string().contains("Failed to read local file"));
    assert_eq!(count_log_calls(&log_path).await, 0);
}

#[tokio::test]
async fn ssh_backend_execute_runs_post_command_download_when_enabled() {
    let (_dir, log_path, fake_ssh, workspace) = setup_fake_ssh_workspace().await;
    let backend = base_backend()
        .with_ssh_program(fake_ssh.to_string_lossy().into_owned())
        .with_auto_sync(
            SshAutoSyncSpec::new(workspace.clone())
                .with_download_paths(vec![PathBuf::from("out.txt")]),
        )
        .with_sync_files(true);

    let out = backend
        .execute_command("echo hello", None, None, false, false)
        .await
        .expect("enabled post-command download runs");
    assert_eq!(out.exit_code, 0);
    assert_eq!(count_log_calls(&log_path).await, 2);
    let downloaded = tokio::fs::read_to_string(workspace.join("out.txt"))
        .await
        .expect("read downloaded out.txt");
    assert_eq!(downloaded.trim(), "remote-content");
    assert_eq!(
        backend
            .sync_files_to_remote(&workspace, &[])
            .await
            .expect("empty enabled upload"),
        SyncOutcome::Synced { files: 0 }
    );
    assert_eq!(
        backend
            .sync_files_from_remote(&workspace, &[PathBuf::from("explicit.txt")])
            .await
            .expect("explicit enabled download"),
        SyncOutcome::Synced { files: 1 }
    );
}

#[cfg(unix)]
const OPTOUT_CAPTURE_SSH: &str = r#"#!/bin/sh
printf '%s\n' "$@" > "$HOME/last-args.txt"
for argument do command=$argument; done
cd "$HOME/remote" || exit 90
SHELL=/bin/sh PATH=/usr/bin:/bin exec /bin/sh -c "$command"
"#;

#[cfg(unix)]
async fn assert_unix_opt_outs_enabled(remote: &Path, local: &Path) {
    let spec = SshAutoSyncSpec::new(local.to_path_buf())
        .with_upload_paths(vec![PathBuf::from("seed.txt")])
        .with_download_paths(vec![PathBuf::from("result.txt")]);
    let enabled = SshBackend::new("fixture.invalid".to_owned(), 22, None, None, 5, 1 << 20)
        .with_options(SshOptions::default())
        .with_auto_sync(spec)
        .with_passthrough_env_names(["MY_SEND_VAR"])
        .with_passthrough_env_vars([("SAFE_ENV", "it's $(touch pwned)")]);

    let out = enabled
        .execute_command(
            "printf '%s' \"$SAFE_ENV\" > result.txt; cat seed.txt",
            None,
            None,
            false,
            false,
        )
        .await
        .expect("enabled ssh command");
    assert_eq!(out.stdout, "hello-seed");
    assert!(!tokio::fs::try_exists(remote.join("pwned"))
        .await
        .expect("check pwned absent"));
    let downloaded = tokio::fs::read_to_string(local.join("result.txt"))
        .await
        .expect("read downloaded result");
    assert_eq!(downloaded, "it's $(touch pwned)");
}

#[cfg(unix)]
async fn assert_unix_opt_outs_disabled(dir: &Path, local: &Path) {
    let disabled = SshBackend::new("fixture.invalid".to_owned(), 22, None, None, 5, 1 << 20)
        .with_options(
            SshOptions::new()
                .with_sync_files(false)
                .with_passthrough_env(false),
        )
        .with_auto_sync(
            SshAutoSyncSpec::new(local.to_path_buf())
                .with_upload_paths(vec![PathBuf::from("never-uploaded.txt")])
                .with_download_paths(vec![PathBuf::from("never-downloaded.txt")]),
        )
        .with_passthrough_env_names(["MY_SEND_VAR"])
        .with_passthrough_env_vars([("SAFE_ENV", "should-not-forward")]);

    let out = disabled
        .execute_command(
            "printf '[%s]' \"${SAFE_ENV:-unset}\"",
            None,
            None,
            false,
            false,
        )
        .await
        .expect("disabled ssh command");
    assert_eq!(out.stdout, "[unset]");
    let captured_args = tokio::fs::read_to_string(dir.join("last-args.txt"))
        .await
        .expect("read captured args");
    assert!(!captured_args.contains("SendEnv="));
    assert!(!tokio::fs::try_exists(local.join("never-downloaded.txt"))
        .await
        .expect("check never-downloaded absent"));
}

#[cfg(unix)]
#[tokio::test]
async fn unix_ssh_opt_outs_control_live_shell_env_and_auto_sync() {
    let Some(dir) = super::tests::isolated_ssh_fixture(
        "ssh::sync_optout_tests::unix_ssh_opt_outs_control_live_shell_env_and_auto_sync",
        OPTOUT_CAPTURE_SSH,
    )
    .await
    else {
        return;
    };
    let remote = dir.join("remote");
    let local = dir.join("local");
    tokio::fs::create_dir(&remote)
        .await
        .expect("create remote dir");
    tokio::fs::create_dir(&local)
        .await
        .expect("create local dir");
    tokio::fs::write(local.join("seed.txt"), "hello-seed")
        .await
        .expect("write local seed");

    assert_unix_opt_outs_enabled(&remote, &local).await;
    assert_unix_opt_outs_disabled(&dir, &local).await;
}
