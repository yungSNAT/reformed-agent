use super::super::redact::RedactedCapture;

pub(super) fn withheld(n: usize) -> String {
    format!("\n[REDACTED: {n} bytes withheld after an unterminated secret]")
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
fn redacted_capture_forced_flush_emits_a_redacted_tail_whole_then_drops_the_token() {
    let mut bearer = RedactedCapture::new();
    let token = "s".repeat(33_000);
    let payload = format!("authorization: bearer {token}9 MY_TOKEN=\"a b\"");
    assert!(!bearer.push(payload.as_bytes()));
    assert!(!bearer.push(b",next\n"));
    let out = bearer.finish(false);
    assert!(!out.contains(&"s".repeat(20)), "{out}");
    assert!(out.ends_with(" MY_TOKEN=\"[REDACTED]\"\n"), "{out}");

    // The next chunk's text is dropped up to whitespace, even after a closed value.
    let x = "x".repeat(33_000);
    let mut url = RedactedCapture::new();
    assert!(!url.push(format!("{x}?MY_TOKEN=\"ab\"").as_bytes()));
    assert!(!url.push(b"&signature=abcdef ok\n"));
    let out = url.finish(false);
    assert!(!out.contains("abcdef"), "{out}");
    assert!(out.ends_with("?MY_TOKEN=\"[REDACTED]\" ok\n"), "{out}");

    // A quote in the dropped text may open a value, so the rest is withheld instead.
    let mut json = RedactedCapture::new();
    assert!(!json.push(format!("{x}?MY_TOKEN=\"ab\"").as_bytes()));
    let next = b",\"password\":\"a b c\"} ok\n";
    assert!(!json.push(next));
    let out = json.finish(false);
    assert!(!out.contains("b c"), "{out}");
    assert!(out.ends_with(&withheld(next.len())), "{out}");
}
