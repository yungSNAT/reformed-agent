use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::process::Command;

use super::apply_codex_probe_env;
use super::build_codex_version_probe_command;
use super::check_codex_binary_status;
use super::codex_probe_base_env;
use super::codex_probe_base_env_from;
use super::codex_probe_env_key_matches;
use super::is_allowed_codex_probe_env_key;
use super::CODEX_PROBE_BASE_ENV_KEYS;
use hermes_core::subprocess::CommandNoWindowExt;

const ENV_CHILD_FLAG: &str = "HERMES_CODEX_PROBE_ENV_TEST_CHILD";
const STATUS_CHILD_FLAG: &str = "HERMES_CODEX_PROBE_STATUS_TEST_CHILD";
const SHIM_CHILD_FLAG: &str = "HERMES_CODEX_PROBE_SHIM_TEST_CHILD";
const FAKE_CODEX_SENTINEL: &str = "codex-probe-clean 9.9.9";

const CODEX_BLOCKED_KEYS: &str = "\
OPENAI_API_KEY \
CODEX_API_KEY \
ANTHROPIC_API_KEY \
GH_TOKEN \
GITHUB_TOKEN \
AWS_ACCESS_KEY_ID \
AWS_SECRET_ACCESS_KEY \
GOOGLE_APPLICATION_CREDENTIALS \
TELEGRAM_BOT_TOKEN \
HERMES_DASHBOARD_SESSION_TOKEN \
OP_SERVICE_ACCOUNT_TOKEN \
NODE_OPTIONS \
HTTPS_PROXY \
SSH_AUTH_SOCK \
LD_PRELOAD \
PM_PARENT_ONLY";

const EXPECTED_CHILD_ENV: &[(&str, &str)] = &[
    ("LANG", "C.UTF-8"),
    ("XDG_CONFIG_HOME", "/tmp/probe-xdg-cfg"),
    ("XDG_CACHE_HOME", "/tmp/probe-xdg-cache"),
];

fn codex_blocked_value(key: &str) -> String {
    format!("codex-scrub-sentinel-{key}")
}

fn non_unicode_os_key() -> OsString {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(&[0xd800])
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        OsStr::from_bytes(&[0xff]).to_os_string()
    }
}

fn parse_env_output(stdout: &[u8]) -> BTreeMap<String, String> {
    let text = String::from_utf8_lossy(stdout);
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim_end_matches('\r');
        if let Some((key, value)) = trimmed.split_once('=') {
            map.insert(key.to_ascii_uppercase(), value.to_string());
        }
    }
    map
}

fn make_env_dump_command() -> Command {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "set"]);
        c
    };
    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.args(["-c", "env"]);
        c
    };
    cmd.suppress_windows_console();
    cmd
}

fn build_child_test_command(test_name: &str, flag: &str, override_path: Option<&OsStr>) -> Command {
    let exe = std::env::current_exe().expect("test executable"); // nosemgrep: rust.lang.security.current-exe.current-exe
    let mut cmd = Command::new(exe);
    cmd.env_clear().suppress_windows_console();
    for key in [
        "PATH",
        "HOME",
        "TMPDIR",
        "TMP",
        "TEMP",
        "SYSTEMROOT",
        "SYSTEMDRIVE",
        "WINDIR",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "COMSPEC",
        "PATHEXT",
        "LLVM_PROFILE_FILE",
    ] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    if let Some(path) = override_path {
        cmd.env("PATH", path);
    }
    cmd.env(flag, "1").env("Lc_Ctype", "C.UTF-8");
    for &(key, val) in EXPECTED_CHILD_ENV {
        cmd.env(key, val);
    }
    for key in CODEX_BLOCKED_KEYS.split_whitespace() {
        cmd.env(key, codex_blocked_value(key));
    }
    cmd.args(["--exact", test_name, "--color", "never"]);
    cmd
}

fn assert_isolated_child_passes(mut cmd: Command, context: &str) {
    let output = cmd.output().expect(context);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed; 0 failed"),
        "{context} exited {}:\n{stdout}\n{stderr}",
        output.status
    );
}

#[test]
fn codex_probe_allowlist_preserves_os_and_xdg_keys_and_strips_secrets() {
    let mut input: Vec<(OsString, OsString)> = Vec::new();
    for &key in CODEX_PROBE_BASE_ENV_KEYS {
        input.push((OsString::from(key), OsString::from(format!("val-{key}"))));
    }
    for key in CODEX_BLOCKED_KEYS.split_whitespace() {
        input.push((
            OsString::from(key),
            OsString::from(codex_blocked_value(key)),
        ));
    }
    input.push((non_unicode_os_key(), OsString::from("bad-key-value")));

    let kept: BTreeMap<OsString, OsString> = codex_probe_base_env_from(input, false)
        .into_iter()
        .collect();
    for &key in CODEX_PROBE_BASE_ENV_KEYS {
        assert_eq!(
            kept.get(OsStr::new(key)),
            Some(&OsString::from(format!("val-{key}"))),
            "expected allowed key {key} to be preserved"
        );
    }
    for key in CODEX_BLOCKED_KEYS.split_whitespace() {
        assert!(
            !kept.contains_key(OsStr::new(key)),
            "secret key {key} must be excluded from Codex probe env"
        );
    }
    assert!(
        !kept.contains_key(&non_unicode_os_key()),
        "non-Unicode env keys must be excluded"
    );
}

