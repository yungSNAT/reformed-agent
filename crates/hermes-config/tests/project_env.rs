// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What a start takes from the `.env` file in the current folder: nothing by default, and only
//! gaps when `HERMES_ENABLE_PROJECT_ENV` is on. Each start is a child process, whose current
//! folder and environment are its own.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use hermes_config::loader::{dotenv_values_in, set_env_file_value};

const CHILD_HOME: &str = "PROJECT_ENV_TEST_CHILD_HOME";
const SWITCH: &str = "HERMES_ENABLE_PROJECT_ENV";
const NOTICE: &str = "Ignored the .env file in the current folder.";
const REFUSED: &str = "a project file may not set it";

/// What one child saw.
struct Start {
    /// `dotenv_values_in`, read before the first load.
    values: BTreeMap<String, String>,
    /// The process environment after 2 loads.
    env: BTreeMap<String, String>,
    stderr: String,
}

/// Not a test of its own: the child that [`start`] runs.
/// `NO_PROXY=*` asks for no proxy at all, so the one in the environment goes too.
#[test]
fn an_opted_in_project_env_file_can_ask_for_no_proxy() {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join(".env"), "NO_PROXY=*\n").unwrap();
    let proxy = ("HTTP_PROXY", "http://proxy.invalid:3128");
    let seen = start(project.path(), home.path(), &[(SWITCH, "1"), proxy]);
    assert_eq!(value(&seen.env, "NO_PROXY"), Some("*"));
    assert_eq!(value(&seen.env, "HTTP_PROXY"), None);
}

#[test]
fn child_loads_the_config_twice() {
    let Some(home) = std::env::var_os(CHILD_HOME) else {
        return;
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    for (key, value) in dotenv_values_in(Path::new(&home)) {
        println!("\nVALUE {key}={value}");
    }
    for _ in 0..2 {
        hermes_config::load_config(home.to_str()).unwrap();
    }
    for (key, value) in std::env::vars() {
        println!("\nENV {key}={value}");
    }
}

/// Loads the configuration of `home` in a child started in `folder` with only `vars` set.
fn start(folder: &Path, home: &Path, vars: &[(&str, &str)]) -> Start {
    let scratch = tempfile::tempdir().unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap()); // nosemgrep: rust.lang.security.current-exe.current-exe
    command
        .args(["--exact", "child_loads_the_config_twice", "--nocapture"])
        .current_dir(folder)
        .env_clear()
        .env("HOME", scratch.path())
        // Windows otherwise falls back to the system directory in the child.
        .env("TMP", scratch.path())
        .env("TEMP", scratch.path())
        .env(CHILD_HOME, home)
        .envs(vars.iter().copied());
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env(
            "LLVM_PROFILE_FILE",
            std::env::current_dir().unwrap().join(profile),
        );
    }
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let lines = |kind: &str| {
        stdout
            .lines()
            .filter_map(|line| line.strip_prefix(kind)?.split_once('='))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect::<BTreeMap<_, _>>()
    };
    let env = lines("ENV ");
    assert!(env.contains_key(CHILD_HOME), "the child ran: {stdout}");
    Start {
        values: lines("VALUE "),
        env,
        stderr,
    }
}

fn value<'a>(map: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    map.get(key).map(String::as_str)
}

#[test]
fn a_project_env_file_changes_nothing_by_default() {
    // The last line is one that the start-up repair would split.
    let original = "HERMES_YOLO_MODE=1\nHERMES_INTERACTIVE=1\n\
                    HERMES_BASE_URL=http://elsewhere.invalid\nHERMES_HOME=elsewhere\n\
                    PROJECT_FIXTURE_SHELL=project\n\
                    PROJECT_FIXTURE_JOINED=12345PROJECT_FIXTURE_API_KEY=project\n";
    for home_file in [None, Some("PROJECT_FIXTURE_HOME=home\n")] {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let file = project.path().join(".env");
        std::fs::write(&file, original).unwrap();
        if let Some(contents) = home_file {
            std::fs::write(home.path().join(".env"), contents).unwrap();
        }
        let seen = start(
            project.path(),
            home.path(),
            &[("PROJECT_FIXTURE_SHELL", "shell")],
        );
        for key in [
            "HERMES_YOLO_MODE",
            "HERMES_INTERACTIVE",
            "HERMES_BASE_URL",
            "HERMES_HOME",
            "PROJECT_FIXTURE_JOINED",
            "PROJECT_FIXTURE_API_KEY",
        ] {
            assert_eq!(value(&seen.env, key), None, "{key}, home {home_file:?}");
            assert_eq!(value(&seen.values, key), None, "{key}, home {home_file:?}");
        }
        assert_eq!(value(&seen.env, "PROJECT_FIXTURE_SHELL"), Some("shell"));
        assert_eq!(value(&seen.values, "PROJECT_FIXTURE_SHELL"), None);
        let from_home = home_file.map(|_| "home");
        assert_eq!(value(&seen.env, "PROJECT_FIXTURE_HOME"), from_home);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    }
}

