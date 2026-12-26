// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

pub(super) fn build(vars: &[(&str, &str)], inherit_credentials: bool) -> BTreeMap<String, String> {
    hermes_subprocess_env_from(
        vars.iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string())),
        inherit_credentials,
    )
}

fn invalid_utf8_os(prefix: &str) -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec([prefix.as_bytes(), &[0xff]].concat())
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let units: Vec<u16> = prefix
            .encode_utf16()
            .chain(std::iter::once(0xD800))
            .collect();
        std::ffi::OsString::from_wide(&units)
    }
}

/// Runs `test` (its full path) in a child copy of this test binary with
/// `envs` added, so a variable that is not UTF-8 never enters this process,
/// whose other tests read the environment. True when the child ran it and it
/// passed.
fn passes_in_child(test: &str, envs: &[(std::ffi::OsString, std::ffi::OsString)]) -> bool {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--test-threads=1"])
        .env("REFORMED_TEST_CHILD", "1")
        .envs(envs.iter().map(|(k, v)| (k, v)))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    output.status.success() && stdout.contains("1 passed")
}

#[test]
fn irc_passwords_are_stripped_even_when_credentials_are_inherited() {
    assert!(should_strip_subprocess_env_key("IRC_SERVER_PASSWORD", true));
    assert!(should_strip_subprocess_env_key(
        "IRC_NICKSERV_PASSWORD",
        true
    ));
}

#[test]
fn a_variable_that_is_not_utf8_is_skipped_not_fatal() {
    if std::env::var_os("REFORMED_TEST_CHILD").is_some() {
        let env = hermes_subprocess_env(false);
        assert_eq!(
            env.get("REFORMED_TEST_GOOD").map(String::as_str),
            Some("kept")
        );
        assert!(!env.keys().any(|key| key.starts_with("REFORMED_TEST_BAD")));
        return;
    }
    assert!(passes_in_child(
        "subprocess_env::tests::a_variable_that_is_not_utf8_is_skipped_not_fatal",
        &[
            ("REFORMED_TEST_GOOD".into(), "kept".into()),
            ("REFORMED_TEST_BAD_VALUE".into(), invalid_utf8_os("x")),
            (invalid_utf8_os("REFORMED_TEST_BAD_NAME"), "x".into()),
        ],
    ));
}

#[test]
fn selected_home_and_allowlisted_overrides_reach_children() {
    if std::env::var_os("REFORMED_TEST_CHILD").is_none() {
        assert!(passes_in_child(
            "subprocess_env::tests::selected_home_and_allowlisted_overrides_reach_children",
            &[
                ("HERMES_HOME".into(), "old-profile".into()),
                ("REFORMED_TEST_REMOVED".into(), "stale".into()),
            ],
        ));
        return;
    }
    crate::runtime_env::set("HERMES_HOME", "selected-profile");
    crate::runtime_env::set("REFORMED_TEST_LISTED", "explicit");
    crate::runtime_env::set("REFORMED_TEST_PRIVATE", "unlisted");
    crate::runtime_env::remove("REFORMED_TEST_REMOVED");
    let env = hermes_subprocess_env_with_passthrough(&BTreeSet::from([
        "REFORMED_TEST_LISTED".into(),
        "REFORMED_TEST_REMOVED".into(),
    ]));
    assert_eq!(env["HERMES_HOME"], "selected-profile");
    assert_eq!(env["REFORMED_TEST_LISTED"], "explicit");
    assert!(!env.contains_key("REFORMED_TEST_REMOVED"));
    assert!(!env.contains_key("REFORMED_TEST_PRIVATE"));
    assert_eq!(std::env::var("HERMES_HOME").as_deref(), Ok("old-profile"));
}

#[test]
fn model_facing_force_overrides_cannot_restore_a_kanban_binding() {
    if std::env::var_os("REFORMED_TEST_CHILD").is_some() {
        let env = hermes_subprocess_env_with_passthrough(&BTreeSet::new());
        assert!(!env.contains_key("HERMES_KANBAN_TASK"));
        assert_eq!(
            env.get("OPENAI_API_KEY").map(String::as_str),
            Some("fixture")
        );
        return;
    }
    assert!(passes_in_child(
        "subprocess_env::tests::model_facing_force_overrides_cannot_restore_a_kanban_binding",
        &[
            ("_HERMES_FORCE_HERMES_KANBAN_TASK".into(), "fixture".into()),
            ("_HERMES_FORCE_OPENAI_API_KEY".into(), "fixture".into()),
        ],
    ));
}

