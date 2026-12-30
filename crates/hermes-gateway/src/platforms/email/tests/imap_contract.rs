// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::io::{Cursor, Read, Write};
use std::sync::{LazyLock, Mutex};

use super::*;

const USER: &str = "agent@example.invalid";
// Derived at run time so the fixture holds no fixed credential.
static PASSWORD: LazyLock<String> = LazyLock::new(|| format!("fixture-{}", std::process::id()));
static LOGIN: LazyLock<String> = LazyLock::new(|| format!("A0001 LOGIN {USER} {}\r\n", *PASSWORD));

const BODY: &str = "BODY[TEXT]<0>";
const HEADERS: &str = "BODY[HEADER.FIELDS (FROM SUBJECT AUTHENTICATION-RESULTS)]";
/// More than one read buffer, so that discarding a body takes several reads.
const CAP: usize = 10_000;

/// An IMAP server in memory: checks each command and sends its reply. It hangs up when the
/// client reads past a reply or sends a command after the last one.
struct Server<'a> {
    exchange: std::slice::Iter<'a, (String, Vec<u8>)>,
    unread: Cursor<Vec<u8>>,
}

impl Read for Server<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.unread.read(buf)
    }
}

impl Write for Server<'_> {
    fn write(&mut self, command: &[u8]) -> std::io::Result<usize> {
        let Some((expected, reply)) = self.exchange.next() else {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        };
        assert_eq!(String::from_utf8_lossy(command), *expected);
        let mut rest = Vec::new();
        self.unread.read_to_end(&mut rest)?;
        assert_eq!(
            String::from_utf8_lossy(&rest),
            "",
            "unread before {expected}"
        );
        self.unread = Cursor::new(reply.clone());
        Ok(command.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Runs `read` against the scripted server and checks that it sent every command.
fn run<'a, T>(exchange: &'a [(String, Vec<u8>)], read: impl FnOnce(&mut Server<'a>) -> T) -> T {
    let mut server = Server {
        exchange: exchange.iter(),
        unread: Cursor::new(b"* OK fixture started\r\n".to_vec()),
    };
    server.flush().unwrap();
    let result = read(&mut server);
    assert_eq!(server.exchange.next(), None);
    result
}

fn login_and_search(search: &str) -> Vec<(String, Vec<u8>)> {
    vec![
        (LOGIN.clone(), b"A0001 OK logged in\r\n".to_vec()),
        (
            "A0002 SELECT INBOX\r\n".to_owned(),
            b"* 3 EXISTS\r\nA0002 OK selected\r\n".to_vec(),
        ),
        (
            "A0003 SEARCH UNSEEN\r\n".to_owned(),
            format!("* SEARCH {search}\r\nA0003 OK search complete\r\n").into_bytes(),
        ),
    ]
}

/// Polls a mailbox where SEARCH returns these numbers and each FETCH gets the next reply. The
/// server hangs up after a reply without its closing `)` line, or when there are no more.
fn poll(
    search: &str,
    replies: &[Vec<u8>],
    policy: &EmailInboundAuthPolicy,
) -> Result<Vec<IncomingMessage>, GatewayError> {
    let mut exchange = login_and_search(search);
    let mut complete = search.split_whitespace().count() == replies.len();
    for (id, reply) in search.split_whitespace().zip(replies) {
        let tag = format!("A{:04}", exchange.len() + 1);
        let mut reply = reply.clone();
        if reply.ends_with(b")\r\n") {
            reply.extend_from_slice(format!("{tag} OK fetch complete\r\n").as_bytes());
        } else {
            complete = false;
        }
        let command = format!("{tag} FETCH {id} (BODY[TEXT]<0.{}> {HEADERS})\r\n", CAP + 1);
        exchange.push((command, reply));
    }
    if complete {
        let command = format!("A{:04} LOGOUT\r\n", exchange.len() + 1);
        exchange.push((command, Vec::new()));
    }
    run(&exchange, |server| {
        read_unseen_imap_messages_with_cap(server, USER, &PASSWORD, policy, CAP)
    })
}

/// A FETCH reply with these sections as literals, in this order.
fn fetched(sections: &[(&str, &[u8])]) -> Vec<u8> {
    let mut reply = b"* 1 FETCH (".to_vec();
    for (name, data) in sections {
        reply.extend_from_slice(format!(" {name} {{{}}}\r\n", data.len()).as_bytes());
        reply.extend_from_slice(data);
    }
    reply.extend_from_slice(b")\r\n");
    reply
}

fn headers(from: &str, subject: &str) -> String {
    let domain = domain_of(&extract_email_address(from));
    format!(
        "From: {from}\r\nSubject: {subject}\r\n\
         Authentication-Results: mx.example.invalid; dmarc=pass header.from={domain}\r\n\r\n"
    )
}

/// Authenticated mail from the allowlisted address.
fn mail(subject: &str, body: &[u8]) -> Vec<u8> {
    let headers = headers("Admin <ADMIN@example.invalid>", subject);
    fetched(&[(BODY, body), (HEADERS, headers.as_bytes())])
}

fn allowlist() -> EmailInboundAuthPolicy {
    EmailInboundAuthPolicy {
        require_authenticated_sender: true,
        authserv_id: Some("mx.example.invalid".to_owned()),
        allowed_users: vec!["admin@example.invalid".to_owned()],
        admin_users: Vec::new(),
        allow_all_users: false,
    }
}

fn allow_all() -> EmailInboundAuthPolicy {
    EmailInboundAuthPolicy {
        allow_all_users: true,
        ..allowlist()
    }
}

/// The sender and text of each message.
fn summary(messages: &[IncomingMessage]) -> Vec<(&str, &str)> {
    messages
        .iter()
        .map(|message| (message.user_id.as_str(), message.text.as_str()))
        .collect()
}

/// Runs `work` and also returns the fields of every event it logged.
fn logged<T>(work: impl FnOnce() -> T) -> (T, String) {
    use tracing::span::{Attributes, Id, Record};

    struct Logs(Arc<Mutex<String>>);
    impl tracing::Subscriber for Logs {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            event.record(
                &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                    let entry = format!("{field}={value:?}\n");
                    self.0.lock().unwrap().push_str(&entry);
                },
            );
        }
    }

    let logs = Arc::new(Mutex::new(String::new()));
    let result = tracing::subscriber::with_default(Logs(logs.clone()), || {
        tracing::callsite::rebuild_interest_cache();
        let span = tracing::debug_span!("fixture", k = tracing::field::Empty);
        span.record("k", 1);
        span.follows_from(Id::from_u64(1));
        span.in_scope(work)
    });
    let logs = logs.lock().unwrap().clone();
    (result, logs)
}

