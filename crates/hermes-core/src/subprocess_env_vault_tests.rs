use super::*;

fn build_env(vars: &[(&str, &str)], inherit_credentials: bool) -> BTreeMap<String, String> {
    hermes_subprocess_env_from(
        vars.iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string())),
        inherit_credentials,
    )
}

#[test]
fn onepassword_credentials_are_tier1_while_lookalike_names_pass() {
    let vars = [
        ("OP_SERVICE_ACCOUNT_TOKEN", "ops-service-token"),
        ("OP_SESSION", "ops-session"),
        ("OP_SESSION_my", "ops-account-session"),
        ("OP_SESSION_TEAM_PROD", "ops-team-session"),
        ("OP_CONNECT_TOKEN", "ops-connect-token"),
        ("OP_CONNECT_HOST", "https://connect.invalid"),
        ("OP_SESSIONX", "keep-lookalike"),
        ("OP_OTHER", "keep-other"),
    ];

    for inherit in [false, true] {
        let env = build_env(&vars, inherit);
        for withheld in [
            "OP_SERVICE_ACCOUNT_TOKEN",
            "OP_SESSION",
            "OP_SESSION_my",
            "OP_SESSION_TEAM_PROD",
            "OP_CONNECT_TOKEN",
            "OP_CONNECT_HOST",
        ] {
            assert!(
                !env.contains_key(withheld),
                "{withheld} leaked with inherit={inherit}"
            );
            assert!(is_op_vault_auth_env_key(withheld), "{withheld}");
            assert!(is_always_strip_env_key(withheld), "{withheld}");
        }
        assert_eq!(
            env.get("OP_SESSIONX").map(String::as_str),
            Some("keep-lookalike")
        );
        assert_eq!(env.get("OP_OTHER").map(String::as_str), Some("keep-other"));
        assert!(!is_op_vault_auth_env_key("OP_SESSIONX"));
        assert!(!is_always_strip_env_key("OP_SESSIONX"));
    }
}

#[test]
fn passthrough_refuses_onepassword_and_tier1_in_any_case_but_keeps_lookalike_and_tier2() {
    for refused in [
        "OP_SERVICE_ACCOUNT_TOKEN",
        "op_service_account_token",
        "OP_SESSION",
        "op_session",
        "OP_SESSION_my",
        "op_session_my",
        "OP_CONNECT_TOKEN",
        "op_connect_token",
        "OP_CONNECT_HOST",
        "Op_Connect_Host",
        "GH_TOKEN",
        "gh_token",
        "HERMES_DASHBOARD_SESSION_TOKEN",
        "TELEGRAM_BOT_TOKEN",
    ] {
        assert_eq!(
            normalize_env_passthrough_name(refused),
            None,
            "{refused} must be refused by env_passthrough"
        );
    }

    let parsed = parse_subprocess_env_passthrough(
        "OP_SESSION_my,OP_CONNECT_TOKEN,OP_SESSIONX,OPENAI_API_KEY,HERMES_GATEWAY_SECRET",
    );
    assert_eq!(
        parsed.into_iter().collect::<Vec<_>>(),
        vec!["HERMES_GATEWAY_SECRET", "OPENAI_API_KEY", "OP_SESSIONX"]
    );
}

#[cfg(windows)]
#[test]
fn windows_mixed_case_onepassword_credentials_are_withheld() {
    let env = build_env(
        &[
            ("op_session_my", "mixed-session"),
            ("Op_Connect_Token", "mixed-connect"),
            ("op_connect_host", "https://connect.invalid"),
            ("Op_Service_Account_Token", "mixed-sa"),
            ("op_sessionx", "keep-lookalike"),
        ],
        true,
    );
    for withheld in [
        "op_session_my",
        "Op_Connect_Token",
        "op_connect_host",
        "Op_Service_Account_Token",
    ] {
        assert!(!env.contains_key(withheld), "{withheld} leaked on Windows");
    }
    assert_eq!(
        env.get("op_sessionx").map(String::as_str),
        Some("keep-lookalike")
    );
}

#[test]
fn with_passthrough_and_force_never_leak_onepassword_or_tier1_secrets() {
    use std::ffi::OsStr;

    const CHILD_FLAG: &str = "HERMES_SUBPROCESS_ENV_OP_VAULT_CHILD";
    if std::env::var_os(CHILD_FLAG).is_none() {
        let qualified = concat!(
            module_path!(),
            "::with_passthrough_and_force_never_leak_onepassword_or_tier1_secrets"
        );
        let (_, test_name) = qualified.split_once("::").unwrap();
        let envs: &[(&str, &OsStr)] = &[
            ("OP_SESSION_my", OsStr::new("secret-session")),
            ("OP_CONNECT_TOKEN", OsStr::new("secret-connect")),
            ("TELEGRAM_BOT_TOKEN", OsStr::new("secret-tg")),
            ("OP_SESSIONX", OsStr::new("keep-lookalike")),
            ("_HERMES_FORCE_OP_SESSION_my", OsStr::new("forced-session")),
            (
                "_HERMES_FORCE_OP_CONNECT_TOKEN",
                OsStr::new("forced-connect"),
            ),
            ("_HERMES_FORCE_OPENAI_API_KEY", OsStr::new("forced-tier2")),
            (
                SUBPROCESS_ENV_PASSTHROUGH_VAR,
                OsStr::new("OP_SESSION_my,OP_CONNECT_TOKEN,OP_SESSIONX"),
            ),
        ];
        super::tests::run_in_child_env(test_name, CHILD_FLAG, envs);
        return;
    }

    let passthrough = BTreeSet::from([
        "OP_SESSION_my".to_string(),
        "OP_CONNECT_TOKEN".to_string(),
        "TELEGRAM_BOT_TOKEN".to_string(),
        "OP_SESSIONX".to_string(),
    ]);
    let env = hermes_subprocess_env_with_passthrough(&passthrough);
    for withheld in ["OP_SESSION_my", "OP_CONNECT_TOKEN", "TELEGRAM_BOT_TOKEN"] {
        assert!(!env.contains_key(withheld), "{withheld} leaked");
    }
    assert_eq!(
        env.get("OP_SESSIONX").map(String::as_str),
        Some("keep-lookalike")
    );
    assert_eq!(
        env.get("OPENAI_API_KEY").map(String::as_str),
        Some("forced-tier2")
    );
}
