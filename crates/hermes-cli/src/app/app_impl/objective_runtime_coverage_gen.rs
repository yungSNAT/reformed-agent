// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[test]
fn stream_extra_event_leaves_an_empty_handle_slot_available() {
    if run_isolated("stream_extra_event_leaves_an_empty_handle_slot_available") {
        return;
    }

    let shared = Arc::new(StdMutex::new(None));

    App::push_stream_extra_event(&shared, serde_json::json!({"event": "test"}));

    assert!(shared
        .try_lock()
        .expect("pushing an event should leave the slot unlocked")
        .is_none());
}

#[test]
fn status_preview_collapses_whitespace_and_truncates_by_character() {
    if run_isolated("status_preview_collapses_whitespace_and_truncates_by_character") {
        return;
    }

    assert_eq!(App::preview_for_status(" \t\n ", 8), "");
    assert_eq!(App::preview_for_status(" é\t中\n🙂 ", 5), "é 中 🙂");
    assert_eq!(App::preview_for_status("  é中🙂\tfin  ", 4), "é中🙂…");
    assert_eq!(App::preview_for_status("é中", 1), "…");
    assert_eq!(App::preview_for_status("é中", 0), "…");
}

#[test]
fn objective_runtime_reads_normalized_environment() {
    if run_isolated("objective_runtime_reads_normalized_environment") {
        return;
    }

    // The retry and enforcer keys are shared with the rest of the crate.
    // Run the environment cases in a separate copy of the test binary.
    const CHILD: &str = "HERMES_OBJECTIVE_RUNTIME_COVERAGE_CHILD";
    if std::env::var(CHILD).ok().as_deref() != Some("1") {
        let (_, module) = module_path!()
            .split_once("::")
            .expect("this test belongs to a child module");
        let test = format!("{module}::objective_runtime_reads_normalized_environment");
        let output = std::process::Command::new(
            std::env::current_exe().expect("locate the current test binary"), // nosemgrep: rust.lang.security.current-exe.current-exe
        )
        .args(["--exact", test.as_str(), "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .expect("run the isolated environment test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let status = output.status;
        assert!(
            status.success() && stdout.contains("running 1 test"),
            "isolated test exited with {status}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        return;
    }

    use hermes_core::runtime_env;
    let flag = "HERMES_TEST_OBJECTIVE_RUNTIME_FLAG";
    runtime_env::set(flag, "original");
    {
        let _nested = runtime_env::ScopedOverride::set(flag, "override");
        assert_eq!(runtime_env::var(flag).as_deref(), Ok("override"));
    }
    assert_eq!(runtime_env::var(flag).as_deref().ok(), Some("original"));
    assert!(!App::set_env_if_changed(flag, " \t\n "));
    assert_eq!(runtime_env::var(flag).as_deref().ok(), Some("original"));
    assert!(App::set_env_if_changed(flag, " \tTrUe\n "));
    assert_eq!(runtime_env::var(flag).as_deref().ok(), Some("TrUe"));
    assert!(!App::set_env_if_changed(flag, " TrUe "));
    assert_eq!(runtime_env::var(flag).as_deref().ok(), Some("TrUe"));

    for value in [" 1 ", " TrUe ", " YES ", " On "] {
        runtime_env::set(flag, value);
        assert_eq!(App::bool_env(flag), Some(true), "{value:?}");
    }
    for value in [" 0 ", " FaLsE ", " NO ", " Off "] {
        runtime_env::set(flag, value);
        assert_eq!(App::bool_env(flag), Some(false), "{value:?}");
    }
    runtime_env::set(flag, " maybe ");
    assert_eq!(App::bool_env(flag), None);
    runtime_env::remove(flag);
    assert_eq!(App::bool_env(flag), None);

    let auth = "HERMES_AUTH_REFRESH_MAX_RETRIES";
    let quorum = "HERMES_QUORUM_VOTER_MAX_RETRIES";
    runtime_env::set(auth, "9");
    for value in [" Off ", " UnLiMiTeD ", " infinite ", " MAX "] {
        runtime_env::set(quorum, value);
        assert_eq!(App::quorum_voter_retry_limit(), 16, "{value:?}");
    }
    runtime_env::set(quorum, " 1 ");
    assert_eq!(App::quorum_voter_retry_limit(), 2);
    runtime_env::set(quorum, " 4 ");
    assert_eq!(App::quorum_voter_retry_limit(), 4);
    for value in ["0", "invalid"] {
        runtime_env::set(quorum, value);
        assert_eq!(App::quorum_voter_retry_limit(), 9, "{value:?}");
    }
    runtime_env::set(auth, "1");
    assert_eq!(App::quorum_voter_retry_limit(), 6);

    let enforcer = "HERMES_OBJECTIVE_EXECUTION_ENFORCER";
    for value in [" 0 ", " FaLsE ", " OFF ", " No "] {
        runtime_env::set(enforcer, value);
        assert!(!App::objective_execution_enforcer_enabled(), "{value:?}");
    }
    runtime_env::set(enforcer, " yes ");
    assert!(App::objective_execution_enforcer_enabled());
    runtime_env::remove(enforcer);
    assert!(App::objective_execution_enforcer_enabled());
}

#[test]
fn transient_retry_classification_checks_messages_across_error_variants() {
    if run_isolated("transient_retry_classification_checks_messages_across_error_variants") {
        return;
    }

    for error in [
        AgentError::LlmApi("RATE LIMIT exceeded".into()),
        AgentError::Config("Connection REFUSED while loading settings".into()),
        AgentError::ToolExecution("Worker TIMED OUT".into()),
        AgentError::Gateway("Upstream returned HTTP 502".into()),
        AgentError::AuthFailed("Provider REJECTED the request".into()),
        AgentError::Io("Connection RESET by peer".into()),
    ] {
        assert!(App::is_transient_retryable_error(&error), "{error:?}");
    }

    for error in [
        AgentError::Config("Unknown option".into()),
        AgentError::AuthFailed("Invalid credentials".into()),
        AgentError::Io("Permission denied".into()),
        AgentError::Timeout("request timed out".into()),
    ] {
        assert!(!App::is_transient_retryable_error(&error), "{error:?}");
    }
}

#[test]
fn status_only_output_distinguishes_blank_output_from_execution_evidence() {
    if run_isolated("status_only_output_distinguishes_blank_output_from_execution_evidence") {
        return;
    }

    assert!(App::looks_like_status_only_output(" \n\t "));
    assert!(App::looks_like_status_only_output("I WILL check the file."));
    assert!(!App::looks_like_status_only_output(
        "Verified the result: exit code 0. Next I will summarize it."
    ));
}

#[cfg(any(unix, windows))]
#[test]
fn objective_pid_probe_reports_the_current_process_alive() {
    if run_isolated("objective_pid_probe_reports_the_current_process_alive") {
        return;
    }

    assert!(App::objective_pid_is_alive(std::process::id()));
}

#[cfg(windows)]
#[test]
fn objective_pid_probe_rejects_invalid_and_exited_processes() {
    assert!(!App::objective_pid_is_alive(0));
    let mut child = std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "exit 0"])
        .spawn()
        .unwrap();
    assert!(child.wait().unwrap().success());
    assert!(!App::objective_pid_is_alive(child.id()));
}

#[cfg(target_os = "linux")]
#[test]
fn objective_pid_probe_rejects_a_pid_above_the_kernel_limit() {
    if run_isolated("objective_pid_probe_rejects_a_pid_above_the_kernel_limit") {
        return;
    }

    // Linux cannot allocate a PID this large, even with pid_max raised.
    assert!(!App::objective_pid_is_alive(0x7fff_ffff));
}

/// Re-runs one test of this module alone in a child test process with the isolation marker set,
/// because these tests change process-wide state. Returns true in the parent (which then returns)
/// once the child passed, and false inside the child, which runs the test body.
fn run_isolated(test: &str) -> bool {
    if std::env::var_os("HERMES_COVERAGE_GEN_ISOLATED").is_some() {
        return false;
    }
    let path = format!("{}::{test}", module_path!());
    let name = path
        .split_once("::")
        .map_or(path.as_str(), |(_, rest)| rest);
    let out = std::process::Command::new(std::env::current_exe().expect("test binary")) // nosemgrep: rust.lang.security.current-exe.current-exe
        .args([name, "--exact", "--test-threads=1", "--nocapture"])
        .env("HERMES_COVERAGE_GEN_ISOLATED", "1")
        .output()
        .expect("run the isolated test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "isolated test {name} failed:\n{stdout}\n{stderr}"
    );
    true
}
