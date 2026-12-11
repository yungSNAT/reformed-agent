//! Plain-text skill proposal review panel for Reformed Desktop (PR M2).
//!
//! Diffs are rendered strictly as literal plain text (no Markdown or HTML interpretation) so
//! untrusted proposal text can never spoof controls or inject markup.

use eframe::egui::{self, RichText, Ui};

use crate::palette;

/// Metadata summary for one pending skill proposal (mirrors `skills.proposals.list`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalSummaryItem {
    pub proposal_id: String,
    pub target_skill_id: String,
    pub revision_sha256: String,
    pub original_sha256: Option<String>,
    pub proposed_sha256: String,
}

/// Selected proposal detail with byte-capped plain-text unified diff (mirrors `skills.proposals.get`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalDetailView {
    pub summary: ProposalSummaryItem,
    pub unified_diff: String,
    pub truncated: bool,
}

/// View state for the skill proposal review panel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProposalReviewState {
    pub items: Vec<ProposalSummaryItem>,
    pub next_cursor: Option<String>,
    pub selected: Option<ProposalDetailView>,
    pub busy: bool,
    pub last_error: Option<String>,
}

/// User action emitted by [`show_proposal_review_panel`]; executed off-paint by the bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposalReviewAction {
    Select {
        proposal_id: String,
        revision_sha256: String,
    },
    LoadMore {
        cursor: String,
    },
    Approve {
        proposal_id: String,
        revision_sha256: String,
    },
    Reject {
        proposal_id: String,
        revision_sha256: String,
    },
}

/// Renders the plain-text skill proposal review panel and returns at most one emitted action.
pub fn show_proposal_review_panel(
    ui: &mut Ui,
    state: &ProposalReviewState,
) -> Option<ProposalReviewAction> {
    let mut action = None;
    ui.heading("Pending Skill Proposals");

    if let Some(err) = &state.last_error {
        ui.label(format!("Proposal error: {err}"));
    }

    if state.items.is_empty() {
        ui.label("No pending skill proposals.");
        return None;
    }

    ui.horizontal_wrapped(|ui| {
        for item in &state.items {
            let label = format!("{} ({})", item.target_skill_id, item.proposal_id);
            let btn = egui::Button::new(RichText::new(label).color(palette::PLATINUM))
                .fill(palette::TYRIAN_PURPLE);
            if ui.add_enabled(!state.busy, btn).clicked() {
                action = Some(ProposalReviewAction::Select {
                    proposal_id: item.proposal_id.clone(),
                    revision_sha256: item.revision_sha256.clone(),
                });
            }
        }
        if let Some(cursor) = &state.next_cursor {
            if ui
                .add_enabled(!state.busy, egui::Button::new("Load more"))
                .clicked()
            {
                action = Some(ProposalReviewAction::LoadMore {
                    cursor: cursor.clone(),
                });
            }
        }
    });

    if let Some(detail) = &state.selected {
        ui.separator();
        ui.label(format!(
            "Skill: {} | Proposal: {} | Revision: {}",
            detail.summary.target_skill_id,
            detail.summary.proposal_id,
            &detail.summary.revision_sha256[..detail.summary.revision_sha256.len().min(12)]
        ));
        if detail.truncated {
            ui.label("Diff truncated to safe preview limit.");
        }
        egui::ScrollArea::vertical()
            .id_salt("proposal_plain_diff")
            .max_height(240.0)
            .show(ui, |ui| {
                // Strictly plain monospace text: never parse Markdown or HTML.
                ui.add(
                    egui::Label::new(RichText::new(&detail.unified_diff).monospace())
                        .selectable(true),
                );
            });
        ui.horizontal(|ui| {
            let approve_btn = egui::Button::new(RichText::new("Approve").color(palette::PLATINUM))
                .fill(palette::TYRIAN_PURPLE);
            if ui.add_enabled(!state.busy, approve_btn).clicked() {
                action = Some(ProposalReviewAction::Approve {
                    proposal_id: detail.summary.proposal_id.clone(),
                    revision_sha256: detail.summary.revision_sha256.clone(),
                });
            }
            if ui
                .add_enabled(!state.busy, egui::Button::new("Reject"))
                .clicked()
            {
                action = Some(ProposalReviewAction::Reject {
                    proposal_id: detail.summary.proposal_id.clone(),
                    revision_sha256: detail.summary.revision_sha256.clone(),
                });
            }
            if state.busy {
                ui.label("Working...");
            }
        });
    }

    action
}
