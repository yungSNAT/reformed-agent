// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Verbatim-or-deny-only Slack Block Kit approval card rendering.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;
use std::fmt::Write as _;

use hermes_tools::approval::ApprovalChoice;
use hermes_tools::approval::GatewayApprovalRequest;
use uuid::Uuid;

use super::session_title::is_bidi_control;
use super::session_title::is_invisible_format;
use super::session_title::is_unicode_line_separator;
use super::Block;
use super::BlockElement;
use super::BlockKitMessage;
use super::ContextElement;
use super::TextObject;

/// Safe UTF-16 code-unit budget for a Slack Block Kit mrkdwn section block
/// (keeping margin below Slack's 3,000-character limit).
pub const SLACK_APPROVAL_SECTION_BUDGET: usize = 2_800;

/// Prefix shared by all Slack Block Kit approval button `action_id` values.
pub const SLACK_APPROVAL_ACTION_PREFIX: &str = "hermes_approval:";

const SLACK_APPROVAL_DESCRIPTION_BUDGET: usize = 400;
const FENCE_WRAPPER_UNITS: usize = 8; // "```\n" (4) + "\n```" (4)
const PREVIEW_ELLIPSIS: &str = "...";

/// Ordered Slack approval button choices mapped to [`ApprovalChoice`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[must_use]
pub enum SlackApprovalChoice {
    Once,
    Session,
    Always,
    Deny,
}

impl SlackApprovalChoice {
    /// Returns the stable action suffix for this choice.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Session => "session",
            Self::Always => "always",
            Self::Deny => "deny",
        }
    }

    /// Returns the Slack Block Kit `action_id` for this choice.
    #[must_use]
    pub const fn action_id(self) -> &'static str {
        match self {
            Self::Once => "hermes_approval:once",
            Self::Session => "hermes_approval:session",
            Self::Always => "hermes_approval:always",
            Self::Deny => "hermes_approval:deny",
        }
    }

    /// Parses a Slack Block Kit `action_id` into a [`SlackApprovalChoice`].
    #[must_use]
    pub fn from_action_id(action_id: &str) -> Option<Self> {
        match action_id {
            "hermes_approval:once" => Some(Self::Once),
            "hermes_approval:session" => Some(Self::Session),
            "hermes_approval:always" => Some(Self::Always),
            "hermes_approval:deny" => Some(Self::Deny),
            _ => None,
        }
    }

    /// Returns the human-readable button label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Once => "Approve once",
            Self::Session => "Approve session",
            Self::Always => "Always approve",
            Self::Deny => "Deny",
        }
    }

    /// Returns the optional Slack Block Kit button style (`"primary"` or `"danger"`).
    #[must_use]
    pub const fn button_style(self) -> Option<&'static str> {
        match self {
            Self::Once => Some("primary"),
            Self::Deny => Some("danger"),
            Self::Session | Self::Always => None,
        }
    }

    /// Converts this choice to the gateway [`ApprovalChoice`].
    #[must_use]
    pub const fn to_approval_choice(self) -> ApprovalChoice {
        match self {
            Self::Once => ApprovalChoice::Once,
            Self::Session => ApprovalChoice::Session,
            Self::Always => ApprovalChoice::Always,
            Self::Deny => ApprovalChoice::Deny,
        }
    }
}

impl From<SlackApprovalChoice> for ApprovalChoice {
    fn from(choice: SlackApprovalChoice) -> Self {
        choice.to_approval_choice()
    }
}

/// Hazard that prevents displaying a command verbatim in Slack Block Kit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum SlackVerbatimHazard {
    /// Command text is empty or whitespace-only.
    EmptyCommand,
    /// Command contains triple backticks that would break out of a Slack code fence.
    CodeFenceBreakout,
    /// Command contains unsafe control characters (other than newline or tab).
    ControlCharacter,
    /// Command contains a Unicode line or paragraph separator (`U+2028` / `U+2029`).
    LineSeparator,
    /// Command contains a Unicode bidirectional formatting or override character.
    BidiControl,
}

