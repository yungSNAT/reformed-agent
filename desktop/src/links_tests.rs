// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Unit tests for the web address check, the browser command and the navigation guard.

use std::path::Path;
use std::process::Command;

use tauri::Manager;
use tauri::Url;
use tauri::plugin::Plugin;

use crate::engine::platform::new_child_command;
use crate::ipc::tests::build_mock_webview;
use crate::state::AppState;

use super::MAX_ADDRESS_BYTES;
use super::NOT_A_WEB_LINK;
use super::NOT_OPENED;
use super::TOO_LONG;
use super::browser_command;
use super::guard;
use super::open;

const ADDRESS: &str = "https://example.com/a?b=1&c=$(id)#d";

fn script(unix: &str, windows: &str) -> Command {
    let (shell, flag, text) = if cfg!(windows) {
        ("cmd", "/C", windows)
    } else {
        ("sh", "-c", unix)
    };
    let mut command = new_child_command(Path::new(shell));
    command.args([flag, text]);
    command
}

fn open_with(address: &str, opener: fn(&str) -> Command) -> Result<(), String> {
    tauri::async_runtime::block_on(open(address, opener))
}

fn succeeds(_: &str) -> Command {
    script("exit 0", "exit 0")
}

#[test]
fn web_addresses_up_to_the_limit_open() {
    let longest = format!("https://example.com/{}", "a".repeat(MAX_ADDRESS_BYTES - 20));
    assert_eq!(longest.len(), MAX_ADDRESS_BYTES);
    for address in [
        ADDRESS,
        "http://example.com/",
        "HTTPS://example.com",
        &longest,
    ] {
        assert_eq!(open_with(address, succeeds), Ok(()), "{address}");
    }
    assert_eq!(
        open_with(&format!("{longest}a"), succeeds),
        Err(TOO_LONG.to_owned())
    );
}

#[test]
fn anything_but_a_plain_web_address_is_refused_before_a_program_starts() {
    for address in [
        "",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "mailto:someone@example.com",
        "tauri://localhost/",
        "src/main.rs",
        "//example.com",
        "http://[::1",
        "https://example.com/a b",
        "https://example.com/a\nb",
        "https://example.com/\"b",
        "https://example.com/\u{202e}b",
        " https://example.com",
        "-https://example.com",
    ] {
        let refused = open_with(address, |_| panic!("no program may start"));
        assert_eq!(refused, Err(NOT_A_WEB_LINK.to_owned()), "{address}");
    }
}

#[test]
fn a_missing_or_failing_program_is_reported_and_a_running_one_is_not() {
    let missing = open_with(ADDRESS, |_| {
        new_child_command(Path::new("reformed-no-such-opener"))
    });
    assert_eq!(missing, Err(NOT_OPENED.to_owned()));
    let failing = open_with(ADDRESS, |_| script("exit 3", "exit 3"));
    assert_eq!(failing, Err(NOT_OPENED.to_owned()));
    // The failure at the end shows that the app did not wait for it.
    let running = open_with(ADDRESS, |_| {
        script("sleep 4; exit 3", "ping -n 5 127.0.0.1 >NUL & exit 3")
    });
    assert_eq!(running, Ok(()));
}

#[test]
fn the_address_is_one_argument_to_the_system_opener_and_never_to_a_shell() {
    let command = browser_command(ADDRESS);
    let program = Path::new(command.get_program());
    let args: Vec<_> = command.get_args().collect();
    if cfg!(windows) {
        assert!(program.is_absolute());
        assert!(program.ends_with(r"System32\rundll32.exe"));
        assert_eq!(args, ["url.dll,FileProtocolHandler", ADDRESS]);
    } else if cfg!(target_os = "macos") {
        assert_eq!(program, Path::new("/usr/bin/open"));
        assert_eq!(args, [ADDRESS]);
    } else {
        assert_eq!(program, Path::new("xdg-open"));
        assert_eq!(args, [ADDRESS]);
    }
}

#[test]
fn the_window_stays_on_the_app_page() {
    let window = build_mock_webview(AppState::new(false, false, None));
    let mut plugin = guard();
    let mut allows = |address: &str| {
        let url: Url = address.parse().expect("test address should parse");
        plugin.on_navigation(window.as_ref(), &url)
    };
    let (own, other_system) = if cfg!(windows) {
        ("http://tauri.localhost/", "tauri://localhost/")
    } else {
        ("tauri://localhost/", "http://tauri.localhost/")
    };
    assert!(allows(own));
    assert!(allows(&format!("{own}index.html#main-content")));
    for address in [
        other_system,
        "https://example.com/",
        "http://tauri.localhost.evil.example/",
        "tauri://localhost.evil.example/",
        "http://tauri.localhost:8080/",
        "tauri://localhost:8080/",
        "tauri://evil.example/",
        "file:///etc/passwd",
        "data:text/html,hello",
        "about:blank",
    ] {
        assert!(!allows(address), "{address}");
    }

    assert!(window.app_handle().remove_plugin("links"));
}
