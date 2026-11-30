use super::*;
use std::os::unix::process::CommandExt;

#[test]
fn a_process_outside_the_sessions_cannot_join_a_session_group() {
    let dir = tempfile::tempdir().unwrap();
    let linger = dir.path().join("work/s0/.hermes/linger.pid");
    std::thread::scope(|scope| {
        let run = scope.spawn(|| run_mode(dir.path(), "hang", &["--timeout-ms", "3000"]));
        wait_for(&linger);
        // The helper creates the file before it writes the pid.
        let pid = (0..1000)
            .find_map(|_| {
                let pid = fs::read_to_string(&linger).unwrap();
                if pid.is_empty() {
                    std::thread::sleep(Duration::from_millis(10));
                    return None;
                }
                Some(pid)
            })
            .unwrap_or_else(|| panic!("{} stayed empty", linger.display()));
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

#[test]
fn refuses_a_proc_from_another_pid_namespace() {
    let status = |ids: &str| Ok(format!("Name:\tx\nNSpid:\t{ids}\n").into_bytes());
    assert!(same_pid_namespace(status("42"), 42));
    // A `/proc` of an ancestor namespace lists the pid there first, even when it is the same.
    assert!(!same_pid_namespace(status("42\t42"), 42));
    assert!(!same_pid_namespace(status("7"), 42));
    assert!(!same_pid_namespace(Ok(b"Name:\tx\n".to_vec()), 42));
    assert!(!same_pid_namespace(Err(io::ErrorKind::NotFound.into()), 42));
}

#[test]
fn takes_a_bare_name_on_path_and_refuses_a_file_it_cannot_execute() {
    let dir = tempfile::tempdir().unwrap();
    assert!(cli(dir.path(), "{base_url}", &["--", "true"]).is_ok());
    let plain = tempfile::tempdir().unwrap();
    let file = plain.path().join("agent");
    fs::write(&file, "").unwrap();
    for program in [file.as_path(), plain.path()] {
        let error = cli(
            plain.path(),
            "{base_url}",
            &["--", program.to_str().unwrap()],
        );
        assert!(
            format!("{error:?}").contains("not an executable file"),
            "{error:?}"
        );
    }
}

#[test]
fn counts_a_session_that_has_not_yet_left_the_runner_group() {
    // A session counted by its pid, still in the runner's group before `setsid(2)`, brings its
    // descendants with it.
    let process = |ppid, start| Process {
        ppid,
        pgrp: 1,
        start,
    };
    let procs = HashMap::from([
        (10, process(1, 5)),
        (11, process(10, 6)),
        (12, process(1, 7)),
    ]);
    assert_eq!(
        members(&procs, &[10], &HashMap::new()),
        HashSet::from([10, 11])
    );
}
