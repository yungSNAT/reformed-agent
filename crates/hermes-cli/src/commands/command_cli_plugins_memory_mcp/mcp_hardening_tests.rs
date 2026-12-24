use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};

use super::mcp_auth::{classify_http_probe_status, McpProbeOutcome};
use super::{
    build_secret_rotation_plan, commit_rotated_env_secrets, guard_oauth_authorize_entry,
    load_dotenv_map, read_rotation_values_with, rotate_server_secrets_with_probe,
    validate_env_batch_writable,
};
use crate::mcp_config::{commit_oauth_only_if_token_landed, parse_mcp_config_json};

#[test]
fn classify_http_probe_status_covers_401_403_oauth_and_redaction() {
    let url = "https://mcp.example.com/mcp?token=secret999";

    let rej_401 = classify_http_probe_status("srv?token=bad", url, 401, false, true);
    match rej_401 {
        McpProbeOutcome::NeedsAuth {
            status,
            credentials_sent,
            detail,
        } => {
            assert_eq!(status, 401);
            assert!(credentials_sent);
            assert!(detail.contains("credentials rejected"), "{detail}");
            assert!(!detail.contains("secret999"), "{detail}");
            assert!(!detail.contains("token=bad"), "{detail}");
        }
        other => panic!("expected NeedsAuth, got {other:?}"),
    }

    let rej_403 = classify_http_probe_status("srv", url, 403, false, true);
    assert!(matches!(
        rej_403,
        McpProbeOutcome::NeedsAuth {
            status: 403,
            credentials_sent: true,
            ..
        }
    ));

    let req_401 = classify_http_probe_status("srv", url, 401, false, false);
    match req_401 {
        McpProbeOutcome::NeedsAuth {
            status,
            credentials_sent,
            detail,
        } => {
            assert_eq!(status, 401);
            assert!(!credentials_sent);
            assert!(detail.contains("authentication required"), "{detail}");
        }
        other => panic!("expected NeedsAuth, got {other:?}"),
    }

    assert_eq!(
        classify_http_probe_status("srv", url, 403, false, false),
        McpProbeOutcome::Reachable(403)
    );
    assert_eq!(
        classify_http_probe_status("srv", url, 401, true, true),
        McpProbeOutcome::Reachable(401)
    );
    assert_eq!(
        classify_http_probe_status("srv", url, 200, false, true),
        McpProbeOutcome::Reachable(200)
    );
}

#[test]
fn oauth_guards_reject_stdio_header_auth_and_missing_token_with_rollback() {
    let cfg = parse_mcp_config_json(
        r#"{
          "stdio_srv": {"command": "echo", "args": ["hi"]},
          "hdr_srv": {
            "url": "https://api.example.com/mcp",
            "headers": {"Authorization": "Bearer literal-token"}
          },
          "oauth_hdr_srv": {
            "url": "https://api.example.com/mcp",
            "auth": "oauth",
            "headers": {"X-Custom": "1"}
          },
          "plain_http": {"url": "https://api.example.com/mcp"}
        }"#,
    )
    .expect("parse");

    let stdio_err = guard_oauth_authorize_entry(cfg.get("stdio_srv").unwrap())
        .expect_err("stdio must fail");
    assert!(stdio_err.to_string().contains("stdio server"));

    let hdr_err = guard_oauth_authorize_entry(cfg.get("hdr_srv").unwrap())
        .expect_err("header-auth must fail");
    assert!(hdr_err.to_string().contains("uses header/API-key auth, not OAuth"));

    assert!(guard_oauth_authorize_entry(cfg.get("oauth_hdr_srv").unwrap()).is_ok());
    assert!(guard_oauth_authorize_entry(cfg.get("plain_http").unwrap()).is_ok());

    let rolled_back = AtomicBool::new(false);
    let err = commit_oauth_only_if_token_landed(false, || {
        rolled_back.store(true, Ordering::SeqCst);
    })
    .expect_err("missing token must rollback");
    assert!(rolled_back.load(Ordering::SeqCst));
    assert!(err.to_string().contains("no OAuth token was obtained"));

    let rolled_back_ok = AtomicBool::new(false);
    commit_oauth_only_if_token_landed(true, || {
        rolled_back_ok.store(true, Ordering::SeqCst);
    })
    .expect("token present commits");
    assert!(!rolled_back_ok.load(Ordering::SeqCst));
}

