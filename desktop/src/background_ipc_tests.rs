// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Profile choice, IPC persistence and explicit launch modes.

use std::fs;

use serde_json::json;
use tauri::Manager;
use tempfile::TempDir;

use super::tests::build_mock_webview;
use super::tests::invoke_ok;
use super::tests::invoke_raw;
use crate::background::Choice;
use crate::state::AppState;

fn launch_in(dir: &TempDir, flags: &[&str]) -> AppState {
    let args = std::iter::once("reformed-desktop")
        .chain(flags.iter().copied())
        .map(Into::into)
        .collect::<Vec<_>>();
    let crate::LaunchPlan::Launch { state, .. } =
        crate::prepare_launch(&args, Some(dir.path().into()), None).expect("launch")
    else {
        panic!("expected a window");
    };
    state
}

#[test]
fn background_choice_is_saved_for_the_next_default_launch_only() {
    let dir = TempDir::new().expect("profile");
    let launch = |flags: &[&str]| launch_in(&dir, flags);
    let initial = launch(&[]);
    assert!(initial.is_owned_mode());
    assert_eq!(initial.app_info().background, Some(Choice::Ask));
    let window = build_mock_webview(initial);
    let save = |keep: bool| invoke_ok::<()>(&window, "save_background", json!({"keep":keep}));
    save(true);
    let reloaded = || invoke_ok::<crate::state::AppInfo>(&window, "app_info", json!({})).background;
    assert_eq!(reloaded(), Some(Choice::Keep));
    assert!(window.state::<AppState>().is_owned_mode());
    assert!(!launch(&[]).is_owned_mode());
    for (flags, private) in [
        (&["--private-engine"][..], true),
        (&["--attach-gateway"][..], false),
        (&["--exit-after-first-frame"][..], true),
        (&["--gateway-url", "ws://127.0.0.1:9999"][..], true),
    ] {
        let state = launch(flags);
        assert_eq!(state.is_owned_mode(), private);
        assert_eq!(state.app_info().background, None);
        assert!(
            invoke_raw(
                &build_mock_webview(state),
                "save_background",
                json!({"keep":false})
            )
            .is_err()
        );
    }
    assert_eq!(launch(&[]).app_info().background, Some(Choice::Keep));
    save(false);
    assert_eq!(reloaded(), Some(Choice::Stop));
    assert_eq!(launch(&[]).app_info().background, Some(Choice::Stop));
    assert!(launch(&[]).is_owned_mode());
    let path = dir.path().join("desktop-shared-gateway");
    fs::remove_file(&path).expect("clear choice");
    fs::create_dir(&path).expect("block save");
    assert!(invoke_raw(&window, "save_background", json!({"keep":true})).is_err());
    assert_eq!(launch(&[]).app_info().background, Some(Choice::Ask));
    fs::remove_dir(path).expect("unblock");
    save(true);
    assert_eq!(launch(&[]).app_info().background, Some(Choice::Keep));
}

#[test]
fn a_debug_line_shows_the_launch_choice_but_not_the_profile_path() {
    let dir = TempDir::new().expect("profile");
    crate::background::save(dir.path(), true).expect("opt in");
    let line = format!("{:?}", launch_in(&dir, &[]));
    assert!(line.contains("background: Some(Keep)"), "{line}");
    let folder = dir.path().file_name().expect("a folder name");
    assert!(!line.contains(&*folder.to_string_lossy()), "{line}");
}
