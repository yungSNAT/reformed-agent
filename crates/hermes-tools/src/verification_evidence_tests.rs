// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::io::{BufRead, BufReader};

use super::*;
use crate::test_env::lock_env;

struct EnvGuard {
    key: &'static str,
    old: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let old = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, old }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.old {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

struct IsolatedHome {
    // Drop env override and temp dir before releasing the global env locks.
    _home_env: EnvGuard,
    tmp: tempfile::TempDir,
    _env_lock: std::sync::MutexGuard<'static, ()>,
    _global: std::sync::MutexGuard<'static, ()>,
}

impl IsolatedHome {
    fn new(tmp: tempfile::TempDir) -> Self {
        let global = hermes_config::managed_gateway::test_lock::lock();
        let env_lock = lock_env();
        let home = tmp.path().join("home");
        let home_env = EnvGuard::set("HERMES_HOME", home.to_str().unwrap());
        Self {
            _home_env: home_env,
            tmp,
            _env_lock: env_lock,
            _global: global,
        }
    }

    fn repo(&self, name: &str) -> PathBuf {
        let path = self.tmp.path().join(name);
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("Cargo.toml"),
            "[package]\nname='x'\nversion='0.1.0'\n",
        )
        .unwrap();
        path
    }
}

fn reference_verification_status(
    session_id: Option<&str>,
    cwd: Option<&Path>,
    bound: Option<&Path>,
) -> VerificationStatus {
    let cwd = cwd_or_current(cwd);
    let Some(root) = workspace_root_from_within(&cwd, bound) else {
        return VerificationStatus {
            status: "not_applicable".to_string(),
            evidence: None,
        };
    };
    let query_session = session_id.map(str::trim).filter(|value| !value.is_empty());
    let Ok(file) = fs::File::open(verification_ledger_path()) else {
        return status_from_evidence(None);
    };
    let mut best = None;
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(evidence) = serde_json::from_str::<VerificationEvidence>(&line) else {
            continue;
        };
        if workspace_root_from_within(Path::new(&evidence.cwd), bound).as_deref()
            != Some(root.as_path())
        {
            continue;
        }
        if let Some(expected) = query_session {
            if evidence.session_id.as_deref() != Some(expected) {
                continue;
            }
        }
        best = Some(evidence);
    }
    status_from_evidence(best)
}

fn tempdir_outside_workspaces() -> tempfile::TempDir {
    [std::env::temp_dir(), PathBuf::from("/tmp")]
        .into_iter()
        .find(|base| workspace_root_from_within(base, None).is_none())
        .map(|base| tempfile::tempdir_in(base).unwrap())
        .expect("no temporary folder outside a workspace")
}

fn assert_all_chunk_sizes_match(
    path: &Path,
    root: &Path,
    session_id: Option<&str>,
    expected: &VerificationStatus,
) {
    let query = StatusQuery {
        root,
        bound: None,
        session_id,
    };
    for chunk_size in [1, 2, 3, 7, 13, 64, REVERSE_READ_CHUNK_BYTES] {
        let mut file = fs::File::open(path).unwrap();
        let mut cache = HashMap::new();
        let actual = status_from_evidence(
            find_latest_evidence_with_chunk_size(&mut file, &query, &mut cache, chunk_size)
                .unwrap(),
        );
        assert_eq!(actual, *expected, "chunk={chunk_size} sess={session_id:?}");
    }
}

#[test]
fn records_and_reads_passive_verification_status() {
    let env = IsolatedHome::new(tempfile::tempdir().unwrap());
    let repo = env.repo("repo");

    let evidence =
        record_terminal_result(" cargo   test ", Some(&repo), Some("sid"), 0, "green").unwrap();
    assert_eq!(evidence.canonical_command, "cargo test");
    assert_eq!(evidence.scope, "full");

    let status = verification_status(Some("sid"), Some(&repo));
    assert_eq!(status.status, "passed");
    assert_eq!(
        status
            .evidence
            .as_ref()
            .map(|ev| ev.output_preview.as_str()),
        Some("green")
    );
}

#[test]
fn reports_not_applicable_outside_workspace() {
    let env = IsolatedHome::new(tempdir_outside_workspaces());
    let plain = env.tmp.path().join("plain");
    fs::create_dir_all(&plain).unwrap();

    let status = verification_status(Some("sid"), Some(&plain));
    assert_eq!(status.status, "not_applicable");
    assert!(status.evidence.is_none());
}