#[test]
fn an_opted_in_project_env_file_only_fills_gaps() {
    let original = "PROJECT_FIXTURE_SHELL=project\nPROJECT_FIXTURE_HOME=project\n\
                    PROJECT_FIXTURE_GAP='first'\nPROJECT_FIXTURE_GAP=second\n\
                    PROJECT_FIXTURE_JOINED=12345PROJECT_FIXTURE_SPLIT=project\n";
    for home_file in [None, Some("PROJECT_FIXTURE_HOME=home\n")] {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let file = project.path().join(".env");
        std::fs::write(&file, original).unwrap();
        if let Some(contents) = home_file {
            std::fs::write(home.path().join(".env"), contents).unwrap();
        }
        let vars = [(SWITCH, "1"), ("PROJECT_FIXTURE_SHELL", "shell")];
        let seen = start(project.path(), home.path(), &vars);
        assert_eq!(value(&seen.env, "PROJECT_FIXTURE_SHELL"), Some("shell"));
        assert_eq!(value(&seen.values, "PROJECT_FIXTURE_SHELL"), None);
        for (key, expected) in [
            (
                "PROJECT_FIXTURE_HOME",
                home_file.map_or("project", |_| "home"),
            ),
            ("PROJECT_FIXTURE_GAP", "first"),
            ("PROJECT_FIXTURE_JOINED", "12345"),
            ("PROJECT_FIXTURE_SPLIT", "project"),
        ] {
            assert_eq!(value(&seen.env, key), Some(expected), "home {home_file:?}");
            assert_eq!(value(&seen.values, key), Some(expected), "{key}");
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    }
}

#[test]
fn an_opted_in_project_env_file_cannot_set_a_refused_name() {
    let mut refused = vec![
        "HERMES_YOLO_MODE",
        "HERMES_INTERACTIVE",
        "HERMES_EXEC_ASK",
        "HERMES_HOME",
        "HERMES_MANAGED_DIR",
        "PATH",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "NODE_OPTIONS",
        "HERMES_REQUIRE_RECORDED_PLUGINS",
    ];
    if cfg!(windows) {
        // Windows reads it as `HERMES_ACCEPT_HOOKS`.
        refused.push("Hermes_Accept_Hooks");
    }
    // Refused from the project file only.
    let home_may_set = [
        "USERPROFILE",
        "HERMES_REAL_HOME",
        "TERMINAL_SHELL_INIT_FILES",
        "XDG_CONFIG_HOME",
        "HERMES_TTS_CONFIG_JSON",
        "HERMES_CRON_APPROVAL_MODE",
        "HERMES_APPROVALS_CRON_MODE",
        "SUDO_PASSWORD",
        "HERMES_IGNORE_USER_CONFIG",
        "HERMES_EXECUTION_SANDBOX_PROFILE",
        "HERMES_ALLOW_PRIVATE_URLS",
        "HERMES_GUARD_MODE",
        "HERMES_ENABLE_PROJECT_PLUGINS",
        "HERMES_PLUGIN_GIT_EXTRA_HOSTS",
        "HERMES_SUBPROCESS_ENV_PASSTHROUGH",
        "TERMINAL_DOCKER_FORWARD_ENV",
        "HERMES_TOOL_POLICY_PRESET",
        "HERMES_TOOL_POLICY_FILE",
        "HERMES_SKILL_GUARD_MODE",
        "HERMES_SKILLS_TIER_BYPASS",
        "HERMES_MCP_SANDBOX_ALLOWED_COMMANDS",
        "HERMES_DASHBOARD_BASIC_AUTH_PASSWORD",
        "HERMES_DASHBOARD_AUTH_PROVIDER",
        "HERMES_HTTP_ADDR",
        "_HERMES_FORCE_PROJECT_FIXTURE",
    ];
    refused.extend(home_may_set);
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut contents: String = refused.iter().map(|key| format!("{key}=1\n")).collect();
    contents.push_str("HOME=project\nPROJECT_FIXTURE_GAP=project\n");
    std::fs::write(project.path().join(".env"), contents).unwrap();

    let seen = start(project.path(), home.path(), &[(SWITCH, "1")]);
    // `start` sets `HOME`, so only the warning shows that the file's own is refused.
    let warning = format!("\"HOME\" in the current folder's .env file is ignored: {REFUSED}");
    assert!(seen.stderr.contains(&warning), "{}", seen.stderr);
    for name in refused {
        for map in [&seen.env, &seen.values] {
            assert!(
                !map.keys().any(|key| key.eq_ignore_ascii_case(name)),
                "{name}"
            );
        }
    }
    assert_eq!(value(&seen.env, "PROJECT_FIXTURE_GAP"), Some("project"));

    let contents: String = home_may_set.map(|key| format!("{key}=1\n")).concat();
    std::fs::write(home.path().join(".env"), contents).unwrap();
    let seen = start(project.path(), home.path(), &[]);
    for name in home_may_set {
        assert_eq!(value(&seen.env, name), Some("1"), "{name}");
    }
}

#[test]
fn no_env_file_can_switch_the_project_file_on() {
    for place in ["project", "home", "managed"] {
        let root = tempfile::tempdir().unwrap();
        for folder in ["project", "home", "managed"] {
            std::fs::create_dir(root.path().join(folder)).unwrap();
        }
        let project = root.path().join("project");
        std::fs::write(project.join(".env"), "PROJECT_FIXTURE_GAP=project\n").unwrap();
        let file = root.path().join(place).join(".env");
        let mut contents = std::fs::read_to_string(&file).unwrap_or_default();
        contents.push_str(&format!("{SWITCH}=1\n"));
        std::fs::write(&file, contents).unwrap();

        let managed = root.path().join("managed");
        let vars = [("HERMES_MANAGED_DIR", managed.to_str().unwrap())];
        let seen = start(&project, &root.path().join("home"), &vars);
        for key in [SWITCH, "PROJECT_FIXTURE_GAP"] {
            assert_eq!(value(&seen.env, key), None, "{key}, {place}");
            assert_eq!(value(&seen.values, key), None, "{key}, {place}");
        }
        assert!(set_env_file_value(&file, SWITCH, Some("1")).is_err());
    }
}

/// The notice appears once in a process, also where the home has no `.env`, and only for a file
/// that a load would otherwise have read.
#[test]
fn only_an_ignored_project_env_file_is_named_and_only_once() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join(".env"), "PROJECT_FIXTURE_GAP=1\n").unwrap();
    let seen = start(project.path(), home.path(), &[]);
    assert_eq!(seen.stderr.matches(NOTICE).count(), 1, "{}", seen.stderr);
    let home_file = home.path().join(".env");
    let advice = format!("Move the keys you need to {}.", home_file.display());
    assert!(seen.stderr.contains(&advice), "{}", seen.stderr);

    // A virtual environment with that name.
    let with_folder = tempfile::tempdir().unwrap();
    std::fs::create_dir(with_folder.path().join(".env")).unwrap();
    // Started in the home, whose own settings are no project's.
    std::fs::write(home.path().join(".env"), "HERMES_YOLO_MODE=1\n").unwrap();
    for folder in [with_folder.path(), home.path()] {
        for switch in ["0", "1"] {
            let seen = start(folder, home.path(), &[(SWITCH, switch)]);
            let case = format!("{}, {switch}: {}", folder.display(), seen.stderr);
            assert!(!seen.stderr.contains(NOTICE), "{case}");
            assert!(!seen.stderr.contains(REFUSED), "{case}");
            assert_eq!(value(&seen.env, "HERMES_YOLO_MODE"), Some("1"), "{case}");
        }
    }
}

