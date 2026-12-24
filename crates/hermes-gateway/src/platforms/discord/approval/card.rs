use std::collections::BTreeSet;
use std::time::Duration;

use hermes_tools::approval::{ApprovalChoice, GatewayApprovalRequest};

use super::super::core_config::{
    discord_utf16_len, truncate_discord_utf16_units, truncate_discord_utf16_with_suffix,
};
use super::super::MAX_MESSAGE_LENGTH;
use super::store::DiscordApprovalCallbackRejection;

const DISCORD_ACTION_ROW_TYPE: u8 = 1;
const DISCORD_BUTTON_TYPE: u8 = 2;
const DISCORD_MAX_APPROVAL_REASON_UNITS: usize = 240;
const DISCORD_APPROVAL_CUSTOM_ID_PREFIX: &str = "approval";
const DISCORD_MAX_CUSTOM_ID_LEN: usize = 100;
const DISCORD_MAX_APPROVAL_ID_LEN: usize = 64;
const DEFAULT_APPROVAL_PROMPT_TTL_SECS: u64 = 300;

/// Interactive approval actions offered on a Discord approval card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiscordApprovalAction {
    AllowOnce,
    AllowSession,
    AllowAlways,
    Deny,
}

impl DiscordApprovalAction {
    /// Wire token used in Discord button `custom_id` values.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow_once",
            Self::AllowSession => "allow_session",
            Self::AllowAlways => "allow_always",
            Self::Deny => "deny",
        }
    }

    /// Parse a wire action token from a Discord approval `custom_id`.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "allow_once" => Some(Self::AllowOnce),
            "allow_session" => Some(Self::AllowSession),
            "allow_always" => Some(Self::AllowAlways),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }

    /// Convert to the gateway command-approval choice enum.
    #[must_use]
    pub const fn to_approval_choice(self) -> ApprovalChoice {
        match self {
            Self::AllowOnce => ApprovalChoice::Once,
            Self::AllowSession => ApprovalChoice::Session,
            Self::AllowAlways => ApprovalChoice::Always,
            Self::Deny => ApprovalChoice::Deny,
        }
    }

    /// Human-facing button label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AllowOnce => "Allow once",
            Self::AllowSession => "Allow session",
            Self::AllowAlways => "Allow always",
            Self::Deny => "Deny",
        }
    }

    /// Discord button style value (1 Primary, 2 Secondary, 3 Success, 4 Danger).
    #[must_use]
    pub const fn button_style(self) -> u8 {
        match self {
            Self::AllowOnce => 3,
            Self::AllowSession => 1,
            Self::AllowAlways => 2,
            Self::Deny => 4,
        }
    }

    /// Format the Discord `custom_id` for this action and approval prompt ID.
    #[must_use]
    pub fn custom_id(self, approval_id: &str) -> String {
        format!(
            "{DISCORD_APPROVAL_CUSTOM_ID_PREFIX}:{approval_id}:{}",
            self.as_str()
        )
    }
}

/// Reason a Discord approval card downgraded to deny-only mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscordApprovalDenyOnlyReason {
    /// Full verbatim command exceeded Discord's safe display limit.
    ExceedsDisplayLimit,
    /// Command was blank or contained fence-breaking / control / bidi characters.
    UnsafeFormatting,
}

/// Rendering mode chosen for a Discord approval card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscordApprovalCardMode {
    Verbatim,
    DenyOnly(DiscordApprovalDenyOnlyReason),
}

/// Options governing Discord approval card rendering and prompt lifetime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordApprovalCardOptions {
    pub allow_session: bool,
    pub allow_always: bool,
    pub max_content_units: usize,
    pub prompt_ttl: Duration,
    pub guild_id: Option<String>,
    pub authorized_actor_id: Option<String>,
}

impl Default for DiscordApprovalCardOptions {
    fn default() -> Self {
        Self {
            allow_session: true,
            allow_always: true,
            max_content_units: MAX_MESSAGE_LENGTH,
            prompt_ttl: Duration::from_secs(DEFAULT_APPROVAL_PROMPT_TTL_SECS),
            guild_id: None,
            authorized_actor_id: None,
        }
    }
}

