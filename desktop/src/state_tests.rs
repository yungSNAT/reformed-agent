//! Unit tests for `AppState`, profile directory resolution, and atomic client installation.

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;

use crate::gateway::GatewayMode;
use crate::rpc::RpcClient;
use crate::rpc::RpcConfig;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::rpc::resolve_loopback_target;

use super::AppState;
use super::MOTTO;
use super::TITLE;
use super::ThemePreference;
use super::resolve_home_dir;
use super::select_home_override;

#[test]
fn theme_round_trips_across_all_variants() {
    let state = AppState::new(false, false, None);
    assert_eq!(state.theme(), ThemePreference::System);
    assert_eq!(
        state.set_theme(ThemePreference::Light),
        ThemePreference::Light
    );
    assert_eq!(state.theme(), ThemePreference::Light);
    assert_eq!(
        state.set_theme(ThemePreference::Dark),
        ThemePreference::Dark
    );
    assert_eq!(state.theme(), ThemePreference::Dark);
    assert_eq!(
        state.set_theme(ThemePreference::System),
        ThemePreference::System
    );
    assert_eq!(state.theme(), ThemePreference::System);
}

#[test]
fn app_info_gateway_status_and_onboarding_reflect_configuration() {
    let owned = AppState::new(false, false, None);
    let owned_info = owned.app_info();
    assert_eq!(owned_info.name, TITLE);
    assert_eq!(owned_info.motto, MOTTO);
    assert!(!owned_info.attach_gateway);
    assert_eq!(owned.gateway_status().mode, GatewayMode::Owned);
    assert!(format!("{owned:?}").contains("AppState"));

    let attached = AppState::with_home(
        true,
        true,
        Some("ws://127.0.0.1:9120/ws".to_owned()),
        Some(PathBuf::from("nonexistent-test-home")),
    );
    assert_eq!(
        attached.home_dir(),
        Some(PathBuf::from("nonexistent-test-home"))
    );
    let status = attached.gateway_status();
    assert_eq!(status.mode, GatewayMode::Attached);
    assert!(status.loopback_only);
    assert_eq!(status.endpoint.as_deref(), Some("ws://127.0.0.1:9120/ws"));
    assert!(attached.is_current_connection(0));
    assert!(!attached.is_current_connection(1));
    let op1 = attached.next_op_id("req");
    let op2 = owned.next_op_id("req");
    assert!(op1.len() >= 16 && op1.len() <= 128);
    assert_ne!(op1, op2);

    let initial_ob = attached.onboarding_status();
    assert!(initial_ob.visible);
    assert!(!initial_ob.blocking);
    let dismissed = attached.dismiss_onboarding();
    assert!(!dismissed.visible);
    let ready = attached.apply_gateway_setup(true, "ready", true);
    assert!(!ready.needs_setup);
}

#[test]
fn first_frame_exit_triggers_at_most_once() {
    let armed = AppState::new(false, true, None);
    assert!(armed.mark_first_frame_ready(), "first call should trigger");
    assert!(!armed.mark_first_frame_ready());

    let unarmed = AppState::new(false, false, None);
    assert!(!unarmed.mark_first_frame_ready());
}

#[test]
fn resolve_home_dir_matches_engine_profile_selection_and_overrides() {
    let explicit = resolve_home_dir(
        Some(OsString::from("  custom-home  ")),
        Some(PathBuf::from("ignored")),
    )
    .expect("explicit override should win");
    assert_eq!(explicit, PathBuf::from("custom-home"));

    let empty_home = TempDir::new().expect("tempdir");
    fs::create_dir_all(empty_home.path().join(".hermes")).expect("upstream dir");
    fs::write(empty_home.path().join(".hermes").join("config.yaml"), "x").expect("upstream cfg");
    let default_profile = resolve_home_dir(
        Some(OsString::from("   ")),
        Some(empty_home.path().to_path_buf()),
    )
    .expect("blank override should fall back to reformed profile");
    assert_eq!(default_profile, empty_home.path().join(".reformed-agent"));

    fs::create_dir_all(empty_home.path().join(".hermes-agent-ultra")).expect("earlier dir");
    let empty_earlier =
        resolve_home_dir(None, Some(empty_home.path().to_path_buf())).expect("empty earlier");
    assert_eq!(empty_earlier, empty_home.path().join(".reformed-agent"));

    fs::write(
        empty_home
            .path()
            .join(".hermes-agent-ultra")
            .join("config.yaml"),
        "model: demo\n",
    )
    .expect("earlier marker");
    let adopted =
        resolve_home_dir(None, Some(empty_home.path().to_path_buf())).expect("adopt earlier");
    assert_eq!(adopted, empty_home.path().join(".hermes-agent-ultra"));

    fs::create_dir_all(empty_home.path().join(".reformed-agent")).expect("own dir");
    fs::write(
        empty_home.path().join(".reformed-agent").join("state.db"),
        b"x",
    )
    .expect("own marker");
    let own_wins =
        resolve_home_dir(None, Some(empty_home.path().to_path_buf())).expect("own profile wins");
    assert_eq!(own_wins, empty_home.path().join(".reformed-agent"));

    let missing = resolve_home_dir(None, None).expect_err("missing both must fail");
    assert!(missing.contains("HERMES_HOME"));
}

#[test]
fn select_home_override_respects_engine_env_precedence() {
    assert_eq!(
        select_home_override(
            Some(OsString::from("a")),
            Some(OsString::from("b")),
            Some(OsString::from("c")),
        ),
        Some(OsString::from("a"))
    );
    assert_eq!(
        select_home_override(
            Some(OsString::from("   ")),
            Some(OsString::from("b")),
            Some(OsString::from("c")),
        ),
        Some(OsString::from("b"))
    );
    assert_eq!(
        select_home_override(None, Some(OsString::from("")), Some(OsString::from("c"))),
        Some(OsString::from("c"))
    );
    assert_eq!(select_home_override(None, None, None), None);
}

#[test]
fn install_client_if_rejects_without_disturbing_live_client() {
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let state = AppState::new(false, false, None);

    tauri::async_runtime::block_on(async {
        let target = resolve_loopback_target(&server.url).expect("target");
        let (live, _ev1, _) = RpcClient::connect(&target, None, RpcConfig::default())
            .await
            .expect("live connect");
        let (gen1, st1) = state
            .install_client(live, "ws://127.0.0.1:10001/api/ws".to_owned())
            .await;
        assert_eq!(gen1, 1);
        assert_eq!(st1.endpoint.as_deref(), Some("ws://127.0.0.1:10001/api/ws"));

        let (stale, mut ev2, _) = RpcClient::connect(&target, None, RpcConfig::default())
            .await
            .expect("stale connect");
        let rejected = state
            .install_client_if(stale, "ws://127.0.0.1:10002/api/ws".to_owned(), |_| false)
            .await;
        assert!(rejected.is_none());
        assert!(state.live_status_for(gen1).await.is_some());
        assert_eq!(
            state.gateway_status().endpoint.as_deref(),
            Some("ws://127.0.0.1:10001/api/ws")
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), ev2.recv())
                .await
                .is_ok()
        );
        assert!(state.close_client_for_generation(gen1).await);
    });
}
