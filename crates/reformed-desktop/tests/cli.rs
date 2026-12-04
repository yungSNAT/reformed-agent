//! The built binary: options that need no display, start-up refusals, and on
//! Linux one real first frame when a display (such as Xvfb) is present.

use std::ffi::OsStr;
use std::process::Command;

use reformed_desktop::instance;

fn desktop() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_reformed-desktop"));
    for name in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "HERMES_HOME",
        "HERMES_AGENT_ULTRA_HOME",
    ] {
        command.env_remove(name);
    }
    command
}

/// Starts the app for one frame with `envs`; returns the exit code and stderr.
fn launch(envs: &[(&str, &OsStr)]) -> (Option<i32>, String) {
    let output = desktop()
        .envs(envs.iter().copied())
        .arg("--exit-after-first-frame")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stderr).into_owned();
    (output.status.code(), log)
}

#[test]
fn version_and_help_need_no_display() {
    let version = desktop().arg("--version").output().unwrap();
    assert!(version.status.success());
    let version = String::from_utf8_lossy(&version.stdout);
    assert_eq!(
        version.trim(),
        concat!("reformed-desktop ", env!("CARGO_PKG_VERSION"))
    );

    let help = desktop().arg("--help").output().unwrap();
    assert!(help.status.success());
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("Reformed Agent Desktop") && help.contains("--exit-after-first-frame"));
}

#[test]
fn a_second_launch_says_the_app_is_already_open() {
    let home = tempfile::tempdir().unwrap();
    let _first = instance::acquire(home.path()).unwrap();
    let (code, log) = launch(&[("HERMES_HOME", home.path().as_os_str())]);
    assert_eq!(code, Some(1), "{log}");
    assert!(log.contains("already open"), "{log}");
}

#[test]
fn a_home_that_cannot_be_created_stops_start_up() {
    let parent = tempfile::tempdir().unwrap();
    let file = parent.path().join("not-a-folder");
    std::fs::write(&file, b"").unwrap();
    let (code, log) = launch(&[("HERMES_HOME", file.join("home").as_os_str())]);
    assert_eq!(code, Some(1), "{log}");
    assert!(log.contains("Couldn't create the home"), "{log}");
}

#[cfg(unix)]
#[test]
fn an_implicit_home_linked_into_upstream_is_refused() {
    let user_home = tempfile::tempdir().unwrap();
    let upstream = user_home.path().join(".hermes");
    std::fs::create_dir(&upstream).unwrap();
    std::os::unix::fs::symlink(&upstream, user_home.path().join(".hermes-agent-ultra")).unwrap();
    let (code, log) = launch(&[("HOME", user_home.path().as_os_str())]);
    assert_eq!(code, Some(1), "{log}");
    assert!(log.contains("Refusing to start"), "{log}");
    assert!(!upstream.join(instance::LOCK_FILE).exists());
}

#[cfg(target_os = "linux")]
#[test]
fn no_font_and_no_display_are_reported_not_a_panic() {
    let home = tempfile::tempdir().unwrap();
    // A font configuration naming only an empty folder: no system font.
    let empty = tempfile::tempdir().unwrap();
    let config = home.path().join("fonts.conf");
    let xml = format!(
        "<fontconfig><dir>{}</dir></fontconfig>",
        empty.path().display()
    );
    std::fs::write(&config, xml).unwrap();
    let (code, log) = launch(&[
        ("HERMES_HOME", home.path().as_os_str()),
        ("FONTCONFIG_FILE", config.as_os_str()),
    ]);
    assert_eq!(code, Some(1), "{log}");
    assert!(
        log.contains(reformed_desktop::fonts::NO_FONT_MESSAGE),
        "{log}"
    );
    assert!(log.contains("Couldn't open the window"), "{log}");
    // The lock went with the process.
    instance::acquire(home.path()).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn first_frame_under_a_display() {
    let Some(display) = std::env::var_os("DISPLAY") else {
        eprintln!("skipped: no DISPLAY (CI runs this under xvfb-run)");
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (code, log) = launch(&[
        ("DISPLAY", &display),
        ("HERMES_HOME", home.path().as_os_str()),
    ]);
    assert_eq!(code, Some(0), "{log}");
    assert!(log.contains("wgpu back end: "), "{log}");
    println!("{log}");
}

/// With a Wayland session variable set but no compositor behind it, the window
/// must still open through X11: the app never uses the Wayland back end.
#[cfg(target_os = "linux")]
#[test]
fn first_frame_uses_x11_even_when_a_wayland_display_is_named() {
    let Some(display) = std::env::var_os("DISPLAY") else {
        eprintln!("skipped: no DISPLAY (CI runs this under xvfb-run)");
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let (code, log) = launch(&[
        ("DISPLAY", &display),
        ("WAYLAND_DISPLAY", OsStr::new("reformed-no-such-socket")),
        ("HERMES_HOME", home.path().as_os_str()),
    ]);
    assert_eq!(code, Some(0), "{log}");
    assert!(log.contains("wgpu back end: "), "{log}");
}