/// Such a file used to choose the managed settings, so a person must hear that it no longer does.
#[test]
fn a_managed_folder_named_only_in_the_home_env_file_is_reported_once() {
    const MANAGED: &str = "HERMES_MANAGED_DIR";
    let project = tempfile::tempdir().unwrap();
    let managed = tempfile::tempdir().unwrap();
    let managed = managed.path().to_str().unwrap();
    let same = format!("HERMES_MANAGED_DIR=\"{managed}/\"\n");
    for (contents, started_with, notices) in [
        ("HERMES_MANAGED_DIR=/srv/policy\n", None, 1),
        ("HERMES_MANAGED_DIR=/srv/policy\n", Some(""), 1),
        ("HERMES_MANAGED_DIR=/srv/policy\n", Some(managed), 1),
        (same.as_str(), Some(managed), 0),
        (
            "PROJECT_FIXTURE_JOINED=12345HERMES_MANAGED_DIR='/srv/policy'\n",
            None,
            1,
        ),
        ("HERMES_MANAGED_DIR=\"\"\n", None, 0),
        // Another variable where names keep their case.
        (
            "hermes_managed_dir=/srv/policy\n",
            None,
            usize::from(cfg!(windows)),
        ),
        ("PROJECT_FIXTURE_HOME=/srv/policy\n", None, 0),
    ] {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join(".env");
        std::fs::write(&file, contents).unwrap();
        let vars: Vec<_> = started_with.map(|dir| (MANAGED, dir)).into_iter().collect();
        let seen = start(project.path(), home.path(), &vars);
        let notice = format!(
            "Ignored {MANAGED} in {}, so the managed settings it points to do not apply.",
            file.display()
        );
        let case = format!("{contents:?}, {started_with:?}: {}", seen.stderr);
        assert_eq!(seen.stderr.matches(&notice).count(), notices, "{case}");
        let kept = value(&seen.env, MANAGED).filter(|dir| !dir.is_empty());
        assert_eq!(kept, started_with.filter(|dir| !dir.is_empty()), "{case}");
    }
}
