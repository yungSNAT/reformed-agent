use std::collections::BTreeMap;
use std::sync::Mutex;

use super::{
    parse_ssh_env_names, validate_ssh_env_name, SshBackend, SshOptions,
    HERMES_SSH_PASSTHROUGH_ENV_VAR, HERMES_SSH_SYNC_FILES_ENV, TERMINAL_SSH_PASSTHROUGH_ENV_VAR,
    TERMINAL_SSH_SYNC_FILES_ENV,
};

static SSH_OPT_ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvVarGuard {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }

    fn remove(key: &'static str) -> Self {
        let previous = std::env::var_os(key);
        std::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

pub(super) fn base_backend() -> SshBackend {
    SshBackend::new("example.com".to_string(), 22, None, None, 30, 1_048_576)
        .with_options(SshOptions::default())
}

#[test]
fn ssh_options_defaults_serde_and_mutators_behave_independently() {
    let defaults = SshOptions::default();
    assert!(defaults.sync_files_enabled());
    assert!(defaults.passthrough_env_enabled());

    let parsed_empty: SshOptions =
        serde_json::from_str("{}").expect("empty json defaults both knobs true");
    assert_eq!(parsed_empty, defaults);

    let no_sync: SshOptions =
        serde_json::from_str(r#"{"ssh_sync_files": false}"#).expect("parse ssh_sync_files=false");
    assert!(!no_sync.sync_files_enabled());
    assert!(no_sync.passthrough_env_enabled());

    let no_env: SshOptions = serde_json::from_str(r#"{"ssh_passthrough_env": false}"#)
        .expect("parse ssh_passthrough_env=false");
    assert!(no_env.sync_files_enabled());
    assert!(!no_env.passthrough_env_enabled());

    let mut built = SshOptions::new()
        .with_sync_files(false)
        .with_passthrough_env(false);
    assert!(!built.sync_files_enabled());
    assert!(!built.passthrough_env_enabled());
    built.set_sync_files(true);
    built.set_passthrough_env(true);
    assert_eq!(built, defaults);
}

#[test]
fn ssh_options_env_resolution_precedence_and_invalid_values() {
    let lookup_from = |pairs: &[(&str, &str)]| {
        let map: BTreeMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        SshOptions::from_env_with(move |key| map.get(key).cloned())
    };

    assert_eq!(lookup_from(&[]), SshOptions::default());

    let from_fallback = lookup_from(&[
        (HERMES_SSH_SYNC_FILES_ENV, "false"),
        (HERMES_SSH_PASSTHROUGH_ENV_VAR, "0"),
    ]);
    assert!(!from_fallback.sync_files_enabled());
    assert!(!from_fallback.passthrough_env_enabled());

    let primary_wins = lookup_from(&[
        (TERMINAL_SSH_SYNC_FILES_ENV, "YES"),
        (HERMES_SSH_SYNC_FILES_ENV, "0"),
        (TERMINAL_SSH_PASSTHROUGH_ENV_VAR, "off"),
        (HERMES_SSH_PASSTHROUGH_ENV_VAR, "1"),
    ]);
    assert!(primary_wins.sync_files_enabled());
    assert!(!primary_wins.passthrough_env_enabled());

    let blank_primary_falls_back = lookup_from(&[
        (TERMINAL_SSH_SYNC_FILES_ENV, "   "),
        (HERMES_SSH_SYNC_FILES_ENV, "no"),
        (TERMINAL_SSH_PASSTHROUGH_ENV_VAR, ""),
        (HERMES_SSH_PASSTHROUGH_ENV_VAR, "on"),
    ]);
    assert!(!blank_primary_falls_back.sync_files_enabled());
    assert!(blank_primary_falls_back.passthrough_env_enabled());

    let invalid_keeps_default = lookup_from(&[
        (TERMINAL_SSH_SYNC_FILES_ENV, "not-a-bool"),
        (HERMES_SSH_SYNC_FILES_ENV, "false"),
        (HERMES_SSH_PASSTHROUGH_ENV_VAR, "maybe"),
    ]);
    assert!(invalid_keeps_default.sync_files_enabled());
    assert!(invalid_keeps_default.passthrough_env_enabled());
}

#[test]
fn ssh_options_from_process_env_reads_live_opt_out_variables() {
    let _lock = SSH_OPT_ENV_LOCK.lock().expect("ssh env lock");
    let _g1 = EnvVarGuard::set(TERMINAL_SSH_SYNC_FILES_ENV, "false");
    let _g2 = EnvVarGuard::remove(HERMES_SSH_SYNC_FILES_ENV);
    let _g3 = EnvVarGuard::remove(TERMINAL_SSH_PASSTHROUGH_ENV_VAR);
    let _g4 = EnvVarGuard::set(HERMES_SSH_PASSTHROUGH_ENV_VAR, "0");

    let backend = SshBackend::new("example.com".to_string(), 22, None, None, 30, 1_048_576);
    assert!(!backend.sync_files_enabled());
    assert!(!backend.passthrough_env_enabled());
    assert_eq!(
        backend.options(),
        SshOptions::new()
            .with_sync_files(false)
            .with_passthrough_env(false)
    );
}

#[test]
fn validate_and_parse_ssh_env_names_rejects_unsafe_and_restricted_keys() {
    assert_eq!(
        validate_ssh_env_name("  MY_API_KEY_2 "),
        Some("MY_API_KEY_2".to_string())
    );
    assert_eq!(
        validate_ssh_env_name("_INTERNAL_OK"),
        Some("_INTERNAL_OK".to_string())
    );
    for bad in [
        "",
        "   ",
        "1LEADING_DIGIT",
        "BAD-NAME",
        "FOO=BAR",
        "FOO;id",
        "FOO*",
        "-oProxyCommand=id",
        "GH_TOKEN",
        "gh_token",
        "GITHUB_TOKEN",
        "HERMES_KANBAN_TASK",
        "OP_SESSION_work",
        "HERMES_SUBPROCESS_ENV_PASSTHROUGH",
        "_HERMES_FORCE_OPENAI_API_KEY",
    ] {
        assert_eq!(validate_ssh_env_name(bad), None, "must reject {bad:?}");
    }

    let parsed = parse_ssh_env_names("ALPHA,BETA:1BAD;GH_TOKEN _GAMMA BAD-NAME");
    assert_eq!(
        parsed.into_iter().collect::<Vec<_>>(),
        vec!["ALPHA", "BETA", "_GAMMA"]
    );
}

fn configured_passthrough_backend() -> SshBackend {
    base_backend()
        .with_passthrough_env_names(["Z_VAR", "A_VAR", "GH_TOKEN", "1BAD"])
        .with_passthrough_env_list("M_VAR,BAD=1")
        .with_passthrough_env_vars([
            ("SAFE_VAL", "plain123"),
            ("QUOTED_VAL", "it's $(touch pwned); \\x"),
            ("EMPTY_VAL", ""),
            ("NUL_VAL", "abc\0def"),
            ("GITHUB_TOKEN", "secret-must-drop"),
            ("1INVALID", "drop"),
        ])
}

#[test]
fn ssh_passthrough_env_enabled_emits_send_env_and_escaped_exports() {
    let backend = configured_passthrough_backend();
    assert_eq!(
        backend
            .passthrough_env_names()
            .iter()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["A_VAR", "M_VAR", "Z_VAR"]
    );
    assert_eq!(backend.passthrough_env_vars().len(), 3);
    assert!(!backend.passthrough_env_vars().contains_key("NUL_VAL"));
    assert!(!backend.passthrough_env_vars().contains_key("GITHUB_TOKEN"));

    let args = backend.build_execute_args("echo ok", Some("/work dir"), false, true);
    assert_eq!(args[0], "-t");
    for name in ["SendEnv=A_VAR", "SendEnv=M_VAR", "SendEnv=Z_VAR"] {
        assert!(args.windows(2).any(|w| w == ["-o", name]), "missing {name}");
    }
    let remote = args.last().expect("remote command arg");
    let expected = concat!(
        "export EMPTY_VAL='' ",
        r#"QUOTED_VAL='it'\''s $(touch pwned); '\\'x' "#,
        "SAFE_VAL=plain123; cd '/work dir' && echo ok",
    );
    assert_eq!(remote, expected);

    let bg = backend.build_remote_command("echo bg", Some("/work"), true);
    assert!(bg.contains("export EMPTY_VAL='' "));
    assert!(bg.contains("cd /work && nohup \"$SHELL\" -c 'echo bg'"));
}

#[test]
fn ssh_passthrough_env_disabled_suppresses_send_env_and_export_prefixes() {
    let mut backend = configured_passthrough_backend().with_passthrough_env(false);
    assert!(!backend.passthrough_env_enabled());

    let args = backend.build_execute_args("echo ok", Some("/work dir"), false, false);
    assert!(!args.iter().any(|arg| arg.starts_with("SendEnv=")));
    assert_eq!(
        args.last().expect("remote command arg"),
        "cd '/work dir' && echo ok"
    );
    assert_eq!(args[args.len() - 3..args.len() - 1], ["--", "example.com"]);

    let bg = backend.build_remote_command("echo bg", None, true);
    assert!(!bg.contains("export "));
    assert!(bg.contains("nohup \"$SHELL\" -c 'echo bg'"));

    backend.set_passthrough_env(true);
    assert!(backend.passthrough_env_enabled());
    assert!(backend
        .build_ssh_args()
        .iter()
        .any(|arg| arg == "SendEnv=A_VAR"));
    let _with_proc = base_backend().with_process_passthrough_env();
}
