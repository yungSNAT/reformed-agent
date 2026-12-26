// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[test]
fn trust_scopes_group_allowlist_for_users_and_sender_chats() {
    let group = chat(-1001, "supergroup", None, None);
    let adapter = adapter_with(&[], &["77", "@news_chan"], None);

    let group_user = msg_with(
        1,
        group.clone(),
        Some(user(77, None, None, false)),
        Some("ok"),
    );
    assert_eq!(
        classify_reply_sender_trust(&adapter, &group_user, true),
        TelegramQuoteTrust::Allowlisted
    );
    assert_eq!(
        classify_reply_sender_trust(&adapter, &group_user, false),
        TelegramQuoteTrust::UnverifiedSender
    );

    let mut post = msg_with(2, group, None, Some("Channel notice"));
    post.sender_chat = Some(chat(-2002, "channel", Some("news_chan"), Some("News")));
    assert_eq!(
        classify_reply_sender_trust(&adapter, &post, true),
        TelegramQuoteTrust::Allowlisted
    );
    assert_eq!(
        classify_reply_sender_trust(&adapter, &post, false),
        TelegramQuoteTrust::UnverifiedSender
    );

    post.sender_chat = Some(chat(-2003, "channel", Some("unlisted"), None));
    assert_eq!(
        classify_reply_sender_trust(&adapter, &post, true),
        TelegramQuoteTrust::UnverifiedSender
    );

    post.sender_chat = Some(chat(0, "channel", None, None));
    assert_eq!(
        classify_reply_sender_trust(&adapter, &post, true),
        TelegramQuoteTrust::UnknownOrHiddenSender
    );
}

#[test]
fn sender_chat_overrides_the_compatibility_user_for_trust_and_display() {
    let adapter = adapter_with(&["77", "@news"], &[], Some("OwnBot"));
    let mut post = msg_with(
        9,
        chat(-1001, "supergroup", None, None),
        Some(user(77, Some("OwnBot"), None, true)),
        Some("post"),
    );
    post.sender_chat = Some(chat(-2, "channel", Some("other"), None));
    assert_eq!(
        classify_reply_sender_trust(&adapter, &post, true),
        TelegramQuoteTrust::UnverifiedSender
    );
    assert_eq!(quoted_sender_label(&post), "@other (chat:-2)");
    post.sender_chat = Some(chat(0, "channel", Some("news"), None));
    assert_eq!(
        classify_reply_sender_trust(&adapter, &post, true),
        TelegramQuoteTrust::UnknownOrHiddenSender
    );
    assert_eq!(quoted_sender_label(&post), "unknown");
    post.from = Some(user(99, Some("not_allowed"), None, false));
    post.sender_chat = Some(chat(-3, "channel", Some("news"), None));
    assert_eq!(
        classify_reply_sender_trust(&adapter, &post, true),
        TelegramQuoteTrust::Allowlisted
    );
    assert_eq!(quoted_sender_label(&post), "@news (chat:-3)");
}