impl fmt::Display for SlackVerbatimHazard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::EmptyCommand => f.write_str("command text is empty"),
            Self::CodeFenceBreakout => f.write_str("triple backtick code-fence breakout hazard"),
            Self::ControlCharacter => f.write_str("unsafe control characters"),
            Self::LineSeparator => f.write_str("Unicode line separator characters"),
            Self::BidiControl => f.write_str("bidirectional control characters"),
        }
    }
}

/// Explains whether an approval card rendered the command verbatim or fell back
/// to Deny-only mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum SlackApprovalRenderMode {
    /// Full command fit verbatim inside the Block Kit text budget without hazards.
    Verbatim,
    /// Command exceeded Slack's safe Block Kit text budget, so only Deny is offered.
    DenyOnlyTruncated { total_chars: usize },
    /// Command had a formatting or spoofing hazard, so only Deny is offered.
    DenyOnlyUnsafe(SlackVerbatimHazard),
}

/// Configuration controlling which approval options and text budget a card uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlackApprovalCardOptions {
    pub allow_session: bool,
    pub allow_permanent: bool,
    pub max_section_units: usize,
}

impl Default for SlackApprovalCardOptions {
    fn default() -> Self {
        Self {
            allow_session: true,
            allow_permanent: false,
            max_section_units: SLACK_APPROVAL_SECTION_BUDGET,
        }
    }
}

/// Rendered Slack Block Kit approval card and its bound button metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct SlackApprovalCard {
    pub prompt_id: String,
    pub blocks: serde_json::Value,
    pub fallback_text: String,
    pub render_mode: SlackApprovalRenderMode,
    pub offered_choices: BTreeSet<SlackApprovalChoice>,
    pub button_tokens: BTreeMap<SlackApprovalChoice, String>,
}

impl SlackApprovalCard {
    /// Returns `true` when the card only offers Deny and omits all Approve actions.
    #[must_use]
    pub fn is_deny_only(&self) -> bool {
        !self.is_verbatim()
    }

    /// Returns `true` when the card displayed the full command verbatim.
    #[must_use]
    pub fn is_verbatim(&self) -> bool {
        matches!(self.render_mode, SlackApprovalRenderMode::Verbatim)
    }
}

