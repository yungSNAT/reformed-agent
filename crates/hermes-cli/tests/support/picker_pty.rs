// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::{read_until, start_command_in_pty, terminal_flags};
use hermes_cli::{curses_checklist, curses_select, curses_select_embedded};
use std::collections::HashSet;
use std::io::Write;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

const PICKER_MODE: &str = "HERMES_TEST_NATIVE_PICKER_MODE";

#[test]
fn native_picker_driver() {
    let Ok(mode) = std::env::var(PICKER_MODE) else {
        return;
    };
    let choices: Vec<_> = (0..35).map(|i| format!("Choice {i:02}")).collect();
    let selected = match mode.as_str() {
        "drop-tui" => {
            let mut tui = hermes_cli::Tui::new().unwrap();
            tui.set_mouse_capture(true).unwrap();
            // An early return can drop the UI without an explicit restore.
            return;
        }
        "standalone" => curses_select("Select a survey", &choices, 0),
        "embedded" | "embedded-early" => {
            crossterm::terminal::enable_raw_mode().unwrap();
            if mode == "embedded-early" {
                println!("PICKER_WAITS");
                assert!(crossterm::event::poll(Duration::from_secs(10)).unwrap());
            }
            let result = curses_select_embedded("Select a report", &choices, 9);
            assert!(!hermes_cli::checklist::embedded_picker_active());
            crossterm::terminal::disable_raw_mode().unwrap();
            result
        }
        "checklist-confirm" | "checklist-cancel" => {
            let initial = HashSet::from([0, 2]);
            let status = |chosen: &HashSet<usize>| {
                if mode == "checklist-confirm" {
                    format!("Fixture chosen {}", chosen.len())
                } else {
                    String::new()
                }
            };
            let result =
                curses_checklist("Select survey records", &choices, &initial, Some(&status));
            let mut selected: Vec<_> = result.selected.into_iter().collect();
            selected.sort_unstable();
            println!(
                "CHECKLIST_RESULT selected={selected:?} confirmed={}",
                result.confirmed
            );
            return;
        }
        other => panic!("unexpected picker fixture mode {other}"),
    };
    println!(
        "PICKER_RESULT index={} confirmed={}",
        selected.index, selected.confirmed
    );
}

fn picker_command(sandbox: &std::path::Path, mode: &str) -> Command {
    let executable = std::env::current_dir()
        .unwrap()
        .join(std::env::args_os().next().expect("test executable"));
    let mut command = Command::new(executable);
    command
        .env_clear()
        .env("HOME", sandbox)
        .env("HERMES_HOME", sandbox.join("hermes"))
        .env(PICKER_MODE, mode)
        .current_dir(sandbox)
        .kill_on_drop(true)
        .args(["--exact", "picker_pty::native_picker_driver", "--nocapture"]);
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    command
}

/// The frame shows each note and the current row in the default skin's colours.
fn assert_palette(frame: &[u8], notes: &[&str], row: &str) {
    let frame = String::from_utf8_lossy(frame);
    let styled = notes
        .iter()
        .map(|note| format!("\x1b[38;2;168;168;180m{note}"))
        .chain([format!("\x1b[38;2;0;0;0m\x1b[1m{row}")]);
    for text in styled {
        assert!(frame.contains(&text), "missing {text:?} in {frame:?}");
    }
}

