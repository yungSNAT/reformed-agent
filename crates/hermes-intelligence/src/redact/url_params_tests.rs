// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::{holds_credential, redact_sensitive_text};

#[test]
fn redacts_bracketed_and_percent_encoded_query_params() {
    let cases = [
        (
            "https://example.test/cb?access_token[]=secret-a&state=ok",
            "https://example.test/cb?access_token[]=***&state=ok",
        ),
        (
            "https://example.test/cb?access_token[0]=secret-b&token_count[]=42",
            "https://example.test/cb?access_token[0]=***&token_count[]=42",
        ),
        (
            "https://example.test/cb?access_token%5B%5D=secret-c&session_id[0]=ok",
            "https://example.test/cb?access_token%5B%5D=***&session_id[0]=ok",
        ),
        (
            "https://example.test/cb?access_token%255B0%255D=secret-d",
            "https://example.test/cb?access_token%255B0%255D=***",
        ),
        (
            "https://example.test/cb?%6b%65%79=secret-e&%ZZ=keep",
            "https://example.test/cb?%6b%65%79=***&%ZZ=keep",
        ),
        (
            "https://example.test/cb?user[password]=secret-f&user[name]=alex",
            "https://example.test/cb?user[password]=***&user[name]=alex",
        ),
    ];

    for (input, expected) in cases {
        assert!(holds_credential(input), "expected credential in {input}");
        let redacted = redact_sensitive_text(input);
        assert_eq!(redacted, expected);
        assert_eq!(redact_sensitive_text(&redacted), expected);
        assert!(!holds_credential(&redacted));
    }
}

#[test]
fn redacts_html_entity_and_semicolon_separated_params() {
    let cases = [
        (
            "https://example.test/cb?note=caf\u{00e9}&amp;access_token=secret-g&amp;state=ok",
            "https://example.test/cb?note=caf\u{00e9}&amp;access_token=***&amp;state=ok",
        ),
        (
            "https://example.test/cb?a=1&AMP;token=secret-h&amp;",
            "https://example.test/cb?a=1&AMP;token=***&amp;",
        ),
        (
            "https://example.test/cb?a=1&amp;&access_token=secret-q",
            "https://example.test/cb?a=1&amp;&access_token=***",
        ),
        (
            "https://example.test/cb?a=1;api_key=secret-i;page=2",
            "https://example.test/cb?a=1;api_key=***;page=2",
        ),
        (
            "GET /oauth/cb?a=1&amp;access_token[]=secret-j HTTP/1.1",
            "GET /oauth/cb?a=1&amp;access_token[]=*** HTTP/1.1",
        ),
    ];

    for (input, expected) in cases {
        assert!(holds_credential(input), "expected credential in {input}");
        let redacted = redact_sensitive_text(input);
        assert_eq!(redacted, expected);
        assert_eq!(redact_sensitive_text(&redacted), expected);
    }
}

#[test]
fn redacts_semicolon_secret_suffixes_without_leaking() {
    let cases = [
        (
            "https://example.test/cb?access_token=alpha;bravo",
            "https://example.test/cb?access_token=***",
        ),
        (
            "https://example.test/cb?access_token=alpha;bravo&state=ok",
            "https://example.test/cb?access_token=***&state=ok",
        ),
        (
            "https://example.test/cb?access_token=alpha;=bravo&state=ok",
            "https://example.test/cb?access_token=***&state=ok",
        ),
        (
            "https://example.test/cb?access_token=alpha;bravo;state=ok",
            "https://example.test/cb?access_token=***;state=ok",
        ),
        (
            "https://example.test/cb?access_token=alpha;base64==",
            "https://example.test/cb?access_token=***",
        ),
        (
            "https://example.test/cb?access_token=alpha;base64=&state=ok",
            "https://example.test/cb?access_token=***&state=ok",
        ),
        (
            "https://example.test/cb?access_token=alpha;base64=;state=ok",
            "https://example.test/cb?access_token=***;state=ok",
        ),
        (
            "https://example.test/?state=ok;access_token==opaque-cobalt",
            "https://example.test/?state=ok;access_token=***",
        ),
        (
            "https://example.test/cb?access_token=alpha;tok/2=x",
            "https://example.test/cb?access_token=***",
        ),
    ];

    for (input, expected) in cases {
        assert!(holds_credential(input), "expected credential in {input}");
        let redacted = redact_sensitive_text(input);
        assert_eq!(redacted, expected);
        assert_eq!(redact_sensitive_text(&redacted), expected);
        assert!(!holds_credential(&redacted));
    }
}

