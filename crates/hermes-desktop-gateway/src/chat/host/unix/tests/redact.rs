use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWriteExt, ReadBuf};
use tokio::sync::watch;

use super::super::redact::{read_capped, utf8_floor, RedactedCapture};

struct ErrReader;

impl AsyncRead for ErrReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(std::io::Error::other("broken pipe")))
    }
}

#[tokio::test]
async fn redacted_capture_masks_secret_spanning_8kib_chunk_boundary() {
    let (mut writer, reader) = tokio::io::duplex(4096);
    let (_stop, stopped) = watch::channel(());
    let task = tokio::spawn(read_capped(Some(reader), stopped));
    let prefix = format!("{} ", "safe ".repeat(1636));
    writer.write_all(prefix.as_bytes()).await.unwrap();
    writer.write_all(b"sk-proj-abc123").await.unwrap();
    writer.write_all(b"def456ghi789jkl012 ok\n").await.unwrap();
    drop(writer);
    let out = task.await.unwrap();
    assert!(!out.contains("abc123def456"), "{out}");
    assert!(out.contains("sk-pro"), "{out}");
    assert!(!out.contains("[output truncated]"), "{out}");
}

#[tokio::test]
async fn redacted_capture_drops_partial_secret_at_read_cap_truncation() {
    let (mut writer, reader) = tokio::io::duplex(16 * 1024);
    let (_stop, stopped) = watch::channel(());
    let task = tokio::spawn(read_capped(Some(reader), stopped));
    let line = b"safe output line\n";
    let pad = ((1 << 20) - 24) / line.len();
    for _ in 0..pad {
        writer.write_all(line).await.unwrap();
    }
    let rem = ((1 << 20) - 24) - pad * line.len();
    writer.write_all(&vec![b' '; rem]).await.unwrap();
    writer
        .write_all(b"https://user:supersecret@example.com/path\n")
        .await
        .unwrap();
    drop(writer);
    let out = task.await.unwrap();
    assert!(!out.contains("supersecret"), "{out}");
    assert!(out.contains("safe output line"), "{out}");
    assert!(out.ends_with("\n[output truncated]"), "{out}");
}

#[tokio::test]
async fn redacted_capture_drops_partial_secret_at_drain_cutoff() {
    let (mut writer, reader) = tokio::io::duplex(4096);
    let (stop, stopped) = watch::channel(());
    let task = tokio::spawn(read_capped(Some(reader), stopped));
    for _ in 0..64 {
        writer.write_all(b"safe output line\n").await.unwrap();
    }
    writer.write_all(b"password=mytopsecret").await.unwrap();
    writer.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(stop);
    let out = task.await.unwrap();
    assert!(!out.contains("mytopsecret"), "{out}");
    assert!(out.contains("safe output line"), "{out}");
    assert!(out.ends_with("\n[output truncated]"), "{out}");
}

#[test]
fn redacted_capture_drops_overlap_and_unsafe_truncation_fragments() {
    let mut cap = RedactedCapture::with_cap(1000);
    assert!(cap.push(&vec![b'a'; 1100]));
    let out = cap.finish(true);
    assert!(out.starts_with(&"a".repeat(488)));
    assert!(out.ends_with("\n[output truncated]"));
    assert!(out.len() < 600);

    let mut unsafe_only = RedactedCapture::with_cap(600);
    let mut payload = b"password = ".to_vec();
    payload.extend_from_slice(&vec![b'z'; 700]);
    assert!(unsafe_only.push(&payload));
    assert_eq!(unsafe_only.finish(true), "\n[output truncated]");
}

#[tokio::test]
async fn read_capped_marks_stream_error_and_small_pem_boundaries() {
    let (_stop, stopped) = watch::channel(());
    assert_eq!(
        read_capped(Some(ErrReader), stopped).await,
        "\n[output truncated]"
    );

    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    let mut closed_pem = RedactedCapture::new();
    let pem = format!(
        "safe\n{begin}\n{}\n{end}\n{}",
        "A".repeat(4500),
        "x\n".repeat(2100)
    );
    assert!(!closed_pem.push(pem.as_bytes()));
    let out = closed_pem.finish(false);
    assert!(out.contains("[REDACTED PRIVATE KEY]"), "{out}");
    assert!(!out.contains("AAAA"), "{out}");

    let mut unclosed = RedactedCapture::new();
    let body = format!("{begin}\n{}", "secret_".repeat(100));
    assert!(!unclosed.push(body.as_bytes()));
    assert_eq!(unclosed.finish(true), "\n[output truncated]");
}