#[test]
fn codex_probe_case_matching_respects_platform_case_flag() {
    assert!(codex_probe_env_key_matches("PATH", "PATH", false));
    assert!(!codex_probe_env_key_matches("Path", "PATH", false));
    assert!(codex_probe_env_key_matches("Path", "PATH", true));
    assert!(codex_probe_env_key_matches(
        "SystemRoot",
        "SYSTEMROOT",
        true
    ));
    assert!(!codex_probe_env_key_matches("openai_api_key", "PATH", true));

    assert!(is_allowed_codex_probe_env_key("PATHEXT", false));
    assert!(!is_allowed_codex_probe_env_key("pathext", false));
    assert!(is_allowed_codex_probe_env_key("pathext", true));
    assert!(!is_allowed_codex_probe_env_key("OPENAI_API_KEY", true));

    let mixed = [
        ("Path", "C:\\Windows\\System32"),
        ("ComSpec", "C:\\Windows\\System32\\cmd.exe"),
        ("openai_api_key", "test-openai-placeholder"),
    ];
    let sensitive = codex_probe_base_env_from(mixed, false);
    assert!(
        sensitive.is_empty(),
        "case-sensitive mode rejects mixed case"
    );

    let insensitive: BTreeMap<OsString, OsString> =
        codex_probe_base_env_from(mixed, true).into_iter().collect();
    assert_eq!(insensitive.len(), 2);
    assert!(insensitive.contains_key(OsStr::new("Path")));
    assert!(insensitive.contains_key(OsStr::new("ComSpec")));
    assert!(!insensitive.contains_key(OsStr::new("openai_api_key")));
}

fn write_fake_codex_shim(bin_dir: &std::path::Path) {
    #[cfg(windows)]
    {
        let script = concat!(
            "@echo off\r\n",
            "if not \"%~1\"==\"--version\" exit /b 71\r\n",
            "if defined OPENAI_API_KEY exit /b 80\r\n",
            "if defined CODEX_API_KEY exit /b 81\r\n",
            "if defined ANTHROPIC_API_KEY exit /b 82\r\n",
            "if defined GH_TOKEN exit /b 83\r\n",
            "if defined AWS_SECRET_ACCESS_KEY exit /b 84\r\n",
            "if defined NODE_OPTIONS exit /b 85\r\n",
            "echo codex-probe-clean 9.9.9\r\n",
        );
        std::fs::write(bin_dir.join("codex.cmd"), script).expect("write fake codex.cmd shim");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let script = concat!(
            "#!/bin/sh\n",
            "if [ \"$#\" -ne 1 ] || [ \"$1\" != \"--version\" ]; then exit 71; fi\n",
            "if [ -n \"${OPENAI_API_KEY:-}\" ] || [ -n \"${CODEX_API_KEY:-}\" ] ",
            "|| [ -n \"${ANTHROPIC_API_KEY:-}\" ] || [ -n \"${GH_TOKEN:-}\" ] ",
            "|| [ -n \"${AWS_SECRET_ACCESS_KEY:-}\" ] || [ -n \"${NODE_OPTIONS:-}\" ]; ",
            "then exit 80; fi\n",
            "printf 'codex-probe-clean 9.9.9\\n'\n",
        );
        let shim = bin_dir.join("codex");
        std::fs::write(&shim, script).expect("write fake codex shim");
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o700))
            .expect("chmod fake codex shim");
    }
}

#[test]
fn codex_version_probe_command_configures_expected_args_and_scrubbed_env() {
    let cmd = build_codex_version_probe_command();
    let program_stem = std::path::Path::new(cmd.get_program())
        .file_stem()
        .and_then(OsStr::to_str);
    assert_eq!(program_stem, Some("codex"));
    let args: Vec<&OsStr> = cmd.get_args().collect();
    assert_eq!(args, [OsStr::new("--version")]);
    let configured_keys: Vec<String> = cmd
        .get_envs()
        .filter_map(|(k, v)| v.map(|_| k.to_string_lossy().to_ascii_uppercase()))
        .collect();
    assert!(
        !configured_keys.is_empty(),
        "codex version probe must explicitly populate allowlisted env vars"
    );
    for secret in CODEX_BLOCKED_KEYS.split_whitespace() {
        assert!(
            !configured_keys.iter().any(|k| k == secret),
            "codex version probe must not pass secret {secret}"
        );
    }
}