#[test]
fn redacts_bracketed_and_percent_encoded_form_bodies() {
    let cases = [
        (
            "access_token[]=secret-k&username=alex",
            "access_token[]=***&username=alex",
        ),
        (
            "access_token%5B%5D=secret-l&username=alex",
            "access_token%5B%5D=***&username=alex",
        ),
        (
            "%61ccess_token=opaque-cobalt&username=alex",
            "%61ccess_token=***&username=alex",
        ),
        (
            "username=alex&%61ccess_token=opaque-cobalt",
            "username=alex&%61ccess_token=***",
        ),
    ];

    for (input, expected) in cases {
        assert!(holds_credential(input), "expected credential in {input}");
        let redacted = redact_sensitive_text(input);
        assert_eq!(redacted, expected);
        assert_eq!(redact_sensitive_text(&redacted), expected);
        assert!(!holds_credential(&redacted));
    }
}

#[test]
fn redacts_url_fragments_whilst_preserving_benign_hashes() {
    let secret_cases = [
        (
            "https://example.test/cb#access_token=secret-m&token_type=bearer",
            "https://example.test/cb#access_token=***&token_type=bearer",
        ),
        (
            "https://example.test/cb?state=ok#id_token=secret-n&amp;access_token[]=secret-o",
            "https://example.test/cb?state=ok#id_token=***&amp;access_token[]=***",
        ),
        (
            "https://example.test/#/oauth/cb?access_token=secret-p&state=ok",
            "https://example.test/#/oauth/cb?access_token=***&state=ok",
        ),
        (
            "https://example.test/#client_secret=opaque-cobalt?mode=ok",
            "https://example.test/#client_secret=***",
        ),
        (
            "https://example.test/#foo=1&client_secret=opaque-cobalt?mode=ok&state=1",
            "https://example.test/#foo=1&client_secret=***&state=1",
        ),
        (
            "https://example.test/#client_secret=opaque-a&state=ok?access_token=opaque-b",
            "https://example.test/#client_secret=***&state=ok?access_token=***",
        ),
        (
            "https://example.test/#client_secret=a?b&state=ok?access_token=c",
            "https://example.test/#client_secret=***&state=ok?access_token=***",
        ),
    ];
    for (input, expected) in secret_cases {
        assert!(holds_credential(input), "expected credential in {input}");
        let redacted = redact_sensitive_text(input);
        assert_eq!(redacted, expected);
        assert_eq!(redact_sensitive_text(&redacted), expected);
        assert!(!holds_credential(&redacted));
    }

    let benign_cases = [
        "https://example.test/docs#getting-started",
        "https://example.test/docs?page=2#section=intro",
        "https://example.test/cb?state=ok&amp;",
    ];
    for input in benign_cases {
        assert!(!holds_credential(input), "unexpected credential in {input}");
        assert_eq!(redact_sensitive_text(input), input);
    }
}

#[test]
fn redacts_bracketed_question_mark_keys_and_preserves_benign_routes() {
    let secret_cases = [
        (
            "https://example.test/?access_token[tenant?region]=opaque-cobalt",
            "https://example.test/?access_token[tenant?region]=***",
        ),
        (
            "https://example.test/?access_token%5Btenant?region%5D=opaque-cobalt",
            "https://example.test/?access_token%5Btenant?region%5D=***",
        ),
        (
            "https://example.test/#/oauth/cb?access_token[tenant?region]=opaque-cobalt",
            "https://example.test/#/oauth/cb?access_token[tenant?region]=***",
        ),
        (
            "https://example.test/#state=ok?access_token[tenant?region]=opaque-cobalt",
            "https://example.test/#state=ok?access_token[tenant?region]=***",
        ),
        (
            "https://example.test/#/users/[id]?access_token=opaque-cobalt",
            "https://example.test/#/users/[id]?access_token=***",
        ),
        (
            "https://example.test/#/oauth/cb?foo[bar]%3Faccess_token=opaque-cobalt",
            "https://example.test/#/oauth/cb?foo[bar]%3Faccess_token=***",
        ),
    ];
    for (input, expected) in secret_cases {
        assert!(holds_credential(input), "expected credential in {input}");
        let redacted = redact_sensitive_text(input);
        assert_eq!(redacted, expected);
        assert_eq!(redact_sensitive_text(&redacted), expected);
        assert!(!holds_credential(&redacted));
    }

    let benign = "https://example.test/docs#token?page=2";
    assert!(!holds_credential(benign));
    assert_eq!(redact_sensitive_text(benign), benign);
}
