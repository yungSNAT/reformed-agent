// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::path::absolute(std::env::temp_dir().join(format!(
            "hermes-entrypoint-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
        .expect("absolute entrypoint test directory");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .expect("entrypoint test directory");
        let fixture = Self(root);
        fs::create_dir(fixture.0.join("bin")).expect("test executable directory");
        fixture
    }

    fn executable(&self, name: &str, body: &str) {
        let path = self.0.join("bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}")).expect("test executable");
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).expect("stub permissions");
    }

    fn entrypoint(&self) -> Command {
        let path = std::env::join_paths([self.0.join("bin")]).expect("path to test executables");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hermes-entrypoint"));
        cmd.env_clear()
            .env("PATH", path)
            .env("HERMES_HOME", self.0.join("home"))
            .current_dir(&self.0);
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            cmd.env("LLVM_PROFILE_FILE", profile);
        }
        cmd
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_and_capture_pid(command: &mut Command) -> (u32, Output) {
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start entrypoint");
    (
        child.id(),
        child.wait_with_output().expect("wait for entrypoint"),
    )
}

#[test]
fn rejects_root_uid_and_gid_overrides() {
    let fixture = Fixture::new();
    let uid_zero = fixture
        .entrypoint()
        .env("HERMES_UID", "0")
        .arg("fixture-program")
        .output()
        .expect("run with HERMES_UID=0");
    assert_eq!(uid_zero.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&uid_zero.stderr).contains("must be between 1 and 4294967294"));

    let gid_zero = fixture
        .entrypoint()
        .env("HERMES_GID", "0")
        .arg("fixture-program")
        .output()
        .expect("run with HERMES_GID=0");
    assert_eq!(gid_zero.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&gid_zero.stderr).contains("must be between 1 and 4294967294"));
}

#[test]
fn non_root_entrypoint_handles_empty_command_and_preserves_exit_status() {
    let fixture = Fixture::new();
    // An `id` on PATH that claims root must not be believed.
    fixture.executable("id", "printf '0\\n'\n");
    fixture.executable(
        "fixture-program",
        "printf '<%s>\\n' \"$$\" \"$@\"\nexit 7\n",
    );
    let empty = fixture.entrypoint().output().expect("empty invocation");
    assert!(empty.status.success());
    assert!(empty.stdout.is_empty());
    assert!(fixture.0.join("home").is_dir());

    let (pid, output) = run_and_capture_pid(
        fixture
            .entrypoint()
            .args(["fixture-program", "one value with spaces"]),
    );
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(
        output.stdout,
        format!("<{pid}>\n<one value with spaces>\n").as_bytes()
    );

    let missing = fixture
        .entrypoint()
        .arg("missing-fixture-program")
        .output()
        .expect("run missing program");
    assert_eq!(missing.status.code(), Some(127));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("exec: missing-fixture-program:"));
}

#[test]
fn entrypoint_reports_home_creation_failure() {
    let fixture = Fixture::new();
    let home = fixture.0.join("home");
    fs::write(&home, b"existing file").expect("blocked home");
    let output = fixture.entrypoint().output().expect("start entrypoint");
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("failed to create"));
    assert_eq!(
        fs::read(home).expect("preserved home file"),
        b"existing file"
    );
}

#[test]
fn created_home_is_private_and_its_new_parents_stay_open() {
    let fixture = Fixture::new();
    let parent = fixture.0.join("new-parent");
    let home = parent.join("home");
    let status = Command::new("/bin/sh")
        .args(["-c", "umask 000 && exec \"$0\""])
        .arg(env!("CARGO_BIN_EXE_hermes-entrypoint"))
        .env("HERMES_HOME", &home)
        .env_remove("HERMES_UID")
        .env_remove("HERMES_GID")
        .status()
        .expect("run entrypoint with an open umask");
    assert!(status.success());
    let mode = |path: &Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode(&home), 0o700);
    // The agent runs as another user than root, so it must be able to pass through.
    assert_eq!(mode(&parent) & 0o001, 0o001);
}
