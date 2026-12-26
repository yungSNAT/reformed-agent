// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Opens web links from replies in the system's browser and keeps the window on its own page.

use std::path::Path;
use std::process::Command;
use std::process::Stdio;
use std::time::Duration;

use tauri::Runtime;
use tauri::plugin;
use tauri::plugin::TauriPlugin;
use tokio::sync::oneshot;
use url::Url;

use crate::engine::platform::new_child_command;

const PLUGIN_NAME: &str = "links";
/// A cautious choice, not a measured limit of any browser or system.
const MAX_ADDRESS_BYTES: usize = 2_048;
/// `xdg-open` can stay running as long as the browser that it started.
const OPEN_WAIT: Duration = Duration::from_secs(1);

/// The scheme and host that Tauri gives the app's own page.
#[cfg(windows)]
const APP_PAGE: (&str, &str) = ("http", "tauri.localhost");
#[cfg(not(windows))]
const APP_PAGE: (&str, &str) = ("tauri", "localhost");

const NOT_A_WEB_LINK: &str = "Only web links can be opened.";
const TOO_LONG: &str = "This address is too long to open. Select it and copy it instead.";
const NOT_OPENED: &str = "Could not open your browser. Select the address and copy it instead.";

/// Opens a web address with the program that `opener` builds.
///
/// # Errors
///
/// Returns the reason in words for the window when the address is refused, or when the program
/// is missing or fails within a second.
pub(crate) async fn open(address: &str, opener: fn(&str) -> Command) -> Result<(), String> {
    check(address)?;
    run(opener(address)).await.map_err(str::to_owned)
}

/// Builds the system's own opener. The address is one argument and no shell reads it.
pub(crate) fn browser_command(address: &str) -> Command {
    #[cfg(windows)]
    let mut command = {
        let system = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let mut command = new_child_command(&Path::new(&system).join(r"System32\rundll32.exe"));
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = new_child_command(Path::new("/usr/bin/open"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut command = new_child_command(Path::new("xdg-open"));
    command.arg(address);
    command
}

/// Stops the window from moving to any page but the app's own.
pub(crate) fn guard<R: Runtime>() -> TauriPlugin<R> {
    plugin::Builder::new(PLUGIN_NAME)
        .on_navigation(|_, url| is_app_page(url))
        .build()
}

fn is_app_page(url: &Url) -> bool {
    let (scheme, host) = APP_PAGE;
    url.scheme() == scheme && url.host_str() == Some(host) && url.port().is_none()
}

fn check(address: &str) -> Result<(), &'static str> {
    if address.len() > MAX_ADDRESS_BYTES {
        return Err(TOO_LONG);
    }
    let plain = address.bytes().all(|b| b.is_ascii_graphic() && b != b'"');
    let web = Url::parse(address).is_ok_and(|url| matches!(url.scheme(), "http" | "https"));
    if plain && web {
        Ok(())
    } else {
        Err(NOT_A_WEB_LINK)
    }
}

async fn run(mut command: Command) -> Result<(), &'static str> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| NOT_OPENED)?;
    let (report, finished) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = report.send(child.wait().is_ok_and(|status| status.success()));
    });
    match tokio::time::timeout(OPEN_WAIT, finished).await {
        Err(_) | Ok(Ok(true)) => Ok(()),
        Ok(_) => Err(NOT_OPENED),
    }
}

#[cfg(test)]
#[path = "links_tests.rs"]
mod tests;
