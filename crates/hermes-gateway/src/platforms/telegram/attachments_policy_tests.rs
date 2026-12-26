// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[tokio::test]
async fn invalid_images_and_svgs_are_rejected() {
    let bot = Fixture::new(json!({})).await;
    for (id, file_path, body) in [
        (
            "fake-photo",
            "photos/fake.png",
            b"<html>not a png</html>".as_slice(),
        ),
        (
            "svg-doc",
            "documents/icon.bin",
            b"<svg onload=alert(1)/>".as_slice(),
        ),
        (
            "svg-plain",
            "documents/evil.svg",
            b"<svg onload=alert(1)/>".as_slice(),
        ),
        (
            "fake-img-doc",
            "documents/fake.png",
            b"plain text".as_slice(),
        ),
    ] {
        bot.serve_file(
            id,
            file_path,
            ResponseTemplate::new(200).set_body_bytes(body),
        )
        .await;
    }

    for (update_id, payload, kind) in [
        (1, json!({"photo": photo("fake-photo")}), "photo"),
        (
            2,
            json!({"document": {"file_id": "svg-doc", "file_name": "icon.bin", "mime_type": "IMAGE/SVG+XML; charset=utf-8"}}),
            "document",
        ),
        (
            3,
            json!({"document": {"file_id": "svg-plain", "file_name": "evil.svg", "mime_type": "text/plain"}}),
            "document",
        ),
        (
            4,
            json!({"document": {"file_id": "fake-img-doc", "file_name": "fake.png"}}),
            "document",
        ),
    ] {
        assert_eq!(
            bot.receive(message(update_id, payload)).await,
            [format!(
                "[The user sent a {kind}, but it could not be downloaded.]"
            )]
        );
    }
    assert_eq!(TELEGRAM_MEDIA_CACHE_MAX_BYTES, 536_870_912);
    assert_eq!(TELEGRAM_MEDIA_CACHE_TTL_SECS, 604_800);
    assert!(!bot.home.path().join("cache/images").exists());
    assert!(!bot.home.path().join("cache/documents").exists());
}

#[tokio::test]
async fn trailing_whitespace_cannot_hide_svg_or_fake_image_extension() {
    let bot = Fixture::new(json!({})).await;
    bot.serve_file(
        "svg-ws",
        "documents/evil.svg",
        ResponseTemplate::new(200).set_body_bytes(b"<svg onload=alert(1)/>".as_slice()),
    )
    .await;
    bot.serve_file(
        "png-ws",
        "documents/fake.png",
        ResponseTemplate::new(200).set_body_bytes(b"plain text".as_slice()),
    )
    .await;
    for (update_id, payload) in [
        (
            1,
            json!({"document": {"file_id": "svg-ws", "file_name": "evil.svg "}}),
        ),
        (
            2,
            json!({"document": {"file_id": "png-ws", "file_name": "fake.png ", "mime_type": "text/plain"}}),
        ),
    ] {
        assert_eq!(
            bot.receive(message(update_id, payload)).await,
            ["[The user sent a document, but it could not be downloaded.]"]
        );
    }
    assert!(!bot.home.path().join("cache/images").exists());
    assert!(!bot.home.path().join("cache/documents").exists());
}

#[tokio::test]
async fn unsafe_paths_and_cache_errors_fail_cleanly() {
    let mut bot = Fixture::new(json!({})).await;
    // Unsafe path from getFile fails file_url validation inside store_attachment.
    bot.serve_file("bad-path", "../secret.png", ResponseTemplate::new(200))
        .await;
    assert_eq!(
        bot.receive(message(1, json!({"photo": photo("bad-path")})))
            .await,
        ["[The user sent a photo, but it could not be downloaded.]"]
    );

    // A regular file at media_cache_dir forces MediaCache::new to error.
    let blocker = bot.home.path().join("not-a-dir");
    std::fs::write(&blocker, b"file").unwrap();
    bot.adapter.media_cache_dir = blocker;
    bot.serve_file(
        "p2",
        "photos/p2.jpg",
        ResponseTemplate::new(200).set_body_bytes(b"\xff\xd8\xff\xe0".as_slice()),
    )
    .await;
    assert_eq!(
        bot.receive(message(2, json!({"photo": photo("p2")}))).await,
        ["[The user sent a photo, but it could not be downloaded.]"]
    );

    // A regular file blocking cache/images forces cache_media_bytes to error.
    let broken_cache = bot.home.path().join("broken-cache");
    std::fs::create_dir_all(&broken_cache).unwrap();
    std::fs::write(broken_cache.join("images"), b"file").unwrap();
    bot.adapter.media_cache_dir = broken_cache;
    assert_eq!(
        bot.receive(message(3, json!({"photo": photo("p2")}))).await,
        ["[The user sent a photo, but it could not be downloaded.]"]
    );
}

#[tokio::test]
async fn muted_chat_blocks_regular_messages_but_allows_slash_commands() {
    let bot = Fixture::new(json!({})).await;
    let sender = crate::gateway::IncomingSender::human();
    let mut incoming = crate::gateway::IncomingMessage {
        platform: "telegram".into(),
        chat_id: USER.to_string(),
        user_id: USER.to_string(),
        text: "hello".into(),
        message_id: Some("99".into()),
        thread_id: None,
        is_dm: true,
    };
    assert!(
        bot.gateway
            .admits_sender_in(bot.home.path(), &incoming, sender)
            .await
    );

    let mute_key = crate::chat_mute::chat_key("telegram", &USER.to_string());
    let mute_store = crate::chat_mute::store_path(bot.home.path());
    crate::chat_mute::set_mute(&mute_store, &mute_key, Some(600.0), crate::chat_mute::now())
        .unwrap();
    assert!(
        !bot.gateway
            .admits_sender_in(bot.home.path(), &incoming, sender)
            .await
    );

    incoming.text = "/status".into();
    assert!(
        bot.gateway
            .admits_sender_in(bot.home.path(), &incoming, sender)
            .await
    );
}
