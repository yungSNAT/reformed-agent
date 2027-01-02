// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Parity, concurrency, security and scale tests for streaming Git blob hashing.

use std::io::{self, Cursor, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use hermes_core::subprocess::CommandNoWindowExt;
use tempfile::TempDir;

use super::{hash_reader_blob_oid, open_regular_nofollow, BlobHashAlg, BLOB_HASH_CHUNK_BYTES};
use crate::git_checkpoint::limits::{
    run_git_bounded, validate_rel_path_excluding, wait_child_bounded, MAX_META_STDOUT_BYTES,
};
use crate::git_checkpoint::restore::parse_ls_tree_blob_size;
use crate::git_checkpoint::{
    capture_checkpoint, diff_checkpoints, restore_checkpoint, rollback_pending_checkpoint,
    CheckpointError, CheckpointLimits, DiffStatus,
};

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .suppress_windows_console()
        .output()
        .expect("run git command");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn git_hash_object_no_filters(dir: &Path, bytes: &[u8]) -> String {
    let mut child = Command::new("git")
        .current_dir(dir)
        .args(["hash-object", "--no-filters", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .suppress_windows_console()
        .spawn()
        .expect("spawn git hash-object");
    child
        .stdin
        .as_mut()
        .expect("stdin pipe")
        .write_all(bytes)
        .expect("write blob bytes");
    let out = child.wait_with_output().expect("wait git hash-object");
    assert!(out.status.success(), "git hash-object must succeed");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn init_repo_with_format(object_format: &str) -> TempDir {
    let dir = TempDir::new().expect("create temp repo");
    run_git(
        dir.path(),
        &[
            "init",
            "-b",
            "main",
            &format!("--object-format={object_format}"),
        ],
    );
    run_git(dir.path(), &["config", "user.name", "Test"]);
    run_git(dir.path(), &["config", "user.email", "test@local"]);
    run_git(dir.path(), &["config", "core.autocrlf", "false"]);
    dir
}

fn parity_payloads() -> Vec<(&'static str, Vec<u8>)> {
    let binary: Vec<u8> = (0u8..=255).cycle().take(1_024).collect();
    let multi_chunk: Vec<u8> = (0u8..=251)
        .cycle()
        .take(BLOB_HASH_CHUNK_BYTES * 3 + 137)
        .collect();
    vec![
        ("empty", Vec::new()),
        ("small-lf", b"hello\n".to_vec()),
        ("crlf", b"line1\r\nline2\r\nline3\r\n".to_vec()),
        ("pad-48", vec![b'a'; 48]),
        ("pad-50", vec![b'b'; 50]),
        ("pad-55", vec![b'c'; 55]),
        ("pad-56", vec![b'd'; 56]),
        ("pad-57", vec![b'e'; 57]),
        ("pad-64", vec![b'f'; 64]),
        ("binary", binary),
        ("chunk-minus-1", vec![0x5a; BLOB_HASH_CHUNK_BYTES - 1]),
        ("chunk-exact", vec![0xa5; BLOB_HASH_CHUNK_BYTES]),
        ("chunk-plus-1", vec![0x3c; BLOB_HASH_CHUNK_BYTES + 1]),
        ("multi-chunk", multi_chunk),
    ]
}

#[test]
fn streaming_blob_hash_matches_git_hash_object_for_sha1_and_sha256() {
    let deadline = Instant::now() + Duration::from_secs(30);
    for (fmt, alg) in [("sha1", BlobHashAlg::Sha1), ("sha256", BlobHashAlg::Sha256)] {
        let repo = init_repo_with_format(fmt);
        for (label, bytes) in parity_payloads() {
            let expected = git_hash_object_no_filters(repo.path(), &bytes);
            assert_eq!(
                BlobHashAlg::from_oid(&expected).expect("detect alg"),
                alg,
                "{fmt}/{label} oid length must select {alg:?}"
            );
            let file_path = repo.path().join(format!("{label}.bin"));
            std::fs::write(&file_path, &bytes).expect("write payload");
            let mut file = open_regular_nofollow(&file_path, label)
                .expect("open regular")
                .expect("file exists");
            let actual = hash_reader_blob_oid(&mut file, bytes.len() as u64, alg, deadline)
                .expect("stream hash")
                .expect("stable size");
            assert_eq!(
                actual, expected,
                "bit-identical OID parity for {fmt}/{label}"
            );
        }
    }
    assert!(matches!(
        BlobHashAlg::from_oid("not-a-valid-oid"),
        Err(CheckpointError::InvalidIdentifier(_))
    ));
}

struct FlakyReader {
    data: Cursor<Vec<u8>>,
    interrupted_once: bool,
    fail_after_first: bool,
}

impl Read for FlakyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.interrupted_once {
            self.interrupted_once = true;
            return Err(io::Error::new(ErrorKind::Interrupted, "retry"));
        }
        if self.fail_after_first {
            return Err(io::Error::new(ErrorKind::BrokenPipe, "synthetic read err"));
        }
        self.data.read(buf)
    }
}

#[test]
fn streaming_blob_hash_detects_concurrent_growth_and_truncation() {
    let tmp = TempDir::new().expect("tempdir");
    let path = tmp.path().join("mutable.txt");
    let deadline = Instant::now() + Duration::from_secs(15);

    std::fs::write(&path, b"initial").expect("write initial");
    let mut grow_file = open_regular_nofollow(&path, "mutable.txt")
        .expect("open")
        .expect("exists");
    let stale_len = grow_file.metadata().expect("meta").len();
    std::fs::write(&path, b"initial-plus-concurrent-growth").expect("grow file");
    for alg in [BlobHashAlg::Sha1, BlobHashAlg::Sha256] {
        let mut cursor = Cursor::new(b"initial-plus-concurrent-growth".as_slice());
        assert_eq!(
            hash_reader_blob_oid(&mut cursor, stale_len, alg, deadline).expect("grow cursor"),
            None
        );
    }
    assert_eq!(
        hash_reader_blob_oid(&mut grow_file, stale_len, BlobHashAlg::Sha1, deadline)
            .expect("grow file"),
        None
    );

    std::fs::write(&path, b"longer-content-here").expect("write long");
    let mut shrink_file = open_regular_nofollow(&path, "mutable.txt")
        .expect("open")
        .expect("exists");
    let long_len = shrink_file.metadata().expect("meta").len();
    std::fs::write(&path, b"short").expect("shrink file");
    assert_eq!(
        hash_reader_blob_oid(&mut shrink_file, long_len, BlobHashAlg::Sha256, deadline)
            .expect("shrink"),
        None
    );
}

#[test]
fn streaming_blob_hash_retries_interrupted_and_propagates_errors() {
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut retry_reader = FlakyReader {
        data: Cursor::new(b"hello\n".to_vec()),
        interrupted_once: false,
        fail_after_first: false,
    };
    assert_eq!(
        hash_reader_blob_oid(&mut retry_reader, 6, BlobHashAlg::Sha1, deadline)
            .expect("retry ok")
            .as_deref(),
        Some("ce013625030ba8dba906f756967f9e9ca394464a")
    );
    let mut err_reader = FlakyReader {
        data: Cursor::new(b"hello\n".to_vec()),
        interrupted_once: false,
        fail_after_first: true,
    };
    assert!(matches!(
        hash_reader_blob_oid(&mut err_reader, 6, BlobHashAlg::Sha1, deadline),
        Err(CheckpointError::Io(_))
    ));
    let mut expired_cursor = Cursor::new(b"hello\n".as_slice());
    assert!(matches!(
        hash_reader_blob_oid(
            &mut expired_cursor,
            6,
            BlobHashAlg::Sha1,
            Instant::now() - Duration::from_secs(1)
        ),
        Err(CheckpointError::TimedOut)
    ));
}

#[test]
fn sha256_repo_capture_diff_and_restore_with_same_length_divergence() {
    let repo = init_repo_with_format("sha256");
    let limits = CheckpointLimits::default();
    std::fs::write(repo.path().join("a.txt"), "aaaa\n").expect("write a");
    std::fs::write(repo.path().join("b.txt"), "bbbb\n").expect("write b");
    run_git(repo.path(), &["add", "a.txt", "b.txt"]);
    run_git(repo.path(), &["commit", "-m", "init sha256"]);

    std::fs::write(repo.path().join("a.txt"), "v111\n").expect("edit a v1");
    let cp1 = capture_checkpoint(repo.path(), "s256", "t1", &[], &limits).expect("cp1");
    assert_eq!(cp1.commit_oid.len(), 64);
    assert_eq!(cp1.tree_oid.len(), 64);
    assert_eq!(cp1.captured_paths, vec!["a.txt".to_owned()]);

    std::fs::write(repo.path().join("a.txt"), "v222\n").expect("edit a v2");
    let cp2 = capture_checkpoint(repo.path(), "s256", "t2", &[], &limits).expect("cp2");
    let diff = diff_checkpoints(repo.path(), &cp1.ref_name, &cp2.ref_name, &limits).expect("diff");
    assert_eq!(diff.len(), 1);
    assert_eq!(diff[0].path, "a.txt");
    assert_eq!(diff[0].status, DiffStatus::Modified);

    // Same-length different content MUST trigger WorkspaceDiverged via streaming hash check.
    std::fs::write(repo.path().join("a.txt"), "xxxx\n").expect("same-len diverge");
    assert!(matches!(
        restore_checkpoint(repo.path(), &cp1, Some(&cp2.tree_oid), None, &limits),
        Err(CheckpointError::WorkspaceDiverged)
    ));

    // Matching cp2 restores cleanly back to cp1.
    std::fs::write(repo.path().join("a.txt"), "v222\n").expect("match cp2");
    restore_checkpoint(repo.path(), &cp1, Some(&cp2.tree_oid), None, &limits).expect("restore");
    assert_eq!(
        std::fs::read_to_string(repo.path().join("a.txt")).expect("read restored"),
        "v111\n"
    );
}

#[test]
fn dirty_scan_150_tracked_files_completes_fast_and_preserves_exclusions() {
    let repo = init_repo_with_format("sha1");
    let src_dir = repo.path().join("src");
    std::fs::create_dir_all(&src_dir).expect("mkdir src");
    for i in 0..150 {
        std::fs::write(
            src_dir.join(format!("mod_{i:04}.rs")),
            format!("pub fn func_{i}(x: usize) -> usize {{ x + {i} }}\n"),
        )
        .expect("write tracked file");
    }
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-q", "-m", "150 files"]);

    std::fs::write(src_dir.join("mod_0000.rs"), "dirty-0\n").expect("dirty 0");
    std::fs::write(src_dir.join("mod_0149.rs"), "dirty-149\n").expect("dirty 149");

    let limits = CheckpointLimits::default();
    let cp = capture_checkpoint(repo.path(), "s-150", "t1", &[], &limits).expect("capture 150");
    assert_eq!(
        cp.captured_paths,
        vec!["src/mod_0000.rs".to_owned(), "src/mod_0149.rs".to_owned(),]
    );

    // Worktree rooted inside an excluded dir must still reject plain leaf files.
    let git_dir = repo.path().join(".git");
    assert!(matches!(
        validate_rel_path_excluding(&git_dir, Path::new("HEAD"), &[git_dir.as_path()]),
        Err(CheckpointError::InvalidPath(_))
    ));
}

#[test]
fn ls_tree_blob_size_parser_accepts_blobs_and_rejects_non_blobs() {
    assert_eq!(
        parse_ls_tree_blob_size(
            b"100644 blob ce013625030ba8dba906f756967f9e9ca394464a       6\ta.txt"
        )
        .expect("parse valid size"),
        6
    );
    assert!(matches!(
        parse_ls_tree_blob_size(
            b"040000 tree ce013625030ba8dba906f756967f9e9ca394464a       -\tdir"
        ),
        Err(CheckpointError::GitFailed(_))
    ));
}

#[test]
fn rollback_pending_checkpoint_enforces_budgets_and_rewrites_modified_file() {
    let repo = init_repo_with_format("sha1");
    let limits = CheckpointLimits::default();
    let x_path = [PathBuf::from("x.txt")];
    std::fs::write(repo.path().join("x.txt"), "backup-bytes\n").expect("write backup");
    run_git(repo.path(), &["add", "x.txt"]);
    run_git(repo.path(), &["commit", "-q", "-m", "init x"]);
    let backup = capture_checkpoint(repo.path(), "s-rb2", "b1", &x_path, &limits).expect("backup");
    std::fs::write(repo.path().join("x.txt"), "target-bytes\n").expect("write target");
    let target = capture_checkpoint(repo.path(), "s-rb2", "t1", &x_path, &limits).expect("target");

    let zero_files = CheckpointLimits {
        max_files: 0,
        ..limits
    };
    assert!(matches!(
        rollback_pending_checkpoint(repo.path(), &backup, &target, &x_path, &zero_files),
        Err(CheckpointError::BudgetExceeded { .. })
    ));
    let tiny_total = CheckpointLimits {
        max_total_bytes: 4,
        ..limits
    };
    assert!(matches!(
        rollback_pending_checkpoint(repo.path(), &backup, &target, &x_path, &tiny_total),
        Err(CheckpointError::BudgetExceeded { .. })
    ));
    std::fs::write(repo.path().join("x.txt"), "external-edit\n").expect("diverge x");
    assert!(matches!(
        rollback_pending_checkpoint(repo.path(), &backup, &target, &x_path, &limits),
        Err(CheckpointError::WorkspaceDiverged)
    ));
    std::fs::write(repo.path().join("x.txt"), "target-bytes\n").expect("restore target x");
    let dup_paths = [PathBuf::from("x.txt"), PathBuf::from("x.txt")];
    let rolled = rollback_pending_checkpoint(repo.path(), &backup, &target, &dup_paths, &limits)
        .expect("rollback rewrite");
    assert_eq!(rolled, vec!["x.txt".to_owned()]);
    assert_eq!(
        std::fs::read_to_string(repo.path().join("x.txt")).expect("read rolled"),
        "backup-bytes\n"
    );
}

#[test]
fn run_git_bounded_and_wait_child_bounded_enforce_deadlines() {
    let repo = init_repo_with_format("sha1");
    let mut blocked_cmd = Command::new("git");
    blocked_cmd
        .current_dir(repo.path())
        .args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .suppress_windows_console();
    assert!(matches!(
        run_git_bounded(
            blocked_cmd,
            None,
            Instant::now() + Duration::from_millis(25),
            MAX_META_STDOUT_BYTES,
        ),
        Err(CheckpointError::TimedOut)
    ));

    let mut child = Command::new("git")
        .current_dir(repo.path())
        .args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .suppress_windows_console()
        .spawn()
        .expect("spawn blocking git");
    let _keep_stdin = child.stdin.take();
    assert!(matches!(
        wait_child_bounded(&mut child, Instant::now() + Duration::from_millis(25)),
        Err(CheckpointError::TimedOut)
    ));
}

#[cfg(windows)]
#[test]
fn verify_opened_regular_rejects_reparse_point_handle() {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;

    use crate::git_checkpoint::limits::apply_scrubbed_subprocess_env;

    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    let tmp = TempDir::new().expect("create temp dir");
    let target = tmp.path().join("target");
    std::fs::create_dir_all(&target).expect("create junction target dir");
    let link = tmp.path().join("junc");
    let mut cmd = Command::new("cmd");
    apply_scrubbed_subprocess_env(&mut cmd);
    let status = cmd
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&target)
        .status()
        .expect("run mklink junction command");
    assert!(status.success(), "mklink /J must create junction");

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&link)
        .expect("open junction handle");
    assert!(matches!(
        super::verify_opened_regular(file, "junc"),
        Err(CheckpointError::SymlinkOrSpecialFile(_))
    ));
}