#[test]
fn provider_keys_are_stripped_by_default() {
    let env = build(
        &[
            ("PATH", "/custom/bin"),
            ("HOME", "/home/user"),
            ("OPENAI_API_KEY", "sk-test"),
            ("HERMES_OPENAI_API_KEY", "sk-hermes"),
            ("ANTHROPIC_API_KEY", "ant-test"),
            ("SAFE_VAR", "keep"),
        ],
        false,
    );
    assert_eq!(env.get("SAFE_VAR").map(String::as_str), Some("keep"));
    assert!(!env.contains_key("OPENAI_API_KEY"));
    assert!(!env.contains_key("HERMES_OPENAI_API_KEY"));
    assert!(!env.contains_key("ANTHROPIC_API_KEY"));
}

#[test]
fn whatsapp_cloud_secrets_never_reach_a_child() {
    for key in [
        "WHATSAPP_CLOUD_ACCESS_TOKEN",
        "WHATSAPP_CLOUD_APP_SECRET",
        "WHATSAPP_CLOUD_VERIFY_TOKEN",
    ] {
        for inherit_credentials in [false, true] {
            assert!(
                should_strip_subprocess_env_key(key, inherit_credentials),
                "{key} reached the child"
            );
        }
    }
}

#[test]
fn a_kanban_worker_binding_never_reaches_a_child() {
    let env = build(
        &[
            ("HERMES_KANBAN_BOARD", "main"),
            ("HERMES_KANBAN_TASK", "K-0001"),
            ("HERMES_KANBAN_RUN_ID", "run-a"),
            ("HERMES_KANBAN_WORKER_SCOPE", "main/K-0001"),
            ("GITHUB_TOKEN", "placeholder"),
            ("SAFE_VAR", "keep"),
        ],
        true,
    );
    assert_eq!(env.get("SAFE_VAR").map(String::as_str), Some("keep"));
    // The worker-tree marker is a board and task id, not a credential: it stays so
    // the CLI can hold a worker's terminal children to the worker's task.
    assert_eq!(
        env.get("HERMES_KANBAN_WORKER_SCOPE").map(String::as_str),
        Some("main/K-0001")
    );
    assert!(!env.contains_key("GITHUB_TOKEN"));
    for key in [
        "HERMES_KANBAN_BOARD",
        "HERMES_KANBAN_TASK",
        "HERMES_KANBAN_RUN_ID",
    ] {
        assert!(!env.contains_key(key), "{key} reached the child");
    }
}

#[test]
fn a_passthrough_list_cannot_name_a_kanban_binding_variable() {
    assert_eq!(normalize_env_passthrough_name("HERMES_KANBAN_TASK"), None);
    let names = parse_subprocess_env_passthrough("SAFE_VAR,HERMES_KANBAN_RUN_ID");
    assert_eq!(names.into_iter().collect::<Vec<_>>(), vec!["SAFE_VAR"]);
}

#[cfg(windows)]
#[test]
fn windows_kanban_keys_follow_environment_name_casing() {
    let task = "Hermes_Kanban_Task";
    let scope = "Hermes_Kanban_Worker_Scope";
    let env = build(&[(task, "K-0001"), (scope, "main/K-0001")], true);
    assert!(!env.contains_key(task));
    // The worker tree still receives its scope, but a caller cannot replace it.
    assert_eq!(env.get(scope).map(String::as_str), Some("main/K-0001"));
    assert_eq!(normalize_env_passthrough_name(task), None);
    assert_eq!(normalize_env_passthrough_name(scope), None);
}

#[cfg(windows)]
const WINDOWS_MIXED_CASE_VARS: &[(&str, &str)] = &[
    ("Openai_Api_Key", "sk-mixed"),
    ("Anthropic_Token", "ant-mixed"),
    ("hermes_openai_api_key", "sk-hermes-mixed"),
    ("gh_token", "ghp-lower"),
    ("Github_Token", "ghp-mixed"),
    ("Hermes_Policy_Admin_Token", "admin-mixed"),
    ("Tool_Gateway_Url", "https://gw.local"),
    ("hermes_gateway_token", "gw-lower"),
    ("Hermes_Http_Port", "8080"),
    ("hermes_managed_tool_gateway_key", "mtg-lower"),
    ("_hermes_force_OPENAI_API_KEY", "sk-force-lower"),
    ("hermes_subprocess_env_passthrough", "OPENAI_API_KEY"),
    ("HERMES_HOME", r"C:\Users\hermes\.hermes"),
    ("Hermes_Home", r"C:\Users\hermes\.hermes"),
    ("NOUS_INFERENCE_BASE_URL", "https://inference.invalid"),
    ("Nous_Inference_Base_Url", "https://inference.invalid"),
    ("Path", r"C:\Windows\System32"),
    ("Hermes_Kanban_Worker_Scope", "main/K-0001"),
    ("ééééééé", "keep-utf8"),
];