#[test]
fn imap_exchange_fetches_authenticated_unseen_mail_and_logs_out() {
    let policy = EmailInboundAuthPolicy {
        allowed_users: vec!["surveyor@example.invalid".to_owned()],
        ..allowlist()
    };
    let mut exchange = login_and_search("42");
    exchange.push((
        "A0004 FETCH 42 (BODY[TEXT]<0.16777217> BODY[HEADER.FIELDS (FROM SUBJECT AUTHENTICATION-RESULTS)])\r\n"
            .to_owned(),
        concat!(
            "* 42 FETCH (BODY[HEADER.FIELDS (FROM SUBJECT AUTHENTICATION-RESULTS)] {154}\r\n",
            "From: Surveyor <surveyor@example.invalid>\r\n",
            "Subject: Estuary survey\r\n",
            "Authentication-Results: mx.example.invalid; dmarc=pass header.from=example.invalid\r\n",
            "\r\n",
            " BODY[TEXT]<0> {19}\r\n",
            "Survey completed.\r\n",
            ")\r\n",
            "A0004 OK fetch complete\r\n",
        )
        .as_bytes()
        .to_vec(),
    ));
    exchange.push(("A0005 LOGOUT\r\n".to_owned(), Vec::new()));
    let messages = run(&exchange, |server| {
        read_unseen_imap_messages(server, USER, &PASSWORD, &policy)
    })
    .unwrap();
    assert_eq!(messages.len(), 1);
    let message = &messages[0];
    assert_eq!(message.chat_id, "surveyor@example.invalid");
    assert_eq!(message.user_id, "surveyor@example.invalid");
    assert_eq!(message.message_id.as_deref(), Some("42"));
    assert_eq!(message.text, "Survey completed.");
    assert!(message.is_dm);
}