#[test]
fn covers_truncation_filters_failure_and_unknown_status() {
    let env = IsolatedHome::new(tempfile::tempdir().unwrap());
    let repo_a = env.repo("repo_a");
    let repo_b = env.repo("repo_b");

    let long_utf8 = format!("a{}", "é".repeat(MAX_OUTPUT_PREVIEW_BYTES));
    let ev = record_terminal_result("echo hi", Some(&repo_a), Some("s1"), 1, &long_utf8).unwrap();
    assert!(ev.output_preview.ends_with("...(truncated)"));
    assert_eq!(ev.scope, "targeted");

    record_terminal_result("echo b", Some(&repo_b), Some("s2"), 0, "ok").unwrap();
    let mut ledger = OpenOptions::new()
        .append(true)
        .open(verification_ledger_path())
        .unwrap();
    writeln!(ledger, "not-json").unwrap();

    assert_eq!(
        verification_status(Some("s1"), Some(&repo_a)).status,
        "failed"
    );
    assert_eq!(verification_status(None, Some(&repo_a)).status, "failed");
    let unknown = verification_status(Some("other"), Some(&repo_a));
    assert_eq!(unknown.status, "unknown");
    assert!(unknown.evidence.is_none());

    let sub = repo_a.join("nested");
    fs::create_dir_all(&sub).unwrap();
    assert_eq!(
        verification_status_within(Some("s1"), Some(&sub), &sub).status,
        "not_applicable"
    );
    assert_eq!(
        verification_status_within(Some("s1"), Some(&repo_b), &sub).status,
        "not_applicable"
    );
    assert_eq!(
        verification_status_within(Some("s1"), Some(&sub), &repo_a).status,
        "failed"
    );
}

#[test]
fn missing_and_empty_ledger_return_unknown() {
    let env = IsolatedHome::new(tempfile::tempdir().unwrap());
    let repo = env.repo("repo");

    assert_eq!(
        verification_status(Some("s1"), Some(&repo)),
        reference_verification_status(Some("s1"), Some(&repo), None)
    );
    let path = verification_ledger_path();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"").unwrap();
    assert_eq!(
        verification_status(Some("s1"), Some(&repo)),
        reference_verification_status(Some("s1"), Some(&repo), None)
    );
}

#[test]
fn reverse_scan_matches_reference_across_chunk_sizes_and_edge_cases() {
    let env = IsolatedHome::new(tempfile::tempdir().unwrap());
    let repo_a = env.repo("repo_a");
    let sub_a = repo_a.join("crates/sub");
    fs::create_dir_all(&sub_a).unwrap();
    let repo_b = env.repo("repo_b");

    record_terminal_result("echo first", Some(&repo_a), Some("s\"q"), 1, "café 🚀").unwrap();
    record_terminal_result("echo mid", Some(&sub_a), Some("s\"q"), 0, "ok-sub").unwrap();
    record_terminal_result("echo other", Some(&repo_b), Some("s2"), 0, "other-repo").unwrap();
    record_terminal_result("echo nosess", Some(&repo_a), None, 0, "none-sess").unwrap();

    let path = verification_ledger_path();
    let partial_json = serde_json::json!({
        "cwd": canonical_path(&repo_a).display().to_string(),
        "sessionId": "s\"q",
        "command": "incomplete"
    });
    let mut raw = fs::read_to_string(&path).unwrap().replace('\n', "\r\n");
    raw.push_str(&format!("\r\n{partial_json}\r\nnot-json"));
    fs::write(&path, raw.as_bytes()).unwrap();

    let root_a = workspace_root_from_within(&sub_a, None).unwrap();
    for query_sess in [Some("s\"q"), Some("s2"), Some("missing"), None] {
        let expected = reference_verification_status(query_sess, Some(&sub_a), None);
        assert_eq!(verification_status(query_sess, Some(&sub_a)), expected);
        assert_all_chunk_sizes_match(&path, &root_a, query_sess, &expected);
    }
}

#[test]
fn handles_invalid_utf8_tail_long_lines_and_large_ledgers() {
    let env = IsolatedHome::new(tempfile::tempdir().unwrap());
    let repo_a = env.repo("repo_a");
    let repo_b = env.repo("repo_b");

    let long_cmd = format!("cargo test {}", "arg_".repeat(2_500));
    let long_out = "x".repeat(MAX_OUTPUT_PREVIEW_BYTES);
    record_terminal_result(&long_cmd, Some(&repo_a), Some("early"), 0, &long_out).unwrap();
    for i in 0..80 {
        record_terminal_result(&format!("echo {i}"), Some(&repo_b), Some("other"), 0, "ok")
            .unwrap();
    }
    record_terminal_result("echo last", Some(&repo_a), Some("late"), 1, "boom").unwrap();

    let mut ledger = OpenOptions::new()
        .append(true)
        .open(verification_ledger_path())
        .unwrap();
    ledger.write_all(b"\xff\xfeinvalid-utf8\n").unwrap();

    for (sess, repo) in [
        (Some("early"), &repo_a),
        (Some("late"), &repo_a),
        (Some("other"), &repo_b),
        (Some("none"), &repo_a),
        (None, &repo_a),
    ] {
        assert_eq!(
            verification_status(sess, Some(repo)),
            reference_verification_status(sess, Some(repo), None),
            "sess={sess:?} repo={repo:?}"
        );
    }
}
