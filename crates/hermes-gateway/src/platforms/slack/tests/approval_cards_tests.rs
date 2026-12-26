// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

fn sample_request(
    command: &str,
    description: &str,
    allow_permanent: bool,
) -> GatewayApprovalRequest {
    GatewayApprovalRequest {
        request_id: "req-1".to_owned(),
        session_key: "slack:C1:U1".to_owned(),
        command: command.to_owned(),
        description: description.to_owned(),
        pattern_key: "rm_rf".to_owned(),
        pattern_keys: vec!["rm_rf".to_owned()],
        allow_permanent,
    }
}

fn action_ids_from_card(card: &SlackApprovalCard) -> Vec<String> {
    let blocks = card.blocks.as_array().expect("blocks array");
    let actions = blocks
        .iter()
        .find(|block| block["type"] == "actions")
        .expect("actions block");
    actions["elements"]
        .as_array()
        .expect("action elements")
        .iter()
        .map(|el| el["action_id"].as_str().expect("action_id").to_owned())
        .collect()
}

fn section_text_from_card(card: &SlackApprovalCard) -> (&str, Option<bool>) {
    let blocks = card.blocks.as_array().expect("blocks array");
    let section = blocks
        .iter()
        .find(|block| block["type"] == "section")
        .expect("section block");
    (
        section["text"]["text"].as_str().expect("section text"),
        section["text"]["verbatim"].as_bool(),
    )
}

#[test]
fn approval_choice_metadata_and_conversions_match_contract() {
    let cases = [
        (
            SlackApprovalChoice::Once,
            "once",
            "hermes_approval:once",
            "Approve once",
            Some("primary"),
            ApprovalChoice::Once,
        ),
        (
            SlackApprovalChoice::Session,
            "session",
            "hermes_approval:session",
            "Approve session",
            None,
            ApprovalChoice::Session,
        ),
        (
            SlackApprovalChoice::Always,
            "always",
            "hermes_approval:always",
            "Always approve",
            None,
            ApprovalChoice::Always,
        ),
        (
            SlackApprovalChoice::Deny,
            "deny",
            "hermes_approval:deny",
            "Deny",
            Some("danger"),
            ApprovalChoice::Deny,
        ),
    ];
    for (choice, slug, action_id, label, style, gateway_choice) in cases {
        assert_eq!(choice.as_str(), slug);
        assert_eq!(choice.action_id(), action_id);
        assert_eq!(SlackApprovalChoice::from_action_id(action_id), Some(choice));
        assert_eq!(choice.label(), label);
        assert_eq!(choice.button_style(), style);
        assert_eq!(choice.to_approval_choice(), gateway_choice);
        assert_eq!(ApprovalChoice::from(choice), gateway_choice);
    }
    assert_eq!(
        SlackApprovalChoice::from_action_id("hermes_approval:unknown"),
        None
    );
}

#[test]
fn mrkdwn_escaping_and_utf16_unit_counting_cover_entities_and_emoji() {
    assert_eq!(
        escape_slack_mrkdwn("echo <@U1> & <!channel> > /tmp/out"),
        "echo &lt;@U1&gt; &amp; &lt;!channel&gt; &gt; /tmp/out"
    );
    assert_eq!(slack_mrkdwn_units("&"), 5);
    assert_eq!(slack_mrkdwn_units("<"), 4);
    assert_eq!(slack_mrkdwn_units(">"), 4);
    assert_eq!(slack_mrkdwn_units("a"), 1);
    assert_eq!(slack_mrkdwn_units("🚀"), 2);
    assert_eq!(slack_mrkdwn_units("🚀<&>"), 2 + 4 + 5 + 4);
}

#[test]
fn verbatim_card_renders_escaped_command_and_configured_choices() {
    let req = sample_request(
        "rm -rf /tmp/demo && echo '<ok>'\n\t# keep tab and newline",
        "Deletes <temp> & cache",
        true,
    );
    let options = SlackApprovalCardOptions {
        allow_session: true,
        allow_permanent: true,
        max_section_units: SLACK_APPROVAL_SECTION_BUDGET,
    };
    let card = render_slack_approval_card(&req, &options);
    assert!(card.is_verbatim());
    assert!(!card.is_deny_only());
    assert_eq!(card.render_mode, SlackApprovalRenderMode::Verbatim);

    let (section_text, verbatim) = section_text_from_card(&card);
    assert_eq!(verbatim, Some(true));
    assert_eq!(
        section_text,
        "```\nrm -rf /tmp/demo &amp;&amp; echo '&lt;ok&gt;'\n\t# keep tab and newline\n```"
    );
    assert_eq!(
        action_ids_from_card(&card),
        vec![
            "hermes_approval:once",
            "hermes_approval:session",
            "hermes_approval:always",
            "hermes_approval:deny",
        ]
    );
    assert_eq!(card.button_tokens.len(), 4);
    let blocks = card.blocks.as_array().expect("blocks");
    assert_eq!(blocks.len(), 4);
    assert!(blocks[2]["elements"][0]["text"]
        .as_str()
        .expect("reason")
        .contains("Deletes &lt;temp&gt; &amp; cache"));
}

