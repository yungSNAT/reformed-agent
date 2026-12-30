// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What a settings file or the managed file must not undo in the files below it.

use super::settings_files::{load, try_load};
use super::*;

#[test]
fn a_blank_managed_name_keeps_the_setting_of_the_user() {
    let user = "terminal: {backend: ssh, workdir: /user}
llm_providers: {sample: {max_tokens: 5}}
auxiliary: {vision: {timeout: 6}}
platforms: {discord: {allowed_users: [ann]}}
";
    let docker = user.replace("ssh", "docker");
    for blank in [
        "terminal: {env_type: , timeout: 60}",
        "terminal: {env_type: ~, timeout: 60}",
        "terminal: {backend: , timeout: 60}",
        "terminal: {env_type: , backend: , cwd: , timeout: 60}",
        "terminal: {workdir: , timeout: 60}",
        "{llm_providers: {sample: {max_output_tokens: }}, terminal: {timeout: 60}}",
        "{auxiliary: {vision: {timeout_secs: }}, terminal: {timeout: 60}}",
        "{platforms: {discord: {allow_from: []}}, terminal: {timeout: 60}}",
        "{platforms: {discord: {allow_from: }}, terminal: {timeout: 60}}",
        "{platforms: {discord: {allowed_users: []}}, terminal: {timeout: 60}}",
        "{platforms: {discord: {allowed_users: }}, terminal: {timeout: 60}}",
    ] {
        for user in [user, &docker] {
            let mut expected = load(&[("config.yaml", user)]);
            expected.terminal.timeout = 60;
            let config = try_load(&[("config.yaml", user)], Some(blank)).unwrap();
            // Not `assert_eq!`, which would print keys from the environment.
            assert!(config == expected, "{blank}");
        }
    }
}

#[test]
fn a_managed_backend_counts_beside_a_blank_one() {
    let ssh = ("config.yaml", "terminal: {backend: ssh}\n");
    for managed in [
        "terminal: {env_type: docker, backend: }",
        "terminal: {env_type: , backend: docker}",
    ] {
        let config = try_load(&[ssh], Some(managed)).unwrap();
        assert_eq!(config.terminal.backend, TerminalBackendType::Docker);
    }
}

#[test]
fn a_managed_file_with_two_backends_is_not_applied() {
    let docker = ("config.yaml", "terminal: {backend: docker}\n");
    let managed = "{max_turns: 3, terminal: {env_type: docker, backend: local}}";
    let config = try_load(&[docker], Some(managed)).unwrap();
    assert_eq!(config.terminal.backend, TerminalBackendType::Docker);
    assert_eq!(config.max_turns, GatewayConfig::default().max_turns);

    let managed = "terminal: {env_type: local, backend: docker}";
    let err = try_load(&[docker], Some(managed)).unwrap_err().to_string();
    assert!(err.contains("sets the terminal backend `docker`"), "{err}");
}

#[test]
fn a_managed_user_list_that_does_not_read_is_not_applied() {
    let user = (
        "config.yaml",
        "platforms: {discord: {allowed_users: [ann]}}",
    );
    let managed = "{max_turns: 3, platforms: {discord: {allowed_users: 5, allow_from: [bob]}}}";
    let config = try_load(&[user], Some(managed)).unwrap();
    assert_eq!(config.platforms["discord"].allowed_users, ["ann"]);
    assert_eq!(config.max_turns, GatewayConfig::default().max_turns);
}

#[test]
fn a_zero_limit_below_another_file_is_ignored() {
    let defaults = GatewayConfig::default();
    let model = ("cli-config.yaml", "model: sample\n");
    let yaml = "max_turns: 0\nterminal: {timeout: 0, backend: docker}\n";
    let json = r#"{"max_turns": 0, "terminal": {"timeout": 0, "backend": "docker"}}"#;
    for below in [("config.yaml", yaml), ("gateway.json", json)] {
        let (config, warnings) = count_warnings(|| load(&[below, model]));
        assert_eq!(warnings, 2);
        assert_eq!(config.terminal.backend, TerminalBackendType::Docker);
        assert_eq!(config.max_turns, defaults.max_turns);
        assert_eq!(config.terminal.timeout, defaults.terminal.timeout);
    }
    let set = r#"{"max_turns": 8, "terminal": {"timeout": 9}}"#;
    let config = load(&[("gateway.json", set), ("config.yaml", yaml), model]);
    assert_eq!(config.max_turns, 8);
    assert_eq!(config.terminal.timeout, 9);

    // In the highest file it is refused, as it is in the only one.
    for text in ["max_turns: 0\n", "terminal: {timeout: 0}\n"] {
        let err = try_load(&[("gateway.json", set), ("config.yaml", text)], None).unwrap_err();
        assert!(err.to_string().contains("must be greater than 0"), "{err}");
    }
}

