use std::fs;

use hermes_core::runtime_lifecycle::estop::{EstopMarker, ESTOP_FILENAME};
use tempfile::tempdir;

use super::*;
use crate::runner::tests::EnvGuard;

#[test]
fn estop_dispatch_gate_allows_clear_and_defers_engaged_and_corrupt() {
    let dir = tempdir().expect("tempdir");
    let marker = EstopMarker::for_hermes_home(dir.path());

    let clear = check_dispatch_estop(dir.path());
    assert_eq!(clear, CronDispatchGate::Allow);
    assert!(clear.is_allowed());
    assert_eq!(clear.deferral_message(), None);
    assert!(check_dispatch_allowed(dir.path()).is_ok());

    let state = marker
        .engage_at("ops", "freeze scheduled jobs", 1_700_000_001_000)
        .expect("engage estop");
    let engaged = check_dispatch_estop(dir.path());
    assert_eq!(engaged, CronDispatchGate::DeferEngaged(state));
    assert!(!engaged.is_allowed());
    let engaged_msg = engaged
        .deferral_message()
        .expect("engaged deferral message");
    assert!(engaged_msg.contains("ops"));
    assert!(engaged_msg.contains("freeze scheduled jobs"));
    let engaged_err = check_dispatch_allowed(dir.path()).expect_err("must defer when engaged");
    assert!(matches!(engaged_err, CronError::Scheduler(_)));

    // Corrupt marker must fail closed and defer dispatch rather than allowing runs.
    fs::write(dir.path().join(ESTOP_FILENAME), b"{corrupt").expect("write corrupt estop");
    let corrupt = check_dispatch_estop(dir.path());
    assert!(matches!(
        corrupt,
        CronDispatchGate::DeferCorruptFailClosed { .. }
    ));
    assert!(!corrupt.is_allowed());
    let corrupt_msg = corrupt
        .deferral_message()
        .expect("corrupt deferral message");
    assert!(corrupt_msg.contains("fail-closed"));
    let corrupt_err = check_dispatch_allowed(dir.path()).expect_err("must defer when corrupt");
    assert!(matches!(corrupt_err, CronError::Scheduler(_)));

    assert_eq!(marker.clear(), Ok(true));
    assert_eq!(check_dispatch_estop(dir.path()), CronDispatchGate::Allow);
}

#[tokio::test]
async fn async_and_default_home_estop_dispatch_gates_reflect_marker_state() {
    let dir = tempdir().expect("tempdir");
    let marker = EstopMarker::for_hermes_home(dir.path());

    assert_eq!(
        check_dispatch_estop_async(dir.path().to_path_buf()).await,
        CronDispatchGate::Allow
    );
    marker
        .engage_async("oncall", "async pause")
        .await
        .expect("engage async");
    let gate = check_dispatch_estop_async(dir.path().to_path_buf()).await;
    assert!(matches!(gate, CronDispatchGate::DeferEngaged(ref s) if s.actor == "oncall"));

    {
        let _lock = crate::test_env_lock();
        let home_str = dir.path().to_str().expect("utf-8 tempdir path");
        let _guard = EnvGuard::set("HERMES_HOME", home_str);
        assert!(matches!(
            check_default_dispatch_estop(),
            CronDispatchGate::DeferEngaged(_)
        ));
    }

    assert_eq!(marker.clear_async().await, Ok(true));
    assert_eq!(
        check_dispatch_estop_async(dir.path().to_path_buf()).await,
        CronDispatchGate::Allow
    );
}
