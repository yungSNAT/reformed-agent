// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::Mutex;

use async_trait::async_trait;
use hermes_config::session::SessionConfig;

use super::*;

const TEXT: &str = "Here are the charts.";
const FIRST_IMAGE: &str = "https://example.invalid/first.png";
const SECOND_IMAGE: &str = "https://example.invalid/second.png";
const LOST_REPLY: &str = "Lost reply";

/// Answers one image or file.
type Media = fn(&str) -> Result<(), GatewayError>;

/// Accepts a number of texts, then refuses the rest, or loses the reply to one that starts with
/// `LOST_REPLY`. `media` answers each image and file.
struct FakeMediaAdapter {
    calls: Mutex<Vec<String>>,
    accepted_texts: usize,
    media: Media,
}

impl FakeMediaAdapter {
    fn record(&self, kind: &str, content: &str) {
        self.calls
            .lock()
            .unwrap()
            .push(format!("{kind}: {content}"));
    }
}

#[async_trait]
impl PlatformAdapter for FakeMediaAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        Ok(())
    }

    async fn send_message(
        &self,
        _chat_id: &str,
        text: &str,
        _parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        self.record("text", text);
        let calls = self.calls.lock().unwrap();
        let texts = calls.iter().filter(|call| call.starts_with("text: "));
        if texts.count() > self.accepted_texts {
            return Err(if text.starts_with(LOST_REPLY) {
                GatewayError::SendFailed("timed out; the message may have been delivered".into())
            } else {
                GatewayError::ConnectionFailed("text refused".into())
            });
        }
        Ok(())
    }

    async fn edit_message(
        &self,
        _chat_id: &str,
        _message_id: &str,
        _text: &str,
    ) -> Result<(), GatewayError> {
        Ok(())
    }

    async fn send_file(
        &self,
        _chat_id: &str,
        file_path: &str,
        _caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        self.record("file", file_path);
        (self.media)(file_path)
    }

    async fn send_image_url(
        &self,
        _chat_id: &str,
        image_url: &str,
        _caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        self.record("image", image_url);
        (self.media)(image_url)
    }

    fn is_running(&self) -> bool {
        true
    }

    fn platform_name(&self) -> &str {
        "fake-media"
    }
}

struct Outcome {
    result: Result<(), GatewayError>,
    calls: Vec<String>,
    /// The path of the file, as the adapter is given it.
    path: String,
    logged: Vec<String>,
}

/// Send `text`, 2 images and a file.
async fn send_media(text: &str, accepted_texts: usize, media: Media) -> Outcome {
    let adapter = Arc::new(FakeMediaAdapter {
        calls: Mutex::default(),
        accepted_texts,
        media,
    });
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let gateway = Gateway::with_defaults(sessions, GatewayConfig::default());
    gateway
        .register_adapter("fake-media", adapter.clone())
        .await;
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("notes.txt");
    std::fs::write(&file, "fixture notes").unwrap();
    let message = format!(
        "{text}\n![First]({FIRST_IMAGE})\n![]({SECOND_IMAGE})\nMEDIA:\"{}\"",
        file.display()
    );

    let (logged, guard) = crate::test_support::capture_logs();
    let result = gateway
        .send_message("fake-media", "chat1", &message, None)
        .await;
    drop(guard);

    let calls = adapter.calls.lock().unwrap().clone();
    let path = std::fs::canonicalize(&file).unwrap();
    let logged = logged.lock().unwrap().clone();
    Outcome {
        result,
        calls,
        path: path.display().to_string(),
        logged,
    }
}

#[tokio::test]
async fn media_that_may_have_arrived_is_not_repeated_as_text() {
    let failures: [Media; 2] = [
        |_| {
            Err(GatewayError::SendFailed(
                "LINE send: no reply before the deadline; the message may have been delivered"
                    .into(),
            ))
        },
        |_| {
            Err(GatewayError::SendFailed(
                "LINE send: HTTP 502 Bad Gateway; 5 of 6 messages already delivered".into(),
            ))
        },
    ];
    for fail in failures {
        let Outcome {
            result,
            calls,
            path,
            logged,
        } = send_media(TEXT, usize::MAX, fail).await;
        result.expect("an error would make callers send the text again");
        let expected = [
            format!("text: {TEXT}"),
            format!("image: {FIRST_IMAGE}"),
            format!("image: {SECOND_IMAGE}"),
            format!("file: {path}"),
        ];
        assert_eq!(calls, expected, "{:?}", fail(""));
        let unconfirmed = logged.iter().filter(|m| m.contains("unconfirmed"));
        assert_eq!(unconfirmed.count(), 3, "{logged:?}");
    }
}