#[tokio::test]
async fn native_tui_drop_restores_terminal_modes_and_cursor() {
    let home = tempfile::tempdir().unwrap();
    let (mut child, mut terminal, initial_flags) =
        start_command_in_pty(picker_command(home.path(), "drop-tui"));
    let output = read_until(&mut terminal, b"\x1b[?25h").await;
    assert!(timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert_eq!(terminal_flags(&terminal), initial_flags);
    let output = String::from_utf8_lossy(&output);
    assert!(output.contains("\x1b[?1049h"));
    assert!(output.contains("\x1b[?2004h"));
    let (_, cleanup) = output.rsplit_once("\x1b[?1000h").unwrap();
    for reset in ["\x1b[?1000l", "\x1b[?2004l", "\x1b[?1049l", "\x1b[?25h"] {
        assert!(cleanup.contains(reset), "missing {reset:?} in {cleanup:?}");
    }
}

#[tokio::test]
async fn standalone_picker_wraps_scrolls_and_confirms_the_highlighted_row() {
    let home = tempfile::tempdir().unwrap();
    let command = picker_command(home.path(), "standalone");
    let (mut child, mut terminal, initial_flags) = start_command_in_pty(command);
    let frame = read_until(&mut terminal, b"showing 1-27 of 35").await;
    assert_palette(
        &frame,
        &["  ↑↓ navigate  ENTER", "showing 1-27 of 35"],
        " ❯ Choice 00",
    );

    terminal.write_all(b"k").unwrap();
    read_until(&mut terminal, b"showing 9-35 of 35").await;
    terminal.write_all(b"jjx\r").unwrap();
    let output = read_until(&mut terminal, b"PICKER_RESULT index=1 confirmed=true").await;
    assert!(output.windows(8).any(|bytes| bytes == b"\x1b[?1049l"));
    assert!(timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert_eq!(terminal_flags(&terminal), initial_flags);
}

#[tokio::test]
async fn setup_filters_the_provider_and_model_before_saving_the_confirmed_choice() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let sandbox = tempfile::tempdir().unwrap();
    let config = sandbox.path().join("hermes/config.yaml");
    let catalogue = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{"id": "first-chat-fixture"}, {"id": "second-chat-fixture"}]
        })))
        .expect(1)
        .mount(&catalogue)
        .await;
    let mut command = super::isolated_pty_command(sandbox.path(), &["setup"], true);
    command.env("OLLAMA_BASE_URL", format!("{}/v1", catalogue.uri()));
    let (mut child, mut terminal, flags) = start_command_in_pty(command);
    read_until(&mut terminal, b"Quick setup").await;
    terminal.write_all(b"\r").unwrap();
    read_until(&mut terminal, b"Select provider").await;
    terminal.write_all(b"ollama l").unwrap();
    read_until(&mut terminal, b"Search: ollama l").await;
    terminal.write_all(b"\r").unwrap();
    read_until(&mut terminal, b"Select Ollama Local model").await;
    terminal.write_all(b"second").unwrap();
    read_until(&mut terminal, b"Search: second").await;
    assert!(!tokio::fs::try_exists(&config).await.unwrap());
    terminal.write_all(b"\r").unwrap();
    read_until(&mut terminal, b"Setup complete").await;
    assert!(timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert_eq!(terminal_flags(&terminal), flags);
    let saved = hermes_config::load_user_config_file(&config).unwrap();
    assert_eq!(
        saved.model.as_deref(),
        Some("ollama-local:second-chat-fixture")
    );
}

