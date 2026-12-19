//! Verbatim-or-deny-only Discord command approval cards and prompt-bound
//! component callback verification.

mod adapter_ops;
mod card;
mod store;

pub use adapter_ops::DiscordSentApprovalPrompt;
pub(super) use card::{is_invisible_or_separator_format_char, is_unsafe_command_char};
pub use card::{
    parse_discord_approval_custom_id, render_discord_approval_card, DiscordApprovalAction,
    DiscordApprovalCardMode, DiscordApprovalCardOptions, DiscordApprovalDenyOnlyReason,
    DiscordParsedApprovalCustomId, DiscordRenderedApprovalCard,
};
pub use store::{
    DiscordApprovalCallbackOutcome, DiscordApprovalCallbackRejection, DiscordApprovalPromptStore,
    DiscordOfferedApprovalPrompt, DiscordVerifiedApprovalCallback,
};