#[test]
fn imap_login_failure_stops_polling_before_selecting_the_inbox() {
    let exchange = [(LOGIN.clone(), b"A0001 NO login rejected\r\n".to_vec())];
    let error = run(&exchange, |server| {
        read_unseen_imap_messages(server, USER, &PASSWORD, &allowlist())
    })
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("IMAP LOGIN failed: A0001 NO login rejected"));
}

#[test]
fn imap_literal_framing_blocks_tag_desync_non_utf8_drift_and_keeps_empty_bodies() {
    // Raw non-UTF-8 bytes, a fake command tag and a forged header section.
    let mut poisoned_body = vec![0xff, 0xfe, 0xff, 0xfe, b'\r', b'\n'];
    poisoned_body.extend_from_slice(
        concat!(
            "A0004 OK\r\n",
            "BODY[HEADER.FIELDS (FROM SUBJECT AUTHENTICATION-RESULTS)] {100}\r\n",
            "From: admin@example.invalid\r\n",
            "Authentication-Results: mx.example.invalid; dmarc=pass header.from=example.invalid\r\n",
        )
        .as_bytes(),
    );
    let attacker = headers("attacker@evil.invalid", "attempt");
    let admin = headers("admin@example.invalid", "Quoted empty body");
    let quoted_empty_body = format!("BODY[TEXT] \"\" {HEADERS}");

    let messages = poll(
        "1 2 3",
        &[
            fetched(&[(BODY, &poisoned_body), (HEADERS, attacker.as_bytes())]),
            mail("Subject only ping", b""),
            fetched(&[(&quoted_empty_body, admin.as_bytes())]),
        ],
        &allowlist(),
    )
    .unwrap();

    assert_eq!(
        summary(&messages),
        [
            (
                "attacker@evil.invalid",
                String::from_utf8_lossy(&poisoned_body).trim()
            ),
            ("admin@example.invalid", "Subject only ping"),
            ("admin@example.invalid", "Quoted empty body"),
        ]
    );
}

#[test]
fn email_imap_body_cannot_inject_from_or_authentication_results() {
    let body = concat!(
        "From: admin@example.invalid\r\n",
        "Authentication-Results: mx.example.invalid; dmarc=pass header.from=example.invalid\r\n",
        "BODY[HEADER.FIELDS (FROM)]\r\n",
        "From: admin@example.invalid\r\n",
        "run privileged task",
    );
    let attacker = headers("Attacker <attacker@evil.invalid>", "benign");
    let unauthenticated = "From: admin@example.invalid\r\nSubject: spoof\r\n\r\n";

    let messages = poll(
        "1 2 3 4",
        &[
            fetched(&[(HEADERS, attacker.as_bytes()), (BODY, body.as_bytes())]),
            fetched(&[(BODY, body.as_bytes()), (HEADERS, attacker.as_bytes())]),
            fetched(&[
                (HEADERS, unauthenticated.as_bytes()),
                (BODY, body.as_bytes()),
            ]),
            fetched(&[
                (BODY, body.as_bytes()),
                (HEADERS, unauthenticated.as_bytes()),
            ]),
        ],
        &allowlist(),
    )
    .unwrap();
    assert_eq!(summary(&messages), [("attacker@evil.invalid", body); 2]);
}