#[cfg(windows)]
#[test]
fn windows_mixed_case_secret_keys_and_prefixes_are_stripped() {
    let default_env = build(WINDOWS_MIXED_CASE_VARS, false);
    for stripped in [
        "Openai_Api_Key",
        "Anthropic_Token",
        "hermes_openai_api_key",
        "gh_token",
        "Github_Token",
        "Hermes_Policy_Admin_Token",
        "Tool_Gateway_Url",
        "hermes_gateway_token",
        "Hermes_Http_Port",
        "hermes_managed_tool_gateway_key",
        "_hermes_force_OPENAI_API_KEY",
        "hermes_subprocess_env_passthrough",
    ] {
        assert!(!default_env.contains_key(stripped), "{stripped} leaked");
    }
    for kept in [
        "HERMES_HOME",
        "Hermes_Home",
        "NOUS_INFERENCE_BASE_URL",
        "Nous_Inference_Base_Url",
        "Path",
        "Hermes_Kanban_Worker_Scope",
        "ééééééé",
    ] {
        assert!(default_env.contains_key(kept), "{kept} must be kept");
    }
}

#[cfg(windows)]
#[test]
fn windows_mixed_case_inherited_keeps_tier2_and_strips_tier1() {
    let inherited = build(WINDOWS_MIXED_CASE_VARS, true);
    assert_eq!(
        inherited.get("Openai_Api_Key").map(String::as_str),
        Some("sk-mixed")
    );
    assert_eq!(
        inherited.get("Anthropic_Token").map(String::as_str),
        Some("ant-mixed")
    );
    for always_stripped in [
        "gh_token",
        "Github_Token",
        "Hermes_Policy_Admin_Token",
        "Tool_Gateway_Url",
        "hermes_gateway_token",
        "Hermes_Http_Port",
        "hermes_managed_tool_gateway_key",
        "_hermes_force_OPENAI_API_KEY",
        "hermes_subprocess_env_passthrough",
    ] {
        assert!(
            !inherited.contains_key(always_stripped),
            "{always_stripped} leaked"
        );
    }
}

#[cfg(not(windows))]
#[test]
fn posix_secret_keys_stay_case_sensitive() {
    let env = build(
        &[
            ("Openai_Api_Key", "keep-mixed"),
            ("gh_token", "keep-lower"),
            ("Tool_Gateway_Url", "keep-prefix"),
            ("_hermes_force_X", "keep-force"),
            ("hermes_subprocess_env_passthrough", "keep-pass"),
            ("OPENAI_API_KEY", "strip-upper"),
            ("GH_TOKEN", "strip-tier1"),
            ("TOOL_GATEWAY_URL", "strip-prefix"),
            ("_HERMES_FORCE_X", "strip-force"),
            ("HERMES_SUBPROCESS_ENV_PASSTHROUGH", "strip-pass"),
            ("HERMES_HOME", "/home/user/.hermes"),
            ("NOUS_INFERENCE_BASE_URL", "https://inference.invalid"),
            ("ééééééé", "keep-utf8"),
        ],
        false,
    );
    for kept in [
        "Openai_Api_Key",
        "gh_token",
        "Tool_Gateway_Url",
        "_hermes_force_X",
        "hermes_subprocess_env_passthrough",
        "HERMES_HOME",
        "NOUS_INFERENCE_BASE_URL",
        "ééééééé",
    ] {
        assert!(env.contains_key(kept), "{kept} should stay on POSIX");
    }
    for stripped in [
        "OPENAI_API_KEY",
        "GH_TOKEN",
        "TOOL_GATEWAY_URL",
        "_HERMES_FORCE_X",
        "HERMES_SUBPROCESS_ENV_PASSTHROUGH",
    ] {
        assert!(!env.contains_key(stripped), "{stripped} should be stripped");
    }
}