/// Escapes `&`, `<`, and `>` so Slack `mrkdwn` cannot interpret angle-bracket
/// links, mentions, or broadcast directives inside literal text.
#[must_use]
pub fn escape_slack_mrkdwn(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Computes the UTF-16 code-unit length of `ch` after Slack mrkdwn escaping.
#[must_use]
fn escaped_char_units(ch: char) -> usize {
    match ch {
        '&' => 5,
        '<' | '>' => 4,
        _ => ch.len_utf16(),
    }
}

/// Computes the UTF-16 code-unit length of `text` after Slack mrkdwn escaping.
#[must_use]
pub fn slack_mrkdwn_units(text: &str) -> usize {
    text.chars().map(escaped_char_units).sum()
}

/// Detects markdown/code-fence breakout or visual spoofing hazards that prevent
/// safely rendering `command` verbatim in a Slack Block Kit code block.
#[must_use]
pub fn detect_slack_verbatim_hazard(command: &str) -> Option<SlackVerbatimHazard> {
    if command.trim().is_empty() {
        return Some(SlackVerbatimHazard::EmptyCommand);
    }
    if command.contains("```") {
        return Some(SlackVerbatimHazard::CodeFenceBreakout);
    }
    for ch in command.chars() {
        if let Some(hazard) = detect_char_hazard(ch) {
            return Some(hazard);
        }
    }
    None
}

fn detect_char_hazard(ch: char) -> Option<SlackVerbatimHazard> {
    if is_unicode_line_separator(ch) {
        return Some(SlackVerbatimHazard::LineSeparator);
    }
    if is_bidi_control(ch) {
        return Some(SlackVerbatimHazard::BidiControl);
    }
    if is_invisible_format(ch) || (ch.is_control() && !matches!(ch, '\n' | '\t')) {
        return Some(SlackVerbatimHazard::ControlCharacter);
    }
    None
}

/// Truncates `text` so its Slack-escaped UTF-16 length does not exceed `budget`.
fn prefix_within_escaped_units(text: &str, budget: usize) -> &str {
    let mut used = 0;
    for (idx, ch) in text.char_indices() {
        let next = used + escaped_char_units(ch);
        if next > budget {
            return &text[..idx];
        }
        used = next;
    }
    text
}

/// Neutralizes backtick fences and unsafe control/bidi characters for a
/// non-approvable Deny-only preview.
fn sanitize_preview_text(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    for ch in command.chars() {
        if ch == '`' {
            out.push('\'');
        } else if detect_char_hazard(ch).is_some() {
            let code = u32::from(ch);
            let _ = write!(out, "\\u{{{code:04x}}}");
        } else {
            out.push(ch);
        }
    }
    out
}

fn build_deny_only_section(command: &str, notice: &str, budget: usize) -> String {
    let escaped_notice = escape_slack_mrkdwn(notice);
    let notice_units = slack_mrkdwn_units(notice);
    let separator_units = 2; // "\n\n"
    let min_preview_overhead = FENCE_WRAPPER_UNITS + PREVIEW_ELLIPSIS.len() + separator_units;
    if notice_units + min_preview_overhead >= budget {
        let bounded = prefix_within_escaped_units(notice, budget);
        return escape_slack_mrkdwn(bounded);
    }
    let sanitized = sanitize_preview_text(command);
    if sanitized.trim().is_empty() {
        return escaped_notice;
    }
    let room = budget - notice_units - min_preview_overhead;
    let shown = prefix_within_escaped_units(&sanitized, room);
    let escaped_preview = escape_slack_mrkdwn(shown);
    format!("```\n{escaped_preview}{PREVIEW_ELLIPSIS}\n```\n\n{escaped_notice}")
}

fn determine_render_mode(command: &str, budget: usize) -> SlackApprovalRenderMode {
    if let Some(hazard) = detect_slack_verbatim_hazard(command) {
        return SlackApprovalRenderMode::DenyOnlyUnsafe(hazard);
    }
    let total_units = FENCE_WRAPPER_UNITS + slack_mrkdwn_units(command);
    if total_units <= budget {
        SlackApprovalRenderMode::Verbatim
    } else {
        SlackApprovalRenderMode::DenyOnlyTruncated {
            total_chars: command.chars().count(),
        }
    }
}

fn render_card_copy(
    command: &str,
    mode: SlackApprovalRenderMode,
    budget: usize,
) -> (&'static str, String, String) {
    match mode {
        SlackApprovalRenderMode::Verbatim => {
            let escaped = escape_slack_mrkdwn(command);
            (
                "Command approval required",
                format!("```\n{escaped}\n```"),
                "Command approval required. Review the command in Slack before approving."
                    .to_owned(),
            )
        }
        SlackApprovalRenderMode::DenyOnlyTruncated { total_chars } => {
            let notice = format!(
                "Preview shortened ({total_chars} characters) because the full command does not \
                 fit verbatim in Slack. Only Deny is offered; review the full command manually \
                 in the CLI or Desktop app."
            );
            (
                "Command approval required (Deny only)",
                build_deny_only_section(command, &notice, budget),
                "Command approval required (Deny only): review the full command manually in the \
                 CLI or Desktop app."
                    .to_owned(),
            )
        }
        SlackApprovalRenderMode::DenyOnlyUnsafe(hazard) => {
            let notice = format!(
                "Command cannot be displayed verbatim in Slack ({hazard}). Only Deny is offered; \
                 review the full command manually in the CLI or Desktop app."
            );
            (
                "Command approval required (Deny only)",
                build_deny_only_section(command, &notice, budget),
                "Command approval required (Deny only): review the full command manually in the \
                 CLI or Desktop app."
                    .to_owned(),
            )
        }
    }
}

fn collect_offered_choices(
    render_mode: SlackApprovalRenderMode,
    request: &GatewayApprovalRequest,
    options: &SlackApprovalCardOptions,
) -> Vec<SlackApprovalChoice> {
    if !matches!(render_mode, SlackApprovalRenderMode::Verbatim) {
        return vec![SlackApprovalChoice::Deny];
    }
    let mut choices = vec![SlackApprovalChoice::Once];
    if options.allow_session {
        choices.push(SlackApprovalChoice::Session);
    }
    if options.allow_permanent && request.allow_permanent {
        choices.push(SlackApprovalChoice::Always);
    }
    choices.push(SlackApprovalChoice::Deny);
    choices
}

fn build_action_buttons(
    prompt_id: &str,
    choices: &[SlackApprovalChoice],
) -> (Vec<BlockElement>, BTreeMap<SlackApprovalChoice, String>) {
    let mut elements = Vec::with_capacity(choices.len());
    let mut tokens = BTreeMap::new();
    for &choice in choices {
        let secret = Uuid::new_v4().simple().to_string();
        let value = format!("{prompt_id}:{secret}");
        tokens.insert(choice, secret);
        elements.push(BlockElement::Button {
            text: TextObject::plain(choice.label()),
            action_id: choice.action_id().to_owned(),
            value: Some(value),
            style: choice.button_style().map(str::to_owned),
        });
    }
    (elements, tokens)
}

fn sanitize_description(description: &str) -> Option<String> {
    let trimmed = description.trim();
    if trimmed.is_empty() {
        return None;
    }
    let cleaned = sanitize_preview_text(trimmed);
    let bounded = prefix_within_escaped_units(&cleaned, SLACK_APPROVAL_DESCRIPTION_BUDGET);
    Some(escape_slack_mrkdwn(bounded))
}

/// Renders a Slack Block Kit approval card for `request`.
///
/// When the full command is free of markdown/code-fence breakout and spoofing
/// hazards and fits within Slack's safe Block Kit text budget, the card shows
/// the command verbatim and offers the configured approval choices plus Deny.
/// Otherwise, the card renders Deny-only buttons with manual-review guidance.
pub fn render_slack_approval_card(
    request: &GatewayApprovalRequest,
    options: &SlackApprovalCardOptions,
) -> SlackApprovalCard {
    let budget = options
        .max_section_units
        .clamp(1, SLACK_APPROVAL_SECTION_BUDGET);
    let render_mode = determine_render_mode(&request.command, budget);
    let (header, command_section, fallback_text) =
        render_card_copy(&request.command, render_mode, budget);

    let prompt_id = Uuid::new_v4().simple().to_string();
    let choices = collect_offered_choices(render_mode, request, options);
    let offered_choices: BTreeSet<SlackApprovalChoice> = choices.iter().copied().collect();
    let (buttons, button_tokens) = build_action_buttons(&prompt_id, &choices);

    let mut message = BlockKitMessage::new()
        .add_header(header)
        .add_block(Block::section(TextObject::mrkdwn_verbatim(command_section)));
    if let Some(reason) = sanitize_description(&request.description) {
        message = message.add_context(vec![ContextElement::Mrkdwn {
            text: format!("Reason: {reason}"),
        }]);
    }
    message = message.add_actions(buttons);

    SlackApprovalCard {
        prompt_id,
        blocks: message.to_json(),
        fallback_text,
        render_mode,
        offered_choices,
        button_tokens,
    }
}

#[cfg(test)]
#[path = "tests/approval_cards_tests.rs"]
mod tests;