#[test]
fn secret_rotation_plan_and_batch_validation_enforce_required_and_denylist() {
    let cfg = parse_mcp_config_json(
        r#"{
          "single": {
            "url": "https://api.example.com/mcp",
            "headers": {"Authorization": "Bearer ${SINGLE_KEY}"}
          },
          "multi": {
            "url": "https://api.example.com/mcp",
            "headers": {
              "Authorization": "Bearer ${KEY_A}",
              "X-Secondary": "${env:KEY_B}"
            }
          },
          "oauth": {
            "url": "https://api.example.com/mcp",
            "auth": "oauth",
            "headers": {"Authorization": "Bearer ${SINGLE_KEY}"}
          },
          "literal": {
            "url": "https://api.example.com/mcp",
            "headers": {"Authorization": "Bearer hardcoded"}
          }
        }"#,
    )
    .expect("parse");

    let mut saved = BTreeMap::new();
    saved.insert("SINGLE_KEY".into(), "old-val".into());
    saved.insert("KEY_A".into(), "saved-a".into());

    // Single-key rotation always marks required=true even when already saved.
    let single_plan =
        build_secret_rotation_plan(cfg.get("single").unwrap(), &saved).expect("single plan");
    assert_eq!(single_plan.fields.len(), 1);
    assert!(single_plan.fields[0].required);
    assert_eq!(single_plan.fields[0].prompt, "Enter SINGLE_KEY");

    // Multi-key rotation lets saved KEY_A be optional whilst unsaved KEY_B stays required.
    let multi_plan =
        build_secret_rotation_plan(cfg.get("multi").unwrap(), &saved).expect("multi plan");
    assert_eq!(multi_plan.fields.len(), 2);
    assert!(!multi_plan.fields[0].required);
    assert!(multi_plan.fields[0].prompt.contains("leave blank to keep"));
    assert!(multi_plan.fields[1].required);
    assert_eq!(multi_plan.fields[1].prompt, "Enter KEY_B");

    assert!(build_secret_rotation_plan(cfg.get("oauth").unwrap(), &saved).is_none());
    assert!(build_secret_rotation_plan(cfg.get("literal").unwrap(), &saved).is_none());

    // Batch validation rejects when any key is denylisted or value has newlines.
    let mut bad_batch = BTreeMap::new();
    bad_batch.insert("GOOD_KEY".into(), "ok".into());
    bad_batch.insert("LD_PRELOAD".into(), "/tmp/evil.so".into());
    let err = validate_env_batch_writable(&bad_batch).expect_err("denylisted batch fails");
    assert!(err.to_string().contains("writer denylist"));

    let mut nl_batch = BTreeMap::new();
    nl_batch.insert("GOOD_KEY".into(), "line1\nEVIL=1".into());
    assert!(validate_env_batch_writable(&nl_batch).is_err());

    let mut blank_batch = BTreeMap::new();
    blank_batch.insert("GOOD_KEY".into(), "   ".into());
    assert!(validate_env_batch_writable(&blank_batch).expect("blank dropped").is_empty());
}