#[test]
fn direct_provider_keys_are_stripped_by_default() {
    let env = build(
        &[
            ("DEEPINFRA_API_KEY", "di-test"),
            ("FIREWORKS_API_KEY", "fw-test"),
            ("UPSTAGE_API_KEY", "up-test"),
            ("COREWEAVE_API_KEY", "cw-test"),
            ("TOGETHER_API_KEY", "tg-test"),
            ("REKA_API_KEY", "rk-test"),
            ("BF16_API_KEY", "bf16-test"),
        ],
        false,
    );
    assert!(!env.contains_key("DEEPINFRA_API_KEY"));
    assert!(!env.contains_key("FIREWORKS_API_KEY"));
    assert!(!env.contains_key("UPSTAGE_API_KEY"));
    assert!(!env.contains_key("COREWEAVE_API_KEY"));
    assert!(!env.contains_key("TOGETHER_API_KEY"));
    assert!(!env.contains_key("REKA_API_KEY"));
    assert!(!env.contains_key("BF16_API_KEY"));
}

#[test]
fn vertex_credential_paths_are_stripped_by_default() {
    let env = build(
        &[
            ("VERTEX_CREDENTIALS_PATH", "/secrets/sa.json"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/secrets/sa.json"),
            ("VERTEX_REGION", "global"),
        ],
        false,
    );
    assert!(!env.contains_key("VERTEX_CREDENTIALS_PATH"));
    assert!(!env.contains_key("GOOGLE_APPLICATION_CREDENTIALS"));
    assert_eq!(env.get("VERTEX_REGION").map(String::as_str), Some("global"));
}

#[test]
fn platform_secrets_never_reach_a_child() {
    for key in [
        "DINGTALK_CLIENT_SECRET",
        "LINE_CHANNEL_ACCESS_TOKEN",
        "LINE_CHANNEL_SECRET",
        "MATRIX_ACCESS_TOKEN",
        "MATTERMOST_TOKEN",
        "NTFY_TOKEN",
        "QQ_CLIENT_SECRET",
        "TELEGRAM_WEBHOOK_SECRET",
        "WEIXIN_TOKEN",
    ] {
        assert!(should_strip_subprocess_env_key(key, false), "{key}");
        assert!(should_strip_subprocess_env_key(key, true), "{key}");
        assert_eq!(normalize_env_passthrough_name(key), None, "{key}");
        assert!(!is_forceable_subprocess_env_key(key), "{key}");
    }
}

#[test]
fn graph_credentials_reach_a_child_only_through_the_passthrough_list() {
    for key in [
        "MSGRAPH_ACCESS_TOKEN",
        "MSGRAPH_CLIENT_SECRET",
        "TEAMS_GRAPH_ACCESS_TOKEN",
    ] {
        assert!(should_strip_subprocess_env_key(key, false), "{key}");
        assert!(!should_strip_subprocess_env_key(key, true), "{key}");
        assert_eq!(
            normalize_env_passthrough_name(key).as_deref(),
            Some(key),
            "{key}"
        );
    }
}

#[test]
fn provider_keys_can_be_inherited_but_tier1_stays_stripped() {
    let env = build(
        &[
            ("OPENAI_API_KEY", "sk-test"),
            ("ANTHROPIC_API_KEY", "ant-test"),
            ("GH_TOKEN", "ghp-secret"),
            ("TELEGRAM_BOT_TOKEN", "bot-secret"),
            ("HERMES_GATEWAY_TOKEN", "gateway-secret"),
            ("REFORMED_SUPERVISOR_TOKEN", "supervisor-secret"),
            ("GOOGLE_CHAT_ACCESS_TOKEN", "chat-secret"),
        ],
        true,
    );
    assert_eq!(
        env.get("OPENAI_API_KEY").map(String::as_str),
        Some("sk-test")
    );
    assert_eq!(
        env.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("ant-test")
    );
    assert!(!env.contains_key("GH_TOKEN"));
    assert!(!env.contains_key("TELEGRAM_BOT_TOKEN"));
    assert!(!env.contains_key("HERMES_GATEWAY_TOKEN"));
    assert!(!env.contains_key("REFORMED_SUPERVISOR_TOKEN"));
    assert!(!env.contains_key("GOOGLE_CHAT_ACCESS_TOKEN"));
}

#[test]
fn force_and_passthrough_control_vars_never_leak() {
    let env = build(
        &[
            ("_HERMES_FORCE_OPENAI_API_KEY", "sk-force"),
            ("HERMES_SUBPROCESS_ENV_PASSTHROUGH", "OPENAI_API_KEY"),
        ],
        true,
    );
    assert!(!env.contains_key("_HERMES_FORCE_OPENAI_API_KEY"));
    assert!(!env.contains_key("HERMES_SUBPROCESS_ENV_PASSTHROUGH"));
}

#[test]
fn credential_shaped_names_are_stripped_by_default() {
    let names = [
        "HF_TOKEN",
        "GEMINI_API_KEY",
        "HINDSIGHT_API_KEY",
        "HINDSIGHT_LLM_API_KEY",
        "HONCHO_API_KEY",
        "HERMES_TOKEN_STORE_KEY_B64",
        "SUDO_PASSWORD",
        "PGPASSWORD",
        "MADE_UP_CLIENT_SECRET",
        // The pattern misses these 4, so they are listed by name.
        "HERMES_CUSTOM_STT_AUTH_HEADER",
        "HERMES_CUSTOM_TTS_AUTH_HEADER",
        "HERMES_OTLP_HEADERS",
        "OTEL_EXPORTER_OTLP_HEADERS",
    ];
    let vars = names.map(|name| (name, "fixture"));
    let withheld = build(&vars, false);
    let inherited = build(&vars, true);
    for name in names {
        assert!(!withheld.contains_key(name), "{name} reached the child");
        assert!(inherited.contains_key(name), "{name} was not inherited");
    }
}

#[test]
fn names_children_need_are_kept() {
    let mut names = vec![
        "SSH_AUTH_SOCK",
        "SSH_ASKPASS",
        "GIT_ASKPASS",
        "GPG_AGENT_INFO",
        "HTTPS_PROXY",
        "NO_PROXY",
        "GIT_CONFIG_KEY_0",
        "HERMES_SESSION_KEY",
        "TOKENIZERS_PARALLELISM",
        "SSL_CERT_FILE",
        "AWS_ACCESS_KEY_ID",
        // The container address is of no use without its token.
        "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        "AWS_CONTAINER_AUTHORIZATION_TOKEN",
    ];
    names.extend(CREDENTIAL_PATTERN_EXCEPTIONS);
    let vars: Vec<(&str, &str)> = names.iter().map(|name| (*name, "fixture")).collect();
    let env = build(&vars, false);
    for name in names {
        assert!(env.contains_key(name), "{name} did not reach the child");
    }
}

/// Collects the message of every event.
struct Messages(std::sync::Arc<Mutex<Vec<String>>>);

impl tracing::field::Visit for Messages {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0.lock().unwrap().push(format!("{value:?}"));
        }
    }
}

