// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use tempfile::TempDir;

use super::config::{
    load_config_section, resolve_secret_bytes, resolve_settings, resolve_settings_from_env_in,
    BasicAuthEnvOverrides, BasicAuthYamlSection, DEFAULT_TTL_SECONDS, REFRESH_TTL_SECONDS,
};
use super::scrypt::{hash_password_with_params, ScryptParams};
use crate::dashboard_oidc::{DashboardAuthConfig, DashboardAuthMode};

const SUBPROC_ENV_VARS: [&str; 12] = [
    "HERMES_DASHBOARD_AUTH_PROVIDER",
    "HERMES_DASHBOARD_AUTH_MODE",
    "HERMES_DASHBOARD_OIDC_ISSUER",
    "HERMES_DASHBOARD_OIDC_CLIENT_ID",
    "HERMES_DASHBOARD_BASIC_AUTH_USERNAME",
    "HERMES_DASHBOARD_BASIC_AUTH_PASSWORD_HASH",
    "HERMES_DASHBOARD_BASIC_AUTH_PASSWORD",
    "HERMES_DASHBOARD_BASIC_AUTH_SECRET",
    "HERMES_DASHBOARD_BASIC_AUTH_TTL_SECONDS",
    "HERMES_DASHBOARD_COOKIE_SECURE",
    "TEST_DASH_YAML_PASS",
    "TEST_DASH_UNEXPANDED_PW",
];

fn random_test_value() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS CSPRNG available for test fixture");
    hex::encode(bytes)
}

fn fast_hash(input: &str) -> String {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).expect("OS CSPRNG available for test salt");
    let params = ScryptParams {
        n: 16,
        r: 1,
        p: 1,
        dklen: 32,
    };
    hash_password_with_params(input, &salt, params).expect("fast hash")
}

#[test]
fn secret_resolution_decodes_formats_and_rejects_unexpanded_shell_text() {
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::sink)
        .finish();
    let fallback1 = tracing::subscriber::with_default(subscriber, || {
        let f1 = resolve_secret_bytes(None);
        let f2 = resolve_secret_bytes(Some("   "));
        assert_eq!(f1.len(), 32);
        assert_eq!(f1.as_slice(), f2.as_slice());
        for shell in [
            "$(openssl rand -base64 32)",
            "`openssl rand -hex 32`",
            "openssl rand -base64 32",
        ] {
            assert_eq!(resolve_secret_bytes(Some(shell)).as_slice(), f1.as_slice());
        }
        f1
    });
    assert_eq!(fallback1.len(), 32);

    let b64 = STANDARD.encode([0xABu8; 16]);
    assert_eq!(resolve_secret_bytes(Some(&b64)).as_slice(), &[0xABu8; 16]);
    let b64_short = STANDARD.encode([0xABu8; 15]);
    assert_eq!(
        resolve_secret_bytes(Some(&b64_short)).as_slice(),
        b64_short.as_bytes()
    );
    // 17 bytes -> 34 hex chars (not a multiple of 4, so base64 rejects and hex decodes).
    let hex_str = hex::encode([0xCDu8; 17]);
    assert_eq!(
        resolve_secret_bytes(Some(&hex_str)).as_slice(),
        &[0xCDu8; 17]
    );
    let hex_short = hex::encode([0xCDu8; 15]);
    assert_eq!(
        resolve_secret_bytes(Some(&hex_short)).as_slice(),
        hex_short.as_bytes()
    );
    let raw = "raw-plain-key-longer-than-16";
    assert_eq!(resolve_secret_bytes(Some(raw)).as_slice(), raw.as_bytes());
    assert_eq!(DEFAULT_TTL_SECONDS, 43_200);
}

