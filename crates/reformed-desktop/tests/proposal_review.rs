//! Headless egui_kittest tests for PR M2 plain-text skill proposal review panel.

use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use reformed_desktop::proposal_review::{
    show_proposal_review_panel, ProposalDetailView, ProposalReviewAction, ProposalReviewState,
    ProposalSummaryItem,
};

struct PanelHarnessState {
    review: ProposalReviewState,
    last_action: Option<ProposalReviewAction>,
}

fn render_panel(ui: &mut eframe::egui::Ui, state: &mut PanelHarnessState) {
    if let Some(action) = show_proposal_review_panel(ui, &state.review) {
        state.last_action = Some(action);
    }
}

#[test]
fn plain_text_proposal_panel_emits_select_load_more_approve_and_reject_actions() {
    let item = ProposalSummaryItem {
        proposal_id: "p-01".into(),
        target_skill_id: "skill-a".into(),
        revision_sha256: "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789".into(),
        original_sha256: None,
        proposed_sha256: "1111".into(),
    };
    let state = PanelHarnessState {
        review: ProposalReviewState {
            items: vec![item.clone()],
            next_cursor: Some("p-01".into()),
            selected: Some(ProposalDetailView {
                summary: item.clone(),
                unified_diff: "--- /dev/null\n+++ b/SKILL.md\n+<script>alert(1)</script>".into(),
                truncated: true,
            }),
            busy: false,
            last_error: Some("stale revision".into()),
        },
        last_action: None,
    };

    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(render_panel, state);
    harness.run();

    assert!(harness
        .query_by_label("Diff truncated to safe preview limit.")
        .is_some());
    assert!(harness
        .query_by_label("Proposal error: stale revision")
        .is_some());

    harness.get_by_label("skill-a (p-01)").click();
    harness.run();
    assert_eq!(
        harness.state().last_action,
        Some(ProposalReviewAction::Select {
            proposal_id: "p-01".into(),
            revision_sha256: item.revision_sha256.clone(),
        })
    );

    harness.get_by_label("Load more").click();
    harness.run();
    assert_eq!(
        harness.state().last_action,
        Some(ProposalReviewAction::LoadMore {
            cursor: "p-01".into()
        })
    );

    harness.get_by_label("Approve").click();
    harness.run();
    assert_eq!(
        harness.state().last_action,
        Some(ProposalReviewAction::Approve {
            proposal_id: "p-01".into(),
            revision_sha256: item.revision_sha256.clone(),
        })
    );

    harness.get_by_label("Reject").click();
    harness.run();
    assert_eq!(
        harness.state().last_action,
        Some(ProposalReviewAction::Reject {
            proposal_id: "p-01".into(),
            revision_sha256: item.revision_sha256,
        })
    );
}

#[test]
fn empty_and_busy_states_render_cleanly() {
    let empty = PanelHarnessState {
        review: ProposalReviewState::default(),
        last_action: None,
    };
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(render_panel, empty);
    harness.run();
    assert!(harness
        .query_by_label("No pending skill proposals.")
        .is_some());
}