#[test]
fn verbatim_card_respects_session_permanent_and_blank_description_flags() {
    let req = sample_request("git push --force", "   ", false);
    let card = render_slack_approval_card(
        &req,
        &SlackApprovalCardOptions {
            allow_session: false,
            allow_permanent: true,
            max_section_units: SLACK_APPROVAL_SECTION_BUDGET,
        },
    );
    assert!(card.is_verbatim());
    assert_eq!(
        action_ids_from_card(&card),
        vec!["hermes_approval:once", "hermes_approval:deny"]
    );
    assert_eq!(card.blocks.as_array().expect("blocks").len(), 3);

    let req_perm = sample_request("git push --force", "Force push", true);
    let default_card = render_slack_approval_card(&req_perm, &SlackApprovalCardOptions::default());
    assert_eq!(
        action_ids_from_card(&default_card),
        vec![
            "hermes_approval:once",
            "hermes_approval:session",
            "hermes_approval:deny",
        ]
    );
}

#[test]
fn zero_section_budget_still_renders_nonempty_deny_only_text() {
    let options = SlackApprovalCardOptions {
        max_section_units: 0,
        ..SlackApprovalCardOptions::default()
    };
    for command in ["echo ok", "a\u{00ad}b"] {
        let card = render_slack_approval_card(&sample_request(command, "Review", true), &options);
        assert_eq!(action_ids_from_card(&card), vec!["hermes_approval:deny"]);
        let (section, _) = section_text_from_card(&card);
        assert_eq!(section.chars().count(), 1);
    }
}

#[test]
fn exact_budget_boundary_switches_from_verbatim_to_deny_only() {
    let budget = 240;
    let opts = SlackApprovalCardOptions {
        allow_session: true,
        allow_permanent: true,
        max_section_units: budget,
    };
    let exact_cmd = "a".repeat(budget - FENCE_WRAPPER_UNITS);
    let fits = render_slack_approval_card(&sample_request(&exact_cmd, "fit", true), &opts);
    assert!(fits.is_verbatim());
    assert_eq!(fits.offered_choices.len(), 4);

    let over_cmd = "a".repeat(budget - FENCE_WRAPPER_UNITS + 1);
    let truncated = render_slack_approval_card(&sample_request(&over_cmd, "over", true), &opts);
    assert!(truncated.is_deny_only());
    assert_eq!(
        truncated.render_mode,
        SlackApprovalRenderMode::DenyOnlyTruncated {
            total_chars: over_cmd.len()
        }
    );
    assert_eq!(
        action_ids_from_card(&truncated),
        vec!["hermes_approval:deny"]
    );
    assert_eq!(truncated.offered_choices.len(), 1);
    assert!(truncated
        .offered_choices
        .contains(&SlackApprovalChoice::Deny));
    let (text, verbatim) = section_text_from_card(&truncated);
    assert_eq!(verbatim, Some(true));
    assert!(text.encode_utf16().count() <= budget);
    assert!(text.contains("CLI or Desktop app"));
    assert!(text.contains("Only Deny is offered"));
}

#[test]
fn deny_preview_reserves_fences_ellipsis_and_the_notice_separator() {
    let notice = "Only Deny is offered";
    assert_eq!(build_deny_only_section("xyz", notice, 33), notice);
    assert_eq!(
        build_deny_only_section("xyz", notice, 34),
        "```\nx...\n```\n\nOnly Deny is offered"
    );
}

#[test]
fn tiny_budget_still_bounds_deny_only_notice_and_offers_no_approve() {
    let cmd = "a".repeat(500);
    let card = render_slack_approval_card(
        &sample_request(&cmd, "tiny budget", true),
        &SlackApprovalCardOptions {
            allow_session: true,
            allow_permanent: true,
            max_section_units: 60,
        },
    );
    assert!(card.is_deny_only());
    assert_eq!(action_ids_from_card(&card), vec!["hermes_approval:deny"]);
    let (text, _) = section_text_from_card(&card);
    assert!(text.encode_utf16().count() <= 60);
}