#[tokio::test]
async fn embedded_picker_cancel_preserves_initial_selection_and_screen() {
    let home = tempfile::tempdir().unwrap();
    let command = picker_command(home.path(), "embedded");
    let (mut child, mut terminal, initial_flags) = start_command_in_pty(command);
    let initial = read_until(&mut terminal, b"showing 1-27 of 35").await;
    assert!(!initial.windows(8).any(|bytes| bytes == b"\x1b[?1049h"));

    terminal.write_all(b"j").unwrap();
    read_until(&mut terminal, "❯ Choice 10".as_bytes()).await;
    terminal.write_all(b"q").unwrap();
    let output = read_until(&mut terminal, b"PICKER_RESULT index=9 confirmed=false").await;
    assert!(!output.windows(8).any(|bytes| bytes == b"\x1b[?1049l"));
    assert!(timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert_eq!(terminal_flags(&terminal), initial_flags);
}

const EMBEDDED_MODEL_FIXTURE: &[u8] = b"model: {default: alpha, provider: second}
tools: []
llm_providers:
  second:
    base_url: http://127.0.0.1:1/v1
    api_key: local-provider-fixture
    discover_models: false
    models: {alpha: {}, beta: {}}
";

async fn write_embedded_model_fixture(sandbox: &std::path::Path) -> std::path::PathBuf {
    let home = sandbox.join("hermes");
    let config = home.join("config.yaml");
    tokio::fs::create_dir(&home).await.unwrap();
    tokio::fs::write(&config, EMBEDDED_MODEL_FIXTURE)
        .await
        .unwrap();
    config
}

async fn assert_saved_model(config: &std::path::Path, expected: &str) {
    let saved: serde_yaml::Value =
        serde_yaml::from_slice(&tokio::fs::read(config).await.unwrap()).unwrap();
    assert_eq!(saved["model"]["provider"], "second");
    assert_eq!(saved["model"]["default"], expected);
}

#[tokio::test]
async fn embedded_model_search_saves_only_a_confirmed_match() {
    let sandbox = tempfile::tempdir().unwrap();
    let config = write_embedded_model_fixture(sandbox.path()).await;
    let (child, mut terminal, flags) =
        super::start_in_pty(sandbox.path(), &["--ignore-rules"], false);
    read_until(&mut terminal, b"\x1b[?1049h").await;
    let original = tokio::fs::read(&config).await.unwrap();

    terminal
        .write_all(b"\x1b[200~/ops model second\x1b[201~\r")
        .unwrap();
    read_until(&mut terminal, "❯ alpha".as_bytes()).await;
    terminal.write_all(b"zzz").unwrap();
    read_until(&mut terminal, b"No matches").await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    terminal.write_all(b"\r\x1b[A\x1b[B\x03").unwrap();
    read_until(&mut terminal, b"Model switch cancelled.").await;
    assert_eq!(tokio::fs::read(&config).await.unwrap(), original);

    terminal
        .write_all(b"\x1b[200~/model second\x1b[201~\r")
        .unwrap();
    read_until(&mut terminal, "❯ alpha".as_bytes()).await;
    terminal.write_all(b"betx").unwrap();
    read_until(&mut terminal, b"No matches").await;
    terminal.write_all(b"\x7f").unwrap();
    let frame = read_until(&mut terminal, "❯ beta".as_bytes()).await;
    assert!(String::from_utf8_lossy(&frame).contains("Search: bet"));
    tokio::time::sleep(Duration::from_millis(700)).await;
    terminal.write_all(b"\r").unwrap();
    read_until(&mut terminal, b"Persisted default model").await;
    assert_saved_model(&config, "beta").await;
    super::interrupt_and_check_terminal(child, terminal, flags).await;
}

#[tokio::test]
async fn embedded_model_search_filters_pasted_text() {
    let sandbox = tempfile::tempdir().unwrap();
    let config = write_embedded_model_fixture(sandbox.path()).await;
    let (child, mut terminal, flags) =
        super::start_in_pty(sandbox.path(), &["--ignore-rules"], false);
    read_until(&mut terminal, b"\x1b[?1049h").await;

    terminal
        .write_all(b"\x1b[200~/ops model second\x1b[201~\r")
        .unwrap();
    read_until(&mut terminal, "❯ alpha".as_bytes()).await;
    terminal.write_all(b"\x1b[200~beta\n\x1b[201~").unwrap();
    let frame = read_until(&mut terminal, "❯ beta".as_bytes()).await;
    assert!(String::from_utf8_lossy(&frame).contains("Search: beta"));
    tokio::time::sleep(Duration::from_millis(700)).await;
    terminal.write_all(b"\r").unwrap();
    read_until(&mut terminal, b"Persisted default model").await;
    assert_saved_model(&config, "beta").await;
    super::interrupt_and_check_terminal(child, terminal, flags).await;
}

#[tokio::test]
async fn embedded_picker_ignores_an_enter_from_before_it_opened() {
    let home = tempfile::tempdir().unwrap();
    let command = picker_command(home.path(), "embedded-early");
    let (mut child, mut terminal, _) = start_command_in_pty(command);
    read_until(&mut terminal, b"PICKER_WAITS").await;
    terminal.write_all(b"\r").unwrap();
    read_until(&mut terminal, "❯ Choice 09".as_bytes()).await;
    terminal.write_all(b"jq").unwrap();
    read_until(&mut terminal, b"PICKER_RESULT index=9 confirmed=false").await;
    assert!(timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
}

#[tokio::test]
async fn checklist_confirms_toggles_and_cancels_without_mutating_defaults() {
    let home = tempfile::tempdir().unwrap();
    for (mode, expected) in [
        (
            "checklist-confirm",
            "CHECKLIST_RESULT selected=[2, 34] confirmed=true",
        ),
        (
            "checklist-cancel",
            "CHECKLIST_RESULT selected=[0, 2] confirmed=false",
        ),
    ] {
        let command = picker_command(home.path(), mode);
        let (mut child, mut terminal, initial_flags) = start_command_in_pty(command);
        if mode == "checklist-confirm" {
            let frame = read_until(&mut terminal, b"Fixture chosen 2").await;
            assert_palette(
                &frame,
                &[
                    "  ↑↓ navigate  SPACE",
                    "items 1-26 of 35",
                    "Fixture chosen 2",
                ],
                " ❯ [✓] Choice 00",
            );
            terminal.write_all(b" ").unwrap();
            read_until(&mut terminal, b"Fixture chosen 1").await;
            terminal.write_all(b"k").unwrap();
            read_until(&mut terminal, b"items 10-35 of 35").await;
            terminal.write_all(b" \r").unwrap();
        } else {
            read_until(&mut terminal, b"items 1-26 of 35").await;
            terminal.write_all(b"j ").unwrap();
            read_until(&mut terminal, "❯ [✓] Choice 01".as_bytes()).await;
            terminal.write_all(b"q").unwrap();
        }
        let output = read_until(&mut terminal, expected.as_bytes()).await;
        assert!(output.windows(8).any(|bytes| bytes == b"\x1b[?1049l"));
        assert!(timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success());
        assert_eq!(terminal_flags(&terminal), initial_flags);
    }
}
