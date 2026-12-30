// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::test_env_lock::EnvGuard;

/// A test app in a fresh home, with `keys` cleared from the environment until it drops.
struct SettingsApp {
    app: App,
    _home: TempHomeGuard,
    _env: EnvGuard,
    _tmp: tempfile::TempDir,
    _lock: tokio::sync::MutexGuard<'static, ()>,
}

impl SettingsApp {
    async fn new(keys: &[&'static str]) -> Self {
        let lock = test_env_lock::lock_async().await;
        let env = EnvGuard::capture(keys);
        for key in keys {
            std::env::remove_var(key);
        }
        let tmp = tempdir().expect("tempdir");
        let home = TempHomeGuard::new(tmp.path());
        let app = build_test_app_with_stream(tmp.path()).await;
        Self {
            app,
            _home: home,
            _env: env,
            _tmp: tmp,
            _lock: lock,
        }
    }

    async fn said(&mut self, command: &str, args: &[&str]) -> String {
        let app = &mut self.app;
        app.ui_messages.clear();
        assert_eq!(
            handle_slash_command(app, command, args).await.unwrap(),
            CommandResult::Handled,
            "{command} {args:?}",
        );
        latest_ui_assistant_text(app)
    }
}

#[tokio::test]
async fn config_hides_saved_keys_and_keeps_ordinary_settings() {
    const TOKEN_ENV: &str = "FIXTURE_SERVICE_TOKEN";
    let mut test = SettingsApp::new(&[TOKEN_ENV]).await;
    for (settings, note) in [
        (serde_json::json!({"model": "fixture-model"}), false),
        (
            serde_json::json!({
                "model": "fixture-model",
                "llm_providers": {"local": {"api_key": "madeup-provider-value-1"}},
            }),
            true,
        ),
    ] {
        test.app.config = std::sync::Arc::new(serde_json::from_value(settings).unwrap());
        let shown = test.said("/config", &[]).await;
        assert!(shown.contains("\"model\": \"fixture-model\""), "{shown}");
        assert!(!shown.contains("madeup"), "{shown}");
        assert_eq!(shown.contains("show as ***."), note, "{shown}");
    }

    std::env::set_var(TOKEN_ENV, "madeup-env-value-31");
    let settings = serde_json::json!({"system_prompt": "Use madeup-env-value-31 here."});
    test.app.config = std::sync::Arc::new(serde_json::from_value(settings).unwrap());
    assert_eq!(
        test.said("/config", &["get", "system_prompt"]).await,
        "system_prompt = Use *** here."
    );
}

/// Replaces the profile's config.yaml with a directory, so saving fails; returns its path.
fn break_config() -> std::path::PathBuf {
    let config = hermes_config::paths::config_path();
    std::fs::remove_file(&config).unwrap();
    std::fs::create_dir(&config).unwrap();
    config
}

fn setting(pointer: &str) -> Option<serde_json::Value> {
    hermes_config::load_effective_config_yaml_value(&hermes_config::paths::config_path())
        .and_then(|root| root.pointer(pointer).cloned())
}

const APPROVALS_KEYS: &[&str] = &[
    "HERMES_IGNORE_USER_CONFIG",
    "HERMES_YOLO_MODE",
    "HERMES_INTERACTIVE",
    "HERMES_GATEWAY_SESSION",
    "HERMES_SESSION_KEY",
];
const APPROVALS_MANUAL: &str =
    "Saved approval mode for this profile: manual. In this session: dangerous commands need approval.";
const APPROVALS_OFF_INACTIVE: &str = "Saved approval mode for this profile: off. In this session: the saved off is not active, so dangerous commands still need approval. It requires an attended local CLI or TUI session with HERMES_INTERACTIVE=1. Cron, webhook, gateway and unattended runs stay protected.";
const APPROVALS_OFF_ACTIVE: &str = "Saved approval mode for this profile: off. In this session: dangerous commands run without approval; hardline blocks still apply.";

/// The saved `off` is reported active only in an attended local session.
#[tokio::test]
async fn approvals_reports_the_saved_mode_and_whether_it_applies_here() {
    let mut cli = SettingsApp::new(APPROVALS_KEYS).await;

    assert_eq!(cli.said("/approvals", &[]).await, APPROVALS_MANUAL);
    let off = cli.said("/approvals", &["OFF"]).await;
    assert_eq!(off, APPROVALS_OFF_INACTIVE, "unattended CLI");
    assert_eq!(hermes_tools::approval::persistent_approval_mode(), "off");
    std::env::set_var("HERMES_INTERACTIVE", "1");
    let attended = cli.said("/approvals", &[""]).await;
    assert_eq!(attended, APPROVALS_OFF_ACTIVE, "attended CLI");
    std::env::set_var("HERMES_GATEWAY_SESSION", "1");
    let gateway = cli.said("/approvals", &[]).await;
    assert_eq!(gateway, APPROVALS_OFF_INACTIVE, "gateway");
}

#[tokio::test]
async fn approvals_saves_and_refuses_what_this_build_cannot_enforce() {
    let mut cli = SettingsApp::new(APPROVALS_KEYS).await;

    assert_eq!(
        cli.said("/approvals", &["smart"]).await,
        format!("Smart approval is not available in this build: no model judges commands here. {APPROVALS_MANUAL}")
    );
    let usage = "Usage: /approvals [manual|off]";
    assert_eq!(cli.said("/approvals", &["ask"]).await, usage);
    assert_eq!(
        cli.said("/approvals", &["off"]).await,
        APPROVALS_OFF_INACTIVE
    );
    assert_eq!(cli.said("/approvals", &["manual"]).await, APPROVALS_MANUAL);
    assert_eq!(
        setting("/approvals/mode"),
        Some(serde_json::json!("manual"))
    );

    let config = break_config();
    let failed = cli.said("/approvals", &["off"]).await;
    assert!(
        failed.starts_with("Failed to save approval mode: "),
        "{failed}"
    );
    std::fs::remove_dir(&config).unwrap();
    std::env::set_var("HERMES_IGNORE_USER_CONFIG", "1");
    assert_eq!(
        cli.said("/approvals", &["off"]).await,
        "Approval mode remains manual; the requested value did not become effective."
    );
}

#[test]
fn the_approvals_reply_names_the_saved_mode_and_this_session_apart() {
    use hermes_tools::approval::ApprovalState;
    let text = |saved, env_override, bypass_active| {
        settings_commands::approval_state_text(ApprovalState {
            saved,
            env_override,
            bypass_active,
        })
    };
    let env = " HERMES_YOLO_MODE is set for this process and overrides the saved mode in attended sessions.";
    assert_eq!(text("manual", false, false), APPROVALS_MANUAL);
    assert_eq!(text("off", false, false), APPROVALS_OFF_INACTIVE);
    assert_eq!(text("off", false, true), APPROVALS_OFF_ACTIVE);
    assert_eq!(
        text("smart", false, false),
        "Saved approval mode for this profile: smart (this build has no smart approver, so it is enforced as manual). In this session: dangerous commands need approval."
    );
    assert_eq!(
        text("manual", true, false),
        format!("{APPROVALS_MANUAL}{env}")
    );
    assert_eq!(
        text("manual", true, true),
        format!("Saved approval mode for this profile: manual. In this session: dangerous commands run without approval; hardline blocks still apply.{env}")
    );
}

const AUTOPRUNE_USAGE: &str = "Usage: /autoprune [on|off|status]";
const AUTOPRUNE_OFF: &str = "Auto-prune is off. `reformed sessions prune` still works any time.";

#[tokio::test]
async fn autoprune_shows_and_saves_the_start_up_prune() {
    let mut cli = SettingsApp::new(&["HERMES_IGNORE_USER_CONFIG"]).await;

    assert_eq!(
        cli.said("/autoprune", &[]).await,
        format!("Auto-prune is off (default), retention 90 days. {AUTOPRUNE_USAGE}")
    );
    std::fs::write(
        hermes_config::paths::config_path(),
        "sessions:\n  retention_days: 30\n",
    )
    .unwrap();
    assert_eq!(
        cli.said("/autoprune", &["On"]).await,
        "Auto-prune is on: at start-up, ended sessions inactive for more than 30 days are deleted."
    );
    assert_eq!(
        setting("/sessions/auto_prune"),
        Some(serde_json::json!(true))
    );
    assert_eq!(
        cli.said("/autoprune", &["status"]).await,
        format!("Auto-prune is on (your setting), retention 30 days. {AUTOPRUNE_USAGE}")
    );
    let enable = cli.said("/autoprune", &["enable"]).await;
    assert_eq!(enable, cli.said("/autoprune", &["yes"]).await);
    assert_eq!(
        cli.said("/autoprune", &["later"]).await,
        "This build never asks about auto-prune, so there is nothing to put off. Auto-prune is on."
    );
    for word in ["off", "disable", "no"] {
        assert_eq!(cli.said("/autoprune", &[word]).await, AUTOPRUNE_OFF);
    }
    assert_eq!(
        setting("/sessions/auto_prune"),
        Some(serde_json::json!(false))
    );
}

#[tokio::test]
async fn autoprune_refuses_what_it_cannot_save() {
    let mut cli = SettingsApp::new(&["HERMES_IGNORE_USER_CONFIG"]).await;

    assert_eq!(cli.said("/autoprune", &["off"]).await, AUTOPRUNE_OFF);
    assert_eq!(
        cli.said("/autoprune", &["snooze"]).await,
        "This build never asks about auto-prune, so there is nothing to put off. Auto-prune is off."
    );
    assert_eq!(
        cli.said("/autoprune", &["sometimes"]).await,
        AUTOPRUNE_USAGE
    );
    let config = break_config();
    let failed = cli.said("/autoprune", &["on"]).await;
    assert!(
        failed.starts_with("Failed to save auto-prune: "),
        "{failed}"
    );
    std::fs::remove_dir(&config).unwrap();
    std::env::set_var("HERMES_IGNORE_USER_CONFIG", "1");
    assert_eq!(
        cli.said("/autoprune", &["on"]).await,
        "Auto-prune remains off; the requested value did not become effective."
    );
}

#[tokio::test]
async fn battery_toggles_the_status_bar_reading_and_saves_it() {
    let mut cli = SettingsApp::new(&["HERMES_IGNORE_USER_CONFIG"]).await;
    crate::battery::set_visible(false);
    let now = settings_commands::battery_now();
    assert!(
        now.starts_with("Now: ")
            || now == "No battery found, so nothing is shown."
            || now == "This platform has no battery reader, so nothing is shown.",
        "{now}"
    );
    let on = format!("Battery in the status bar: on. {now}");

    assert_eq!(
        cli.said("/battery", &["status"]).await,
        format!("Battery in the status bar: off. {now}")
    );
    assert_eq!(cli.said("/battery", &[]).await, on);
    assert!(crate::battery::visible());
    assert_eq!(setting("/display/battery"), Some(serde_json::json!(true)));
    assert_eq!(
        cli.said("/statusbar", &["Battery", "off"]).await,
        "Battery in the status bar: off."
    );
    assert_eq!(setting("/display/battery"), Some(serde_json::json!(false)));
    assert_eq!(cli.said("/battery", &["on"]).await, on);
    assert_eq!(cli.said("/battery", &["status"]).await, on);
    assert_eq!(
        cli.said("/battery", &["dim"]).await,
        "Usage: /battery [on|off|status]"
    );
    assert_eq!(
        cli.said("/statusbar", &[]).await,
        "The status bar is always shown. Use `/battery` to show or hide the battery level in it."
    );

    let config = break_config();
    let unsaved = cli.said("/battery", &["off"]).await;
    assert!(
        unsaved.starts_with(
            "Battery in the status bar: off. It could not be saved for the next start: "
        ),
        "{unsaved}"
    );
    assert!(!crate::battery::visible());
    std::fs::remove_dir(&config).unwrap();
}

#[test]
fn the_battery_reply_says_why_nothing_is_shown() {
    use crate::battery::Reading;
    let reading = Reading {
        percent: 7,
        plugged: false,
    };
    assert_eq!(
        settings_commands::battery_now_text(false, Some(reading)),
        "This platform has no battery reader, so nothing is shown."
    );
    assert_eq!(
        settings_commands::battery_now_text(true, Some(reading)),
        "Now: \u{1f50b} 7%."
    );
    assert_eq!(
        settings_commands::battery_now_text(true, None),
        "No battery found, so nothing is shown."
    );
}

#[tokio::test]
async fn refine_starts_the_review_now_and_names_the_focus() {
    let mut cli = SettingsApp::new(&[]).await;

    assert_eq!(
        cli.said("/refine", &[]).await,
        "Nothing to refine yet: the conversation is empty."
    );
    cli.app
        .messages
        .push(hermes_core::Message::user("Use tabs here."));
    assert_eq!(
        cli.said("/refine", &[" "]).await,
        "Refining in the background: lessons from this conversation are saved to memory and skills when the review finishes."
    );
    assert_eq!(
        cli.said("/refine", &["naming", "rules"]).await,
        "Refining in the background, focused on: naming rules. Lessons are saved to memory and skills when the review finishes."
    );
}

#[tokio::test]
async fn without_the_screen_only_commands_that_show_information_run() {
    let mut cli = SettingsApp::new(APPROVALS_KEYS).await;
    let made = cli._tmp.path().join("made");
    let app = &mut cli.app;
    app.set_stream_handle(None);
    let quick = &mut std::sync::Arc::make_mut(&mut app.config).quick_commands;
    for (name, kind, text) in [
        ("make", "exec", format!("echo ran > '{}'", made.display())),
        ("off", "alias", "/approvals off".to_string()),
        ("mode", "alias", "/approvals".to_string()),
    ] {
        let command = hermes_config::QuickCommandConfig {
            kind: kind.to_string(),
            command: Some(text.clone()),
            target: Some(text),
            ..Default::default()
        };
        quick.insert(name.to_string(), command);
    }

    for (command, _) in SLASH_COMMANDS {
        let canonical = canonical_command(command);
        if canonical != "/init" && !SCREENLESS_COMMANDS.contains(&canonical) {
            refused(app, command, canonical).await;
        }
    }
    for command in SCREENLESS_COMMANDS {
        let listed = SLASH_COMMANDS.iter().any(|(name, _)| name == command);
        assert!(listed && canonical_command(command) == *command, "{command}");
        if *command != "/diff" {
            refused(app, &format!("{command} off"), &format!("{command} with options")).await;
        }
    }
    refused(app, "/worktree prune now", "/worktree with options").await;
    let specpatch = format!("/specpatch true | echo ran > '{}'", made.display());
    refused(app, &specpatch, "/specpatch").await;
    refused(app, "/make", "/make").await;
    refused(app, "/off", "/approvals with options").await;
    refused(app, "/mode off", "/approvals with options").await;
    assert!(!made.exists());
    assert_eq!(setting("/approvals/mode"), None);

    for shown in ["/approvals", "/mode", "/status", "/diff session", "/no-such-command"] {
        app.handle_input(shown).await.expect(shown);
    }
}

async fn refused(app: &mut App, input: &str, command: &str) {
    let reply = app.handle_input(input).await.expect_err(input).to_string();
    let expected = format!("Configuration error: {command} works only in the terminal app. Start `reformed` and type it there.");
    assert_eq!(reply, expected);
}