#[test]
fn the_key_of_an_auxiliary_task_stays_with_its_endpoint() {
    let low = "provider: one, base_url: 'https://a.invalid', api_key: made-up-key-41, model: m";
    let address = "base_url: 'https://a.invalid', api_key: made-up-key-41";
    // The lower file, the higher file, then the address and the key they give.
    for (below, above, base_url, api_key) in [
        (
            low,
            "base_url: 'https://b.invalid'",
            "https://b.invalid",
            "",
        ),
        (low, "provider: two", "", ""),
        (address, "provider: two", "", ""),
        (
            "provider: one, api_key: made-up-key-41",
            "base_url: 'https://b.invalid'",
            "https://b.invalid",
            "",
        ),
        (
            low,
            "provider: two, base_url: 'https://b.invalid', api_key: made-up-key-42",
            "https://b.invalid",
            "made-up-key-42",
        ),
        (low, "model: n", "https://a.invalid", "made-up-key-41"),
        (
            low,
            "provider: one, base_url: 'https://a.invalid'",
            "https://a.invalid",
            "made-up-key-41",
        ),
        (
            "base_url: 'https://a.invalid'",
            "provider: one, api_key: made-up-key-42",
            "",
            "made-up-key-42",
        ),
        (
            "provider: one",
            "base_url: 'https://b.invalid', api_key: made-up-key-42",
            "https://b.invalid",
            "made-up-key-42",
        ),
        // A key written without an endpoint is for the one the higher file gives.
        (
            "api_key: made-up-key-41",
            "provider: two, base_url: 'https://b.invalid'",
            "https://b.invalid",
            "made-up-key-41",
        ),
    ] {
        let file = |task: &str| format!("auxiliary: {{vision: {{{task}}}}}");
        let config = load(&[
            ("config.yaml", &file(below)),
            ("cli-config.yaml", &file(above)),
        ]);
        let vision = &config.auxiliary["vision"];
        assert_eq!(vision.base_url, base_url, "{below}, then {above}");
        assert_eq!(vision.api_key, api_key, "{below}, then {above}");
    }
}

#[test]
fn an_auxiliary_task_of_another_file_keeps_its_endpoint() {
    let config = load(&[
        (
            "config.yaml",
            "auxiliary: {vision: {provider: one, api_key: made-up-key-41}}",
        ),
        ("cli-config.yaml", "auxiliary: {approval: {provider: two}}"),
    ]);
    assert_eq!(config.auxiliary["vision"].api_key, "made-up-key-41");
}

/// Everybody a bot lets in by name: it joins the lists under all of these names.
fn listed_users(config: &GatewayConfig) -> Vec<String> {
    let telegram = &config.platforms["telegram"];
    let mut users = telegram.allowed_users.clone();
    for name in [
        "allow_from",
        "allowed_user_ids",
        "allowed_senders",
        "allowed_accounts",
    ] {
        let nested = telegram
            .extra
            .get("extra")
            .and_then(|extra| extra.get(name));
        for list in [telegram.extra.get(name), nested].into_iter().flatten() {
            users.extend(json_value_to_string_list(list).unwrap_or_default());
        }
    }
    users
}

#[test]
fn a_user_list_in_a_higher_file_replaces_the_one_below_it_under_any_name() {
    let names = [
        "allowed_users: [NAME]",
        "allow_from: [NAME]",
        "allowed_user_ids: NAME",
        "allowed_senders: [NAME]",
        "allowed_accounts: [NAME]",
        "extra: {allow_from: [NAME]}",
    ];
    let load_both = |below: &str, above: &str| {
        let file = |block: &str| format!("platforms: {{telegram: {{{block}}}}}");
        load(&[
            (
                "config.yaml",
                &file(&format!("admin_users: [root], {below}")),
            ),
            ("cli-config.yaml", &file(above)),
        ])
    };
    for below in names.map(|name| name.replace("NAME", "low")) {
        for above in names.map(|name| name.replace("NAME", "high")) {
            let config = load_both(&below, &above);
            assert_eq!(listed_users(&config), ["high"], "{below}, then {above}");
            assert_eq!(config.platforms["telegram"].admin_users, ["root"]);
        }
        for above in ["enabled: true", "group_allow_from: [high]"] {
            let config = load_both(&below, above);
            assert_eq!(listed_users(&config), ["low"], "{below}, then {above}");
        }
    }
    let config = load_both("allowed_users: [low]", "allow_from: []");
    assert_eq!(listed_users(&config), ["low"], "an empty list names nobody");
}

/// A new file is owner-only, and so is one that others could read. While such a file has a second
/// name, which would keep the old access, it is refused.
#[test]
fn save_env_key_value_writes_owner_only_files() {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let env = dir.path().join(".env");
    let other = dir.path().join("other.env");
    for existing in [false, true] {
        if existing {
            std::fs::write(&env, "KEEP=yes\n").unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&env, PermissionsExt::from_mode(0o644)).unwrap();
            std::fs::hard_link(&env, &other).unwrap();
            save_env_key_value(&env, "OPENAI_API_KEY", "sk-test-secret").unwrap_err();
            assert_eq!(std::fs::read_to_string(&env).unwrap(), "KEEP=yes\n");
            std::fs::remove_file(&other).unwrap();
        }
        save_env_key_value(&env, "OPENAI_API_KEY", "sk-test-secret").expect("save env key");
        let kept = if existing { "KEEP=yes\n" } else { "" };
        assert_eq!(
            std::fs::read_to_string(&env).unwrap(),
            format!("{kept}OPENAI_API_KEY=sk-test-secret\n")
        );
        #[cfg(unix)]
        assert_eq!(
            std::fs::metadata(&env).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn dotenv_assignments_drops_hermes_managed_dir() {
    let raw = "HERMES_MANAGED_DIR=/tmp/untrusted\nSAFE_KEY=hello\n";
    let parsed: Vec<(&str, &str)> = dotenv_assignments(raw).collect();
    assert_eq!(parsed, vec![("SAFE_KEY", "hello")]);
    assert!(startup_only_on("HERMES_MANAGED_DIR", false));
    assert!(startup_only_on("hermes_managed_dir", true));
}
