//! Finding the engine, and choosing what the child may know.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Absolute paths tried after the folder beside the app: where the Linux packages put the
/// engine (a fixed location, not a search).
#[cfg(target_os = "linux")]
pub(super) const FALLBACKS: &[&str] = &["/usr/bin/hermes-agent-ultra"];
#[cfg(not(target_os = "linux"))]
pub(super) const FALLBACKS: &[&str] = &[];

/// The `hermes` program beside `exe` (the app's own executable), else the first of `fallbacks`
/// that is a file. Never a search of `PATH` or the working folder.
pub fn locate(exe: &Path, fallbacks: &[PathBuf]) -> Result<PathBuf, String> {
    let name = format!("hermes{}", std::env::consts::EXE_SUFFIX);
    let dir = exe.parent().unwrap_or(exe);
    std::iter::once(dir.join(&name))
        .chain(fallbacks.iter().cloned())
        .find(|path| path.is_file())
        .ok_or_else(|| {
            format!(
                "The Reformed Agent engine ({name}) was not found next to this app, in {}. Reinstall Reformed Agent.",
                dir.display()
            )
        })
}

/// Names the child needs to run and to reach the network and the desktop, compared without
/// regard to case (Windows names have none). Provider keys are not here: the engine reads its
/// own saved keys from the home. `HERMES_ULTRA_BIN` and `HERMES_DASHBOARD_SESSION_TOKEN` are
/// left out on purpose, the first because it redirects the `hermes` launcher.
const PASSED: &[&str] = &[
    "PATH",
    "PATHEXT",
    "HOME",
    "USER",
    "USERNAME",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LANGUAGE",
    "TZ",
    "TMPDIR",
    "TEMP",
    "TMP",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "USERPROFILE",
    "USERDOMAIN",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "COMMONPROGRAMW6432",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "DBUS_SESSION_BUS_ADDRESS",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
];
const PASSED_PREFIXES: &[&str] = &["LC_", "XDG_"];

/// The child's whole environment: the named variables of `vars`, and `HERMES_HOME` set to the
/// home the app serves so both agree on it whatever the app's own environment said.
pub fn child_env(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    home: &Path,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<_> = vars
        .into_iter()
        .filter(|(name, _)| {
            let name = name.to_string_lossy().to_ascii_uppercase();
            PASSED.contains(&name.as_str()) || PASSED_PREFIXES.iter().any(|p| name.starts_with(p))
        })
        .collect();
    env.push(("HERMES_HOME".into(), home.as_os_str().to_owned()));
    env
}
