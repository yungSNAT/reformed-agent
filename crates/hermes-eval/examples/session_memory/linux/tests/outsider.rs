use super::*;
use std::os::unix::process::CommandExt;

#[test]
fn a_process_outside_the_sessions_cannot_join_a_session_group() {
    let dir = tempfile::tempdir().unwrap();
    let linger = dir.path().join("work/s0/.hermes/linger.pid");
    std::thread::scope(|scope| {
        let run = scope.spawn(|| run_mode(dir.path(), "hang", &["--timeout-ms", "3000"]));
        wait_for(&linger);
        let pid = fs::read_to_string(&linger).unwrap();
        let stat = fs::read(format!("/proc/{pid}/stat")).unwrap();
        let group = parse_stat(&String::from_utf8_lossy(&stat)).unwrap().pgrp;
        // This test process is the runner. A process in the runner's own POSIX session may
        // join a group in that session, and the run would then count, stop and kill it.
        let joined = std::process::Command::new("sleep")
            .arg("30")
            .process_group(i32::try_from(group).unwrap())
            .spawn();
        let report = run.join().unwrap();
        match joined {
            Ok(mut outsider) => {
                let alive = outsider.try_wait().unwrap().is_none();
                let _ = outsider.kill();
                let _ = outsider.wait();
                panic!("joined group {group}; still alive after the run: {alive}; {report:?}");
            }
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}"),
        }
    });
}
