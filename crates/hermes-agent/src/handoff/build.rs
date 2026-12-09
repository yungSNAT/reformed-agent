//! Deterministic portable handoff plan construction (`T3C-2`).

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::budget::{
    compute_history_budget, estimate_attachment_tokens, estimate_text_tokens, AttachmentBudgetSpec,
    AttachmentKind, HandoffBudgetInput,
};
use super::history::{render_history_entry, HandoffMessage, HistoryEntry};

/// Actionable failure modes when a portable handoff cannot be built safely.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HandoffError {
    #[error("handoff requires a non-empty session_id for scoped history retrieval")]
    EmptySessionId,
    #[error("handoff requires a non-empty new user prompt")]
    EmptyNewPrompt,
    #[error("destination provider does not support current attachment kind: {kind:?}")]
    UnsupportedAttachment { kind: AttachmentKind },
    #[error("token budget arithmetic overflowed u64")]
    BudgetOverflow,
    #[error(
        "mandatory prompt/system/output/margin tokens ({required}) exceed destination context window ({available}); reduce prompt/attachments or choose a larger model"
    )]
    MandatoryContentExceedsContext { required: u64, available: u64 },
    #[error(
        "mandatory original objective ({objective_tokens} tokens) does not fit within remaining history budget ({history_budget} tokens)"
    )]
    ObjectiveExceedsHistoryBudget {
        objective_tokens: u64,
        history_budget: u64,
    },
}

/// Session-scoped retrieval pointer emitted when older history units are omitted.
/// Retrieval must independently enforce session ownership and current permissions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRetrievalPointer {
    pub session_id: String,
    pub omitted_count: usize,
    pub note: String,
}

/// Complete input for building a deterministic portable handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffRequest {
    pub session_id: String,
    /// Mandatory original user objective, preserved verbatim.
    pub original_objective: String,
    /// Mandatory new user prompt, preserved verbatim (never silently truncated).
    pub new_user_prompt: String,
    /// Current-turn attachments accompanying `new_user_prompt`.
    pub current_attachments: Vec<AttachmentBudgetSpec>,
    /// Chronological durable conversation history (oldest first).
    pub history: Vec<HistoryEntry>,
    /// Budget parameters (`new_prompt_tokens` is computed automatically from
    /// `new_user_prompt` + `current_attachments` if left at 0, or taken as a
    /// floor when caller supplies provider-specific prompt tokens).
    pub budget: HandoffBudgetInput,
}

/// Deterministic, provider-neutral handoff output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffPlan {
    pub session_id: String,
    pub original_objective: String,
    pub history_budget_tokens: u64,
    pub used_history_tokens: u64,
    pub selected_messages: Vec<HandoffMessage>,
    pub omitted_entry_count: usize,
    pub retrieval_pointer: Option<SessionRetrievalPointer>,
    pub new_user_prompt: String,
}

/// Builds a deterministic portable handoff plan from durable session state.
///
/// Guarantees:
/// - Mandatory `original_objective` and `new_user_prompt` are preserved verbatim.
/// - Unsupported attachments or insufficient context fail explicitly.
/// - Complete conversational units are selected newest-first and returned in
///   original chronological order.
/// - Historical data is never promoted to system/developer authority.
pub fn build_handoff(req: &HandoffRequest) -> Result<HandoffPlan, HandoffError> {
    let session_id = req.session_id.trim();
    if session_id.is_empty() {
        return Err(HandoffError::EmptySessionId);
    }
    if req.new_user_prompt.trim().is_empty() {
        return Err(HandoffError::EmptyNewPrompt);
    }

    let mut prompt_tokens = estimate_text_tokens(&req.new_user_prompt);
    for att in &req.current_attachments {
        let att_tokens = estimate_attachment_tokens(att)?;
        prompt_tokens = prompt_tokens
            .checked_add(att_tokens)
            .ok_or(HandoffError::BudgetOverflow)?;
    }
    let effective_prompt_tokens = prompt_tokens.max(req.budget.new_prompt_tokens);
    let mut effective_budget = req.budget;
    effective_budget.new_prompt_tokens = effective_prompt_tokens;

    let history_budget = compute_history_budget(&effective_budget)?;
    let objective_tokens = estimate_text_tokens(&req.original_objective);
    if objective_tokens > history_budget {
        return Err(HandoffError::ObjectiveExceedsHistoryBudget {
            objective_tokens,
            history_budget,
        });
    }

    let mut used = objective_tokens;
    let mut selected_rev: Vec<HandoffMessage> = Vec::new();
    let mut omitted = 0usize;

    // Reserve conservative pointer overhead if history might be omitted.
    let pointer_note = format!(
        "Older turns omitted from session {session_id}; query session history with current permissions."
    );
    let pointer_tokens = estimate_text_tokens(&pointer_note);

    for (idx, entry) in req.history.iter().enumerate().rev() {
        let rendered = render_history_entry(entry);
        let cost = estimate_text_tokens(&rendered.content);
        let needs_pointer = idx > 0 && omitted == 0;
        let reserve = if needs_pointer { pointer_tokens } else { 0 };
        let next_used = used.saturating_add(cost);
        if next_used.saturating_add(reserve) <= history_budget {
            used = next_used;
            selected_rev.push(rendered);
        } else {
            // Stop at the first unit that cannot fit so chronological continuity
            // of the recent tail is preserved without cherry-picking gaps.
            omitted += idx + 1;
            break;
        }
    }

    selected_rev.reverse();
    let retrieval_pointer = if omitted > 0 {
        used = used.saturating_add(pointer_tokens);
        Some(SessionRetrievalPointer {
            session_id: session_id.to_owned(),
            omitted_count: omitted,
            note: pointer_note,
        })
    } else {
        None
    };

    Ok(HandoffPlan {
        session_id: session_id.to_owned(),
        original_objective: req.original_objective.clone(),
        history_budget_tokens: history_budget,
        used_history_tokens: used,
        selected_messages: selected_rev,
        omitted_entry_count: omitted,
        retrieval_pointer,
        new_user_prompt: req.new_user_prompt.clone(),
    })
}