#[tokio::test]
async fn media_that_was_not_sent_falls_back_to_text() {
    let failures: [Media; 5] = [
        |_| {
            Err(GatewayError::SendFailed(
                "LINE send: HTTP 400 Bad Request".into(),
            ))
        },
        |_| {
            Err(GatewayError::SendFailed(
                "Matrix upload error: 522: Connection timed out".into(),
            ))
        },
        |_| Err(GatewayError::Auth("LINE send: HTTP 403 Forbidden".into())),
        |_| {
            Err(GatewayError::RateLimited {
                retry_after_secs: Some(3),
            })
        },
        |_| {
            Err(GatewayError::ConnectionFailed(
                "LINE send: connection failed".into(),
            ))
        },
    ];
    for fail in failures {
        let Outcome {
            result,
            calls,
            path,
            logged,
        } = send_media(TEXT, usize::MAX, fail).await;
        result.unwrap();
        let expected = [
            format!("text: {TEXT}"),
            format!("image: {FIRST_IMAGE}"),
            format!("text: First\n{FIRST_IMAGE}"),
            format!("image: {SECOND_IMAGE}"),
            format!("text: {SECOND_IMAGE}"),
            format!("file: {path}"),
            format!("text: [media attachment] {path}"),
        ];
        assert_eq!(calls, expected, "{:?}", fail(""));
        let fallbacks = logged.iter().filter(|m| m.contains("falling back to text"));
        assert_eq!(fallbacks.count(), 3, "{logged:?}");
    }
}

/// Refuse every image and file outright.
fn refuse(_: &str) -> Result<(), GatewayError> {
    Err(GatewayError::ConnectionFailed("media refused".into()))
}

/// Refuse every image and file outright except the first image.
fn refuse_all_but_the_first_image(content: &str) -> Result<(), GatewayError> {
    if content == FIRST_IMAGE {
        return Ok(());
    }
    refuse(content)
}

/// Leave the first image unconfirmed and refuse the other image and the file outright.
fn leave_the_first_image_unconfirmed(content: &str) -> Result<(), GatewayError> {
    if content == FIRST_IMAGE {
        return Err(GatewayError::SendFailed(
            "timed out; the message may have been delivered".into(),
        ));
    }
    refuse(content)
}

#[tokio::test]
async fn a_fallback_that_may_have_arrived_counts_as_delivered() {
    let adapter = Arc::new(FakeMediaAdapter {
        calls: Mutex::default(),
        accepted_texts: 0,
        media: refuse,
    });
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let gateway = Gateway::with_defaults(sessions, GatewayConfig::default());
    gateway
        .register_adapter("fake-media", adapter.clone())
        .await;
    let message = format!("![{LOST_REPLY}]({FIRST_IMAGE})\n![]({SECOND_IMAGE})");
    gateway
        .send_message("fake-media", "chat1", &message, None)
        .await
        .expect("an error would make callers send the first text again");
    let expected = [
        format!("image: {FIRST_IMAGE}"),
        format!("text: {LOST_REPLY}\n{FIRST_IMAGE}"),
        format!("image: {SECOND_IMAGE}"),
        format!("text: {SECOND_IMAGE}"),
    ];
    assert_eq!(*adapter.calls.lock().unwrap(), expected);
}

#[tokio::test]
async fn a_failed_fallback_does_not_hold_back_the_rest_once_anything_arrived() {
    // The leading text, the text for the first image or the first image itself arrives.
    let cases: [(&str, usize, Media, usize); 4] = [
        (TEXT, 1, refuse, 3),
        ("", 1, refuse, 2),
        ("", 0, refuse_all_but_the_first_image, 2),
        ("", 0, leave_the_first_image_unconfirmed, 2),
    ];
    for (text, accepted_texts, media, lost) in cases {
        let Outcome {
            result,
            calls,
            path,
            logged,
        } = send_media(text, accepted_texts, media).await;
        result.expect("an error would make callers send what arrived again");
        let last = [
            format!("image: {SECOND_IMAGE}"),
            format!("text: {SECOND_IMAGE}"),
            format!("file: {path}"),
            format!("text: [media attachment] {path}"),
        ];
        assert!(calls.ends_with(&last), "{calls:?}");
        let failed = logged.iter().filter(|m| m.contains("text fallback failed"));
        assert_eq!(failed.count(), lost, "{logged:?}");
    }
}

#[tokio::test]
async fn a_failed_fallback_is_an_error_while_nothing_has_arrived() {
    let Outcome { result, calls, .. } = send_media("", 0, refuse).await;
    assert_eq!(
        result.unwrap_err().to_string(),
        GatewayError::ConnectionFailed("text refused".into()).to_string()
    );
    let expected = [
        format!("image: {FIRST_IMAGE}"),
        format!("text: First\n{FIRST_IMAGE}"),
    ];
    assert_eq!(calls, expected);
}