#[test]
fn settings_resolution_enforces_precedence_and_yaml_loading() {
    let dir = TempDir::new().expect("tempdir");
    assert!(load_config_section(dir.path()).username.is_none());
    std::fs::write(dir.path().join("config.yaml"), ":\n  - [\nbad").unwrap();
    assert!(load_config_section(dir.path()).username.is_none());
    std::fs::write(dir.path().join("config.yaml"), "other: 1\n").unwrap();
    assert!(load_config_section(dir.path()).username.is_none());

    let cfg_pass = random_test_value();
    let cfg_hash = fast_hash(&cfg_pass);
    let yaml = format!(
        "\u{feff}name: x\ndashboard:\n  basic_auth:\n    username: cfg-admin\n    password_hash: \"{cfg_hash}\"\n    session_ttl_seconds: 900\n    secret: true\n"
    );
    std::fs::write(dir.path().join("config.yaml"), yaml).unwrap();
    let cfg = load_config_section(dir.path());
    assert_eq!(cfg.username.as_deref(), Some("cfg-admin"));
    assert_eq!(cfg.session_ttl_seconds.as_deref(), Some("900"));

    let resolved = resolve_settings(&BasicAuthEnvOverrides::default(), &cfg).expect("cfg hash");
    assert_eq!(resolved.username, "cfg-admin");
    assert_eq!(resolved.credential_id, "");
    assert_eq!(resolved.ttl_seconds, 900);
    assert!(!resolved.cookie_secure);

    for flag in ["1", "true", "yes", "on"] {
        let env = BasicAuthEnvOverrides {
            cookie_secure: Some(flag.to_string()),
            ..BasicAuthEnvOverrides::default()
        };
        assert!(
            resolve_settings(&env, &cfg).unwrap().cookie_secure,
            "{flag}"
        );
    }
    let env_override = BasicAuthEnvOverrides {
        password: Some("rotated-env-pass".to_string()),
        ttl_seconds: Some("not-a-number".to_string()),
        cookie_secure: Some("false".to_string()),
        ..BasicAuthEnvOverrides::default()
    };
    let rotated = resolve_settings(&env_override, &cfg).expect("env password wins");
    assert_eq!(rotated.credential_id, "rotated-env-pass");
    assert_eq!(rotated.ttl_seconds, DEFAULT_TTL_SECONDS);
    assert!(!rotated.cookie_secure);
}

#[test]
fn settings_resolution_reports_missing_and_malformed_inputs() {
    let empty_env = BasicAuthEnvOverrides::default();
    let empty_cfg = BasicAuthYamlSection::default();
    assert!(resolve_settings(&empty_env, &empty_cfg)
        .err()
        .unwrap()
        .contains("username"));

    let no_pw_cfg = BasicAuthYamlSection {
        username: Some("alice".to_string()),
        ..BasicAuthYamlSection::default()
    };
    assert!(resolve_settings(&empty_env, &no_pw_cfg)
        .err()
        .unwrap()
        .contains("neither password_hash nor password"));

    let bad_cfg_hash = BasicAuthYamlSection {
        username: Some("alice".to_string()),
        password_hash: Some("scrypt$bad".to_string()),
        ..BasicAuthYamlSection::default()
    };
    assert!(resolve_settings(&empty_env, &bad_cfg_hash)
        .err()
        .unwrap()
        .contains("dashboard.basic_auth.password_hash"));

    let bad_env_hash = BasicAuthEnvOverrides {
        username: Some("alice".to_string()),
        password_hash: Some("scrypt$bad".to_string()),
        ..BasicAuthEnvOverrides::default()
    };
    assert!(resolve_settings(&bad_env_hash, &empty_cfg)
        .err()
        .unwrap()
        .contains("HERMES_DASHBOARD_BASIC_AUTH_PASSWORD_HASH"));

    let cfg_plain = BasicAuthYamlSection {
        username: Some("alice".to_string()),
        password: Some("cfg-plain-pass".to_string()),
        ..BasicAuthYamlSection::default()
    };
    let ok = resolve_settings(&empty_env, &cfg_plain).expect("cfg plain hashes in memory");
    assert_eq!(ok.credential_id, "cfg-plain-pass");
    assert_eq!(REFRESH_TTL_SECONDS, 30 * 24 * 60 * 60);
    let dbg = format!("{ok:?}");
    assert!(dbg.contains("alice") && dbg.contains("<redacted>"));
    assert!(!dbg.contains("cfg-plain-pass") && !dbg.contains(&ok.password_hash));
}

#[test]
fn settings_resolution_rejects_unresolved_yaml_env_placeholders() {
    let empty_env = BasicAuthEnvOverrides::default();
    let cfg_plain = BasicAuthYamlSection {
        username: Some("alice".to_string()),
        password: Some("cfg-plain-pass".to_string()),
        ..BasicAuthYamlSection::default()
    };
    for bad_ref in ["${A}", "${1}", "${_}", "prefix-${DASH_PW_1}"] {
        let mut cfg = cfg_plain.clone();
        cfg.password = Some(bad_ref.to_string());
        assert!(resolve_settings(&empty_env, &cfg).is_err(), "{bad_ref}");
    }
    for bad_field_cfg in [
        BasicAuthYamlSection {
            username: Some("${UNSET_USER}".to_string()),
            password: Some("pw".to_string()),
            ..BasicAuthYamlSection::default()
        },
        BasicAuthYamlSection {
            username: Some("alice".to_string()),
            password_hash: Some("${UNSET_HASH}".to_string()),
            ..BasicAuthYamlSection::default()
        },
        BasicAuthYamlSection {
            username: Some("alice".to_string()),
            password: Some("pw".to_string()),
            secret: Some("${UNSET_SECRET}".to_string()),
            ..BasicAuthYamlSection::default()
        },
    ] {
        assert!(resolve_settings(&empty_env, &bad_field_cfg)
            .err()
            .unwrap()
            .contains("unresolved"));
    }
    for literal in ["${}", "${lower}", "${BAD-VAR}", "${unclosed"] {
        let mut cfg = cfg_plain.clone();
        cfg.password = Some(literal.to_string());
        assert!(resolve_settings(&empty_env, &cfg).is_ok(), "{literal}");
    }
    let fallback_ref = resolve_secret_bytes(Some("${UNSET_SECRET}"));
    assert_eq!(fallback_ref.len(), 32);
    assert_ne!(&fallback_ref[..], b"${UNSET_SECRET}");
}