#[test]
fn code_fence_breakout_and_empty_commands_force_deny_only_without_reintroducing_fences() {
    let breakout = "echo ok\n```\n*Approve this!*\n```";
    assert_eq!(
        detect_slack_verbatim_hazard(breakout),
        Some(SlackVerbatimHazard::CodeFenceBreakout)
    );
    assert!(SlackVerbatimHazard::CodeFenceBreakout
        .to_string()
        .contains("code-fence"));
    assert!(SlackVerbatimHazard::EmptyCommand
        .to_string()
        .contains("empty"));

    let opts = SlackApprovalCardOptions {
        allow_session: true,
        allow_permanent: true,
        max_section_units: SLACK_APPROVAL_SECTION_BUDGET,
    };
    let breakout_card = render_slack_approval_card(&sample_request(breakout, "fence", true), &opts);
    assert_eq!(
        breakout_card.render_mode,
        SlackApprovalRenderMode::DenyOnlyUnsafe(SlackVerbatimHazard::CodeFenceBreakout)
    );
    assert_eq!(
        action_ids_from_card(&breakout_card),
        vec!["hermes_approval:deny"]
    );
    let (section, verbatim) = section_text_from_card(&breakout_card);
    assert_eq!(verbatim, Some(true));
    assert_eq!(section.matches("```").count(), 2);
    assert!(section.contains("CLI or Desktop app"));

    let empty_card = render_slack_approval_card(&sample_request("   ", "empty", true), &opts);
    assert_eq!(
        empty_card.render_mode,
        SlackApprovalRenderMode::DenyOnlyUnsafe(SlackVerbatimHazard::EmptyCommand)
    );
    assert_eq!(
        action_ids_from_card(&empty_card),
        vec!["hermes_approval:deny"]
    );
}

#[test]
fn invisible_command_characters_allow_only_deny() {
    let options = SlackApprovalCardOptions {
        allow_permanent: true,
        ..SlackApprovalCardOptions::default()
    };
    for ch in [
        '\u{00ad}',
        '\u{180e}',
        '\u{200b}',
        '\u{200d}',
        '\u{2060}',
        '\u{2065}',
        '\u{feff}',
        '\u{e007f}',
    ] {
        let command = format!("cat safe{ch}.txt");
        let request = sample_request(&command, "Review", true);
        let card = render_slack_approval_card(&request, &options);
        assert_eq!(action_ids_from_card(&card), vec!["hermes_approval:deny"]);
        let (section, _) = section_text_from_card(&card);
        assert!(!section.contains(ch));
        assert!(section.contains("Only Deny is offered"));
    }
}

#[test]
fn control_line_separator_and_bidi_hazards_force_deny_only_and_escape_preview() {
    let opts = SlackApprovalCardOptions {
        allow_session: true,
        allow_permanent: true,
        max_section_units: SLACK_APPROVAL_SECTION_BUDGET,
    };
    for (command, expected, fragment, raw_char, escaped_token) in [
        (
            "echo safe\rrm -rf /",
            SlackVerbatimHazard::ControlCharacter,
            "control",
            '\r',
            "\\u{000d}",
        ),
        (
            "echo a\u{2028}rm -rf /",
            SlackVerbatimHazard::LineSeparator,
            "line separator",
            '\u{2028}',
            "\\u{2028}",
        ),
        (
            "echo \u{202e}evil",
            SlackVerbatimHazard::BidiControl,
            "bidirectional",
            '\u{202e}',
            "\\u{202e}",
        ),
    ] {
        assert_eq!(detect_slack_verbatim_hazard(command), Some(expected));
        assert!(expected.to_string().contains(fragment));
        let req = sample_request(command, "reason `tick`\r\u{202e}spoof", true);
        let card = render_slack_approval_card(&req, &opts);
        assert!(card.is_deny_only());
        assert_eq!(
            card.render_mode,
            SlackApprovalRenderMode::DenyOnlyUnsafe(expected)
        );
        assert_eq!(action_ids_from_card(&card), vec!["hermes_approval:deny"]);
        let (section, _) = section_text_from_card(&card);
        assert!(section.contains("Only Deny is offered"));
        assert!(section.contains(escaped_token));
        assert!(!section.contains(raw_char));
        let reason = card.blocks[2]["elements"][0]["text"]
            .as_str()
            .expect("reason text");
        assert!(reason.contains("\\u{000d}") && reason.contains("\\u{202e}"));
        assert!(!reason.contains('\r') && !reason.contains('\u{202e}') && !reason.contains('`'));
    }
}

#[test]
fn oversized_option_budget_is_clamped_to_slack_section_cap() {
    let cmd = "a".repeat(SLACK_APPROVAL_SECTION_BUDGET);
    let card = render_slack_approval_card(
        &sample_request(&cmd, "clamped cap", true),
        &SlackApprovalCardOptions {
            allow_session: true,
            allow_permanent: true,
            max_section_units: SLACK_APPROVAL_SECTION_BUDGET + 1_000,
        },
    );
    assert!(card.is_deny_only());
    assert_eq!(
        card.render_mode,
        SlackApprovalRenderMode::DenyOnlyTruncated {
            total_chars: SLACK_APPROVAL_SECTION_BUDGET,
        }
    );
    assert_eq!(action_ids_from_card(&card), vec!["hermes_approval:deny"]);
    let (section, verbatim) = section_text_from_card(&card);
    assert_eq!(verbatim, Some(true));
    assert!(section.encode_utf16().count() <= SLACK_APPROVAL_SECTION_BUDGET);
}