impl tracing::Subscriber for Messages {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut Messages(self.0.clone()));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Only the 3 existing overrides give a child a name the pattern withholds, and a name withheld
/// with no override is logged once with the setting that passes it.
#[test]
fn passthrough_and_force_restore_a_pattern_name_and_the_rest_are_logged_once() {
    if std::env::var_os("REFORMED_TEST_CHILD").is_none() {
        assert!(passes_in_child(
            "subprocess_env::tests::passthrough_and_force_restore_a_pattern_name_and_the_rest_are_logged_once",
            &[
                ("WITHHELD_PROBE_TOKEN".into(), "fixture".into()),
                ("CONFIGURED_PROBE_TOKEN".into(), "fixture".into()),
                ("LISTED_PROBE_TOKEN".into(), "fixture".into()),
                ("FORCED_PROBE_TOKEN".into(), "fixture".into()),
                ("_HERMES_FORCE_FORCED_PROBE_TOKEN".into(), "fixture".into()),
                ("GH_TOKEN".into(), "fixture".into()),
                ("OPENAI_API_KEY".into(), "fixture".into()),
                ("ORDINARY_PROBE".into(), "fixture".into()),
                (
                    SUBPROCESS_ENV_PASSTHROUGH_VAR.into(),
                    "LISTED_PROBE_TOKEN GH_TOKEN".into()
                ),
            ],
        ));
        return;
    }
    let messages = std::sync::Arc::new(Mutex::new(Vec::new()));
    let configured = BTreeSet::from(["CONFIGURED_PROBE_TOKEN".to_string(), "GH_TOKEN".to_string()]);
    tracing::subscriber::with_default(Messages(messages.clone()), || {
        for _ in 0..2 {
            let env = hermes_subprocess_env_with_passthrough(&configured);
            for passed in [
                "CONFIGURED_PROBE_TOKEN",
                "LISTED_PROBE_TOKEN",
                "FORCED_PROBE_TOKEN",
            ] {
                assert!(env.contains_key(passed), "{passed} was withheld");
            }
            for withheld in ["WITHHELD_PROBE_TOKEN", "GH_TOKEN"] {
                assert!(!env.contains_key(withheld), "{withheld} was passed");
            }
        }
    });
    let messages = messages.lock().unwrap();
    let about = |name: &str| messages.iter().filter(|line| line.contains(name)).count();
    assert_eq!(
        about("WITHHELD_PROBE_TOKEN is not passed"),
        1,
        "{messages:?}"
    );
    assert_eq!(about("terminal.env_passthrough"), about("is not passed"));
    for quiet in [
        "CONFIGURED_PROBE",
        "LISTED_PROBE",
        "FORCED_PROBE",
        "GH_TOKEN",
        // On the exact list, so no advice to pass it.
        "OPENAI_API_KEY",
        // Not shaped like a credential.
        "ORDINARY_PROBE",
    ] {
        assert_eq!(about(quiet), 0, "{messages:?}");
    }
}

