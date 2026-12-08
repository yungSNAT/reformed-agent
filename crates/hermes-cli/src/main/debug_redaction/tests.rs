use super::redact_debug_report;

fn redacted_without(input: &str, secrets: &[&str]) -> String {
    let out = redact_debug_report(input);
    for secret in secrets {
        assert!(!out.contains(secret), "a secret leaked: {out}");
    }
    out
}

// Upstream 9d71fb5: Webapp tickets, session tokens and the session header.
#[test]
fn redacts_webapp_tickets_and_session_token_header() {
    let log = [
        "ws dial failed wss://host.invalid/api/ws?ticket=canaryTicketQzx&ws_ticket=canaryWsTicketQzx",
        "auth redirect https://host.invalid/?session_token=canarySessTokQzx&next=%2Fapi%2Fws%3Fticket%3DcanaryEncTicketQzx",
        "nested https://host.invalid/?r=x%2526ws_ticket%253DcanaryDblWsQzx",
        "X-Hermes-Session-Token: canaryHdrBareQzx",
        r#"headers={"X-Hermes-Session-Token": "canaryHdrJsonQzx"}"#,
    ]
    .join("\n");
    let out = redacted_without(
        &log,
        &[
            "canaryTicketQzx",
            "canaryWsTicketQzx",
            "canarySessTokQzx",
            "canaryEncTicketQzx",
            "canaryDblWsQzx",
            "canaryHdrBareQzx",
            "canaryHdrJsonQzx",
        ],
    );
    assert!(out.contains("ws dial failed"));
    assert!(out.contains("%3Fticket%3D%2A%2A%2A"));
    assert!(out.contains("%2526ws_ticket%253D%252A%252A%252A"));
    assert!(out.contains(r#""X-Hermes-Session-Token": "[REDACTED]""#));
}

#[test]
fn redacts_url_params_userinfo_and_secret_config_keys() {
    let text = [
        "GET https://api.example.test/items?pageToken=pageTokenQzx&page=2&api_key_value=keyValueQzx",
        "clone https://deploy:userinfoPassQzx@git.example.com/repo",
        "open https://ci.example.test/x%3Fflag then %3FapiKey=encodedRawEqQzx",
        "model.max_tokens: 4096",
        "{'api_key': 'opaqueBoundaryKeyABC123456789'}",
        "export OPENAI_API_KEY=envKeyQzxLongEnoughValue",
    ]
    .join("\n");
    let out = redacted_without(
        &text,
        &[
            "pageTokenQzx",
            "keyValueQzx",
            "deploy",
            "userinfoPassQzx",
            "encodedRawEqQzx",
            "opaqueBoundaryKey",
            "envKey",
        ],
    );
    assert!(out.contains("?pageToken=***&page=2&api_key_value=***"));
    assert!(out.contains("//***:***@git.example.com/repo"));
    assert!(out.contains("x%3Fflag then"));
    assert!(out.contains("model.max_tokens: 4096"));
    assert!(out.contains("{'api_key': '[REDACTED]'}"));
}

#[test]
fn redacts_auth_headers_and_secret_cli_flags() {
    let text = [
        "curl --header Authorization Bearer argvBearerSecretQzx",
        "['--header', 'X-API-Key', 'argvHeaderSecretQzx']",
        "['--token', 'quotedFlagSecretQzx']",
        "run --api-key=equalsFlagSecretQzx --verbose",
        "run --client-secret operandSecretQzx",
        "Cookie: sid=cookieOneQzx; prefs=cookieTwoQzx",
        "proxy-authorization: Basic proxySecretQzx",
    ]
    .join("\n");
    let out = redacted_without(
        &text,
        &[
            "argvBearerSecretQzx",
            "argvHeaderSecretQzx",
            "quotedFlagSecretQzx",
            "equalsFlagSecretQzx",
            "operandSecretQzx",
            "cookieOneQzx",
            "cookieTwoQzx",
            "proxySecretQzx",
        ],
    );
    assert!(out.contains("--api-key=[REDACTED] --verbose"));
    assert!(out.contains("['--header', 'X-API-Key', '[REDACTED]']"));
}

#[test]
fn redacts_free_text_bearer_but_keeps_challenges_and_prose() {
    let text = [
        "rejected Bearer freeTextBearerQzx==x",
        r#"WWW-Authenticate: Bearer realm="api", error="invalid_token""#,
        "Basic authentication is documented",
        "see Bearer docs",
    ]
    .join("\n");
    let out = redacted_without(&text, &["freeTextBearerQzx"]);
    assert!(out.contains("rejected Bearer [REDACTED]"));
    assert!(out.contains(r#"Bearer realm="api""#));
    assert!(out.contains("Basic authentication is documented"));
    assert!(out.contains("see Bearer docs"));
}

#[test]
fn redacts_the_credential_after_any_authorization_scheme() {
    let text = [
        "Authorization: Token 0123456789abcdef0123",
        "Authorization: Key keyIdQzx:keySecretQzx",
        "Authorization: Bot botTokenQzx",
        "Authorization: SSWS sswsTokenQzx",
        "Authorization: Api-Key apiKeyQzx",
    ]
    .join("\n");
    let out = redacted_without(
        &text,
        &[
            "0123456789",
            "abcdef0123",
            "keyIdQzx",
            "keySecretQzx",
            "botTokenQzx",
            "sswsTokenQzx",
            "apiKeyQzx",
        ],
    );
    assert_eq!(out.matches("Authorization: [REDACTED]").count(), 5, "{out}");
}

#[test]
fn redacts_more_secret_flags_and_whole_quoted_flag_values() {
    let text = [
        "--session-token abc",
        "--access-key abc",
        "--passphrase abc",
        "--bearer abc",
        "--github-token abc",
        r#"--password "two words""#,
        r#"--token "openQuoteQzx left open"#,
    ]
    .join("\n");
    let out = redacted_without(&text, &["abc", "two", "words", "openQuoteQzx", "left open"]);
    assert!(out.contains(r#"--password "[REDACTED]""#), "{out}");
}

#[test]
fn redacts_escaped_json_in_log_lines() {
    let text = [
        r#"{\"api_key\": \"abc123secret\"}"#,
        r#"\"token\": \"abc\""#,
    ]
    .join("\n");
    let out = redacted_without(&text, &["abc"]);
    assert!(out.contains(r#"{\"api_key\": \"[REDACTED]\"}"#), "{out}");
    assert!(out.contains(r#"\"token\": \"[REDACTED]\""#), "{out}");
}

#[test]
fn redacts_json_escaped_at_any_depth() {
    let out = redacted_without(
        r#"\\\"api_key\\\": \\\"abc123secret\\\""#,
        &["abc123secret"],
    );
    assert_eq!(out, r#"\\\"api_key\\\": \\\"[REDACTED]\\\""#);

    let deep = redacted_without(
        r#"{\\\"X-Hermes-Session-Token\\\":\\\"abc\\\\\\\"canaryDeepQzx\\\"}"#,
        &["canaryDeepQzx"],
    );
    assert_eq!(
        deep,
        r#"{\\\"X-Hermes-Session-Token\\\":\\\"[REDACTED]\\\"}"#
    );

    let depth3 = redacted_without(
        r#"{\\\\\\\"X-Hermes-Session-Token\\\\\\\":\\\\\\\"abc\\\\\\\\\\\\\\\"canaryDeepQzx\\\\\\\"}"#,
        &["canaryDeepQzx"],
    );
    assert_eq!(
        depth3,
        r#"{\\\\\\\"X-Hermes-Session-Token\\\\\\\":\\\\\\\"[REDACTED]\\\\\\\"}"#
    );

    let unclosed = redacted_without(
        r#"{\\\\\\\"X-Hermes-Session-Token\\\\\\\":\\\\\\\"abc\\\\\\\\\\\\\\\"canaryTruncQzx"#,
        &["canaryTruncQzx"],
    );
    assert_eq!(
        unclosed,
        r#"{\\\\\\\"X-Hermes-Session-Token\\\\\\\":[REDACTED]"#
    );
}

#[test]
fn redacts_userinfo_holding_an_at_sign_and_array_query_names() {
    let text = [
        "clone https://user:p@ss@host/repo",
        "GET https://host.invalid/cb?access_token[]=arrayParamQzx",
    ]
    .join("\n");
    let out = redacted_without(&text, &["user:", "p@ss", "ss@host", "arrayParamQzx"]);
    assert!(out.contains("//***:***@host/repo"), "{out}");
    assert!(out.contains("?access_token[]=***"), "{out}");
}

#[test]
fn redacts_keys_shaped_like_systemd_units() {
    // Built from parts so no scanner reads the fixture as a real token.
    let jwt = [
        "eyJhbGci",
        "OiJIUzI1NiJ9.",
        "eyJzdWIi",
        "OiIxMjM0NTY3ODkwIn0.",
        "c2lnbmF0dXJlUXp4",
    ]
    .concat();
    let text = [
        "key sk-proj-AbCdEfGhIjKlMnOpQrStUv@x.service failed".to_string(),
        format!("token {jwt}@x.service"),
        "pwd: hunter2@x.service".to_string(),
        "mail ops@example.com".to_string(),
    ]
    .join("\n");
    let out = redact_debug_report(&text);
    assert_eq!(
        out,
        [
            "key [REDACTED_EMAIL] failed",
            "token [REDACTED_EMAIL]",
            "[REDACTED_PASSWORD]",
            "mail [REDACTED_EMAIL]",
        ]
        .join("\n")
    );
}

#[test]
fn redacts_url_params_encoded_at_any_depth_but_keeps_benign_ones() {
    let text = [
        "https://host.invalid/?r=x%25253Ftoken%25253DcanaryLeakQzx",
        "https://host.invalid/?r=x%2525253F%25252574oken%2525253DcanaryDeepQzx",
        "https://host.invalid/?%25252525%252525%2525%25%333374icket=canaryMultiSplitQzx",
        "https://host.invalid/?r=x%25253Fpage%25253D2&b=%2525&%zz=keep",
        "https://host.invalid/?token%3DcanaryMixQzx&page=2",
        "https://host.invalid/?ticket%25%33%44canarySplitEqQzx",
        "https://host.invalid/?flag&ticket%25%32%36=canaryInnerSepKeyQzx",
        "https://host.invalid/?r%3Fticket%3DcanaryInnerQzx%26%74oken=canaryOuterQzx",
        "https://host.invalid/?flag%3Dtoken%3Dbenign",
        "https://host.invalid/?ticket%3D=abc%26canaryOverlapTailQzx",
        "https://host.invalid/%25%33%46ticket%25%33%44canarySplitAllQzx%25%32%36page%25%33%442",
        "https://host.invalid/?token=a%26bCanaryQzx&page=2",
        "https://host.invalid/?ws_ticket=a%26bTicketCanaryQzx&page=2",
        "https://host.invalid/?r=x%3Ftoken%3DcanaryStopQzx&page=2",
        "https://host.invalid/?r=x%3Fpage%3D2&token%3DcanaryNextQzx",
    ]
    .join("\n");
    let out = redacted_without(
        &text,
        &[
            "canaryLeakQzx",
            "canaryDeepQzx",
            "canaryMultiSplitQzx",
            "canaryMixQzx",
            "canarySplitEqQzx",
            "canaryInnerSepKeyQzx",
            "canaryInnerQzx",
            "canaryOuterQzx",
            "canaryOverlapTailQzx",
            "canarySplitAllQzx",
            "bCanaryQzx",
            "bTicketCanaryQzx",
            "canaryStopQzx",
            "canaryNextQzx",
        ],
    );
    assert_eq!(
        out,
        [
            "https://host.invalid/?r=x%25253Ftoken%25253D%25252A%25252A%25252A",
            "https://host.invalid/?r=x%2525253F%25252574oken%2525253D%2525252A%2525252A%2525252A",
            "https://host.invalid/?%25252525%252525%2525%25%333374icket=***",
            "https://host.invalid/?r=x%25253Fpage%25253D2&b=%2525&%zz=keep",
            "https://host.invalid/?token%3D%2A%2A%2A&page=2",
            "https://host.invalid/?ticket%25%33%44***",
            "https://host.invalid/?flag&ticket%25%32%36=***",
            "https://host.invalid/?r%3Fticket%3D%2A%2A%2A%26%74oken=***",
            "https://host.invalid/?flag%3Dtoken%3Dbenign",
            "https://host.invalid/?ticket%3D%2A%2A%2A",
            "https://host.invalid/%25%33%46ticket%25%33%44***%25%32%36page%25%33%442",
            "https://host.invalid/?token=***&page=2",
            "https://host.invalid/?ws_ticket=***&page=2",
            "https://host.invalid/?r=x%3Ftoken%3D%2A%2A%2A&page=2",
            "https://host.invalid/?r=x%3Fpage%3D2&token%3D%2A%2A%2A",
        ]
        .join("\n")
    );

    // Long percent-encoded names (including split `%2%35...`) and sentinel collisions
    // must be shielded across the shared redactor so PII patterns cannot mangle them.
    for url in [
        "https://host.invalid/?%252525252525252574icket=canaryVeryDeepQzx",
        "~zzzurlkeyaq https://host.invalid/?%2%35252525252574icket=canarySplitShieldQzx",
    ] {
        let out = redacted_without(url, &["canaryVeryDeepQzx", "canarySplitShieldQzx"]);
        assert!(out.ends_with("74icket=***"), "{out}");
    }

    // Percent-encoding depth must not saturate at u16::MAX (65535).
    let deep_url = format!(
        "https://host.invalid/%{}3Fticket=abc%{}26canaryDepthTailQzx",
        "25".repeat(65534),
        "25".repeat(65535)
    );
    let deep_out = redacted_without(&deep_url, &["canaryDepthTailQzx"]);
    assert!(deep_out.ends_with("3Fticket=***"), "{deep_out}");

    // Repeated encoded `=` signs after a non-secret key must stay linear-time.
    let repeated_eq = format!("https://host.invalid/?{}", "a%3D".repeat(50_000));
    assert_eq!(redact_debug_report(&repeated_eq), repeated_eq);
}

#[test]
fn redacts_escaped_quotes_extra_keywords_cookies_and_free_bearer_edges() {
    let text = [
        r#"{"api_key": "abc\"canaryEscQzx"}"#,
        r#"{'api_key': 'abc\'canarySingleQzx'}"#,
        r#"{\"api_key\": \"abc\\\"canaryNestedQzx\"}"#,
        "--pat canaryPatQzx --cookie canaryCookieQzx --authorization canaryAuthQzx --signing-key canarySignKeyQzx",
        "passphrase: canaryPhraseQzx",
        "db_pass=canaryPassQzx github_pat=canaryGhPatQzx session_cookie=canarySessCookieQzx proxy_authorization=canaryProxyAuthQzx signing_key=canaryCfgKeyQzx account_key=canaryAcctKeyQzx",
        "bypass=keep compat=keep monkey=keep",
        "Cookie: a = canaryCookOneQzx; b = canaryCookTwoQzx",
        "Set-Cookie: sid=canarySetOneQzx; Expires=Wed, 21 Oct 2025 07:28:00 GMT; tok=canarySetTwoQzx",
        "Cookie:\nkeepAfterEmptyCookie",
        "Bearer canaryPart!canaryTailQzx",
        "Basic user:p@canaryBasicQzx",
        r#"Bearer "canaryQuotedTokQzx""#,
        r#"Bearer \"canaryEscQuotedTokQzx\""#,
        "Bearer\nkeepAfterNewlineWord",
        "Basic authentication.",
        r#"{"api_key": "truncatedSecretQzx"#,
        r#"api_key="openQuoteSecretQzx more"#,
        r#"{"api_key": \"truncatedEscSecretQzx"#,
        r#"curl --header Authorization "Bearer canaryHdrQuotedQzx""#,
        r#"curl --header Authorization "Bearer canaryHdrOpenQzx"#,
        "Proxy-Authorization: Basic\nkeepAfterSchemeNewline",
        "GET https://host.invalid/?cookie=canaryUrlCookQzx&page=2 HTTP/1.1",
        "GET https://host.invalid/?x-api-key=canaryUrlApiQzx&page=2 HTTP/1.1",
    ]
    .join("\n");
    let out = redacted_without(
        &text,
        &[
            "canaryEscQzx",
            "canarySingleQzx",
            "canaryNestedQzx",
            "canaryPatQzx",
            "canaryCookieQzx",
            "canaryAuthQzx",
            "canarySignKeyQzx",
            "canaryPhraseQzx",
            "canaryPassQzx",
            "canaryGhPatQzx",
            "canarySessCookieQzx",
            "canaryProxyAuthQzx",
            "canaryCfgKeyQzx",
            "canaryAcctKeyQzx",
            "canaryCookOneQzx",
            "canaryCookTwoQzx",
            "canarySetOneQzx",
            "canarySetTwoQzx",
            "canaryTailQzx",
            "canaryBasicQzx",
            "canaryQuotedTokQzx",
            "canaryEscQuotedTokQzx",
            "truncatedSecretQzx",
            "openQuoteSecretQzx",
            "truncatedEscSecretQzx",
            "canaryHdrQuotedQzx",
            "canaryHdrOpenQzx",
            "canaryUrlCookQzx",
            "canaryUrlApiQzx",
        ],
    );
    assert!(out.contains(r#"{"api_key": "[REDACTED]"}"#), "{out}");
    assert!(out.contains("{'api_key': '[REDACTED]'}"), "{out}");
    assert!(out.contains(r#"{\"api_key\": \"[REDACTED]\"}"#), "{out}");
    assert!(out.contains("bypass=keep compat=keep monkey=keep"), "{out}");
    assert!(out.contains("Cookie: [REDACTED]"), "{out}");
    assert!(out.contains("Set-Cookie: [REDACTED]"), "{out}");
    assert!(out.contains("keepAfterEmptyCookie"), "{out}");
    assert!(out.contains("Bearer [REDACTED]"), "{out}");
    assert!(out.contains("Basic [REDACTED]"), "{out}");
    assert!(out.contains(r#"Bearer "[REDACTED]""#), "{out}");
    assert!(out.contains(r#"Bearer \"[REDACTED]\""#), "{out}");
    assert!(out.contains("keepAfterNewlineWord"), "{out}");
    assert!(out.contains("Basic authentication."), "{out}");
    assert!(
        out.contains(r#"curl --header Authorization "[REDACTED]""#),
        "{out}"
    );
    assert!(out.contains("keepAfterSchemeNewline"), "{out}");
    assert!(
        out.contains("GET https://host.invalid/?cookie=***&page=2 HTTP/1.1"),
        "{out}"
    );
    assert!(
        out.contains("GET https://host.invalid/?x-api-key=***&page=2 HTTP/1.1"),
        "{out}"
    );
    // Redaction must be idempotent on already-masked Bearer/Basic placeholders.
    assert_eq!(redact_debug_report(&out), out);
    assert_eq!(
        redact_debug_report("Bearer [REDACTED] Basic [REDACTED] Bearer [REDACTED_TOKEN]"),
        "Bearer [REDACTED] Basic [REDACTED] Bearer [REDACTED_TOKEN]"
    );
    // Asymmetric escaped-quote runs must never panic on byte-slice boundaries.
    assert_eq!(redact_debug_report(r#"Bearer \\\"\\""#), r#"Bearer \\\"\\""#);
    assert_eq!(redact_debug_report(r#"Bearer \\\"é\\""#), r#"Bearer \\\"é\\""#);
    // Unclosed quoted Bearer values must fail closed even when starting with an auth-param.
    assert_eq!(
        redact_debug_report(r#"Bearer "realm=api; Bearer canaryTailQzx"#),
        "Bearer [REDACTED]"
    );
    let json_url = redacted_without(
        r#"{"api_key":"https://host.invalid/?ticket=abc\"canaryTailQzx"}"#,
        &["canaryTailQzx"],
    );
    assert_eq!(json_url, r#"{"api_key":"[REDACTED]"}"#);
    assert_eq!(
        redact_debug_report("phone %2525252525 card %2525252525252523"),
        "phone %[REDACTED_PHONE] card %[REDACTED_CC]"
    );
    let flag_out = redacted_without("`--token canaryFlagQzx`", &["canaryFlagQzx"]);
    assert!(flag_out.contains("--token [REDACTED]"), "{flag_out}");
    for url in [
        "https://host.invalid/?ticket=abc,--token=def&page=2",
        "https://host.invalid/?ticket=abc--token=def&page=2",
    ] {
        let out = redacted_without(url, &["abc", "def"]);
        assert_eq!(out, "https://host.invalid/?ticket=***&page=2");
    }
    for (input, secret) in [
        (
            r"https://host.invalid/?ticket=abc\canarySlashTailQzx",
            "canarySlashTailQzx",
        ),
        (
            r"can't reach https://host.invalid/?ticket=abc\newTailQzx",
            "newTailQzx",
        ),
        (
            r"café's request https://host.invalid/?ticket=abc\newTailQzx",
            "newTailQzx",
        ),
        (
            "cafe\u{0301}'s request https://host.invalid/?ticket=abc\\newTailQzx",
            "newTailQzx",
        ),
        (
            r"B's request https://host.invalid/?ticket=abc\newTailQzx",
            "newTailQzx",
        ),
        (
            r"br'https://host.invalid/?ticket=abc\newTailQzx'",
            "newTailQzx",
        ),
    ] {
        let out = redacted_without(input, &[secret]);
        assert!(out.contains("?ticket=***"), "{out}");
    }
    let email_val = redacted_without(
        "https://host.invalid/?%74icket=alice@example.com/canaryTailQzx",
        &["alice@example.com", "canaryTailQzx"],
    );
    assert_eq!(email_val, "https://host.invalid/?%74icket=***");
    let card_key = redacted_without(
        "https://host.invalid/?4111111111111111%5Ftoken=canaryCardVal",
        &["4111111111111111", "canaryCardVal"],
    );
    assert_eq!(card_key, "https://host.invalid/?[REDACTED_CC]%5Ftoken=***");
}

#[tokio::test]
async fn share_debug_report_saves_only_the_redacted_report() {
    let dir = tempfile::tempdir().unwrap();
    let report = "## Recent Logs\nX-Hermes-Session-Token: shareCanaryQzx\n";
    crate::share_debug_report(
        dir.path(),
        report.to_string(),
        2,
        true,
        crate::debug_paste_upload_request,
    )
    .await
    .unwrap();
    let saved: String = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert!(saved.contains("X-Hermes-Session-Token: [REDACTED]"));
    assert!(!saved.contains("shareCanaryQzx"));
}
