// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

struct RuntimeEnvGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl RuntimeEnvGuard {
    fn set(key: &'static str, value: Option<&str>) -> Self {
        let previous = std::env::var_os(key);
        match value {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
        Self { key, previous }
    }
}

impl Drop for RuntimeEnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}

const CURRENT_THREAD_CLI_CASES: &[&[&str]] = &[
    &["reformed", "version"],
    &["reformed", "status"],
    &["reformed", "config"],
    &["reformed", "doctor"],
    &["reformed", "sessions"],
    &["reformed", "profile"],
    &["reformed", "skills"],
    &["reformed", "policy"],
    &["reformed", "audit", "verify-ledger", "/tmp/ledger.jsonl"],
    &["reformed", "storage"],
    &["reformed", "completion", "bash"],
    &["reformed", "dump"],
    &["reformed", "bench"],
    &["reformed", "migrate"],
    &["reformed", "import-agent", "codex"],
    &[
        "reformed",
        "import-hermes-sessions",
        "/tmp/export.jsonl",
        "--profile-dir",
        "/tmp/profile",
    ],
    &["reformed", "session-eval"],
    &["reformed", "route-learning"],
    &["reformed", "route-health"],
    &["reformed", "route-autotune"],
    &["reformed", "verify-provenance", "/tmp/artifact"],
    &["reformed", "rotate-provenance-key"],
    &["reformed", "incident-pack"],
    &["reformed", "insights"],
    &["reformed", "secrets"],
    &["reformed", "logs"],
    &["reformed", "backup"],
    &["reformed", "import", "/tmp/archive.tar.gz"],
    &["reformed", "uninstall"],
    &["reformed", "gateway", "migrate", "--multiplex"],
    &["reformed", "gateway", "ensure"],
    &["reformed", "cron"],
    &["reformed", "cron", "list"],
    &["reformed", "cron", "status"],
    &["reformed", "cron", "history"],
    &["reformed", "cron", "inbox"],
    &["reformed", "-z", "ignored", "policy"],
    &["reformed", "-z", "ignored", "storage"],
];

const MULTI_THREAD_CLI_CASES: &[&[&str]] = &[
    &["reformed"],
    &["reformed", "hermes"],
    &["reformed", "chat"],
    &["reformed", "chat", "-q", "hello"],
    &["reformed", "resume"],
    &["reformed", "-z", "hello"],
    &["reformed", "-z", "hello", "status"],
    &["reformed", "gateway"],
    &["reformed", "gateway", "run"],
    &["reformed", "gateway", "status"],
    &["reformed", "dashboard"],
    &["reformed", "serve"],
    &["reformed", "desktop-gateway", "--private"],
    &["reformed", "cron", "tick"],
    &["reformed", "cron", "run", "job-1"],
    &["reformed", "webhook", "list"],
    &["reformed", "acp"],
    &["reformed", "mcp", "serve"],
    &["reformed", "up"],
    &["reformed", "setup"],
];

#[test]
fn stack_limit_sufficient_handles_boundaries_and_unlimited() {
    let required = MAIN_RUNTIME_STACK_BYTES as u64;
    let unlimited = u64::MAX;
    assert!(stack_limit_sufficient(required, required, unlimited));
    assert!(stack_limit_sufficient(required + 1, required, unlimited));
    assert!(!stack_limit_sufficient(required - 1, required, unlimited));
    assert!(!stack_limit_sufficient(1024 * 1024, required, unlimited));
    assert!(stack_limit_sufficient(unlimited, required, unlimited));
    assert!(stack_limit_sufficient(0, required, 0));
}

#[cfg(unix)]
#[test]
fn main_thread_has_sufficient_stack_matches_unix_rlimit() {
    // SAFETY: an all-zero `libc::rlimit` is a valid value of this plain C struct.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
    // SAFETY: `RLIMIT_STACK` is a valid resource and `limit` is a live, writable `rlimit`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe { libc::getrlimit(libc::RLIMIT_STACK, &mut limit) } == 0;
    #[allow(clippy::unnecessary_cast)]
    let expected = ok
        && stack_limit_sufficient(
            limit.rlim_cur as u64,
            MAIN_RUNTIME_STACK_BYTES as u64,
            libc::RLIM_INFINITY as u64,
        );
    assert_eq!(main_thread_has_sufficient_stack(), expected);
}