/// Rendered Discord approval card content, buttons, and offered action set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordRenderedApprovalCard {
    pub content: String,
    pub components: serde_json::Value,
    pub offered_choices: BTreeSet<DiscordApprovalAction>,
    pub mode: DiscordApprovalCardMode,
}

/// Parsed Discord approval component `custom_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordParsedApprovalCustomId {
    pub approval_id: String,
    pub action: DiscordApprovalAction,
}

/// Parse a Discord component `custom_id`.
///
/// Returns `Ok(None)` when the `custom_id` does not belong to the approval namespace,
/// `Ok(Some(_))` when valid, and `Err(InvalidCallback)` when an approval-prefixed
/// `custom_id` is malformed.
pub fn parse_discord_approval_custom_id(
    custom_id: &str,
) -> Result<Option<DiscordParsedApprovalCustomId>, DiscordApprovalCallbackRejection> {
    let Some(rest) = custom_id.strip_prefix("approval:") else {
        return Ok(None);
    };
    if custom_id.len() > DISCORD_MAX_CUSTOM_ID_LEN {
        return Err(DiscordApprovalCallbackRejection::InvalidCallback);
    }
    let Some((approval_id, action_raw)) = rest.split_once(':') else {
        return Err(DiscordApprovalCallbackRejection::InvalidCallback);
    };
    if action_raw.contains(':') || !is_valid_approval_id(approval_id) {
        return Err(DiscordApprovalCallbackRejection::InvalidCallback);
    }
    let Some(action) = DiscordApprovalAction::parse(action_raw) else {
        return Err(DiscordApprovalCallbackRejection::InvalidCallback);
    };
    Ok(Some(DiscordParsedApprovalCustomId {
        approval_id: approval_id.to_string(),
        action,
    }))
}

fn is_valid_approval_id(approval_id: &str) -> bool {
    !approval_id.is_empty()
        && approval_id.len() <= DISCORD_MAX_APPROVAL_ID_LEN
        && approval_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(in super::super) fn is_invisible_or_separator_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00ad}'
            | '\u{034f}'
            | '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{feff}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

pub(in super::super) fn is_unsafe_command_char(ch: char) -> bool {
    (ch.is_control() && !matches!(ch, '\n' | '\t')) || is_invisible_or_separator_format_char(ch)
}

fn command_has_formatting_hazard(command: &str) -> bool {
    command.trim().is_empty()
        || command.contains("```")
        || command.chars().any(is_unsafe_command_char)
}

fn neutralize_code_fences(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut backtick_run = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            if backtick_run == 2 {
                out.push(' ');
                backtick_run = 0;
            }
            backtick_run += 1;
        } else {
            backtick_run = 0;
        }
        out.push(ch);
    }
    out
}

fn sanitize_preview_command(command: &str) -> String {
    let cleaned: String = command
        .chars()
        .filter_map(|ch| {
            if ch == '\r' {
                Some(' ')
            } else if is_unsafe_command_char(ch) {
                None
            } else {
                Some(ch)
            }
        })
        .collect();
    neutralize_code_fences(&cleaned)
}

fn sanitize_reason_text(description: &str) -> String {
    let single_line: String = description
        .chars()
        .filter_map(|ch| {
            if matches!(ch, '\r' | '\n' | '\t') {
                Some(' ')
            } else if is_unsafe_command_char(ch) {
                None
            } else {
                Some(ch)
            }
        })
        .collect();
    let collapsed = single_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let fenced_safe = neutralize_code_fences(&collapsed);
    truncate_discord_utf16_with_suffix(&fenced_safe, DISCORD_MAX_APPROVAL_REASON_UNITS, "...")
}

fn build_card_header(description: &str) -> String {
    let reason = sanitize_reason_text(description);
    if reason.is_empty() {
        "**Command approval required**\n\nCommand:\n".to_string()
    } else {
        format!("**Command approval required**\nReason: {reason}\n\nCommand:\n")
    }
}

fn deny_only_notice(reason: DiscordApprovalDenyOnlyReason, total_chars: usize) -> String {
    match reason {
        DiscordApprovalDenyOnlyReason::ExceedsDisplayLimit => format!(
            "Command preview truncated ({total_chars} characters exceeds Discord's safe display \
             limit). Approve buttons are disabled; review the full command in the CLI or Desktop \
             app before approving, or click Deny."
        ),
        DiscordApprovalDenyOnlyReason::UnsafeFormatting => {
            "Command contains formatting or control characters that cannot be shown verbatim in \
             Discord. Approve buttons are disabled; review the full command in the CLI or Desktop \
             app before approving, or click Deny."
                .to_string()
        }
    }
}