#[test]
fn redacted_capture_handles_multi_chunk_pem_crossing_32kib() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end_open = ["-----END ", "PRI"].concat();
    let end_close = "VATE KEY-----";
    let mut cap = RedactedCapture::new();
    assert!(!cap.push(format!("before {begin}\n").as_bytes()));
    for _ in 0..10 {
        assert!(!cap.push(format!("{}\n", "M".repeat(4000)).as_bytes()));
    }
    assert!(!cap.push(end_open.as_bytes()));
    assert!(!cap.push(format!("{end_close}\nafter\n").as_bytes()));
    let out = cap.finish(false);
    assert_eq!(out, "before [REDACTED PRIVATE KEY]\nafter\n");

    let mut unclosed = RedactedCapture::new();
    assert!(!unclosed.push(format!("{begin}\n{}", "K".repeat(34_000)).as_bytes()));
    let trunc = unclosed.finish(true);
    assert_eq!(trunc, "[REDACTED PRIVATE KEY]\n[output truncated]");

    let end = format!("{end_open}{end_close}");
    let mut no_ws_prefix = RedactedCapture::new();
    assert!(!no_ws_prefix.push(format!("id={begin}\n{}", "M".repeat(34_000)).as_bytes()));
    assert!(!no_ws_prefix.push(format!("\n{end}\nafter\n").as_bytes()));
    assert_eq!(
        no_ws_prefix.finish(false),
        "id=[REDACTED PRIVATE KEY]\nafter\n"
    );

    let cert_head = format!("-----BEGIN CERTIFICATE-----\n{}", "C".repeat(33_000));
    let cert_tail = "\n-----END CERTIFICATE-----\n";
    let mut cert_cap = RedactedCapture::new();
    assert!(!cert_cap.push(cert_head.as_bytes()));
    assert!(!cert_cap.push(cert_tail.as_bytes()));
    assert_eq!(cert_cap.finish(false), format!("{cert_head}{cert_tail}"));
}

#[test]
fn redacted_capture_handles_long_quoted_and_newline_credentials() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let mut quoted = RedactedCapture::new();
    let head = "=\"x\" \"token\": \"ok\" \"secret\": \"part1\\\"\npart2 ";
    assert!(!quoted.push(head.as_bytes()));
    for _ in 0..9 {
        assert!(!quoted.push(format!("{} ", "Q".repeat(4000)).as_bytes()));
    }
    assert!(!quoted.push(b"\", \"after\": 1\n"));
    let out = quoted.finish(false);
    assert!(out.contains("\"secret\": \"[REDACTED]\""), "{out}");
    assert!(out.contains("\"after\": 1"), "{out}");
    assert!(!out.contains("QQQQ"), "{out}");

    let mut mixed = RedactedCapture::new();
    assert!(!mixed.push(format!("ok MY_TOKEN=\"ab\n{begin}\n{}", "Z".repeat(700)).as_bytes()));
    assert_eq!(mixed.finish(true), "ok \n[output truncated]");

    let mut trunc_q = RedactedCapture::new();
    assert!(!trunc_q.push(format!("MY_PASSWORD='{}", "P".repeat(34_000)).as_bytes()));
    assert_eq!(
        trunc_q.finish(true),
        "MY_PASSWORD='[REDACTED]\n[output truncated]"
    );

    let mut nl_auth = RedactedCapture::new();
    let pad = "safe ".repeat(820);
    assert!(!nl_auth.push(format!("{pad}authorization:\nbearer\n").as_bytes()));
    assert!(!nl_auth.push(b"topsecret1234567890abcdef\nok\n"));
    let out = nl_auth.finish(false);
    assert!(!out.contains("topsecret123456"), "{out}");
    assert!(out.contains("topsec...cdef"), "{out}");
}