#[cfg(unix)]
#[test]
fn main_thread_has_sufficient_stack_rejects_one_mib_unix_stack() {
    const PROBE_ENV: &str = "HERMES_TEST_ONE_MIB_STACK_PROBE";
    if std::env::var_os(PROBE_ENV).is_some() {
        assert!(!main_thread_has_sufficient_stack());
        return;
    }
    let exe = std::env::current_exe().expect("locate test binary"); // nosemgrep: rust.lang.security.current-exe.current-exe
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(
            "ulimit -s 1024 && exec \"$0\" --exact tests::main_thread_has_sufficient_stack_rejects_one_mib_unix_stack --test-threads=1 --nocapture",
        )
        .arg(exe)
        .env(PROBE_ENV, "1")
        .output()
        .expect("spawn 1 MiB stack probe");
    assert!(output.status.success());
}

#[test]
fn runtime_worker_threads_clamps_default_and_honours_valid_override() {
    assert_eq!(runtime_worker_threads(0, None), 1);
    assert_eq!(runtime_worker_threads(1, None), 1);
    assert_eq!(runtime_worker_threads(2, None), 2);
    assert_eq!(runtime_worker_threads(3, None), 3);
    assert_eq!(runtime_worker_threads(4, None), 4);
    assert_eq!(runtime_worker_threads(16, None), 4);

    assert_eq!(runtime_worker_threads(16, Some("8")), 8);
    assert_eq!(runtime_worker_threads(16, Some(" 1 ")), 1);
    assert_eq!(runtime_worker_threads(16, Some("0")), 4);
    assert_eq!(runtime_worker_threads(16, Some("")), 4);
    assert_eq!(runtime_worker_threads(16, Some("invalid")), 4);
    assert_eq!(runtime_worker_threads(16, Some("-2")), 4);
}

#[test]
fn uses_current_thread_runtime_separates_local_commands_from_agent_paths() {
    use clap::Parser;

    for args in CURRENT_THREAD_CLI_CASES {
        let cli = Cli::try_parse_from(*args).expect("parse current-thread CLI case");
        assert!(
            uses_current_thread_runtime(&cli),
            "expected current_thread runtime for {args:?}"
        );
    }
    for args in MULTI_THREAD_CLI_CASES {
        let cli = Cli::try_parse_from(*args).expect("parse multi-thread CLI case");
        assert!(
            !uses_current_thread_runtime(&cli),
            "expected multi_thread runtime for {args:?}"
        );
    }
}

#[test]
fn build_cli_runtime_applies_flavor_and_worker_cap() {
    let _guard = env_lock();
    let _unset = RuntimeEnvGuard::set("TOKIO_WORKER_THREADS", None);

    let current = build_cli_runtime(true);
    assert_eq!(
        current.handle().runtime_flavor(),
        tokio::runtime::RuntimeFlavor::CurrentThread
    );
    drop(current);

    let default_workers = detected_runtime_worker_threads();
    assert!((1..=MAX_RUNTIME_WORKER_THREADS).contains(&default_workers));
    let multi = build_cli_runtime(false);
    assert_eq!(
        multi.handle().runtime_flavor(),
        tokio::runtime::RuntimeFlavor::MultiThread
    );
    assert_eq!(multi.metrics().num_workers(), default_workers);
    drop(multi);

    {
        let _three = RuntimeEnvGuard::set("TOKIO_WORKER_THREADS", Some("3"));
        assert_eq!(detected_runtime_worker_threads(), 3);
        let overridden = build_cli_runtime(false);
        assert_eq!(overridden.metrics().num_workers(), 3);
        drop(overridden);

        let _two = RuntimeEnvGuard::set("TOKIO_WORKER_THREADS", Some("2"));
        assert_eq!(detected_runtime_worker_threads(), 2);
    }
    assert_eq!(detected_runtime_worker_threads(), default_workers);
}

#[test]
fn run_on_runtime_returns_prepared_failure_and_local_success() {
    let _guard = env_lock();
    let failed = run_on_runtime(vec![
        "reformed".into(),
        "gateway".into(),
        "status".into(),
        "--multiplex".into(),
    ]);
    assert_eq!(failed, ExitCode::FAILURE);

    let _home_guard = RuntimeEnvGuard::set("HERMES_HOME", None);
    let home = tempfile::tempdir().expect("tempdir");
    let ok = run_on_runtime(vec![
        "reformed".into(),
        "--config-dir".into(),
        home.path().as_os_str().to_os_string(),
        "storage".into(),
    ]);
    assert_eq!(ok, ExitCode::SUCCESS);
}
