//! The repository-local CI contract: the gates a contributor runs to reproduce CI.
//!
//! Each step runs as its own process and the first failure ends the run with that
//! step's exit code.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::Args;

const BRANCH: &str = "parity-reference";
const PIN: &str = "docs/parity/upstream-reference.txt";

#[derive(Args, Debug)]
#[command(
    after_help = "Run the repository-local CI contract. This is the authoritative gate for local\n\
changes; hosted GitHub Actions are a convenience mirror when they run.\n\n\
The parity gates compare against one pinned upstream revision, recorded in\n\
docs/parity/upstream-reference.txt and fetched as upstream/parity-reference, so\n\
a result depends on the change under test and not on that day's upstream. The\n\
scheduled parity audit reports drift from upstream's live main.\n\n\
Environment:\n  \
CARGO_TARGET_DIR       Optional external Cargo target directory.\n  \
CARGO_INCREMENTAL      Optional Cargo incremental setting.\n  \
PARITY_PYTHON          Python with pytest 9.2.0 for parity governance tests (default: python3).\n  \
UPSTREAM_REMOTE        Upstream remote name (default: upstream).\n  \
UPSTREAM_URL           Upstream remote URL (default: NousResearch/hermes-agent).\n  \
UPSTREAM_REVISION      Upstream commit or branch to gate against (default: the\n                         \
pinned revision; use main to measure current drift).\n  \
SKIP_UPSTREAM_FETCH    true/false; use the existing upstream/parity-reference."
)]
pub struct RepoCiArgs {
    /// Use the existing upstream/parity-reference instead of fetching it.
    #[arg(long)]
    skip_upstream_fetch: bool,
}

struct Config {
    root: PathBuf,
    remote: String,
    url: String,
    revision: String,
    skip_fetch: bool,
}

impl Config {
    fn upstream_ref(&self) -> String {
        format!("{}/{BRANCH}", self.remote)
    }
}

