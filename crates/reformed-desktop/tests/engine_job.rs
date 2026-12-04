//! The kill-on-close job object around the child (Windows); a no-op elsewhere, where the
//! standard input pipe's closing does the same work.

use std::process::{Command, Stdio};
#[cfg(windows)]
use std::time::{Duration, Instant};

use reformed_desktop::engine::Job;

fn fixture() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_engine-fixture"));
    command.stdin(Stdio::null()).stdout(Stdio::null());
    command
}

#[cfg(windows)]
#[test]
fn closing_the_job_ends_the_child_and_a_finished_child_cannot_join_one() {
    let mut child = fixture().arg("hang").spawn().unwrap();
    let job = Job::attach(&child).unwrap();
    assert!(child.try_wait().unwrap().is_none());
    drop(job);
    let end = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < end, "the child outlived its job");
        std::thread::sleep(Duration::from_millis(20));
    }

    // A process that has ended cannot be assigned: the error is the operating system's.
    assert!(Job::attach(&child).is_err());
}

#[cfg(not(windows))]
#[test]
fn off_windows_the_job_is_nothing() {
    let mut child = fixture().arg("hang").spawn().unwrap();
    let job = Job::attach(&child).unwrap();
    drop(job);
    assert!(child.try_wait().unwrap().is_none());
    child.kill().unwrap();
    child.wait().unwrap();
}