pub(super) fn run_in_child_env(
    test_name: &str,
    child_flag: &str,
    envs: &[(&str, &std::ffi::OsStr)],
) {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", test_name, "--nocapture"])
        .env(child_flag, "1");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env(
            "LLVM_PROFILE_FILE",
            std::env::current_dir().unwrap().join(profile),
        );
    }
    let output = crate::git::output_within_timeout(&mut cmd, std::time::Duration::from_secs(15))
        .expect("child test timed out");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let passed = output.status.success() && stdout.contains("1 passed");
    assert!(
        passed,
        "child test {test_name} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn passthrough_always_skips_kanban_env_keys() {
    const CHILD_FLAG: &str = "HERMES_SUBPROCESS_ENV_KANBAN_CHILD";
    if std::env::var_os(CHILD_FLAG).is_none() {
        let qualified = concat!(module_path!(), "::passthrough_always_skips_kanban_env_keys");
        let (_, test_name) = qualified.split_once("::").unwrap();
        run_in_child_env(
            test_name,
            CHILD_FLAG,
            &[(
                "HERMES_KANBAN_TASK",
                std::ffi::OsStr::new("dummy-kanban-secret"),
            )],
        );
        return;
    }
    assert_eq!(
        std::env::var("HERMES_KANBAN_TASK").as_deref(),
        Ok("dummy-kanban-secret")
    );
    let mut passthrough = BTreeSet::new();
    passthrough.insert("HERMES_KANBAN_TASK".to_string());
    let env = hermes_subprocess_env_with_passthrough(&passthrough);
    assert!(!env.contains_key("HERMES_KANBAN_TASK"));
}

#[cfg(unix)]
#[test]
fn passthrough_skips_non_utf8_environment_entries() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    const CHILD_FLAG: &str = "HERMES_SUBPROCESS_ENV_NON_UTF8_CHILD";
    if std::env::var_os(CHILD_FLAG).is_none() {
        let qualified = concat!(
            module_path!(),
            "::passthrough_skips_non_utf8_environment_entries"
        );
        let (_, test_name) = qualified.split_once("::").unwrap();
        let raw = OsString::from_vec(vec![0xff, 0xfe]);
        run_in_child_env(
            test_name,
            CHILD_FLAG,
            &[("_HERMES_FORCE_CUSTOM_VAR", raw.as_os_str())],
        );
        return;
    }
    let env = hermes_subprocess_env_with_passthrough(&BTreeSet::new());
    assert!(!env.contains_key("CUSTOM_VAR"));
}

#[cfg(unix)]
#[test]
fn path_keeps_its_entries_and_gains_the_sane_ones() {
    let env = build(&[("PATH", "/custom/bin")], false);
    let path = env.get("PATH").expect("PATH is always set");
    assert!(path.starts_with("/custom/bin:"), "{path}");
    assert!(path.split(':').any(|entry| entry == "/usr/bin"), "{path}");

    let env = build(&[("HOME", "/home/user")], false);
    assert_eq!(
        env.get("PATH").map(String::as_str),
        Some(SANE_PATH_ENTRIES.join(":").as_str())
    );
}

#[cfg(windows)]
#[test]
fn windows_path_is_inherited_unchanged_under_either_spelling() {
    let inherited = r"C:\Windows\System32;C:\Program Files\Git\cmd";
    for name in ["PATH", "Path"] {
        let env = build(&[(name, inherited)], false);
        let paths: Vec<(&str, &str)> = env
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("PATH"))
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        assert_eq!(paths, [(name, inherited)]);
    }
}