#[test]
fn redacted_capture_handles_long_unquoted_tokens_and_utf8_floor() {
    let mut cap = RedactedCapture::new();
    assert!(!cap.push(b"authorization: bearer "));
    for _ in 0..9 {
        assert!(!cap.push(&vec![b's'; 4000]));
    }
    assert!(!cap.push(&[b's'; 200]));
    assert!(!cap.push(b"\ntail\n"));
    let out = cap.finish(false);
    assert!(!out.contains(&"s".repeat(20)), "{out}");
    assert!(out.ends_with("\ntail\n"), "{out}");

    let mut plain = RedactedCapture::new();
    assert!(!plain.push(&vec![b'a'; 33_000]));
    assert_eq!(plain.finish(false).len(), 33_000);

    let pad = "x ".repeat(16_122);
    let mut assign = RedactedCapture::new();
    let line = format!("{pad}password = mysecret1234567890 {}", "z".repeat(500));
    assert!(!assign.push(line.as_bytes()));
    let out = assign.finish(false);
    assert!(!out.contains("mysecret1234567890"), "{out}");
    assert!(out.contains("[REDACTED_PASSWORD]"), "{out}");

    assert_eq!(utf8_floor("a€".as_bytes(), 2), 1);
    assert_eq!(utf8_floor(&[0x80; 6], 4), 1);
}

#[test]
fn redacted_capture_prefers_earlier_quoted_and_keeps_harmless_long_suffixes() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let mut quoted_first = RedactedCapture::new();
    let head = format!("MY_TOKEN=\"part1 part2\n{begin}\n");
    assert!(!quoted_first.push(head.as_bytes()));
    for _ in 0..9 {
        assert!(!quoted_first.push(format!("{} ", "Q".repeat(4000)).as_bytes()));
    }
    assert!(!quoted_first.push(b"\", after=ok\n"));
    let out = quoted_first.finish(false);
    assert_eq!(out, "MY_TOKEN=\"[REDACTED]\", after=ok\n");

    let mut ipv4_then_plain = RedactedCapture::new();
    let long_plain = format!("1.2.3.4 {}", "a".repeat(33_000));
    assert!(!ipv4_then_plain.push(long_plain.as_bytes()));
    assert!(!ipv4_then_plain.push(b"after_long\n"));
    let out = ipv4_then_plain.finish(false);
    assert!(out.starts_with("[REDACTED_IP] "), "{out}");
    assert!(out.ends_with("after_long\n"), "{out}");

    let mut cap = RedactedCapture::with_cap(8);
    assert!(!cap.push(b"abcdef"));
    assert!(cap.push(b"ghijk"));
    assert!(cap.push(b"extra"));
    assert_eq!(cap.finish(true), "\n[output truncated]");
}

#[test]
fn redacted_capture_protects_completed_multiline_credentials_and_truncation_tails() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();

    let mut completed_quoted = RedactedCapture::new();
    let q_payload = format!("pre MY_TOKEN=\"first\nsecond\"\n{}", "x\n".repeat(2600));
    assert!(!completed_quoted.push(q_payload.as_bytes()));
    let q_out = completed_quoted.finish(false);
    assert!(
        q_out.starts_with("pre MY_TOKEN=\"[REDACTED]\"\n"),
        "{q_out}"
    );
    assert!(!q_out.contains("second"), "{q_out}");

    let mut completed_pem = RedactedCapture::new();
    let pem_payload = format!("hdr\n{begin}\nline1\nline2\n{end}\n{}", "y\n".repeat(2600));
    assert!(!completed_pem.push(pem_payload.as_bytes()));
    let pem_out = completed_pem.finish(false);
    assert!(
        pem_out.starts_with("hdr\n[REDACTED PRIVATE KEY]\n"),
        "{pem_out}"
    );
    assert!(!pem_out.contains("line1"), "{pem_out}");
    assert!(!pem_out.contains("line2"), "{pem_out}");

    let mut merged_spans = RedactedCapture::new();
    let m_payload = format!(
        "MY_TOKEN=\"in\n{begin}\ninner\n{end}\nendq\" MY_SECRET=\"s1\ns2\"\n{}",
        "z\n".repeat(2600)
    );
    assert!(!merged_spans.push(m_payload.as_bytes()));
    let m_out = merged_spans.finish(false);
    assert!(!m_out.contains("inner"), "{m_out}");
    assert!(!m_out.contains("s2"), "{m_out}");
}

