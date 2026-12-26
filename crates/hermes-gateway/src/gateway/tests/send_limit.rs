// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use crate::platforms::send_limit::SEND_LIMIT;
use hermes_core::errors::SendErrorKind;
use tokio::time::{timeout, Instant};

/// Locks itself for each send and never answers the `silent` kinds: text, image or file.
struct SilentAdapter {
    silent: &'static [&'static str],
    calls: Mutex<Vec<&'static str>>,
    lock: tokio::sync::Mutex<()>,
}

impl SilentAdapter {
    async fn answer(&self, kind: &'static str) -> Result<(), GatewayError> {
        self.calls.lock().unwrap().push(kind);
        let _locked = self.lock.lock().await;
        if self.silent.contains(&kind) {
            std::future::pending::<()>().await;
        }
        Ok(())
    }
}

#[async_trait]
impl PlatformAdapter for SilentAdapter {
    async fn start(&self) -> Result<(), GatewayError> {
        Ok(())
    }

    async fn stop(&self) -> Result<(), GatewayError> {
        Ok(())
    }

    async fn send_message(
        &self,
        _chat_id: &str,
        _text: &str,
        _parse_mode: Option<ParseMode>,
    ) -> Result<(), GatewayError> {
        self.answer("text").await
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
        _file_path: &str,
        _caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        self.answer("file").await
    }

    async fn send_image_url(
        &self,
        _chat_id: &str,
        _image_url: &str,
        _caption: Option<&str>,
    ) -> Result<(), GatewayError> {
        self.answer("image").await
    }

    fn is_running(&self) -> bool {
        true
    }

    fn platform_name(&self) -> &str {
        "silent"
    }
}

async fn register(
    gateway: &Gateway,
    name: &str,
    silent: &'static [&'static str],
) -> Arc<SilentAdapter> {
    let adapter = Arc::new(SilentAdapter {
        silent,
        calls: Mutex::default(),
        lock: tokio::sync::Mutex::default(),
    });
    gateway.register_adapter(name, adapter.clone()).await;
    adapter
}

fn new_gateway() -> Gateway {
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    Gateway::with_defaults(sessions, GatewayConfig::default())
}

fn note(home: &tempfile::TempDir) -> String {
    let file = home.path().join("notes.txt");
    std::fs::write(&file, "fixture notes").unwrap();
    file.to_str().unwrap().to_string()
}

#[tokio::test(start_paused = true)]
async fn a_send_that_is_never_answered_ends_as_possibly_delivered() {
    let home = tempfile::tempdir().unwrap();
    let file = note(&home);
    for (call, kind) in [("message", "text"), ("status", "text"), ("file", "file")] {
        let gateway = new_gateway();
        let adapter = register(&gateway, "silent", &["text", "file"]).await;
        let start = Instant::now();
        let send = async {
            match call {
                "message" => gateway.send_message("silent", "chat1", "Hello", None).await,
                "status" => {
                    gateway
                        .send_or_update_status("silent", "chat1", "key", "Hello", None)
                        .await
                }
                _ => gateway.send_file("silent", "chat1", &file, None).await,
            }
        };
        let sent = timeout(SEND_LIMIT * 2, send).await;
        let error = sent.expect("the send has a limit").unwrap_err();
        assert_eq!(start.elapsed().as_secs(), SEND_LIMIT.as_secs(), "{call}");
        assert!(may_have_arrived(&error), "{call}: {error}");
        assert_eq!(error.send_error_kind(), SendErrorKind::Unknown, "{call}");
        assert_eq!(*adapter.calls.lock().unwrap(), [kind]);
        assert!(adapter.lock.try_lock().is_ok(), "{call} left a lock held");
    }
}

#[tokio::test(start_paused = true)]
async fn media_that_is_never_answered_is_not_repeated_as_text() {
    let home = tempfile::tempdir().unwrap();
    let gateway = new_gateway();
    let adapter = register(&gateway, "silent", &["image", "file"]).await;
    let text = format!(
        "Charts\n![](https://example.invalid/chart.png)\nMEDIA:\"{}\"",
        note(&home)
    );
    let send = gateway.send_message("silent", "chat1", &text, None);
    let sent = timeout(SEND_LIMIT * 3, send).await;
    sent.expect("each send has a limit")
        .expect("an error would make callers send the text again");
    assert_eq!(*adapter.calls.lock().unwrap(), ["text", "image", "file"]);
}

#[tokio::test(start_paused = true)]
async fn one_silent_platform_does_not_hold_up_another() {
    let gateway = new_gateway();
    register(&gateway, "silent", &["text"]).await;
    let healthy = register(&gateway, "healthy", &[]).await;
    let start = Instant::now();
    let stuck = gateway.send_message("silent", "chat1", "Hello", None);
    let others = async {
        tokio::task::yield_now().await;
        for _ in 0..2 {
            let sent = gateway
                .send_message("healthy", "chat1", "Hello", None)
                .await;
            sent.unwrap();
        }
        start.elapsed()
    };
    let both = async { tokio::join!(stuck, others) };
    let ended = timeout(SEND_LIMIT * 2, both).await;
    let (stuck, waited) = ended.expect("the send has a limit");
    stuck.unwrap_err();
    assert_eq!(waited.as_secs(), 0);
    assert_eq!(*healthy.calls.lock().unwrap(), ["text", "text"]);
}
