use super::super::redact::RedactedCapture;

pub(super) fn withheld(n: usize) -> String {
    format!("\n[REDACTED: {n} bytes withheld after a secret]")
}

#[test]
fn redacted_capture_cuts_at_the_span_around_an_unresolved_secret() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    let lines = format!("{}\n", "M".repeat(63)).repeat(520);

    // An unclosed private key inside a quoted value that closes later.
    let key_in_quote = format!("id MY_TOKEN=\"a secret {begin}\n{lines}\"\n");
    let mut forced = RedactedCapture::new();
    assert!(!forced.push(key_in_quote.as_bytes()));
    let n = key_in_quote.len() - 3;
    assert_eq!(
        forced.finish(false),
        format!("id [REDACTED PRIVATE KEY]{}", withheld(n))
    );
    let mut at_eof = RedactedCapture::new();
    let small = format!("id MY_TOKEN=\"a secret {begin}\nMMMM\n\"\n");
    assert!(!at_eof.push(small.as_bytes()));
    let n = small.len() - 3;
    assert_eq!(
        at_eof.finish(false),
        format!("id [REDACTED PRIVATE KEY]{}", withheld(n))
    );

    // An unclosed quoted value inside a closed private key.
    let quote_in_key = format!("id {begin}\nKEYBODY password=\"x\n{lines}{end}\n");
    let mut forced = RedactedCapture::new();
    assert!(!forced.push(quote_in_key.as_bytes()));
    let n = quote_in_key.len() - 3;
    assert_eq!(
        forced.finish(false),
        format!("id \"[REDACTED]{}", withheld(n))
    );
    let mut at_eof = RedactedCapture::new();
    let small = format!("id {begin}\nKEYBODY password=\"x\n{end}\n");
    assert!(!at_eof.push(small.as_bytes()));
    let n = small.len() - 3;
    assert_eq!(
        at_eof.finish(false),
        format!("id \"[REDACTED]{}", withheld(n))
    );
}

#[test]
fn redacted_capture_withholds_everything_after_an_unterminated_secret() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    let lines = format!("{}\n", "M".repeat(63)).repeat(520);

    // An END earlier in the same quoted value does not close the key opened after it.
    let mut early_end = RedactedCapture::new();
    let payload = format!("id MY_TOKEN=\"a {end} secret {begin}\n{lines}\"\n");
    assert!(!early_end.push(payload.as_bytes()));
    let rest = format!("{end}\nlater\n");
    assert!(!early_end.push(rest.as_bytes()));
    let n = payload.len() - 3 + rest.len();
    assert_eq!(
        early_end.finish(false),
        format!("id [REDACTED PRIVATE KEY]{}", withheld(n))
    );

    // Nothing after the flush is emitted, even once the key and the value inside it close.
    let mut closed_later = RedactedCapture::new();
    let head = format!("{begin}\nKEYBODY password=\"x\n{lines}");
    let rest = format!("\" ok\n{end}\n\"password\": \"multi word\"\n");
    assert!(!closed_later.push(head.as_bytes()));
    assert!(!closed_later.push(rest.as_bytes()));
    let out = closed_later.finish(false);
    assert!(!out.contains("multi word"), "{out}");
    let n = head.len() + rest.len();
    assert_eq!(out, format!("[REDACTED PRIVATE KEY]{}", withheld(n)));
}

#[test]
fn redacted_capture_redacts_single_word_values_and_keys_closing_after_their_header() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();

    let mut single = RedactedCapture::new();
    assert!(!single.push(b"api_key = \"abc123\" ok\n"));
    assert_eq!(single.finish(false), "api_key = \"[REDACTED]\" ok\n");

    let mut shared_dashes = RedactedCapture::new();
    let payload = format!("{begin}END PRIVATE KEY-----\nBODY\n{end}\nok\n");
    assert!(!shared_dashes.push(payload.as_bytes()));
    assert_eq!(shared_dashes.finish(false), "[REDACTED PRIVATE KEY]\nok\n");
}

#[test]
fn redacted_capture_redacts_a_quoted_value_inside_or_across_a_private_key_with_it() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();

    let mut inside = RedactedCapture::new();
    assert!(!inside.push(format!("{begin}\nKEYBODY password=\"x y\"\n{end}\nok\n").as_bytes()));
    assert_eq!(inside.finish(false), "[REDACTED PRIVATE KEY]\nok\n");

    let mut across = RedactedCapture::new();
    assert!(!across.push(format!("MY_TOKEN=\"a {begin}\nKEYBODY\" more\n{end}\nok\n").as_bytes()));
    assert_eq!(across.finish(false), "[REDACTED PRIVATE KEY]\nok\n");
}

#[test]
fn redacted_capture_withholds_the_rest_after_a_forced_flush_that_redacts() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    let token = "s".repeat(33_000);
    let x = "x".repeat(33_000);
    let cases = [
        // A token that runs on into a private key, whole or from a split BEGIN line.
        (
            format!("authorization: bearer {token}"),
            format!("sss{begin}\nBODY\n{end}\n"),
            "BODY",
        ),
        (
            format!("authorization: bearer {token}-----BEGI"),
            format!("N PRIVATE KEY-----\nBODY\n{end}\n"),
            "BODY",
        ),
        // A label whose value arrives after the flush, behind something already redacted.
        (
            format!("1.2.3.4,{x},password:"),
            " hunter2secret\n".to_owned(),
            "hunter2secret",
        ),
        (
            format!("1.2.3.4,{x},authorization:"),
            " bearer abcdefghijklmnopqrstuvwxyz\n".to_owned(),
            "abcdefghij",
        ),
    ];
    for (head, rest, secret) in cases {
        let mut cap = RedactedCapture::new();
        assert!(!cap.push(head.as_bytes()));
        assert!(!cap.push(rest.as_bytes()));
        let out = cap.finish(false);
        assert!(!out.contains(secret), "{out}");
        assert!(!out.contains(&"s".repeat(20)), "{out}");
        assert!(out.ends_with(" bytes withheld after a secret]"), "{out}");
    }

    // A redacted token is never cut at the overlap; only the text after the last whitespace,
    // which may continue, is withheld.
    let mut one_push = RedactedCapture::new();
    assert!(!one_push.push(format!("authorization: bearer {token} tail").as_bytes()));
    let out = one_push.finish(false);
    assert!(!out.contains(&"s".repeat(20)), "{out}");
    assert!(out.ends_with(&withheld(4)), "{out}");
}

#[test]
fn redacted_capture_withheld_count_stops_at_the_cap() {
    let mut cap = RedactedCapture::with_cap(40_000);
    assert!(!cap.push(format!("MY_PASSWORD='{}", "P".repeat(34_000)).as_bytes()));
    assert!(cap.push(&[b'P'; 10_000]));
    assert!(cap.push(b"more"));
    assert_eq!(
        cap.finish(true),
        format!(
            "MY_PASSWORD='[REDACTED]{}\n[output truncated]",
            withheld(40_000 - 12)
        )
    );
}