#[test]
fn email_imap_parser_delivers_only_senders_whose_authentication_aligns() {
    let spoofed = concat!(
        "From: Admin <admin@example.invalid>\r\n",
        "Subject: spoof\r\n",
        "Authentication-Results: mx.example.invalid; spf=fail smtp.mailfrom=evil.invalid;\r\n",
        " dkim=fail header.d=evil.invalid; dmarc=fail header.from=example.invalid\r\n",
    );
    let aligned = concat!(
        "From: Admin <ADMIN@example.invalid>\r\n",
        "Subject: hello\r\n",
        "Authentication-Results: mx.example.invalid; spf=pass\r\n",
        " smtp.mailfrom=bounces@mail.example.invalid\r\n",
    );
    let (messages, logs) = logged(|| {
        poll(
            "1 2",
            &[
                fetched(&[(HEADERS, spoofed.as_bytes()), (BODY, b"attack\r\n")]),
                fetched(&[(HEADERS, aligned.as_bytes()), (BODY, b"hello\r\n")]),
            ],
            &allowlist(),
        )
        .unwrap()
    });
    assert_eq!(summary(&messages), [("admin@example.invalid", "hello")]);
    assert_eq!(messages[0].chat_id, "admin@example.invalid");
    assert!(
        logs.contains("sender=\"admin@example.invalid\"\n"),
        "{logs}"
    );
    assert!(logs.contains("reason=\"authentication failed ("), "{logs}");
}

#[test]
fn imap_headers_are_unfolded_before_the_sender_and_subject_are_read() {
    const ADMIN: &str = "admin@example.invalid";
    const EVIL: &str = "attacker@evil.invalid";
    for (headers, expected) in [
        (
            "From: =?UTF-8?B?QWRtaW4=?=\r\n <admin@example.invalid>\r\nSubject: s\r\n",
            Some((ADMIN, "s")),
        ),
        (
            "From: \"admin@example.invalid\"\r\n\t<attacker@evil.invalid>\r\nSubject: s\r\n",
            Some((EVIL, "s")),
        ),
        (
            "From: Admin <admin@example.invalid>\r\n folded\r\nSubject: Hello \r\n world\r\n",
            Some((ADMIN, "Hello world")),
        ),
        (
            "from: admin@example.invalid\r\nSUBJECT:\r\n late\r\nX-Other: a\r\n b\r\n",
            Some((ADMIN, "late")),
        ),
        (
            " stray\r\nFrom: admin@example.invalid\r\nSubject: s\r\n",
            Some((ADMIN, "s")),
        ),
        // Only From fields that name different senders conflict.
        (
            "From: admin@example.invalid\r\nFrom: <ADMIN@example.invalid>\r\nSubject: s\r\n",
            Some((ADMIN, "s")),
        ),
        (
            "From: admin@example.invalid\r\nFrom:\r\nSubject: s\r\n",
            Some((ADMIN, "s")),
        ),
        (
            "From: admin@example.invalid\r\nFrom: attacker@evil.invalid\r\nSubject: s\r\n",
            None,
        ),
        (
            "From:\r\n attacker@evil.invalid\r\nFrom: admin@example.invalid\r\nSubject: s\r\n",
            None,
        ),
        ("Subject: s\r\n", None),
    ] {
        let reply = fetched(&[(HEADERS, headers.as_bytes()), (BODY, b"")]);
        let (messages, logs) = logged(|| poll("7", &[reply], &allow_all()).unwrap());
        assert_eq!(summary(&messages), Vec::from_iter(expected), "{headers:?}");
        for entry in ["From header missing or conflicting\n", "message_id=\"7\"\n"] {
            assert_eq!(
                logs.contains(entry),
                expected.is_none(),
                "{headers:?}: {logs}"
            );
        }
    }
}

#[test]
fn a_literal_belongs_to_the_last_section_named_before_it() {
    let admin = headers("admin@example.invalid", "s");
    let admin = admin.as_bytes();
    let forged = b"From: attacker@evil.invalid\r\n";
    let text = b"text".as_slice();
    for sections in [
        [
            (HEADERS, admin),
            ("BODY[HEADER.FIELDS (DATE)] NIL BODY[TEXT]", text),
        ],
        [
            ("body[text]<0>", text),
            (
                "body[header.fields (from subject authentication-results)]",
                admin,
            ),
        ],
    ] {
        let messages = poll("1", &[fetched(&sections)], &allowlist()).unwrap();
        assert_eq!(summary(&messages), [("admin@example.invalid", "text")]);
    }

    let unrequested = fetched(&[("ENVELOPE", forged), (BODY, text), (HEADERS, admin)]);
    let messages = poll("1", &[unrequested], &allowlist()).unwrap();
    assert_eq!(summary(&messages), [("admin@example.invalid", "text")]);
}