/// The notice for a blocked attachment follows the same rule as a fallback.
#[tokio::test]
async fn a_failed_notice_about_a_blocked_attachment_is_not_an_error_after_the_text() {
    let home = tempfile::tempdir().unwrap();
    let mut message = format!("{TEXT}\nMEDIA:/etc/passwd");
    let mut expected = vec![
        format!("text: {TEXT}"),
        "text: [media attachment blocked: unsafe local file path]".to_string(),
    ];
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;

        let name = std::ffi::OsStr::from_bytes(b"notes-\xff.txt");
        let target = home.path().join(name);
        std::fs::write(&target, "fixture notes").unwrap();
        let alias = home.path().join("alias.txt");
        std::os::unix::fs::symlink(&target, &alias).unwrap();
        message += &format!("\nMEDIA:{}", alias.display());
        expected.push("text: [media attachment blocked: non-UTF-8 local file path]".to_string());
    }
    let file = home.path().join("notes.txt");
    std::fs::write(&file, "fixture notes").unwrap();
    message += &format!("\nMEDIA:{}", file.display());
    let path = std::fs::canonicalize(&file).unwrap();
    expected.push(format!("file: {}", path.display()));

    let adapter = Arc::new(FakeMediaAdapter {
        calls: Mutex::default(),
        accepted_texts: 1,
        media: |_| Ok(()),
    });
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let gateway = Gateway::with_defaults(sessions, GatewayConfig::default());
    gateway
        .register_adapter("fake-media", adapter.clone())
        .await;
    gateway
        .send_message("fake-media", "chat1", &message, None)
        .await
        .unwrap();
    assert_eq!(*adapter.calls.lock().unwrap(), expected);
}

/// Runs `command` with `answer` as the run's reply. Returns what the chat was sent and the log,
/// once there have been `expected` sends or the wait is over.
async fn run_in_background(
    command: &str,
    answer: Result<String, &'static str>,
    accepted_texts: usize,
    expected: usize,
) -> (Vec<String>, Vec<String>) {
    let adapter = Arc::new(FakeMediaAdapter {
        calls: Mutex::default(),
        accepted_texts,
        media: |_| Ok(()),
    });
    let mut dm = DmManager::with_pair_behavior();
    dm.authorize_user("user1");
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let gateway = Gateway::new(sessions, dm, GatewayConfig::default());
    gateway.register_adapter("test", adapter.clone()).await;
    gateway
        .set_message_handler(Arc::new(move |_| {
            let answer = answer.clone();
            Box::pin(async move { answer.map_err(|error| GatewayError::Platform(error.into())) })
        }))
        .await;
    let message = IncomingMessage {
        platform: "test".into(),
        chat_id: "chat1".into(),
        user_id: "user1".into(),
        text: format!("{command} draw the charts"),
        message_id: None,
        thread_id: None,
        is_dm: true,
    };

    let (logged, guard) = crate::test_support::capture_logs();
    gateway.route_message(&message).await.unwrap();
    let sent = async {
        while adapter.calls.lock().unwrap().len() < expected {
            tokio::task::yield_now().await;
        }
    };
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), sent).await;
    drop(guard);
    let calls = adapter.calls.lock().unwrap().clone();
    let logged = logged.lock().unwrap().clone();
    (calls, logged)
}

#[tokio::test]
async fn a_background_result_sends_its_images_and_files_as_a_reply_does() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("notes.txt");
    std::fs::write(&file, "fixture notes").unwrap();
    let media = [
        format!("image: {FIRST_IMAGE}"),
        format!("file: {}", std::fs::canonicalize(&file).unwrap().display()),
    ];
    let answer = format!(
        "{TEXT}\n![First]({FIRST_IMAGE})\nMEDIA:\"{}\"",
        file.display()
    );
    for (command, heading) in [
        ("/background", "text: \u{2705} Background task bg_"),
        ("/btw", "text: \u{1f4ac} /btw result:\n"),
    ] {
        let (calls, _) = run_in_background(command, Ok(answer.clone()), usize::MAX, 4).await;
        assert!(calls[1].starts_with(heading), "{calls:?}");
        assert!(calls[1].ends_with(&format!(":\n{TEXT}")), "{calls:?}");
        assert_eq!(calls[2..], media, "{command}");
    }
}

#[tokio::test]
async fn a_background_message_that_cannot_be_sent_is_logged() {
    for command in ["/background", "/btw"] {
        for answer in [Ok(TEXT.to_string()), Err("fixture failure")] {
            let case = format!("{command}: {answer:?}");
            // The first text says that the run has started.
            let (calls, logged) = run_in_background(command, answer, 1, 2).await;
            assert_eq!(calls.len(), 2, "{case}: {calls:?}");
            let warned = logged.iter().any(|line| line.contains("was not sent"));
            assert!(warned, "{case}: {logged:?}");
        }
    }
}
