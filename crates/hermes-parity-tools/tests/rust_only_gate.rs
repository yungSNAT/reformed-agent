use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(root)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn write(root: &Path, path: &str, body: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, body).unwrap();
}

fn gate(root: &Path, args: &[&str], stdin: &str) -> (Option<i32>, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hermes-parity-tools"))
        .arg("check-rust-only")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    (
        output.status.code(),
        String::from_utf8(output.stdout).unwrap(),
    )
}

#[test]
fn the_gate_compares_two_commits_and_reads_changes_from_standard_input() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git(root, &["init", "-q"]);
    write(root, ".github/rust-only-allow", "legacy/ # old\n");
    write(root, "legacy/old.py", "x");
    write(root, "src/lib.rs", "x");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "base"]);

    write(root, "legacy/new.py", "x");
    write(root, "tools/héllo world.py", "x");
    write(root, "bin/run", "#!/bin/sh\n");
    write(root, "src/lib.rs", "y");
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "head"]);

    let (code, out) = gate(root, &["--base", "HEAD~1"], "");
    assert_eq!(code, Some(1));
    assert_eq!(out.lines().count(), 2, "{out}");
    assert!(out.contains("tools/héllo world.py: adds Python source. Port it to Rust"));
    assert!(out.contains("bin/run: adds shell source."));

    let (code, out) = gate(root, &[], "M\tlegacy/old.py\nD\tsrc/gone.py\n");
    assert_eq!(code, Some(0));
    assert_eq!(out, "rust-only: ok (2 changed paths)\n");
}
