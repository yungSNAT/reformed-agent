use super::*;

fn button_custom_ids(components: &serde_json::Value) -> Vec<String> {
    components[0]["components"]
        .as_array()
        .expect("action row buttons")
        .iter()
        .filter_map(|btn| btn["custom_id"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn approval_action_tokens_labels_styles_and_choices_match_contract() {
    let cases = [
        (
            DiscordApprovalAction::AllowOnce,
            "allow_once",
            ApprovalChoice::Once,
            "Allow once",
            3u8,
        ),
        (
            DiscordApprovalAction::AllowSession,
            "allow_session",
            ApprovalChoice::Session,
            "Allow session",
            1u8,
        ),
        (
            DiscordApprovalAction::AllowAlways,
            "allow_always",
            ApprovalChoice::Always,
            "Allow always",
            2u8,
        ),
        (
            DiscordApprovalAction::Deny,
            "deny",
            ApprovalChoice::Deny,
            "Deny",
            4u8,
        ),
    ];

    for (action, token, choice, label, style) in cases {
        assert_eq!(action.as_str(), token);
        assert_eq!(DiscordApprovalAction::parse(token), Some(action));
        assert_eq!(action.to_approval_choice(), choice);
        assert_eq!(action.label(), label);
        assert_eq!(action.button_style(), style);
        assert_eq!(
            action.custom_id("abc123"),
            format!("approval:abc123:{token}")
        );
    }
    assert_eq!(DiscordApprovalAction::parse("allow_all"), None);
}

#[test]
fn parse_approval_custom_id_validates_namespace_length_and_segments() {
    assert_eq!(
        parse_discord_approval_custom_id("clarify:1:choice"),
        Ok(None)
    );

    let max_id = "a".repeat(64);
    let parsed = parse_discord_approval_custom_id(&format!("approval:{max_id}:allow_session"))
        .expect("max-length valid approval id")
        .expect("parsed id");
    assert_eq!(parsed.approval_id, max_id);
    assert_eq!(parsed.action, DiscordApprovalAction::AllowSession);

    let ok_punct = parse_discord_approval_custom_id("approval:req_1-A:allow_once")
        .expect("valid punctuation id")
        .expect("parsed");
    assert_eq!(ok_punct.action, DiscordApprovalAction::AllowOnce);

    let invalid_cases = [
        format!("approval:{}:deny", "a".repeat(65)),
        format!("approval:{}:allow_session", "a".repeat(90)),
        "approval:missing_action".to_string(),
        "approval:id:deny:extra".to_string(),
        "approval::deny".to_string(),
        "approval:bad/id:deny".to_string(),
        "approval:id:unknown".to_string(),
    ];
    for raw in invalid_cases {
        assert_eq!(
            parse_discord_approval_custom_id(&raw),
            Err(DiscordApprovalCallbackRejection::InvalidCallback),
            "expected InvalidCallback for {raw}"
        );
    }
}

#[test]
fn verbatim_card_renders_full_command_and_honors_choice_options() {
    let req_perm = approval_request("r1", "s1", "rm -rf /tmp/demo", "recursive delete", true);
    let card =
        render_discord_approval_card("id1", &req_perm, &DiscordApprovalCardOptions::default());
    assert_eq!(card.mode, DiscordApprovalCardMode::Verbatim);
    assert!(card.content.contains("Reason: recursive delete"));
    assert!(card.content.contains("```text\nrm -rf /tmp/demo\n```"));
    assert_eq!(
        button_custom_ids(&card.components),
        vec![
            "approval:id1:allow_once",
            "approval:id1:allow_session",
            "approval:id1:allow_always",
            "approval:id1:deny",
        ]
    );
    assert_eq!(card.offered_choices.len(), 4);

    let req_no_perm = approval_request("r2", "s1", "git reset --hard", "  ", false);
    let card_no_perm =
        render_discord_approval_card("id2", &req_no_perm, &DiscordApprovalCardOptions::default());
    assert_eq!(card_no_perm.mode, DiscordApprovalCardMode::Verbatim);
    assert!(!card_no_perm.content.contains("Reason:"));
    assert_eq!(
        button_custom_ids(&card_no_perm.components),
        vec![
            "approval:id2:allow_once",
            "approval:id2:allow_session",
            "approval:id2:deny",
        ]
    );

    let strict_opts = DiscordApprovalCardOptions {
        allow_session: false,
        allow_always: false,
        ..DiscordApprovalCardOptions::default()
    };
    let card_once_only = render_discord_approval_card("id3", &req_perm, &strict_opts);
    assert_eq!(
        button_custom_ids(&card_once_only.components),
        vec!["approval:id3:allow_once", "approval:id3:deny"]
    );
}

#[test]
fn verbatim_card_sanitizes_reason_newlines_control_chars_and_backticks() {
    let long_reason = format!(
        "bad\n\r\t\x07\u{202e}\u{2028}```fence``` {}",
        "r".repeat(300)
    );
    let req = approval_request("r1", "s1", "echo safe", &long_reason, false);
    let card = render_discord_approval_card("id1", &req, &DiscordApprovalCardOptions::default());

    assert_eq!(card.mode, DiscordApprovalCardMode::Verbatim);
    let reason_line = card
        .content
        .lines()
        .find(|line| line.starts_with("Reason: "))
        .expect("reason line present");
    assert!(!reason_line.contains("```"));
    assert!(!reason_line.contains('\x07'));
    assert!(!reason_line.contains('\r'));
    assert!(!reason_line.contains('\u{202e}'));
    assert!(!reason_line.contains('\u{2028}'));
    assert!(reason_line.ends_with("..."));
    assert!(discord_utf16_len(reason_line) <= 260);
}

#[test]
fn display_limit_boundary_switches_to_deny_only_at_one_unit_over() {
    let req = approval_request("r1", "s1", "echo exact-fit", "check boundary", true);
    let full = render_discord_approval_card("id1", &req, &DiscordApprovalCardOptions::default());
    let exact_units = discord_utf16_len(&full.content);

    let exact_opts = DiscordApprovalCardOptions {
        max_content_units: exact_units,
        ..DiscordApprovalCardOptions::default()
    };
    let at_limit = render_discord_approval_card("id1", &req, &exact_opts);
    assert_eq!(at_limit.mode, DiscordApprovalCardMode::Verbatim);
    assert_eq!(at_limit.offered_choices.len(), 4);

    let over_opts = DiscordApprovalCardOptions {
        max_content_units: exact_units - 1,
        ..DiscordApprovalCardOptions::default()
    };
    let over_limit = render_discord_approval_card("id1", &req, &over_opts);
    assert_eq!(
        over_limit.mode,
        DiscordApprovalCardMode::DenyOnly(DiscordApprovalDenyOnlyReason::ExceedsDisplayLimit)
    );
    assert_eq!(
        over_limit.offered_choices,
        BTreeSet::from([DiscordApprovalAction::Deny])
    );
    assert_eq!(
        button_custom_ids(&over_limit.components),
        vec!["approval:id1:deny"]
    );
    assert!(discord_utf16_len(&over_limit.content) < exact_units);
}

#[test]
fn oversized_and_emoji_commands_render_deny_only_with_bounded_preview() {
    let long_cmd = "x".repeat(2100);
    let req = approval_request("r1", "s1", &long_cmd, "long command", true);
    let card = render_discord_approval_card("id1", &req, &DiscordApprovalCardOptions::default());
    assert_eq!(
        card.mode,
        DiscordApprovalCardMode::DenyOnly(DiscordApprovalDenyOnlyReason::ExceedsDisplayLimit)
    );
    assert!(discord_utf16_len(&card.content) <= MAX_MESSAGE_LENGTH);
    assert!(card
        .content
        .contains("Command preview truncated (2100 characters"));
    assert!(card.content.contains("Approve buttons are disabled"));
    assert_eq!(
        button_custom_ids(&card.components),
        vec!["approval:id1:deny"]
    );

    let emoji_cmd = "😀".repeat(1000);
    let emoji_req = approval_request("r2", "s1", &emoji_cmd, "emoji", true);
    let emoji_card =
        render_discord_approval_card("id2", &emoji_req, &DiscordApprovalCardOptions::default());
    assert_eq!(
        emoji_card.mode,
        DiscordApprovalCardMode::DenyOnly(DiscordApprovalDenyOnlyReason::ExceedsDisplayLimit)
    );
    assert!(discord_utf16_len(&emoji_card.content) <= MAX_MESSAGE_LENGTH);
    assert_eq!(
        emoji_card.offered_choices,
        BTreeSet::from([DiscordApprovalAction::Deny])
    );
}

#[test]
fn formatting_control_bidi_and_separator_hazards_force_deny_only() {
    let hazardous_commands = [
        "echo ```\nfake heading\n```",
        "echo ``````six-ticks``````",
        "echo safe\rrm -rf /",
        "echo \x1b[31mred",
        "echo \0hidden",
        "echo \u{202e}spoofed",
        "cat report\u{2060}.txt",
        "echo \u{200b}zero-width",
        "echo \u{feff}bom",
        "echo line1\u{2028}line2",
        "echo para1\u{2029}para2",
        "   \n\t  ",
        "\x1b\u{202e}",
    ];
    for command in hazardous_commands {
        let req = approval_request("r1", "s1", command, "hazard", true);
        let card =
            render_discord_approval_card("id1", &req, &DiscordApprovalCardOptions::default());
        assert_eq!(
            card.mode,
            DiscordApprovalCardMode::DenyOnly(DiscordApprovalDenyOnlyReason::UnsafeFormatting),
            "command must downgrade to deny-only: {command:?}"
        );
        assert_eq!(
            card.offered_choices,
            BTreeSet::from([DiscordApprovalAction::Deny])
        );
        assert_eq!(
            button_custom_ids(&card.components),
            vec!["approval:id1:deny"]
        );
        assert!(card.content.contains("Approve buttons are disabled"));
        assert_eq!(card.content.matches("```").count(), 2, "{}", card.content);
        assert_no_forbidden_preview_chars(&card.content);
    }
}

fn assert_no_forbidden_preview_chars(content: &str) {
    let forbidden = [
        '\r', '\x1b', '\0', '\u{202e}', '\u{200b}', '\u{feff}', '\u{2028}', '\u{2029}',
    ];
    for ch in forbidden {
        assert!(!content.contains(ch), "preview leaked unsafe char {ch:?}");
    }
}

#[test]
fn control_only_command_renders_omitted_placeholder() {
    let blank_req = approval_request("r2", "s1", "\x1b\u{202e}", "only control", true);
    let blank_card =
        render_discord_approval_card("id2", &blank_req, &DiscordApprovalCardOptions::default());
    assert!(blank_card.content.contains("(command omitted)"));
    assert_no_forbidden_preview_chars(&blank_card.content);
}

#[test]
fn tiny_and_oversized_content_budgets_clamp_to_safe_discord_bounds() {
    let req = approval_request("r1", "s1", "echo hi", "reason", true);
    let tiny_opts = DiscordApprovalCardOptions {
        max_content_units: 48,
        ..DiscordApprovalCardOptions::default()
    };
    let tiny = render_discord_approval_card("id1", &req, &tiny_opts);
    assert_eq!(
        tiny.mode,
        DiscordApprovalCardMode::DenyOnly(DiscordApprovalDenyOnlyReason::ExceedsDisplayLimit)
    );
    assert!(discord_utf16_len(&tiny.content) <= 48);
    assert_eq!(
        tiny.offered_choices,
        BTreeSet::from([DiscordApprovalAction::Deny])
    );

    let zero_opts = DiscordApprovalCardOptions {
        max_content_units: 0,
        ..DiscordApprovalCardOptions::default()
    };
    let zero = render_discord_approval_card("id2", &req, &zero_opts);
    assert!(discord_utf16_len(&zero.content) <= 1);
    assert_eq!(
        zero.offered_choices,
        BTreeSet::from([DiscordApprovalAction::Deny])
    );

    let oversized_cmd = "z".repeat(MAX_MESSAGE_LENGTH + 50);
    let big_req = approval_request("r3", "s1", &oversized_cmd, "big", true);
    let over_opts = DiscordApprovalCardOptions {
        max_content_units: MAX_MESSAGE_LENGTH + 500,
        ..DiscordApprovalCardOptions::default()
    };
    let clamped = render_discord_approval_card("id3", &big_req, &over_opts);
    assert_eq!(
        clamped.mode,
        DiscordApprovalCardMode::DenyOnly(DiscordApprovalDenyOnlyReason::ExceedsDisplayLimit)
    );
    assert!(discord_utf16_len(&clamped.content) <= MAX_MESSAGE_LENGTH);
    assert_eq!(
        clamped.offered_choices,
        BTreeSet::from([DiscordApprovalAction::Deny])
    );
}
