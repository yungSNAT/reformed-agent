use super::credential_fields::{
    is_credential_key, mask_token, may_have_assignment_key, may_have_password_key,
    redact_config_assignments, redact_env_assignments, redact_json_fields,
    redact_password_assignments,
};
use super::redact_sensitive_text;

fn long_demo_secret(prefix: &str) -> String {
    format!("{prefix}_{}_{}", "alpha_beta", "gamma_9999")
}

#[test]
fn test_env_assignments_preserve_non_secrets_and_code() {
    for unchanged in [
        "HOME=/home/user",
        "PATH=/usr/local/bin:/usr/bin",
        "before_tokens = response.usage.prompt_tokens",
        "api_key = config.get('api_key')",
        "const token = await getToken();",
    ] {
        assert_eq!(
            redact_sensitive_text(unchanged),
            unchanged,
            "must preserve non-secret line: {unchanged}"
        );
    }

    let result = redact_sensitive_text("export SECRET_TOKEN=mypassword");
    assert!(
        result.starts_with("export ") && result.contains("SECRET_TOKEN="),
        "expected export prefix and key: {result}"
    );
    assert!(!result.contains("mypassword"), "secret leaked: {result}");
}

#[test]
fn multiline_json_and_yaml_passwords_mask_the_whole_value() {
    let json = "{\"ToKeN\"\r\n:\n \"demo_value\"}";
    assert_eq!(redact_sensitive_text(json), "{\"ToKeN\"\r\n:\n \"***\"}");
    let yaml = "password: demo remaining words # note\n  - passwd: a b c\r\nurl: /?a=1&b=2";
    assert_eq!(
        redact_sensitive_text(yaml),
        "[REDACTED_PASSWORD] # note\n  - [REDACTED_PASSWORD]\r\nurl: /?a=1&b=2"
    );
}

#[test]
fn long_json_credentials_never_leave_partial_escape_sequences() {
    for json in [
        r#"{"token":"abcde\"abcdefghijklmnop","ok":1}"#,
        r#"{"token":"abcdefghijklmnop\u1234","ok":1}"#,
    ] {
        let out = redact_sensitive_text(json);
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["token"], "***");
        assert_eq!(value["ok"], 1);
    }
}

#[test]
fn password_in_a_json_message_keeps_the_enclosing_quotes() {
    for json in [
        r#"{"message":"password=demo_pass","ok":1}"#,
        r#"{"message":"password=demo\"remaining","ok":1}"#,
    ] {
        assert_eq!(
            redact_sensitive_text(json),
            r#"{"message":"[REDACTED_PASSWORD]","ok":1}"#
        );
    }
}

#[test]
fn a_trailing_backslash_cannot_consume_the_next_assignment() {
    for newline in ["\n", "\r\n"] {
        let text = format!("API_KEY=demo\\{newline}OTHER=visible");
        assert_eq!(
            redact_env_assignments(&text),
            format!("API_KEY=***{newline}OTHER=visible")
        );
    }
}

#[test]
fn unquoted_password_assignments_mask_the_whole_line_value() {
    let input = "password=demo remaining words # keep\r\nother=visible";
    assert_eq!(
        redact_sensitive_text(input),
        "[REDACTED_PASSWORD] # keep\r\nother=visible"
    );
}

#[test]
fn block_credentials_mask_indented_lines_until_the_next_key() {
    let input = "password: |\n  demo remaining words\n  second\nother: visible\n";
    let expected = "password: |\n  ***\n  ***\nother: visible\n";
    assert_eq!(redact_sensitive_text(input), expected);
    assert_eq!(
        redact_sensitive_text("\"password\": |\n  demo remaining words\nother: ok"),
        "\"password\": |\n  ***\nother: ok"
    );
    let folded = "- private_key: >- # note\r\n    first\r\n\r\n    second\r\n  name: ok";
    assert_eq!(
        redact_sensitive_text(folded),
        "- private_key: >- # note\r\n    ***\r\n\r\n    ***\r\n  name: ok"
    );
}

