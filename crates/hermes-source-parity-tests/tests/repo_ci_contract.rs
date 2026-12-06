//! The local CI runner (`run-repo-ci` in hermes-parity-tools) mirrors the hosted
//! workflow's gates, and both compare against the pinned upstream revision.

use std::fs;
use std::path::PathBuf;

const RUNNER: &str = "crates/hermes-parity-tools/src/repo_ci.rs";

/// The runner builds each command from quoted pieces, so every piece of the CI command must appear there.
fn assert_runner_has(source: &str, command: &str) {
    let pieces = command
        .strip_prefix("cargo run --locked -q -p hermes-parity-tools -- ")
        .unwrap_or(command);
    for piece in pieces.split_whitespace() {
        assert!(
            source.contains(&format!("\"{piece}\"")),
            "run-repo-ci lacks {piece:?} of: {command}"
        );
    }
}

fn read(path: &str) -> String {
    let full = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path);
    fs::read_to_string(&full)
        .unwrap_or_else(|err| panic!("read {}: {err}", full.display()))
        .replace("\r\n", "\n")
}

#[test]
fn repo_ci_runner_exists_and_declares_authority() {
    let text = read(RUNNER);
    assert!(text.contains("repository-local CI contract"));
    assert!(text.contains("hosted GitHub Actions are a convenience mirror"));
    assert!(text.contains("refs/remotes/"));
    assert!(text.contains("[repo-ci] PASS"));
}

#[test]
fn parity_gates_use_the_pinned_upstream_revision() {
    let revision = read("docs/parity/upstream-reference.txt");
    let revision = revision.trim();
    assert_eq!(revision.len(), 40, "{revision}");
    assert!(revision
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

    let script = read(RUNNER);
    let workflow = read(".github/workflows/ci.yml");
    assert!(script.contains("docs/parity/upstream-reference.txt"));
    assert!(workflow.contains("docs/parity/upstream-reference.txt"));
    // A gate that fetched or named upstream's live main would move with it.
    assert!(!script.contains("refs/heads/main"));
    assert!(!workflow.contains("upstream/main"));
    assert!(!workflow.contains("upstream main"));
}

#[test]
fn scheduled_audit_builds_proof_from_single_revision_pair_before_readiness() {
    let audit = read(".github/workflows/parity-audit.yml");
    assert_eq!(audit.matches("git fetch ").count(), 1);
    assert!(!audit.contains("origin/main"));
    assert!(audit.contains("git worktree add --detach ../hermes-agent \"$upstream_sha\""));
    let commands = [
        "generate-upstream-patch-queue",
        "generate-test-coverage-audit",
        "generate-global-parity-proof",
        "generate-release-readiness-summary",
        "Report fork carry contracts",
        "Bind report artifacts to the audit revisions",
        "Upload parity artifacts",
    ];
    let mut remaining = audit.as_str();
    for command in commands {
        let (_, after) = remaining
            .split_once(command)
            .unwrap_or_else(|| panic!("scheduled audit omitted or reordered {command}"));
        remaining = after;
    }
    assert!(remaining.contains(".sync-reports/parity-audit-snapshot.json"));
    assert!(remaining.contains(".sync-reports/fork-carry-contracts.md"));
}

#[test]
fn repo_ci_runner_covers_workflow_test_job_gates() {
    let script = read(RUNNER);
    let workflow = read(".github/workflows/ci.yml");
    for command in [
        "bash scripts/run-python-parity-governance-tests.sh",
        "cargo run --locked -q -p hermes-parity-tools -- generate-parity-matrix --local-ref HEAD",
        "cargo run --locked -q -p hermes-parity-tools -- generate-workstream-status",
        "cargo run --locked -q -p hermes-parity-tools -- generate-test-intent-mapping",
        "cargo run --locked -q -p hermes-parity-tools -- generate-test-coverage-audit --check",
        "cargo run --locked -q -p hermes-parity-tools -- generate-adapter-matrix",
        "cargo run --locked -q -p hermes-parity-tools -- validate-intentional-divergence --check --allow-warnings",
        "cargo run --locked -q -p hermes-parity-tools -- generate-shared-diff-backlog --local-ref HEAD --no-fetch",
        "cargo run --locked -q -p hermes-parity-tools -- generate-upstream-patch-queue --local-ref HEAD --max-commits 0",
        "cargo run --locked -q -p hermes-parity-tools -- generate-global-parity-proof",
        "cargo fmt --all --check",
        "bash scripts/clippy-warning-gate.sh --check",
        "cargo test -p hermes-source-parity-tests --test rust_module_size_policy -- --nocapture",
        "bash scripts/check-runtime-placeholders.sh",
        "cargo nextest run --locked --workspace --no-fail-fast",
        "cargo test --workspace --locked --doc",
        "cargo run --locked -q -p hermes-parity-tools -- check-fork-carry",
        "cargo test -p hermes-parity-tests",
        "cargo test -p hermes-source-parity-tests --test cli_command_contract",
        "cargo test -p hermes-protocol-parity-tests --test protocol_differential_contracts",
        "cargo test -p hermes-source-parity-tests --test global_parity_governance",
        "cargo run --locked -q -p hermes-parity-tools -- run-upstream-slash-parity-gate --upstream-ref",
        "cargo run --locked -q -p hermes-parity-tools -- run-upstream-surface-coverage-gate --repo-root . --upstream-ref",
    ] {
        assert!(workflow.contains(command), "ci.yml lacks: {command}");
        assert_runner_has(&script, command);
    }
}

#[test]
fn readme_names_repo_ci_as_gold_standard() {
    let text = read("README.md");
    assert!(text.contains("Repo-local CI is the authoritative gate"));
    assert!(text.contains("GitHub Actions are a hosted mirror"));
    assert!(text.contains("-p hermes-parity-tools -- run-repo-ci"));
}

#[test]
fn cross_images_are_pinned_by_digest_for_every_built_target() {
    let workflow = read(".github/workflows/ci.yml");
    let cross = read("Cross.toml");
    let job = &workflow[workflow.find("  cross-build:").expect("cross-build job")..];
    let job = &job[..job.find("\n  macos-build:").unwrap_or(job.len())];
    let targets: Vec<&str> = job
        .lines()
        .filter_map(|line| line.trim().strip_prefix("- "))
        .filter(|item| !item.contains(':') && !item.contains(' '))
        .collect();
    assert!(targets.len() >= 4, "{targets:?}");
    let pinned =
        regex::Regex::new(r#"(?m)^image = "ghcr\.io/cross-rs/([a-z0-9_-]+)@sha256:[0-9a-f]{64}"$"#)
            .unwrap();
    for target in targets {
        let section = format!("[target.{target}]");
        let start = cross
            .find(&section)
            .unwrap_or_else(|| panic!("Cross.toml lacks {section}"));
        let body = &cross[start + section.len()..];
        let body = &body[..body.find("\n[").unwrap_or(body.len())];
        let image = pinned
            .captures(body)
            .unwrap_or_else(|| panic!("{section} has no image pinned by digest"));
        assert_eq!(&image[1], target, "{section} pulls another target's image");
    }
}