/// A set but empty variable counts as unset, as with the shell's `${NAME:-default}`.
fn var(get: &dyn Fn(&str) -> Option<String>, name: &str, default: &str) -> String {
    get(name)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn config(
    root: &Path,
    flag: bool,
    get: &dyn Fn(&str) -> Option<String>,
    err: &mut dyn Write,
) -> Result<Config, String> {
    if get("UPSTREAM_REF").is_some_and(|value| !value.is_empty()) {
        let _ = writeln!(
            err,
            "run-repo-ci: UPSTREAM_REF is ignored; the parity gates use the pinned revision (set UPSTREAM_REVISION to compare against another)."
        );
    }
    let revision = match get("UPSTREAM_REVISION").filter(|value| !value.is_empty()) {
        Some(value) => value,
        None => {
            let path = root.join(PIN);
            let text = std::fs::read_to_string(&path)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            text.split_whitespace().collect()
        }
    };
    Ok(Config {
        root: root.to_path_buf(),
        remote: var(get, "UPSTREAM_REMOTE", "upstream"),
        url: var(
            get,
            "UPSTREAM_URL",
            "https://github.com/NousResearch/hermes-agent.git",
        ),
        revision,
        skip_fetch: flag || get("SKIP_UPSTREAM_FETCH").as_deref() == Some("true"),
    })
}

type Argv = Vec<String>;

fn argv(parts: &[&str]) -> Argv {
    parts.iter().map(|part| (*part).to_string()).collect()
}

fn tool(rest: &[&str]) -> Argv {
    let mut command = argv(&[
        "cargo",
        "run",
        "--locked",
        "-q",
        "-p",
        "hermes-parity-tools",
        "--",
    ]);
    command.extend(rest.iter().map(|part| (*part).to_string()));
    command
}

/// The workspace tests: nextest when it is installed, plain `cargo test` otherwise.
fn workspace_tests(nextest: bool) -> Vec<Argv> {
    if nextest {
        vec![
            argv(&[
                "cargo",
                "nextest",
                "run",
                "--locked",
                "--workspace",
                "--no-fail-fast",
            ]),
            argv(&["cargo", "test", "--workspace", "--locked", "--doc"]),
        ]
    } else {
        vec![argv(&["cargo", "test", "--workspace"])]
    }
}

/// Every step after the upstream refresh, in order.
fn steps(upstream_ref: &str) -> Vec<Argv> {
    let mut plan = vec![
        argv(&["bash", "scripts/run-python-parity-governance-tests.sh"]),
        tool(&[
            "generate-parity-matrix",
            "--local-ref",
            "HEAD",
            "--upstream-branch",
            BRANCH,
            "--no-fetch",
        ]),
        tool(&[
            "generate-workstream-status",
            "--upstream-ref",
            upstream_ref,
            "--no-fetch",
        ]),
        tool(&["generate-test-intent-mapping"]),
        tool(&[
            "validate-intentional-divergence",
            "--check",
            "--allow-warnings",
            "--upstream-ref",
            upstream_ref,
            "--no-fetch",
        ]),
        tool(&["generate-test-coverage-audit"]),
        tool(&["generate-test-coverage-audit", "--check"]),
        tool(&["generate-adapter-matrix"]),
        tool(&[
            "generate-shared-diff-backlog",
            "--local-ref",
            "HEAD",
            "--no-fetch",
            "--upstream-branch",
            BRANCH,
        ]),
        tool(&[
            "generate-upstream-patch-queue",
            "--local-ref",
            "HEAD",
            "--max-commits",
            "0",
            "--upstream-branch",
            BRANCH,
            "--no-fetch",
        ]),
        tool(&["generate-global-parity-proof"]),
        tool(&["generate-release-readiness-summary", "--check"]),
        argv(&["cargo", "fmt", "--all", "--check"]),
        argv(&["bash", "scripts/clippy-warning-gate.sh", "--check"]),
        argv(&[
            "cargo",
            "test",
            "-p",
            "hermes-source-parity-tests",
            "--test",
            "rust_module_size_policy",
            "--",
            "--nocapture",
        ]),
        argv(&["bash", "scripts/check-runtime-placeholders.sh"]),
    ];
    // Empty marker: the workspace tests, chosen when this point is reached.
    plan.push(Vec::new());
    plan.extend([
        tool(&["check-fork-carry"]),
        argv(&["cargo", "test", "-p", "hermes-parity-tests"]),
        argv(&[
            "cargo",
            "test",
            "-p",
            "hermes-source-parity-tests",
            "--test",
            "cli_command_contract",
        ]),
        argv(&[
            "cargo",
            "test",
            "-p",
            "hermes-protocol-parity-tests",
            "--test",
            "protocol_differential_contracts",
        ]),
        tool(&[
            "run-upstream-slash-parity-gate",
            "--upstream-ref",
            upstream_ref,
        ]),
        tool(&[
            "run-upstream-surface-coverage-gate",
            "--repo-root",
            ".",
            "--upstream-ref",
            upstream_ref,
            "--local-ref",
            "HEAD",
        ]),
        argv(&[
            "cargo",
            "test",
            "-p",
            "hermes-source-parity-tests",
            "--test",
            "global_parity_governance",
        ]),
    ]);
    for script in [
        "scripts/upstream_webhook_sync.py",
        "scripts/publish_automation_summary.py",
    ] {
        plan.push(argv(&["python3", "-m", "py_compile", script]));
    }
    plan
}

/// Runs one command and returns its exit code. `quiet` hides its output.
type Runner<'a> = dyn FnMut(&[String], bool) -> i32 + 'a;

fn run_step(command: &[String], out: &mut dyn Write, runner: &mut Runner) -> i32 {
    let _ = write!(out, "\n[repo-ci] {}\n", command.join(" "));
    runner(command, false)
}

fn execute(config: &Config, out: &mut dyn Write, runner: &mut Runner) -> i32 {
    let upstream_ref = config.upstream_ref();
    if config.skip_fetch {
        let _ = writeln!(
            out,
            "[repo-ci] skipping upstream fetch; using {upstream_ref} as-is"
        );
    } else {
        let root = config.root.display().to_string();
        let has_remote = runner(
            &argv(&["git", "-C", &root, "remote", "get-url", &config.remote]),
            true,
        ) == 0;
        if !has_remote {
            let code = runner(
                &argv(&[
                    "git",
                    "-C",
                    &root,
                    "remote",
                    "add",
                    &config.remote,
                    &config.url,
                ]),
                false,
            );
            if code != 0 {
                return code;
            }
        }
        let refspec = format!("+{}:refs/remotes/{upstream_ref}", config.revision);
        let fetch = argv(&[
            "git",
            "-C",
            &root,
            "fetch",
            "--no-tags",
            "--depth=1",
            &config.remote,
            &refspec,
        ]);
        let code = run_step(&fetch, out, runner);
        if code != 0 {
            return code;
        }
    }
    for step in steps(&upstream_ref) {
        let batch = if step.is_empty() {
            let nextest = runner(&argv(&["cargo", "nextest", "--version"]), true) == 0;
            workspace_tests(nextest)
        } else {
            vec![step]
        };
        for command in batch {
            let code = run_step(&command, out, runner);
            if code != 0 {
                return code;
            }
        }
    }
    let _ = write!(out, "\n[repo-ci] PASS\n");
    0
}

/// The exit code the shell reports for a finished process.
fn exit_code(status: std::process::ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    status.code().unwrap_or(1)
}

fn spawn(root: &Path, command: &[String], quiet: bool) -> i32 {
    let mut process = Command::new(&command[0]);
    process.args(&command[1..]).current_dir(root);
    if quiet {
        process.stdout(Stdio::null()).stderr(Stdio::null());
    }
    match process.status() {
        Ok(status) => exit_code(status),
        Err(error) => {
            if !quiet {
                eprintln!("run-repo-ci: {}: {error}", command[0]);
            }
            127
        }
    }
}

pub fn run(args: RepoCiArgs) -> Result<i32, String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = root
        .canonicalize()
        .map_err(|error| format!("{}: {error}", root.display()))?;
    let get = |name: &str| std::env::var(name).ok();
    let mut err = std::io::stderr();
    let config = config(&root, args.skip_upstream_fetch, &get, &mut err)?;
    let mut out = std::io::stdout();
    let code = execute(&config, &mut out, &mut |command, quiet| {
        let _ = std::io::stdout().flush();
        spawn(&config.root, command, quiet)
    });
    Ok(code)
}

#[cfg(test)]
mod tests {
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
        assert!(out.starts_with(
            "[repo-ci] skipping upstream fetch; using upstream/parity-reference as-is\n"
        ));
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
}
