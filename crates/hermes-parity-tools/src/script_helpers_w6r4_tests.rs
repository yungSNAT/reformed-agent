use std::ffi::OsStr;
use std::path::PathBuf;

use super::rerun_test_isolated;

const STAGE: &str = "HERMES_PARITY_W6R4_RERUN_STAGE";
const PROBE: &str = "GIT_W6R4_PROBE";
const TEST: &str = "rerun_test_isolated_removes_inherited_git_variables";

fn assert_child_passed(output: std::process::Output) {
    assert!(
        output.status.success(),
        "isolated child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn rerun_test_isolated_removes_inherited_git_variables() {
    match std::env::var_os(STAGE).as_deref().and_then(OsStr::to_str) {
        Some("inner") => assert_eq!(std::env::var_os(PROBE), None),
        Some("outer") => {
            // This child inherited the probe, so rerunning from here has to strip it.
            assert_eq!(std::env::var_os(PROBE).as_deref(), Some(OsStr::new("1")));
            let home = PathBuf::from(std::env::var_os("HOME").unwrap());
            assert_child_passed(rerun_test_isolated(
                module_path!(),
                TEST,
                &home,
                &[(STAGE, OsStr::new("inner"))],
            ));
        }
        _ => {
            let home = tempfile::tempdir().unwrap();
            assert_child_passed(rerun_test_isolated(
                module_path!(),
                TEST,
                home.path(),
                &[(STAGE, OsStr::new("outer")), (PROBE, OsStr::new("1"))],
            ));
        }
    }
}
