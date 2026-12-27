// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

const SEQUENCE: &str = "\x1b]52;c;zrvwn6aA\x07";

#[test]
fn any_ssh_variable_means_the_user_is_elsewhere() {
    for name in ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"] {
        assert!(over_ssh(|key| (key == name).then(|| "set".to_string())));
        assert!(!over_ssh(|key| (key == name).then(String::new)));
    }
    assert!(!over_ssh(|_| None));
}

#[test]
fn only_a_terminal_over_ssh_gets_the_text() {
    let ssh = |_: &str| Some("set".to_string());
    assert!(uses_terminal(true, ssh));
    assert!(!uses_terminal(false, ssh));
    assert!(!uses_terminal(true, |_| None));
}

#[test]
fn tmux_loads_its_buffer_only_inside_tmux() {
    let inside = |key: &str| (key == "TMUX").then(|| "/tmp/tmux-1000/default,1,0".to_string());
    let command = tmux_command(inside).expect("inside tmux");
    assert_eq!(command.get_program(), "tmux");
    assert!(command.get_args().eq(["load-buffer", "-w", "-"]));
    assert!(tmux_command(|_| None).is_none());
    assert!(tmux_command(|_| Some(String::new())).is_none());
}

#[test]
fn text_reaches_the_terminal_as_osc_52() {
    let mut output = Vec::new();
    assert_eq!(send("λ🦀", None, &mut output).unwrap(), Copied::Terminal);
    assert_eq!(String::from_utf8(output).unwrap(), SEQUENCE);
}

#[test]
fn a_missing_tmux_falls_back_to_the_terminal() {
    let missing = Command::new("no-such-program-for-the-clipboard-test");
    let mut output = Vec::new();
    assert_eq!(
        send("λ🦀", Some(missing), &mut output).unwrap(),
        Copied::Terminal
    );
    assert_eq!(String::from_utf8(output).unwrap(), SEQUENCE);
}

#[cfg(unix)]
#[test]
fn tmux_gets_the_text_and_a_failure_falls_back_to_the_terminal() {
    let folder = tempfile::tempdir().unwrap();
    let copied = folder.path().join("copied");
    let shell = |script: &str| {
        let mut command = Command::new("sh");
        command.args(["-c", script, "sh"]).arg(&copied);
        command
    };

    let mut output = Vec::new();
    let sent = send("λ🦀", Some(shell("cat > \"$1\"")), &mut output);
    assert_eq!(sent.unwrap(), Copied::Terminal);
    assert_eq!(std::fs::read_to_string(&copied).unwrap(), "λ🦀");
    assert!(output.is_empty());

    let refused = send("λ🦀", Some(shell("cat > /dev/null; exit 1")), &mut output);
    assert_eq!(refused.unwrap(), Copied::Terminal);
    assert_eq!(String::from_utf8(output).unwrap(), SEQUENCE);
}

#[cfg(unix)]
#[test]
fn a_stuck_command_is_stopped() {
    let mut stuck = Command::new("sleep");
    stuck.arg("60");
    let started = Instant::now();
    // More than a pipe holds, so writing blocks too.
    let text = "x".repeat(1 << 20);
    assert!(!feed(stuck, &text, Duration::from_millis(50)));
    assert!(started.elapsed() < Duration::from_secs(30));
}

#[test]
fn a_closed_terminal_is_reported() {
    let mut full: &mut [u8] = &mut [0; 4];
    let error = send("text", None, &mut full).map_err(|err| err.to_string());
    assert!(report(error, 4).starts_with("Clipboard unavailable ("));
}

#[test]
fn a_copy_over_ssh_says_the_terminal_may_block_it() {
    let text = report(Ok(Copied::Terminal), 2);
    assert!(
        text.starts_with("Sent latest assistant message (2 chars) to your terminal's clipboard.")
    );
    assert!(text.contains("OSC 52"));
}
