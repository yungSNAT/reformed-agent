// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use hermes_tools::ansi_strip::strip_ansi;

/// Closes the interface with Ctrl+C and returns what the shell shows after it.
async fn text_after_closing(mut child: Child, mut terminal: File) -> String {
    let mut output = close_with_ctrl_c(&mut terminal).await;
    // Nothing prints this, so it reads until the terminal closes.
    let (_, rest) = read_for(&mut terminal, b"\0end\0", Duration::from_secs(10)).await;
    output.extend(rest);
    assert!(timeout(Duration::from_secs(10), child.wait())
        .await
        .expect("TUI shutdown timeout")
        .expect("wait for isolated CLI")
        .success());
    let output = String::from_utf8_lossy(&output);
    let (_, after) = output.rsplit_once("\x1b[?1049l").unwrap();
    let text = strip_ansi(after);
    text.replace('\r', "")
}

/// The screen's text without spaces, as a frame can skip them.
fn dense_text(output: &[u8]) -> String {
    let output = String::from_utf8_lossy(output);
    let text = strip_ansi(&output);
    text.split_whitespace().collect()
}

#[tokio::test]
async fn native_tui_says_how_to_set_up_a_provider_and_has_no_unused_chat_to_resume() {
    let sandbox = tempfile::tempdir().unwrap();
    let (child, mut terminal, _) = start_in_pty(
        sandbox.path(),
        &["--ignore-user-config", "--ignore-rules"],
        false,
    );
    let mut output = read_until(&mut terminal, b"setup").await;
    let (_, rest) = read_for(&mut terminal, b"\0end\0", Duration::from_secs(1)).await;
    output.extend(rest);
    let screen = dense_text(&output);
    assert!(screen.contains("isnotsetupyet"), "{screen}");
    let home = sandbox.path().join("hermes");
    let command = format!("reformed-C\"{}\"setup", home.display());
    assert!(screen.contains(&command), "{screen}");

    let after = text_after_closing(child, terminal).await;
    assert!(!after.to_lowercase().contains("this session"), "{after:?}");
}

#[tokio::test]
async fn native_tui_retries_without_the_old_time_and_prints_how_to_resume() {
    let provider = MockServer::start().await;
    for reply in ["QuartzEcho", "AmberEcho", "SlateEcho"] {
        let message = json!({"role": "assistant", "content": reply});
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "fixture", "object": "chat.completion", "created": 0,
                "model": "deterministic",
                "choices": [{"index": 0, "message": message, "finish_reason": "stop"}]
            })))
            .up_to_n_times(1)
            .mount(&provider)
            .await;
    }
    // `HERMES_HOME` names another home, as a shell's can.
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("other home");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(
        home.join("config.yaml"),
        format!(
            r#"model: local-test:deterministic
tools: []
llm_providers:
  local-test:
    base_url: {}
    api_key: local-provider-fixture
    discover_models: false
    models:
      deterministic: {{}}
streaming:
  enabled: false
display:
  timestamps: true
"#,
            provider.uri()
        ),
    )
    .unwrap();
    let folder = home.to_str().unwrap();

    let args = ["--ignore-rules", "-C", folder];
    let (child, mut terminal, _) = start_in_pty(sandbox.path(), &args, true);
    read_until(&mut terminal, b"\x1b[?1049h").await;
    for (input, reply) in [
        ("Open the fixture", "QuartzEcho"),
        ("/retry", "AmberEcho"),
        ("Carry on", "SlateEcho"),
    ] {
        write!(terminal, "\x1b[200~{input}\x1b[201~\r").unwrap();
        read_until(&mut terminal, reply.as_bytes()).await;
        // The turn ends just after its reply shows.
        sleep(Duration::from_millis(700)).await;
    }

    // A taller terminal draws the whole chat again.
    let dimensions = libc::winsize {
        ws_row: 60,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // The child owns the slave as its controlling terminal, so this sends SIGWINCH.
    assert_eq!(
        unsafe { libc::ioctl(terminal.as_raw_fd(), libc::TIOCSWINSZ, &dimensions) },
        0,
        "{}",
        io::Error::last_os_error()
    );
    let mut output = read_until(&mut terminal, b"\x1b[2J").await;
    let (_, rest) = read_for(&mut terminal, b"\0end\0", Duration::from_secs(2)).await;
    output.extend(rest);
    let start = output.windows(4).rposition(|bytes| bytes == b"\x1b[2J");
    let screen = dense_text(&output[start.unwrap()..]);
    // The prompt that `/retry` sent again has no time, unlike the new one after it.
    let has_time = |text: &str| text.starts_with(|first: char| first.is_ascii_digit());
    let prompts: Vec<bool> = screen.split("USER").skip(1).map(has_time).collect();
    assert_eq!(prompts.first(), Some(&false), "{screen}");
    assert_eq!(prompts.last(), Some(&true), "{screen}");

    let after = text_after_closing(child, terminal).await;
    let saved = std::fs::read_dir(home.join("sessions")).unwrap();
    let id = saved
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .and_then(|path| Some(path.file_stem()?.to_str()?.to_string()))
        .unwrap();
    let hint = format!("Resume this session with:\n  reformed -C \"{folder}\" resume {id}\n");
    assert!(after.contains(&hint), "{after:?}");

    // The command opens the chat again.
    let args = ["--ignore-rules", "-C", folder, "resume", id.as_str()];
    let (child, mut terminal, _) = start_in_pty(sandbox.path(), &args, true);
    read_until(&mut terminal, b"Resumed session").await;
    assert!(text_after_closing(child, terminal).await.contains(&hint));
}