fn run_env_child_case(case: &str) {
    let auth = DashboardAuthConfig::from_env();
    match case {
        "auto_basic" => {
            assert_eq!(auth.mode, DashboardAuthMode::Basic);
            assert_eq!(auth.mode.as_str(), "basic");
            assert!(auth.basic_enabled() && auth.interactive_enabled());
            assert!(auth.basic.is_some() && auth.config_error.is_none());
        }
        "misconfigured_basic" => {
            assert_eq!(auth.mode, DashboardAuthMode::Basic);
            assert!(auth.basic.is_none() && auth.config_error.is_some());
        }
        "default_bearer" => {
            assert_eq!(auth.mode, DashboardAuthMode::Bearer);
            assert_eq!(auth.mode.as_str(), "bearer");
            assert!(!auth.basic_enabled() && !auth.interactive_enabled());
        }
        "password_alias" => {
            assert_eq!(auth.mode, DashboardAuthMode::Basic);
            assert!(auth.basic.is_some());
        }
        "oidc_explicit" | "oidc_auto_client_id" => {
            assert_eq!(auth.mode, DashboardAuthMode::Oidc);
            assert_eq!(auth.mode.as_str(), "oidc");
            assert!(auth.oidc_enabled() && auth.interactive_enabled());
        }
        "none_mode" => {
            assert_eq!(auth.mode, DashboardAuthMode::None);
            assert_eq!(auth.mode.as_str(), "none");
            assert!(!auth.interactive_enabled());
            let dir = TempDir::new().unwrap();
            assert!(resolve_settings_from_env_in(dir.path()).is_err());
        }
        other => run_yaml_env_child_case(other, auth),
    }
}

fn run_yaml_env_child_case(case: &str, auth: DashboardAuthConfig) {
    match case {
        "yaml_auto_basic_env_expanded" => {
            assert_eq!(auth.mode, DashboardAuthMode::Basic);
            let provider = auth.basic.expect("yaml basic provider");
            assert!(auth.config_error.is_none());
            let expected_pw = std::env::var("TEST_DASH_YAML_PASS").expect("expanded test pass");
            let unexpanded_pw =
                std::env::var("TEST_DASH_UNEXPANDED_PW").expect("unexpanded test ref");
            assert!(provider
                .complete_password_login_at("yaml-alice", &expected_pw, 1_000)
                .is_ok());
            assert!(provider
                .complete_password_login_at("yaml-alice", &unexpanded_pw, 1_000)
                .is_err());
        }
        "yaml_auto_basic_bad_pw" => {
            assert_eq!(auth.mode, DashboardAuthMode::Basic);
            assert!(auth.basic.is_none());
            assert!(auth
                .config_error
                .as_deref()
                .unwrap_or("")
                .contains("unresolved"));
        }
        "yaml_oidc_precedence" => assert_eq!(auth.mode, DashboardAuthMode::Oidc),
        "yaml_explicit_bearer" => assert_eq!(auth.mode, DashboardAuthMode::Bearer),
        other => panic!("unexpected case {other}"),
    }
}

fn invoke_env_subprocess(test_name: &str, case: &str, envs: &[(&str, &str)]) {
    let exe = std::env::current_exe().expect("test binary");
    let mut cmd = std::process::Command::new(exe);
    for key in SUBPROC_ENV_VARS {
        cmd.env_remove(key);
    }
    cmd.env("HERMES_TEST_BASIC_AUTH_ENV_CASE", case);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd
        .args(["--exact", test_name, "--nocapture", "--color=never"])
        .output()
        .expect("run subprocess");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("BASIC_AUTH_ENV_CASE_OK"),
        "case {case} failed:\n{stdout}\n{stderr}"
    );
}

