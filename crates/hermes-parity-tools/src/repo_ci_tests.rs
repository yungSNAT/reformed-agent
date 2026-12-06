use super::*;

fn cfg(skip: bool) -> Config {
    Config {
        root: PathBuf::from("/repo"),
        remote: "upstream".into(),
        url: "https://example.invalid/up.git".into(),
        revision: "abc123".into(),
        skip_fetch: skip,
    }
}

fn drive(
    config: &Config,
    fail_on: Option<&str>,
    no_remote: bool,
    nextest: bool,
) -> (i32, Vec<String>, String) {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    let code = execute(config, &mut out, &mut |command, _quiet| {
        let line = command.join(" ");
        seen.push(line.clone());
        if line.contains("remote get-url") && no_remote {
            return 2;
        }
        if line == "cargo nextest --version" && !nextest {
            return 101;
        }
        match fail_on {
            Some(needle) if line.contains(needle) => 7,
            _ => 0,
        }
    });
    (code, seen, String::from_utf8(out).unwrap())
}

#[test]
fn passes_in_order_with_fetch_and_nextest() {
    let (code, seen, out) = drive(&cfg(false), None, false, true);
    assert_eq!(code, 0);
    assert_eq!(seen[0], "git -C /repo remote get-url upstream");
    assert_eq!(
        seen[1],
        "git -C /repo fetch --no-tags --depth=1 upstream +abc123:refs/remotes/upstream/parity-reference"
    );
    assert_eq!(
        seen[2],
        "bash scripts/run-python-parity-governance-tests.sh"
    );
    let probe = seen
        .iter()
        .position(|line| line == "cargo nextest --version")
        .unwrap();
    assert_eq!(
        seen[probe - 1],
        "bash scripts/check-runtime-placeholders.sh"
    );
    assert_eq!(
        seen[probe + 1],
        "cargo nextest run --locked --workspace --no-fail-fast"
    );
    assert!(seen.contains(&"cargo test --workspace --locked --doc".to_string()));
    assert!(!seen.contains(&"cargo test --workspace".to_string()));
    assert_eq!(
        seen.last().unwrap(),
        "python3 -m py_compile scripts/publish_automation_summary.py"
    );
    assert!(out.starts_with("\n[repo-ci] git -C /repo fetch"));
    assert!(out.ends_with("\n[repo-ci] PASS\n"));
}

#[test]
fn adds_a_missing_remote_before_fetching() {
    let (code, seen, _) = drive(&cfg(false), None, true, true);
    assert_eq!(code, 0);
    assert_eq!(
        seen[1],
        "git -C /repo remote add upstream https://example.invalid/up.git"
    );
    assert!(seen[2].starts_with("git -C /repo fetch"));
}

#[test]
fn a_failed_remote_add_or_fetch_ends_the_run_with_its_code() {
    let (code, seen, out) = drive(&cfg(false), Some("remote add"), true, true);
    assert_eq!((code, seen.len()), (7, 2));
    assert!(!out.contains("PASS"));
    let (code, seen, _) = drive(&cfg(false), Some("fetch"), false, true);
    assert_eq!((code, seen.len()), (7, 2));
}

#[test]
fn skip_fetch_uses_the_existing_ref_and_plain_tests_without_nextest() {
    let (code, seen, out) = drive(&cfg(true), None, false, false);
    assert_eq!(code, 0);
    assert!(out
        .starts_with("[repo-ci] skipping upstream fetch; using upstream/parity-reference as-is\n"));
    assert!(seen.iter().all(|line| !line.starts_with("git ")));
    assert!(seen.contains(&"cargo test --workspace".to_string()));
    assert!(!seen.iter().any(|line| line.contains("nextest run")));
}

#[test]
fn the_first_failing_step_ends_the_run_with_its_code() {
    let (code, seen, out) = drive(&cfg(true), Some("generate-adapter-matrix"), false, true);
    assert_eq!(code, 7);
    assert!(seen.last().unwrap().ends_with("generate-adapter-matrix"));
    assert!(!out.contains("PASS"));
}

#[test]
fn gates_receive_the_upstream_ref_and_branch() {
    let plan = steps("fork/parity-reference");
    let lines: Vec<String> = plan.iter().map(|step| step.join(" ")).collect();
    assert!(lines.contains(&"cargo run --locked -q -p hermes-parity-tools -- generate-workstream-status --upstream-ref fork/parity-reference --no-fetch".to_string()));
    assert!(lines.contains(&"cargo run --locked -q -p hermes-parity-tools -- generate-parity-matrix --local-ref HEAD --upstream-branch parity-reference --no-fetch".to_string()));
    assert!(lines.contains(&"cargo run --locked -q -p hermes-parity-tools -- run-upstream-surface-coverage-gate --repo-root . --upstream-ref fork/parity-reference --local-ref HEAD".to_string()));
    assert_eq!(plan.len(), 26);
}

#[test]
fn environment_overrides_defaults_and_empty_counts_as_unset() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("docs/parity")).unwrap();
    std::fs::write(dir.path().join(PIN), " ab\ncd \n").unwrap();
    let mut err = Vec::new();
    let none = |_: &str| None;
    let base = config(dir.path(), false, &none, &mut err).unwrap();
    assert_eq!(
        (base.revision.as_str(), base.remote.as_str()),
        ("abcd", "upstream")
    );
    assert_eq!(base.url, "https://github.com/NousResearch/hermes-agent.git");
    assert!(!base.skip_fetch && err.is_empty());

    let table = [
        ("UPSTREAM_REVISION", "main"),
        ("UPSTREAM_REMOTE", ""),
        ("UPSTREAM_URL", "u"),
        ("SKIP_UPSTREAM_FETCH", "true"),
        ("UPSTREAM_REF", "x"),
    ];
    let env = |name: &str| {
        table
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_string())
    };
    let custom = config(dir.path(), false, &env, &mut err).unwrap();
    assert_eq!(
        (
            custom.revision.as_str(),
            custom.remote.as_str(),
            custom.url.as_str()
        ),
        ("main", "upstream", "u")
    );
    assert!(custom.skip_fetch);
    assert!(String::from_utf8(err)
        .unwrap()
        .contains("UPSTREAM_REF is ignored"));

    let flag = config(dir.path(), true, &none, &mut Vec::new()).unwrap();
    assert!(flag.skip_fetch);
}

#[test]
fn a_missing_pin_file_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let none = |_: &str| None;
    assert!(config(dir.path(), false, &none, &mut Vec::new()).is_err());
}

#[test]
fn spawn_reports_exit_codes_and_launch_failures() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    assert_eq!(spawn(here, &argv(&[&cargo, "--version"]), true), 0);
    assert_eq!(spawn(here, &argv(&[&cargo, "--no-such-flag-xyz"]), true), 1);
    assert_eq!(
        spawn(here, &argv(&["definitely-not-a-command-xyz"]), true),
        127
    );
    assert_eq!(
        spawn(here, &argv(&["definitely-not-a-command-xyz"]), false),
        127
    );
}

#[cfg(unix)]
#[test]
fn a_signalled_step_reports_128_plus_the_signal() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(
        spawn(here, &argv(&["sh", "-c", "kill -TERM $$"]), true),
        143
    );
}