#[test]
fn imap_literal_length_is_read_only_from_plain_digits_at_the_end() {
    for (line, expected) in [
        ("BODY[TEXT] {12}\r\n", Some(12)),
        ("BODY[TEXT] {0}\r\n", Some(0)),
        ("BODY[TEXT] {3} {12} \t\r\n", Some(12)),
        ("BODY[TEXT] {12} x\r\n", None),
        ("BODY[TEXT] 12}\r\n", None),
        ("BODY[TEXT] {}\r\n", None),
        ("BODY[TEXT] {+5}\r\n", None),
        ("BODY[TEXT] {5x}\r\n", None),
        ("BODY[TEXT] {99999999999999999999999}\r\n", None),
    ] {
        assert_eq!(imap_literal_byte_len(line), expected, "{line:?}");
    }
}

#[test]
fn an_oversized_body_is_delivered_as_its_subject_with_a_note() {
    let note = "[The message body was left out because it is too large.]";
    let largest = [b'x'; CAP];
    let mut oversized = b"A0005 OK fake tag inside the body\r\n".to_vec();
    oversized.resize(CAP + 1, b'x');
    let spoofed = "From: admin@example.invalid\r\nSubject: spoof\r\n";

    let messages = poll(
        "1 2 3 4 5 6",
        &[
            mail("first", &largest),
            mail("Big attachment", &oversized),
            mail("", &oversized),
            fetched(&[(BODY, &oversized), (HEADERS, spoofed.as_bytes())]),
            fetched(&[(HEADERS, &oversized), (BODY, b"no sender")]),
            mail("last", b"last message"),
        ],
        &allowlist(),
    )
    .unwrap();
    let with_subject = format!("Big attachment\n\n{note}");
    let texts: Vec<&str> = messages.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            std::str::from_utf8(&largest).unwrap(),
            with_subject.as_str(),
            note,
            "last message",
        ]
    );
}

#[test]
fn a_failed_fetch_stops_the_poll_and_keeps_the_mail_read_before_it() {
    let literal = |len: usize| format!("* 2 FETCH (BODY[TEXT] {{{len}}}\r\ncut").into_bytes();
    // Everything has arrived except the closing lines.
    let mut unfinished = mail("s", b"unfinished");
    unfinished.truncate(unfinished.len() - b")\r\n".len());

    for (reply, expected) in [
        (None, "IMAP write: "),
        (Some(unfinished), "IMAP read: "),
        (Some(literal(500)), "IMAP read: "),
        (Some(literal(CAP + 1)), "IMAP read: "),
        (Some(literal(268_435_456)), "IMAP read: "),
        (
            Some(literal(268_435_457)),
            "IMAP literal size 268435457 exceeds drain cap 268435456",
        ),
    ] {
        let mut replies = Vec::from_iter(reply);
        let error = poll("8 9", &replies, &allowlist()).unwrap_err().to_string();
        assert!(error.contains(expected), "{expected}: {error}");

        replies.insert(0, mail("s", b"already read"));
        let (messages, logs) = logged(|| poll("7 8 9", &replies, &allowlist()).unwrap());
        assert_eq!(
            summary(&messages),
            [("admin@example.invalid", "already read")],
            "{expected}"
        );
        assert!(logs.contains("message_id=\"8\"\n"), "{logs}");
        assert!(logs.contains(expected), "{logs}");
    }
}

#[test]
fn a_response_line_may_be_as_long_as_the_cap_but_no_longer() {
    // "* SEARCH 1" and the line ending take 12 bytes.
    let longest = format!("1{}", " ".repeat((16 << 20) - 12));
    let messages = poll(&longest, &[mail("s", b"found")], &allowlist()).unwrap();
    assert_eq!(summary(&messages), [("admin@example.invalid", "found")]);

    let exchange = login_and_search(&format!("{longest} "));
    let mut server = Server {
        exchange: exchange.iter(),
        unread: Cursor::new(b"* OK fixture started\r\n".to_vec()),
    };
    let error = read_unseen_imap_messages(&mut server, USER, &PASSWORD, &allowlist()).unwrap_err();
    assert!(error
        .to_string()
        .contains("IMAP response line exceeds maximum allowed length"));
}
