//! The built binary: options that need no display, start-up refusals, and on
//! Linux one real first frame when a display (such as Xvfb) is present.

use std::process::{Command, Output};

use reformed_desktop::instance;

fn desktop() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_reformed-desktop"));
    command
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("HERMES_AGENT_ULTRA_HOME");
    command
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn version_and_help_need_no_display() {
    let version = desktop().arg("--version").output().unwrap();
    assert!(version.status.success(), "{}", stderr(&version));
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        format!("reformed-desktop {}", env!("CARGO_PKG_VERSION"))
    );

    let help = desktop().arg("--help").output().unwrap();
    assert!(help.status.success(), "{}", stderr(&help));
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("Reformed Agent Desktop"), "{help}");
    assert!(help.contains("--exit-after-first-frame"), "{help}");
}

#[test]
fn a_second_launch_says_the_app_is_already_open() {
    let home = tempfile::tempdir().unwrap();
    let _first = instance::acquire(home.path()).unwrap();

    let output = desktop()
        .env("HERMES_HOME", home.path())
        .arg("--exit-after-first-frame")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("already open"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_home_that_cannot_be_created_stops_start_up() {
    let parent = tempfile::tempdir().unwrap();
    let file = parent.path().join("not-a-folder");
    std::fs::write(&file, b"").unwrap();

    let output = desktop()
        .env("HERMES_HOME", file.join("home"))
        .arg("--exit-after-first-frame")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("Couldn't take the lock"),
        "{}",
        stderr(&output)
    );
}

#[cfg(unix)]
#[test]
fn an_implicit_home_linked_into_upstream_is_refused() {
    let user_home = tempfile::tempdir().unwrap();
    let upstream = user_home.path().join(".hermes");
    std::fs::create_dir(&upstream).unwrap();
    std::os::unix::fs::symlink(&upstream, user_home.path().join(".hermes-agent-ultra")).unwrap();

    let output = desktop()
        .env_remove("HERMES_HOME")
        .env("HOME", user_home.path())
        .arg("--exit-after-first-frame")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("Refusing to start"),
        "{}",
        stderr(&output)
    );
    assert!(!upstream.join(instance::LOCK_FILE).exists());
}

#[cfg(target_os = "linux")]
#[test]
fn no_font_and_no_display_are_reported_not_a_panic() {
    let home = tempfile::tempdir().unwrap();
    // A font configuration naming only an empty folder: no system font.
    let config = home.path().join("fonts.conf");
    let empty = tempfile::tempdir().unwrap();
    std::fs::write(
        &config,
        format!(
            "<fontconfig><dir>{}</dir></fontconfig>",
            empty.path().display()
        ),
    )
    .unwrap();
    let output = desktop()
        .env("HERMES_HOME", home.path())
        .env("FONTCONFIG_FILE", &config)
        .arg("--exit-after-first-frame")
        .output()
        .unwrap();
    let log = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "{log}");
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
    let output = desktop()
        .env("DISPLAY", display)
        .env("HERMES_HOME", home.path())
        .arg("--exit-after-first-frame")
        .output()
        .unwrap();
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert!(log.contains("wgpu back end: "), "{log}");
    println!("{log}");
}