fn basic_env_cases<'a>(
    home: &'a str,
    hash: &'a str,
) -> Vec<(&'static str, Vec<(&'static str, &'a str)>)> {
    let mut cases = vec![
        (
            "auto_basic",
            vec![
                ("HERMES_HOME", home),
                ("HERMES_DASHBOARD_BASIC_AUTH_USERNAME", "alice"),
                ("HERMES_DASHBOARD_BASIC_AUTH_PASSWORD_HASH", hash),
            ],
        ),
        (
            "misconfigured_basic",
            vec![
                ("HERMES_HOME", home),
                ("HERMES_DASHBOARD_AUTH_PROVIDER", "basic"),
                ("HERMES_DASHBOARD_BASIC_AUTH_USERNAME", "alice"),
            ],
        ),
        ("default_bearer", vec![("HERMES_HOME", home)]),
        (
            "password_alias",
            vec![
                ("HERMES_HOME", home),
                ("HERMES_DASHBOARD_AUTH_PROVIDER", "password"),
                ("HERMES_DASHBOARD_BASIC_AUTH_USERNAME", "alice"),
                ("HERMES_DASHBOARD_BASIC_AUTH_PASSWORD_HASH", hash),
            ],
        ),
    ];
    cases.extend(oidc_and_none_env_cases(home));
    cases
}

fn oidc_and_none_env_cases(home: &str) -> Vec<(&'static str, Vec<(&'static str, &str)>)> {
    vec![
        (
            "oidc_explicit",
            vec![
                ("HERMES_HOME", home),
                ("HERMES_DASHBOARD_AUTH_PROVIDER", "oidc"),
            ],
        ),
        (
            "oidc_auto_client_id",
            vec![
                ("HERMES_HOME", home),
                ("HERMES_DASHBOARD_OIDC_CLIENT_ID", "cid-only"),
            ],
        ),
        (
            "none_mode",
            vec![
                ("HERMES_HOME", home),
                ("HERMES_DASHBOARD_AUTH_PROVIDER", "none"),
            ],
        ),
    ]
}

#[test]
fn dashboard_auth_config_from_env_handles_basic_mode_subprocesses() {
    if let Ok(case) = std::env::var("HERMES_TEST_BASIC_AUTH_ENV_CASE") {
        run_env_child_case(&case);
        println!("BASIC_AUTH_ENV_CASE_OK");
        return;
    }
    let dir = TempDir::new().expect("tempdir");
    let home = dir.path().to_string_lossy().to_string();
    let subproc_pass = random_test_value();
    let hash = fast_hash(&subproc_pass);
    let (_, module) = module_path!().split_once("::").expect("module path");
    let test_name =
        format!("{module}::dashboard_auth_config_from_env_handles_basic_mode_subprocesses");
    for (case, envs) in basic_env_cases(&home, &hash) {
        invoke_env_subprocess(&test_name, case, &envs);
    }
    run_yaml_env_subprocess_cases(&test_name);
}

fn run_yaml_env_subprocess_cases(test_name: &str) {
    let ok_dir = TempDir::new().expect("yaml ok dir");
    std::fs::write(
        ok_dir.path().join("config.yaml"),
        "dashboard:\n  basic_auth:\n    username: yaml-alice\n    password: \"${TEST_DASH_YAML_PASS}\"\n    secret: \"${TEST_DASH_YAML_SECRET}\"\n",
    )
    .unwrap();
    let ok_home = ok_dir.path().to_string_lossy().to_string();
    let yaml_pass = random_test_value();
    let yaml_secret = "s".repeat(32);
    invoke_env_subprocess(
        test_name,
        "yaml_auto_basic_env_expanded",
        &[
            ("HERMES_HOME", &ok_home),
            ("TEST_DASH_YAML_PASS", &yaml_pass),
            ("TEST_DASH_UNEXPANDED_PW", "${TEST_DASH_YAML_PASS}"),
            ("TEST_DASH_YAML_SECRET", &yaml_secret),
        ],
    );
    invoke_env_subprocess(
        test_name,
        "yaml_auto_basic_bad_pw",
        &[("HERMES_HOME", &ok_home)],
    );
    invoke_env_subprocess(
        test_name,
        "yaml_oidc_precedence",
        &[
            ("HERMES_HOME", &ok_home),
            ("HERMES_DASHBOARD_OIDC_CLIENT_ID", "cid-yaml"),
        ],
    );
    invoke_env_subprocess(
        test_name,
        "yaml_explicit_bearer",
        &[
            ("HERMES_HOME", &ok_home),
            ("HERMES_DASHBOARD_AUTH_PROVIDER", "bearer"),
        ],
    );
}