#[test]
fn redacted_capture_drops_truncation_tails_inside_protected_spans() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    let mut trunc_q = RedactedCapture::with_cap(600);
    let tq_payload = format!(
        "{},MY_TOKEN=\"secret123\"{}",
        "a".repeat(84),
        "b".repeat(520)
    );
    assert!(trunc_q.push(tq_payload.as_bytes()));
    assert_eq!(
        trunc_q.finish(true),
        format!("{},\n[output truncated]", "a".repeat(84))
    );

    let mut trunc_pem = RedactedCapture::with_cap(600);
    let tp_payload = format!(
        "{}{begin}\n{}\n{end}\n{}",
        "c".repeat(84),
        "d".repeat(30),
        "e".repeat(500)
    );
    assert!(trunc_pem.push(tp_payload.as_bytes()));
    assert_eq!(
        trunc_pem.finish(true),
        format!("{}\n[output truncated]", "c".repeat(84))
    );

    let mut completed_before_cut = RedactedCapture::with_cap(600);
    let cb_payload = format!("MY_TOKEN=\"first second\"{}", "f".repeat(580));
    assert!(completed_before_cut.push(cb_payload.as_bytes()));
    let cb_out = completed_before_cut.finish(true);
    assert!(cb_out.starts_with("MY_TOKEN=\"[REDACTED]\""), "{cb_out}");
    assert!(cb_out.ends_with("\n[output truncated]"), "{cb_out}");
    assert!(!cb_out.contains("first"), "{cb_out}");
    assert!(!cb_out.contains("second"), "{cb_out}");
}

#[test]
fn redacted_capture_forced_flush_keeps_protected_spans_whole() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    let words = format!("{}ab", "ab ".repeat(10_918));

    let mut at_start = RedactedCapture::new();
    let payload = format!("MY_TOKEN=\"{words}\"\n");
    assert_eq!(payload.len(), 32 * 1024);
    assert!(!at_start.push(payload.as_bytes()));
    assert_eq!(at_start.finish(false), "MY_TOKEN=\"[REDACTED]\"\n");

    let mut after_prefix = RedactedCapture::new();
    assert!(!after_prefix.push(format!("id;MY_TOKEN=\"{words}\"\n").as_bytes()));
    assert_eq!(after_prefix.finish(false), "id;MY_TOKEN=\"[REDACTED]\"\n");

    let lines = format!("{}\n", "M".repeat(63)).repeat(520);
    let mut pem = RedactedCapture::new();
    assert!(!pem.push(format!("{begin}\n{lines}{end}\n").as_bytes()));
    assert_eq!(pem.finish(false), "[REDACTED PRIVATE KEY]\n");

    let mut unclosed = RedactedCapture::new();
    let cert = "-----BEGIN CERTIFICATE-----\nCC";
    assert!(!unclosed.push(format!("{begin}\n{lines}{cert}").as_bytes()));
    assert_eq!(
        unclosed.finish(true),
        "[REDACTED PRIVATE KEY]\n[output truncated]"
    );
}

#[test]
fn redacted_capture_never_re_emits_a_redacted_quoted_key() {
    let mut cap = RedactedCapture::new();
    assert!(!cap.push(b"MY_TOKEN=\"first secret second\": \"another value\"\n"));
    assert_eq!(
        cap.finish(false),
        "MY_TOKEN=\"[REDACTED]\": \"[REDACTED]\"\n"
    );

    let mut skipped_key = RedactedCapture::new();
    assert!(!skipped_key.push(b"PASSWORD=\"mytoken12\": \"x y\"\n"));
    let out = skipped_key.finish(false);
    assert!(!out.contains("mytoken12"), "{out}");
    assert!(out.ends_with(": \"[REDACTED]\"\n"), "{out}");
}

#[test]
fn redacted_capture_forced_flush_redacts_a_key_inside_an_earlier_value() {
    let mut cap = RedactedCapture::new();
    let value = "x".repeat(33_000);
    assert!(!cap.push(format!("MY_TOKEN=\"a secret b\": \"{value}").as_bytes()));
    assert!(!cap.push(b"\"\n"));
    assert_eq!(
        cap.finish(false),
        "MY_TOKEN=\"[REDACTED]\": \"[REDACTED]\"\n"
    );

    let mut at_eof = RedactedCapture::new();
    assert!(!at_eof.push(b"id MY_TOKEN=\"a secret b"));
    assert_eq!(at_eof.finish(false), "id MY_TOKEN=\"[REDACTED]");
}

#[test]
fn redacted_capture_keeps_a_private_key_open_until_its_own_end_line() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    let cert = "-----BEGIN CERTIFICATE-----\nCC\n-----END CERTIFICATE-----\n";
    let lines = format!("{}\n", "M".repeat(63)).repeat(520);

    let mut forced = RedactedCapture::new();
    assert!(!forced.push(format!("{cert}{begin}\n{lines}{cert}").as_bytes()));
    assert!(!forced.push(format!("{end}\ntail\n").as_bytes()));
    assert_eq!(
        forced.finish(false),
        format!("{cert}[REDACTED PRIVATE KEY]\ntail\n")
    );

    let mut at_eof = RedactedCapture::new();
    assert!(!at_eof.push(format!("safe\n{begin}\nMMMM\n{cert}").as_bytes()));
    assert_eq!(at_eof.finish(false), "safe\n[REDACTED PRIVATE KEY]");
}