#[tokio::test]
async fn secret_rotation_probes_before_writing_and_preserves_config_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    let env_path = dir.path().join(".env");
    let config_yaml = dir.path().join("config.yaml");
    let mcp_json = dir.path().join("mcp_servers.json");

    let initial_env = concat!(
        "# user comment\n",
        "=ignored\n",
        "SINGLE_LITERAL='keep\\nraw'\n",
        "export UNRELATED=\"keep me\"\n",
        "API_KEY=old_secret\n",
        "API_KEY=stale_duplicate\n",
    );
    let initial_yaml = "mcp_servers:\n  svc:\n    url: https://api.example.com/mcp\n";
    let initial_json = r#"{
      "svc": {
        "url": "https://api.example.com/mcp",
        "headers": {"Authorization": "Bearer ${API_KEY}"}
      }
    }"#;
    fs::write(&env_path, initial_env).expect("write .env");
    fs::write(&config_yaml, initial_yaml).expect("write config.yaml");
    fs::write(&mcp_json, initial_json).expect("write mcp_servers.json");

    let cfg = parse_mcp_config_json(initial_json).expect("parse");
    let entry = cfg.get("svc").expect("svc");

    // Failed probe leaves .env, config.yaml and mcp_servers.json byte-for-byte unchanged.
    let mut bad_sub = BTreeMap::new();
    bad_sub.insert("API_KEY".into(), "rejected_secret".into());
    let err = rotate_server_secrets_with_probe(dir.path(), entry, &bad_sub, |env_map| async move {
        assert_eq!(env_map.get("API_KEY").map(String::as_str), Some("rejected_secret"));
        Err(hermes_core::AgentError::Config("HTTP 401 rejected".into()))
    })
    .await
    .expect_err("failed probe must fail");
    assert!(err.to_string().contains("401"));
    assert_eq!(fs::read_to_string(&env_path).unwrap(), initial_env);
    assert_eq!(fs::read_to_string(&config_yaml).unwrap(), initial_yaml);
    assert_eq!(fs::read_to_string(&mcp_json).unwrap(), initial_json);

    // Rejects blank single-key submission and undeclared keys.
    assert!(
        rotate_server_secrets_with_probe(dir.path(), entry, &BTreeMap::new(), |_| async { Ok(()) })
            .await
            .is_err()
    );
    let mut wrong_key = BTreeMap::new();
    wrong_key.insert("OTHER_KEY".into(), "val".into());
    assert!(
        rotate_server_secrets_with_probe(dir.path(), entry, &wrong_key, |_| async { Ok(()) })
            .await
            .is_err()
    );

    // Successful probe writes .env atomically while preserving unrelated lines & config files.
    let mut good_sub = BTreeMap::new();
    good_sub.insert("API_KEY".into(), "new secret \"quoted\"".into());
    rotate_server_secrets_with_probe(dir.path(), entry, &good_sub, |env_map| async move {
        assert_eq!(
            env_map.get("API_KEY").map(String::as_str),
            Some("new secret \"quoted\"")
        );
        Ok(())
    })
    .await
    .expect("rotation succeeds");

    let updated_env = fs::read_to_string(&env_path).unwrap();
    assert!(updated_env.contains("# user comment"));
    assert!(updated_env.contains("export UNRELATED=\"keep me\""));
    assert!(
        !updated_env.contains("stale_duplicate"),
        "duplicate key must be deduplicated: {updated_env}"
    );
    let parsed = load_dotenv_map(&env_path);
    assert_eq!(
        parsed.get("API_KEY").map(String::as_str),
        Some("new secret \"quoted\"")
    );
    assert_eq!(parsed.get("UNRELATED").map(String::as_str), Some("keep me"));
    assert_eq!(
        parsed.get("SINGLE_LITERAL").map(String::as_str),
        Some("keep\\nraw")
    );
    assert_eq!(fs::read_to_string(&config_yaml).unwrap(), initial_yaml);
    assert_eq!(fs::read_to_string(&mcp_json).unwrap(), initial_json);

    // Committing into a fresh .env creates it with new keys appended.
    let fresh_env = dir.path().join("fresh.env");
    let mut fresh_vals = BTreeMap::new();
    fresh_vals.insert("FRESH_TOKEN".into(), "plain123".into());
    commit_rotated_env_secrets(&fresh_env, &fresh_vals).expect("fresh write");
    assert_eq!(fs::read_to_string(&fresh_env).unwrap(), "FRESH_TOKEN=plain123\n");

    // Directory at env path triggers Io error; literal entry rejects rotation cleanly.
    assert!(commit_rotated_env_secrets(dir.path(), &fresh_vals).is_err());
    let literal_cfg = parse_mcp_config_json(
        r#"{"lit": {"url": "https://api.example.com/mcp", "headers": {"X-Key": "fixed"}}}"#,
    )
    .expect("parse");
    assert!(
        rotate_server_secrets_with_probe(
            dir.path(),
            literal_cfg.get("lit").unwrap(),
            &fresh_vals,
            |_| async { Ok(()) }
        )
        .await
        .is_err()
    );
}

#[test]
fn read_rotation_values_with_prefers_env_then_prompt_and_propagates_io_errors() {
    let cfg = parse_mcp_config_json(
        r#"{
          "multi": {
            "url": "https://api.example.com/mcp",
            "headers": {
              "Authorization": "Bearer ${KEY_ENV}",
              "X-Second": "${KEY_PROMPT}",
              "X-Keep": "${KEY_BLANK}"
            }
          }
        }"#,
    )
    .expect("parse");
    let plan = build_secret_rotation_plan(cfg.get("multi").unwrap(), &BTreeMap::new())
        .expect("plan");

    let mut prompts = Vec::new();
    let collected = read_rotation_values_with(
        &plan,
        |name| match name {
            "KEY_ENV" => Some("  from_env  ".into()),
            "KEY_PROMPT" => Some("   ".into()),
            _ => None,
        },
        |prompt| {
            prompts.push(prompt.to_string());
            if prompt.contains("KEY_PROMPT") {
                Ok(" from_stdin \n".into())
            } else {
                Ok("   \n".into())
            }
        },
    )
    .expect("collected");
    assert_eq!(collected.get("KEY_ENV").map(String::as_str), Some("from_env"));
    assert_eq!(collected.get("KEY_PROMPT").map(String::as_str), Some("from_stdin"));
    assert!(!collected.contains_key("KEY_BLANK"));
    assert_eq!(prompts.len(), 2);

    let err = read_rotation_values_with(
        &plan,
        |_| None,
        |_| Err(hermes_core::AgentError::Io("stdin closed".into())),
    )
    .expect_err("io error must propagate");
    assert!(err.to_string().contains("stdin closed"));
}

