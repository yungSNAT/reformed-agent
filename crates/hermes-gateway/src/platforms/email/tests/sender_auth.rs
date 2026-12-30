// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

/// Why mail from admin@example.com passes with this header, or `None` when it does not.
fn pass_reason(header: &str, authserv_id: Option<&str>) -> Option<String> {
    let auth = verify_sender_authentication(&[header.to_owned()], "admin@example.com", authserv_id);
    auth.authenticated.then_some(auth.reason)
}

#[test]
fn only_an_aligned_result_of_the_receiving_server_authenticates_the_sender() {
    const DMARC: Option<&str> = Some("dmarc=pass");
    const SPF: Option<&str> = Some("spf=pass aligned");
    const DKIM: Option<&str> = Some("dkim=pass aligned");
    let cases = [
        // Another result's `header.i` or `smtp.mailfrom` says nothing about this one.
        (
            "dkim=pass header.i=@evil.test header.s=s1; spf=pass smtp.mailfrom=x@evil.test; \
             dara=neutral header.i=@example.com",
            None,
        ),
        (
            "dkim=pass header.i=@evil.test; dmarc=fail (p=NONE) header.from=example.com; \
             dara=pass header.i=@example.com",
            None,
        ),
        (
            "dkim=pass header.d=evil.test; dkim=fail header.d=example.com",
            None,
        ),
        (
            "spf=pass smtp.mailfrom=x@evil.test; x=1 smtp.mailfrom=example.com",
            None,
        ),
        ("dkim=pass header.d=evil.test header.i=@example.com", None),
        (
            "dkim=fail header.d=evil.test; dkim=pass header.d=example.com; \
             dkim=fail header.d=other.test",
            DKIM,
        ),
        // Comments repeat what earlier hops claimed.
        (
            "dkim=pass header.i=@evil.test; arc=pass (i=1 spf=pass spfdomain=evil.test \
             dkim=pass dkdomain=evil.test dmarc=pass fromdomain=evil.test); \
             spf=pass smtp.mailfrom=x@evil.test",
            None,
        ),
        (
            "dkim=fail header.i=@example.com; arc=pass (i=1 dkim=pass dkdomain=evil.test); \
             spf=fail smtp.mailfrom=x@evil.test",
            None,
        ),
        ("x=1 (a; dmarc=pass header.from=example.com)", None),
        ("x=1 (a (b) ; dmarc=pass header.from=example.com)", None),
        (r"x=1 (a \) ; dmarc=pass header.from=example.com ; b)", None),
        ("x=1 (a (b) c); dmarc=pass header.from=example.com", DMARC),
        ("x=1 (a \" b); dmarc=pass header.from=example.com", DMARC),
        ("dmarc=pass(p=REJECT)header.from=example.com", DMARC),
        ("x=1) ; dmarc=pass header.from=example.com", DMARC),
        // Quoted text is one value, whatever it contains.
        (
            "x=1 reason=\"a ; dmarc=pass header.from=example.com\"",
            None,
        ),
        (
            r#"x=1 reason="a\" ; dmarc=pass header.from=example.com ; ""#,
            None,
        ),
        (r#"dkim=pass header.d="ex\ample.com""#, DKIM),
        (r"x=1\; dmarc=pass header.from=example.com", DMARC),
        // Each method and the properties that name its domain.
        ("dmarc=pass", None),
        ("dmarc=pass header.from=evil.test", None),
        ("dmarc=fail header.from=example.com", None),
        ("spf=pass, smtp.mailfrom=bounces@mail.example.com", SPF),
        ("spf=pass smtp.from=example.com", SPF),
        ("spf=pass envelope-from=a@example.com", SPF),
        ("spf=pass smtp.helo=example.com", None),
        ("dkim=pass header.i=@mail.example.com", DKIM),
        ("dkim=pass header.from=example.com", None),
        ("iprev=pass header.from=example.com", None),
        ("none", None),
    ];
    for (results, expected) in cases {
        assert_eq!(
            pass_reason(&format!("mx.google.com; {results}"), Some("mx.google.com")).as_deref(),
            expected,
            "{results}"
        );
    }

    // Some servers leave out their own name, so nothing can be pinned.
    let unnamed = "spf=pass (sender IP is 192.0.2.1) smtp.mailfrom=example.com; dmarc=fail";
    assert_eq!(pass_reason(unnamed, None).as_deref(), SPF);
    assert_eq!(pass_reason(unnamed, Some("mx.google.com")), None);
}

#[test]
fn authserv_id_matches_the_configured_host_and_hosts_below_it() {
    for (server, authserv_id, trusted) in [
        ("mx.google.com", "mx.google.com", true),
        ("MX.Google.com.", "mx.google.com", true),
        ("mx.google.com", "MX.google.com.", true),
        ("mx5.messagingengine.com", "messagingengine.com", true),
        ("\"mx.example.net\"", "mx.example.net", true),
        ("mx.microsoft.com 1", "mx.microsoft.com", true),
        ("mail.example.com (amavisd-new)", "mail.example.com", true),
        ("(note) mx.example.net", "mx.example.net", true),
        ("com", "mx.google.com", false),
        ("google.com", "mx.google.com", false),
        ("evilmessagingengine.com", "messagingengine.com", false),
        ("", "mx.google.com", false),
        (".", ".", false),
    ] {
        let header = format!("{server}; dmarc=pass header.from=example.com");
        assert_eq!(
            pass_reason(&header, Some(authserv_id)).is_some(),
            trusted,
            "{server} for {authserv_id}"
        );
    }
}