#[test]
fn redacted_capture_emits_a_completed_span_ending_at_the_forced_flush() {
    let mut cap = RedactedCapture::new();
    let payload = format!("x_auth=\"{}ab\"", "ab ".repeat(10_919));
    assert_eq!(payload.len(), 32 * 1024);
    assert!(!cap.push(payload.as_bytes()));
    // The next chunk starts without whitespace, so it survives only if the flush emitted the whole
    // span and stayed in the normal state rather than suppressing the token after it.
    assert!(!cap.push(b",after\n"));
    assert_eq!(cap.finish(false), "x_auth=\"[REDACTED]\",after\n");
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
    assert_eq!(forced.finish(false), "id [REDACTED PRIVATE KEY]");
    let mut at_eof = RedactedCapture::new();
    assert!(!at_eof.push(format!("id MY_TOKEN=\"a secret {begin}\nMMMM\n\"\n").as_bytes()));
    assert_eq!(at_eof.finish(false), "id [REDACTED PRIVATE KEY]");

    // An unclosed quoted value inside a closed private key.
    let quote_in_key = format!("id {begin}\nKEYBODY password=\"x\n{lines}{end}\n");
    let mut forced = RedactedCapture::new();
    assert!(!forced.push(quote_in_key.as_bytes()));
    assert_eq!(forced.finish(false), "id \"[REDACTED]");
    let mut at_eof = RedactedCapture::new();
    assert!(!at_eof.push(format!("id {begin}\nKEYBODY password=\"x\n{end}\n").as_bytes()));
    assert_eq!(at_eof.finish(false), "id \"[REDACTED]");
}

#[test]
fn redacted_capture_suppresses_an_open_key_from_its_own_begin_line() {
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    let lines = format!("{}\n", "M".repeat(63)).repeat(520);

    // An END earlier in the same quoted value does not close the key opened after it.
    let mut early_end = RedactedCapture::new();
    let payload = format!("id MY_TOKEN=\"a {end} secret {begin}\n{lines}\"\n");
    assert!(!early_end.push(payload.as_bytes()));
    assert_eq!(early_end.finish(false), "id [REDACTED PRIVATE KEY]");

    // A quoted value opened inside an open key stays suppressed past the key's END line.
    let mut key_then_quote = RedactedCapture::new();
    let head = format!("id {begin}\nKEYBODY password=\"x\n{lines}");
    assert!(!key_then_quote.push(head.as_bytes()));
    assert!(!key_then_quote.push(format!("{end} more secret\" tail\n").as_bytes()));
    assert_eq!(
        key_then_quote.finish(false),
        "id [REDACTED PRIVATE KEY]\" tail\n"
    );

    // So does a key opened inside an open quoted value.
    let mut quote_then_key = RedactedCapture::new();
    assert!(!quote_then_key.push(format!("id MY_TOKEN=\"a {begin}\n{lines}").as_bytes()));
    assert!(!quote_then_key.push(format!("{end} more secret\" tail\n").as_bytes()));
    assert_eq!(
        quote_then_key.finish(false),
        "id MY_TOKEN=\"[REDACTED]\" tail\n"
    );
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
fn redacted_capture_forced_flush_emits_a_redacted_tail_ending_a_span_whole() {
    let mut bearer = RedactedCapture::new();
    let token = "s".repeat(33_000);
    let payload = format!("authorization: bearer {token}9 MY_TOKEN=\"a b\"");
    assert!(!bearer.push(payload.as_bytes()));
    assert!(!bearer.push(b",next\n"));
    let out = bearer.finish(false);
    assert!(!out.contains(&"s".repeat(20)), "{out}");
    assert!(out.ends_with(" MY_TOKEN=\"[REDACTED]\",next\n"), "{out}");

    let mut glued = RedactedCapture::new();
    assert!(!glued.push(format!("{};MY_TOKEN=\"ab\"", "x".repeat(33_000)).as_bytes()));
    assert!(!glued.push(b",next\n"));
    let out = glued.finish(false);
    assert!(!out.contains("\"ab\""), "{out}");
    assert!(out.ends_with(",next\n"), "{out}");
}