fn verify_child_probe_builder_envs() {
    let base: BTreeMap<String, String> = codex_probe_base_env()
        .into_iter()
        .map(|(k, v)| {
            (
                k.to_string_lossy().to_ascii_uppercase(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    for &(key, val) in EXPECTED_CHILD_ENV {
        assert_eq!(base.get(key).map(String::as_str), Some(val));
    }
    let expected_mixed = cfg!(windows).then_some("C.UTF-8");
    assert_eq!(base.get("LC_CTYPE").map(String::as_str), expected_mixed);
    assert!(!base.contains_key("OPENAI_API_KEY"));
    assert!(!base.contains_key(ENV_CHILD_FLAG));

    let cmd = build_codex_version_probe_command();
    let cmd_envs: BTreeMap<String, Option<String>> = cmd
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().to_ascii_uppercase(),
                v.map(|val| val.to_string_lossy().into_owned()),
            )
        })
        .collect();
    assert_eq!(cmd_envs.get("LANG"), Some(&Some("C.UTF-8".to_string())));
    assert!(!cmd_envs.contains_key("OPENAI_API_KEY"));
}

fn verify_child_spawned_env() {
    let mut probe = make_env_dump_command();
    apply_codex_probe_env(&mut probe);
    let output = probe.output().expect("spawn env dump child");
    assert!(output.status.success(), "env dump child failed");
    let child_env = parse_env_output(&output.stdout);

    for &(key, val) in EXPECTED_CHILD_ENV {
        assert_eq!(child_env.get(key).map(String::as_str), Some(val));
    }
    assert!(child_env.contains_key("PATH"), "child must receive PATH");
    assert!(!child_env.contains_key(ENV_CHILD_FLAG));
    let raw_stdout = String::from_utf8_lossy(&output.stdout);
    for secret_key in CODEX_BLOCKED_KEYS.split_whitespace() {
        let secret_val = codex_blocked_value(secret_key);
        assert!(
            !child_env.contains_key(secret_key),
            "spawned probe child leaked secret key {secret_key}"
        );
        assert!(
            !raw_stdout.contains(secret_val.as_str()),
            "spawned probe child leaked secret value for {secret_key}"
        );
    }
}

#[test]
fn spawned_codex_probe_subprocess_strips_parent_secrets_and_keeps_base_env() {
    if std::env::var_os(ENV_CHILD_FLAG).is_some() {
        verify_child_probe_builder_envs();
        verify_child_spawned_env();
        return;
    }
    let (_, test_module) = module_path!().split_once("::").expect("nested test module");
    let test_name = format!(
        "{test_module}::spawned_codex_probe_subprocess_strips_parent_secrets_and_keeps_base_env"
    );
    let cmd = build_child_test_command(&test_name, ENV_CHILD_FLAG, None);
    assert_isolated_child_passes(cmd, "isolated Codex probe test");
}

#[test]
fn check_codex_binary_status_runs_with_scrubbed_probe_environment() {
    if std::env::var_os(STATUS_CHILD_FLAG).is_some() {
        let (ok, detail) = check_codex_binary_status();
        assert!(!ok, "empty PATH must report codex unavailable");
        assert!(!detail.is_empty(), "unavailable status must report detail");
        return;
    }
    let empty_dir = tempfile::tempdir().expect("create isolated empty dir");
    let (_, test_module) = module_path!().split_once("::").expect("nested test module");
    let test_name =
        format!("{test_module}::check_codex_binary_status_runs_with_scrubbed_probe_environment");
    let mut cmd = build_child_test_command(
        &test_name,
        STATUS_CHILD_FLAG,
        Some(empty_dir.path().as_os_str()),
    );
    cmd.env("HERMES_HOME", empty_dir.path());
    assert_isolated_child_passes(cmd, "isolated Codex status test");
}

#[test]
fn check_codex_binary_status_scrubs_secrets_when_invoking_codex_shim() {
    if std::env::var_os(SHIM_CHILD_FLAG).is_some() {
        assert_eq!(
            check_codex_binary_status(),
            (true, FAKE_CODEX_SENTINEL.to_string())
        );
        return;
    }
    let dir = tempfile::tempdir().expect("create fake codex tempdir");
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir(&bin_dir).expect("create fake codex bin dir");
    write_fake_codex_shim(&bin_dir);
    let mut path_entries = vec![bin_dir];
    if let Some(existing_path) = std::env::var_os("PATH") {
        path_entries.extend(std::env::split_paths(&existing_path));
    }
    let shim_path = std::env::join_paths(path_entries).expect("join shim PATH");
    let (_, test_module) = module_path!().split_once("::").expect("nested test module");
    let test_name =
        format!("{test_module}::check_codex_binary_status_scrubs_secrets_when_invoking_codex_shim");
    let mut cmd =
        build_child_test_command(&test_name, SHIM_CHILD_FLAG, Some(shim_path.as_os_str()));
    cmd.env("HERMES_HOME", dir.path());
    assert_isolated_child_passes(cmd, "isolated Codex shim test");
}