#[test]
fn test_redact_json_value_with_escaped_quote() {
    let out = redact_sensitive_text(r#"{"api_key": "abc\"canaryEscQzx"}"#);
    assert_eq!(out, r#"{"api_key": "***"}"#);
}

#[test]
fn assignment_fast_path_skips_ordinary_progress_and_covers_all_keywords() {
    let progress = "line42 val=128 ".repeat(200);
    assert!(!may_have_assignment_key(&progress));
    assert!(!may_have_assignment_key("APP_TOKEN without equals"));
    assert!(!may_have_assignment_key("token_count=20"));
    assert!(!may_have_password_key(&progress));
    assert_eq!(redact_sensitive_text(&progress), progress);

    for keyword in "API_KEY|APIKEY|TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL|AUTH".split('|') {
        let value = "examplevaluetoredact";
        let line = format!("APP_{keyword}={value}");
        assert!(may_have_assignment_key(&line), "gate must pass {keyword}");
        let masked = redact_sensitive_text(&line);
        assert!(
            !masked.contains(value),
            "secret leaked for {keyword}: {masked}"
        );
        assert!(
            masked.contains("..."),
            "expected preview mask for {keyword}: {masked}"
        );
    }

    for keyword in ["password", "passwd", "pwd", "PaSsWoRd", "PwD"] {
        let line = format!("{keyword}: hunter2value");
        assert!(
            may_have_password_key(&line),
            "password gate must pass {keyword}"
        );
        assert_eq!(redact_sensitive_text(&line), "[REDACTED_PASSWORD]");
    }

    assert!(may_have_assignment_key("进度=10"));
    assert!(may_have_password_key("进度=10"));
}

#[test]
fn credential_key_classifier_covers_new_names_and_rejects_non_secrets() {
    let secret_keys = "api_key|apiKey|APIKey|apikey|client_secret|clientSecret|clientsecret|\
        private_key|privateKey|privatekey|access_token|accessToken|refresh_token|refreshToken|\
        id_token|idToken|session_token|sessionToken|auth_token|authToken|signing_key|signingKey|\
        webhook_secret|webhookSecret|bot_token|botToken|encryption_key|encryptionKey|master_key|\
        masterKey|oauth2Token|pin|pin_code|pwd|db_pwd|bearer|secret_value|raw_secret|\
        secret_input|api_key_value|key_material|access_ToKeN|ApI_KeY";
    for key in secret_keys.split('|') {
        assert!(is_credential_key(key), "expected credential key: {key}");
    }

    let non_keys = "|___|PWD|old_pwd|value|max_tokens|max_tokens_value|token_count|port|ratio|\
        public_key|cache_key|api_key_env|private_key_path|session_id|area_code|raw_material";
    for non_key in non_keys.split('|') {
        assert!(!is_credential_key(non_key), "false positive key: {non_key}");
    }
}

#[test]
fn json_quoted_fields_mask_snake_and_camel_case_keys_and_keep_valid_json() {
    let long_val = long_demo_secret("demo_cs");
    let payload = serde_json::json!({
        "client_secret": long_val, "clientSecret": "demo_val_01", "private_key": "demo_pk_01",
        "privateKey": "demo_pk_02", "access_token": "demo_at_01", "refresh_token": "demo_rt_01",
        "id_token": "demo_it_01", "session_token": "demo_st_01", "auth_token": "demo_au_01",
        "signing_key": "demo_sk_01", "webhook_secret": "demo_ws_01", "bot_token": "demo_bt_01",
        "encryption_key": "demo_ek_01", "master_key": "demo_mk_01", "apiKey": "demo_ak_01",
        "public_key": "keep_pub_01", "api_key_env": "MY_ENV_NAME"
    });
    let text = serde_json::to_string(&payload).expect("serialize test json");
    let out = redact_sensitive_text(&text);
    let parsed: serde_json::Value =
        serde_json::from_str(&out).expect("redacted json must stay valid");

    assert_eq!(parsed["client_secret"], "demo_c...9999");
    let masked_keys = "clientSecret|private_key|privateKey|access_token|refresh_token|id_token|\
        session_token|auth_token|signing_key|webhook_secret|bot_token|encryption_key|master_key|\
        apiKey";
    for key in masked_keys.split('|') {
        assert_eq!(parsed[key], "***", "expected masked {key} in {out}");
    }
    assert_eq!(parsed["public_key"], "keep_pub_01");
    assert_eq!(parsed["api_key_env"], "MY_ENV_NAME");
}

#[test]
fn json_bare_numeric_and_scalar_credentials_mask_as_valid_json() {
    let input = concat!(
        r#"{"api_key": 918273645546372819, "pin": 987654, "secret": 98765432, "#,
        r#""client_secret": 3.14159, "password": -123456, "signing_key": 1.5e12, "#,
        r#""max_tokens": 4096, "token_count": 7, "port": 8080, "ratio": 0.5}"#
    );
    let out = redact_sensitive_text(input);
    let parsed: serde_json::Value =
        serde_json::from_str(&out).expect("numeric redaction must keep valid json");

    for secret in "918273645546372819|987654|98765432|3.14159|123456|1.5e12".split('|') {
        assert!(!out.contains(secret), "bare number leaked {secret}: {out}");
    }
    for key in "api_key|pin|secret|client_secret|password|signing_key".split('|') {
        assert_eq!(parsed[key], "***", "expected masked {key}");
    }
    assert_eq!(parsed["max_tokens"], 4096);
    assert_eq!(parsed["token_count"], 7);
    assert_eq!(parsed["port"], 8080);
    assert_eq!(parsed["ratio"], 0.5);

    let bare_scalar = redact_sensitive_text(r#"{"api_key": rawtok99, "ok": true}"#);
    assert_eq!(bare_scalar, r#"{"api_key": "***", "ok": true}"#);
}

#[test]
fn json_escaped_nested_and_single_quoted_repr_credentials_are_masked() {
    let inner =
        r#"{"api_key": 918273645546372819, "client_secret": "demo_val", "max_tokens": 4096}"#;
    let wrapped = serde_json::json!({ "output": inner }).to_string();
    let out = redact_sensitive_text(&wrapped);
    assert!(
        !out.contains("918273645546372819"),
        "escaped num leaked: {out}"
    );
    assert!(!out.contains("demo_val"), "escaped str leaked: {out}");
    let outer: serde_json::Value =
        serde_json::from_str(&out).expect("outer json must remain valid");
    let inner_str = outer["output"].as_str().expect("output string");
    let inner_val: serde_json::Value =
        serde_json::from_str(inner_str).expect("inner json must remain valid");
    assert_eq!(inner_val["api_key"], "***");
    assert_eq!(inner_val["client_secret"], "***");
    assert_eq!(inner_val["max_tokens"], 4096);

    // Unbalanced leading literal backslash before escaped key quote.
    let unbalanced = "\\\\\\\"api_key\\\": 918273645546372819";
    assert_eq!(
        redact_json_fields(unbalanced),
        "\\\\\\\"api_key\\\": \\\"***\\\""
    );

    let repr = "{'api_key': 918273645546372819, 'client_secret': 'demo_val', 'max_tokens': 4096}";
    assert_eq!(
        redact_sensitive_text(repr),
        "{'api_key': '***', 'client_secret': '***', 'max_tokens': 4096}"
    );
}

#[test]
fn json_preserves_harmless_values_code_and_handles_edges_in_linear_time() {
    let harmless = concat!(
        r#"{"api_key": null, "token": true, "secret": false, "pin": "", "#,
        r#""client_secret": "[REDACTED_SECRET]", "private_key": "${PRIV_KEY}", "#,
        r#""bot_token": "***", "auth_token": "{{ secrets.TOK }}", "signing_key": "$SIGN_KEY"}"#
    );
    assert_eq!(redact_sensitive_text(harmless), harmless);

    let code_and_nested = concat!(
        r#"{"api_key": getKey(), "token": config.token, "": 123, "#,
        r#""secret": {"api_key": 424242}, "port": 8080}"#
    );
    assert_eq!(
        redact_json_fields(code_and_nested),
        concat!(
            r#"{"api_key": getKey(), "token": config.token, "": 123, "#,
            r#""secret": {"api_key": "***"}, "port": 8080}"#
        )
    );

    // Unclosed quotes (newline and EOF), non-matching escape depths, fast-path, and DoS guard.
    assert_eq!(
        redact_json_fields("\"api_key\": \"unclosed\n\"secret\": \"demo_val\""),
        "\"api_key\": \"unclosed\n\"secret\": \"***\""
    );
    assert_eq!(
        redact_json_fields("\"api_key\": \"eof_unclosed"),
        "\"api_key\": \"eof_unclosed"
    );
    assert_eq!(
        redact_json_fields("\"api_key\\\": 123"),
        "\"api_key\\\": 123"
    );
    assert_eq!(
        redact_json_fields(r#"{"api_key", 123}"#),
        r#"{"api_key", 123}"#
    );
    assert_eq!(redact_json_fields("no json here"), "no json here");
    assert_eq!(redact_json_fields(r#"{"port": 8080}"#), r#"{"port": 8080}"#);
    assert_eq!(
        redact_json_fields("\\\"api_key\\\": \"bad_depth\""),
        "\\\"api_key\\\": \"bad_depth\""
    );

    let dos = format!("{}:", "\\".repeat(50_000));
    assert_eq!(redact_json_fields(&dos), dos);
}

#[test]
fn yaml_and_config_assignments_mask_lowercase_indented_and_numeric_values() {
    let long_val = long_demo_secret("demo_cfg");
    let yaml = format!(
        concat!(
            "providers:\n  primary:\n",
            "    api_key: 918273645546372819\n",
            "    client_secret: {}\n",
            "    private_key: 'demo_priv_val'\n",
            "    access_token: \"demo_tok_val\" # inline comment\n",
            "    bot_token: demo_bot_val # keep note\r\n",
            "  - webhook_secret: \"two word secret\"\n",
            "export encryption_key=demo_enc_val\n",
            "\"master_key\" = \"demo_master_val\"\n",
            "clientSecret = 98765432\n",
            "  password: 123\n"
        ),
        long_val
    );
    let out = redact_sensitive_text(&yaml);

    let leaked = "918273645546372819|alpha_beta|demo_priv_val|demo_tok_val|demo_bot_val|\
        two word secret|demo_enc_val|demo_master_val|98765432|123";
    for secret in leaked.split('|') {
        assert!(
            !out.contains(secret),
            "yaml secret leaked ({secret}):\n{out}"
        );
    }
    let expected = concat!(
        "providers:\n  primary:\n",
        "    api_key: ***\n",
        "    client_secret: demo_c...9999\n",
        "    private_key: '***'\n",
        "    access_token: \"***\" # inline comment\n",
        "    bot_token: *** # keep note\r\n",
        "  - webhook_secret: \"***\"\n",
        "export encryption_key=***\n",
        "\"master_key\" = \"***\"\n",
        "clientSecret = ***\n",
        "  password: ***\n"
    );
    assert_eq!(out, expected);
}

#[test]
fn yaml_and_config_assignments_preserve_harmless_comments_and_code() {
    let safe = concat!(
        "\n",
        "  # api_key: commented_out\n",
        "  // client_secret: commented_slash\n",
        "  api_key:\n",
        "  api_key: # unset comment\n",
        "  api_key: null\n",
        "  api_key: true\n",
        "  api_key: false\n",
        "  api_key: ~\n",
        "  api_key: \"\"\n",
        "  api_key: ''\n",
        "  api_key: [REDACTED]\n",
        "  api_key: <redacted>\n",
        "  api_key: ${OPENAI_API_KEY}\n",
        "  api_key: ***\n",
        "  private_key: |\n",
        "  secret: {nested: 1}\n",
        "  token: invalid or expired\n",
        "  api_key: \"quoted\" + other\n",
        "  api_key: Option<String>,\n",
        "  api_key: string;\n",
        "  api_key = config.api_key\n",
        "  api_key = a&b\n",
        "  api_key == demo_cmp\n",
        "  api_key := demo_go\n",
        "  api_key::path\n",
        "  api_key://scheme\n",
        "  123: 456\n",
        "  \"api_key\": 123\n",
        "  max_tokens: 4096\n",
        "  model.max_tokens: 4096\n",
        "  private_key_path: /etc/keys/id.pem\n",
        "  public_key: demo_public_val\n",
        "plain line without separators\n"
    );
    assert_eq!(redact_config_assignments(safe), safe);
    assert_eq!(redact_config_assignments("no sep at all"), "no sep at all");
}

#[test]
fn env_and_password_assignments_handle_quotes_edges_and_harmless_values() {
    assert_eq!(
        redact_env_assignments("MY_TOKEN=\"first secret second\""),
        "MY_TOKEN=\"***\""
    );
    assert_eq!(
        redact_env_assignments("MY_TOKEN=\"first\nsecond\""),
        "MY_TOKEN=\"***\nsecond\""
    );
    assert_eq!(
        redact_env_assignments("NPM_TOKEN=\nDB_PASSWORD=demo_pass"),
        "NPM_TOKEN=\nDB_PASSWORD=***"
    );
    assert_eq!(
        redact_env_assignments("API_KEY=null API_KEY=${VAR} API_KEY=[REDACTED]"),
        "API_KEY=null API_KEY=${VAR} API_KEY=[REDACTED]"
    );
    assert_eq!(
        redact_env_assignments("API_KEY==cmp API_KEY: val API_KEYx=val"),
        "API_KEY==cmp API_KEY: val API_KEYx=val"
    );

    assert_eq!(
        redact_password_assignments("password: \"demo two words\""),
        "[REDACTED_PASSWORD]"
    );
    assert_eq!(
        redact_password_assignments("password=demo_pass\""),
        "[REDACTED_PASSWORD]"
    );
    for safe in [
        "password: null",
        "password: true",
        "password: false",
        "password: [REDACTED]",
        "password: ${DB_PASS}",
        "password: <redacted>",
        "I have password=foo and other things",
        "password_hint: demo_hint",
        "password=demo_pass&user=bob",
        "no separator here",
    ] {
        assert_eq!(
            redact_password_assignments(safe),
            safe,
            "must preserve: {safe}"
        );
    }
}

#[test]
fn utf8_credentials_redact_safely_without_panicking() {
    assert_eq!(redact_sensitive_text(""), "");
    assert_eq!(mask_token(""), "***");
    assert_eq!(mask_token("ключ_секрет_значение_1234"), "ключ_с...1234");

    let json = r#"{"api_key": "ключ_секрет_значение_1234", "client_secret": "пароль123"}"#;
    let out = redact_sensitive_text(json);
    assert_eq!(
        out,
        r#"{"api_key": "ключ_с...1234", "client_secret": "***"}"#
    );

    let yaml = "  api_key: пароль_секрет_значение_99\n  client_secret: пароль123\n";
    let yaml_out = redact_sensitive_text(yaml);
    assert_eq!(yaml_out, "  api_key: пароль...е_99\n  client_secret: ***\n");

    assert_eq!(
        redact_env_assignments("ключ APP_TOKEN=пароль123"),
        "ключ APP_TOKEN=***"
    );
    assert_eq!(
        redact_password_assignments("ключ password: пароль123"),
        "ключ [REDACTED_PASSWORD]"
    );
}

fn assert_idempotent_redaction(cases: &[(&str, &str)]) {
    for &(input, expected) in cases {
        let once = redact_sensitive_text(input);
        assert_eq!(once, expected, "first pass mismatch for {input:?}");
        assert_eq!(
            redact_sensitive_text(&once),
            expected,
            "second pass mismatch for {input:?}"
        );
    }
}

#[test]
fn desktop_gateway_env_span_markers_normalize_to_stars() {
    assert_idempotent_redaction(&[
        ("ok MY_TOKEN=\"[REDACTED]", "ok MY_TOKEN=\"***"),
        ("MY_TOKEN=\"[REDACTED]\"\n", "MY_TOKEN=\"***\"\n"),
        ("id;MY_TOKEN=\"[REDACTED]\"\n", "id;MY_TOKEN=\"***\"\n"),
        (
            "MY_TOKEN=\"[REDACTED]\": \"[REDACTED]\"\n",
            "MY_TOKEN=\"***\": \"[REDACTED]\"\n",
        ),
        (
            "PASSWORD=\"[REDACTED]\": \"[REDACTED]\"\n",
            "PASSWORD=\"***\": \"[REDACTED]\"\n",
        ),
        (
            "pre MY_TOKEN=\"[REDACTED]\"\nx\n",
            "pre MY_TOKEN=\"***\"\nx\n",
        ),
        ("MY_TOKEN=\"[REDACTED]", "MY_TOKEN=\"***"),
        ("id MY_TOKEN=\"[REDACTED]", "id MY_TOKEN=\"***"),
        ("echo \"TOKEN=\"[REDACTED]\"\n", "echo \"TOKEN=\"***\"\n"),
        ("echo 'TOKEN='[REDACTED]'\n", "echo 'TOKEN='***'\n"),
    ]);
}

#[test]
fn desktop_gateway_json_and_preserved_span_markers_match_contract() {
    assert_idempotent_redaction(&[
        (
            "=\"x\" \"token\": \"[REDACTED]\" \"secret\": \"[REDACTED]\", \"after\": 1\n",
            "=\"x\" \"token\": \"***\" \"secret\": \"***\", \"after\": 1\n",
        ),
        (
            "[REDACTED PRIVATE KEY]\n\"password\": \"[REDACTED]\"\n",
            "[REDACTED PRIVATE KEY]\n\"password\": \"***\"\n",
        ),
        (
            r#"{"client_secret": "[REDACTED]"}"#,
            r#"{"client_secret": "***"}"#,
        ),
        (
            "{'password': '[REDACTED]'}\n",
            "{'password': '[REDACTED]'}\n",
        ),
        (
            "api_key = \"[REDACTED]\" ok\n",
            "api_key = \"[REDACTED]\" ok\n",
        ),
        ("id \"[REDACTED]", "id \"[REDACTED]"),
    ]);
}