fn render_deny_only_content(
    header: &str,
    command: &str,
    reason: DiscordApprovalDenyOnlyReason,
    max_units: usize,
) -> String {
    let notice = deny_only_notice(reason, command.chars().count());
    let open = "```text\n";
    let close = "\n```\n\n";
    let fixed_units = discord_utf16_len(header)
        + discord_utf16_len(open)
        + discord_utf16_len(close)
        + discord_utf16_len(&notice);
    if max_units <= fixed_units {
        let fallback = format!("**Command approval required**\n{notice}");
        return truncate_discord_utf16_with_suffix(&fallback, max_units, "...");
    }
    let preview_budget = max_units - fixed_units;
    let sanitized = sanitize_preview_command(command);
    let preview = if sanitized.trim().is_empty() {
        truncate_discord_utf16_units("(command omitted)", preview_budget)
    } else {
        truncate_discord_utf16_with_suffix(&sanitized, preview_budget, "...")
    };
    format!("{header}{open}{preview}{close}{notice}")
}

fn verbatim_offered_choices(
    request: &GatewayApprovalRequest,
    options: &DiscordApprovalCardOptions,
) -> BTreeSet<DiscordApprovalAction> {
    let mut choices = BTreeSet::from([
        DiscordApprovalAction::AllowOnce,
        DiscordApprovalAction::Deny,
    ]);
    if options.allow_session {
        choices.insert(DiscordApprovalAction::AllowSession);
    }
    if options.allow_always && request.allow_permanent {
        choices.insert(DiscordApprovalAction::AllowAlways);
    }
    choices
}

fn build_approval_components(
    approval_id: &str,
    offered_choices: &BTreeSet<DiscordApprovalAction>,
) -> serde_json::Value {
    let buttons: Vec<serde_json::Value> = offered_choices
        .iter()
        .map(|action| {
            serde_json::json!({
                "type": DISCORD_BUTTON_TYPE,
                "style": action.button_style(),
                "label": action.label(),
                "custom_id": action.custom_id(approval_id),
            })
        })
        .collect();
    serde_json::json!([
        {
            "type": DISCORD_ACTION_ROW_TYPE,
            "components": buttons,
        }
    ])
}

/// Render an interactive Discord approval card.
///
/// Displays the full command verbatim and offers approve buttons only when the
/// redacted command contains no formatting or control hazards and fits within
/// Discord's safe display limit. Otherwise omits all approve buttons and renders
/// a deny-only card with an explicit manual-review notice.
#[must_use]
pub fn render_discord_approval_card(
    approval_id: &str,
    request: &GatewayApprovalRequest,
    options: &DiscordApprovalCardOptions,
) -> DiscordRenderedApprovalCard {
    let display = request.redacted_for_display();
    let max_units = options.max_content_units.clamp(1, MAX_MESSAGE_LENGTH);
    let header = build_card_header(&display.description);
    let has_hazard = command_has_formatting_hazard(&display.command);
    let verbatim = format!("{header}```text\n{}\n```", display.command);

    if !has_hazard && discord_utf16_len(&verbatim) <= max_units {
        let offered_choices = verbatim_offered_choices(&display, options);
        let components = build_approval_components(approval_id, &offered_choices);
        return DiscordRenderedApprovalCard {
            content: verbatim,
            components,
            offered_choices,
            mode: DiscordApprovalCardMode::Verbatim,
        };
    }

    let reason = if has_hazard {
        DiscordApprovalDenyOnlyReason::UnsafeFormatting
    } else {
        DiscordApprovalDenyOnlyReason::ExceedsDisplayLimit
    };
    let content = render_deny_only_content(&header, &display.command, reason, max_units);
    let offered_choices = BTreeSet::from([DiscordApprovalAction::Deny]);
    let components = build_approval_components(approval_id, &offered_choices);
    DiscordRenderedApprovalCard {
        content,
        components,
        offered_choices,
        mode: DiscordApprovalCardMode::DenyOnly(reason),
    }
}
