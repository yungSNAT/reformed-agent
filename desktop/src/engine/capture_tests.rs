// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The output limit of a startup probe, read from memory beside a real child process.

use std::sync::mpsc::channel;

use super::*;
use crate::engine::launch_tests::CHILD_WAIT;

#[test]
fn output_is_kept_up_to_the_limit_and_refused_past_it() {
    let (_send, inbox) = channel();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let reply = |text: &str| {
        // A filter that matches no test: the child does nothing and exits with success.
        let mut child = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "no test has this name"])
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn child");
        let read = collect(&mut child, text.as_bytes(), &inbox, 4, CHILD_WAIT);
        let reply = runtime.block_on(read).expect("reply");
        let _ = child.kill();
        let _ = child.wait();
        reply
    };
    assert!(
        matches!(reply("1234"), Reply::Output(kept) if kept == b"1234"),
        "output of exactly the limit"
    );
    assert!(
        matches!(reply("12345"), Reply::Refused(kept) if kept.is_empty()),
        "output one byte over the limit"
    );
}
