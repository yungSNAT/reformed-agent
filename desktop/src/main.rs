// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Thin binary entrypoint: parses CLI flags before Tauri initializes GTK or WebView2.

// Without this, Windows opens a console beside the window, and closing it ends the app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::env;
use std::fmt;
use std::path::PathBuf;
use std::process::ExitCode;

use reformed_desktop_tauri::LaunchPlan;
use reformed_desktop_tauri::ipc;
use reformed_desktop_tauri::owned;
use reformed_desktop_tauri::prepare_launch;
use reformed_desktop_tauri::state::select_home_override;

fn main() -> ExitCode {
    let env_home = select_home_override(
        env::var_os("HERMES_HOME"),
        env::var_os("REFORMED_AGENT_HOME"),
        env::var_os("HERMES_AGENT_ULTRA_HOME"),
    );
    let fallback_home = ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(env::var_os)
        .find(|home| !home.is_empty())
        .map(PathBuf::from);

    let args: Vec<_> = env::args_os().collect();
    let (state, _lock) = match prepare_launch(&args, env_home, fallback_home) {
        Ok(LaunchPlan::DisplayAndExit(output)) => {
            #[cfg(windows)]
            hermes_config::windows_app::attach_parent_console();
            print!("{output}");
            return ExitCode::SUCCESS;
        }
        Ok(LaunchPlan::Launch { state, lock }) => (state, lock),
        Err(err) => {
            report(&err);
            return ExitCode::from(err.exit_code());
        }
    };

    let app = match ipc::configure_builder(tauri::Builder::default(), state)
        .setup(|app| {
            owned::start_owned_for_app(app.handle());
            Ok(())
        })
        .build(tauri::generate_context!())
    {
        Ok(app) => app,
        Err(err) => {
            report(&format_args!("Couldn't open the window: {err}"));
            return ExitCode::FAILURE;
        }
    };

    app.run(|app_handle, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            owned::shutdown(app_handle);
        }
    });
    ExitCode::SUCCESS
}

/// Says why the app did not start: in a message box when no terminal or program reads stderr.
fn report(problem: &dyn fmt::Display) {
    #[cfg(windows)]
    hermes_config::windows_app::show_error_without_console(
        "Reformed Agent Desktop",
        &problem.to_string(),
    );
    eprintln!("{problem}");
}
