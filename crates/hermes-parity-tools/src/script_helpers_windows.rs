// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Windows process-tree kill for `script_helpers`. Mutation testing runs on
//! Linux, where this file is not compiled, so `.cargo/mutants.toml` excludes it.

use std::process::{Child, Command, Stdio};
use std::time::Instant;

use super::{poll_child, POST_KILL_DRAIN_TIMEOUT};

pub(super) fn stop_tree(child: Child) {
    let taskkill = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &child.id().to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    finish_kill(child, taskkill);
}

fn finish_kill(child: Child, taskkill: std::io::Result<Child>) {
    if let Ok(mut taskkill) = taskkill {
        let deadline = Some(Instant::now() + POST_KILL_DRAIN_TIMEOUT);
        if matches!(
            poll_child(|| taskkill.try_wait(), deadline, "taskkill"),
            Ok(None)
        ) {
            // A slow taskkill still needs the root PID to discover its descendants.
            std::thread::spawn(move || {
                let _ = taskkill.wait();
                reap(child);
            });
            return;
        }
    }
    reap(child);
}

fn reap(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;
    use crate::script_helpers::PipeReader;

    #[test]
    fn missing_taskkill_still_stops_the_child() {
        let mut child = Command::new("ping")
            .args(["-n", "12", "127.0.0.1"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let reader = PipeReader::spawn(child.stdout.take().unwrap());
        finish_kill(child, Err(std::io::ErrorKind::NotFound.into()));
        assert!(reader.wait_until(Instant::now() + Duration::from_secs(2)));
    }

    #[test]
    fn delayed_taskkill_can_still_find_the_descendant() {
        let mut root = Command::new("cmd")
            .args(["/D", "/C", "ping -n 12 127.0.0.1"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = root.stdout.take().unwrap();
        pipe.read_exact(&mut [0]).unwrap();
        let descendant = PipeReader::spawn(pipe);
        let command = format!("set /p start= & taskkill /F /T /PID {}", root.id());
        let mut helper = Command::new("cmd")
            .args(["/D", "/C", &command])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut start = helper.stdin.take().unwrap();
        let (done, returned) = mpsc::channel();
        let caller = std::thread::spawn(move || {
            finish_kill(root, Ok(helper));
            done.send(()).unwrap();
        });
        returned.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!descendant.wait_until(Instant::now()));
        start.write_all(b"go\r\n").unwrap();
        assert!(descendant.wait_until(Instant::now() + Duration::from_secs(4)));
        caller.join().unwrap();
    }
}
