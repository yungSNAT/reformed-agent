//! Status notices above the transcript keep the Send row inside default and smallest windows
//! without clipping the last transcript reply or adding empty gaps when no notice is active.
use std::time::Duration;

use super::*;

const OMITTED_NOTICE: &str = "This view omits earlier tool activity.";
const MISSING_NOTICE: &str = "Some earlier messages are missing from this view.";
const UNSAVED_NOTICE: &str =
    "The reply was not saved. Copy it before you switch chats or close this window.";

fn apply_notice_bits(harness: &mut Harness<'static, AppState>, bits: u8) {
    let chat = harness.state_mut().chat.as_mut().expect("a chat");
    chat.tool_activity_omitted = bits & 1 != 0;
    chat.history_incomplete = bits & 2 != 0;
    chat.unsaved_reply = (bits & 4 != 0).then(|| "earlier".into());
}

fn check_matrix_case(size: egui::Vec2, scale: f32, stream: bool, bits: u8) {
    let mut harness = window(SIX_LINES, stream, scale, size, true);
    apply_notice_bits(&mut harness, bits);
    harness.run();
    assert_eq!(
        harness.query_by_label(OMITTED_NOTICE).is_some(),
        bits & 1 != 0
    );
    assert_eq!(
        harness.query_by_label(MISSING_NOTICE).is_some(),
        bits & 2 != 0
    );
    assert_eq!(
        harness.query_by_label("Dismiss warning").is_some(),
        bits & 4 != 0
    );
    assert_send_row_inside(&harness, stream);
    let composer = composer_top(&harness);
    let last_label = if stream {
        "Assistant: Reply 29 ..."
    } else {
        "Assistant: Reply 29"
    };
    let last = harness.get_by_label(last_label).rect();
    assert!(
        last.height() > 0.0 && last.bottom() <= composer,
        "last reply {last:?} is not above composer {composer} (w={}, scale={scale}, stream={stream}, bits={bits})",
        size.x
    );
    if bits == 7 {
        check_three_notice_clearance(&mut harness, last_label, size.x, scale, stream);
    }
}

fn check_three_notice_clearance(
    harness: &mut Harness<'static, AppState>,
    last_label: &str,
    width: f32,
    scale: f32,
    stream: bool,
) {
    harness.step();
    assert_eq!(
        passes(harness),
        1,
        "notices settle in one pass (w={width}, scale={scale}, stream={stream})"
    );
    harness.get_by_label("Dismiss warning").scroll_to_me();
    harness.run();
    assert_inside(harness, &["Dismiss warning"]);
    let dismiss = harness.get_by_label("Dismiss warning").rect();
    let last = harness.get_by_label(last_label).rect();
    assert!(
        last.top() - dismiss.bottom() >= 10.0,
        "dismiss {dismiss:?} lacks full spacing above unclipped transcript {last:?} (w={width}, scale={scale}, stream={stream})"
    );
    harness.get_by_label("Dismiss warning").click();
    harness.run();
    assert_eq!(
        harness.state_mut().take_actions(),
        vec![UiAction::DismissUnsavedReply("earlier".into())]
    );
}

#[test]
fn saved_tool_activity_and_other_notices_keep_the_composer_inside_every_window() {
    for size in [SIZE, smallest()] {
        for scale in [1.0, 1.25] {
            for stream in [false, true] {
                for bits in 0..8 {
                    check_matrix_case(size, scale, stream, bits);
                }
            }
        }
    }
}

#[test]
fn three_notices_fit_unclipped_and_tightly_grouped_with_a_short_draft() {
    let mut roomy = window(ONE_LINE, true, 1.0, SIZE, true);
    apply_notice_bits(&mut roomy, 7);
    roomy
        .state_mut()
        .chat
        .as_mut()
        .expect("a chat")
        .transcript
        .clear();
    roomy.run();
    assert_send_row_inside(&roomy, true);
    assert_inside(&roomy, &[OMITTED_NOTICE, MISSING_NOTICE, "Dismiss warning"]);
    let missing = roomy.get_by_label(MISSING_NOTICE).rect();
    let omitted = roomy.get_by_label(OMITTED_NOTICE).rect();
    assert!(
        omitted.top() - missing.bottom() <= 6.0,
        "status notices stay tightly grouped ({missing:?} vs {omitted:?})"
    );
    let dismiss = roomy.get_by_label("Dismiss warning").rect();
    let empty_transcript = roomy.get_by_label("No messages yet.").rect();
    assert!(
        empty_transcript.top() - dismiss.bottom() >= 11.5,
        "all notices must render unclipped above transcript ({dismiss:?} vs {empty_transcript:?})"
    );
    let composer = composer_top(&roomy);
    assert!(
        empty_transcript.bottom() <= composer,
        "composer {composer} clips notices or transcript ({dismiss:?}, {empty_transcript:?})"
    );
}

#[test]
fn an_empty_banner_adds_no_gap() {
    let mut baseline = window(ONE_LINE, false, 1.0, SIZE, false);
    baseline.state_mut().chat = None;
    baseline.run();
    let empty_top = baseline.get_by_label("No messages yet.").rect().top();

    let mut quiet = window(ONE_LINE, false, 1.0, SIZE, false);
    let chat = quiet.state_mut().chat.as_mut().expect("a chat");
    chat.transcript.clear();
    chat.last_error = Some(UNSAVED_NOTICE.into());
    quiet.run();
    assert_eq!(
        quiet.get_by_label("No messages yet.").rect().top(),
        empty_top,
        "an idle chat without active notices adds no banner gap"
    );
    assert!(quiet.query_by_label_contains(UNSAVED_NOTICE).is_none());
}

#[test]
fn each_status_notice_renders_on_its_own() {
    check_single_notice("Session disconnected", |c| {
        c.lifecycle = SessionLifecycle::Disconnected;
    });
    check_single_notice("Creating session...", |c| {
        c.lifecycle = SessionLifecycle::CreatingSession {
            run: 1,
            epoch: "ep-1".into(),
            request_id: "r1".into(),
        };
    });
    check_single_notice("Recovering session events...", |c| {
        c.lifecycle = SessionLifecycle::Replaying {
            run: 1,
            session_id: "s-send".into(),
            epoch: "ep-1".into(),
            request_id: "r2".into(),
        };
    });
    check_single_notice("Submission failed: rejected", |c| {
        c.submit = SubmitState::Failed {
            reason: "rejected".into(),
        };
    });
    check_single_notice("Dismiss", |c| {
        c.submit = SubmitState::Uncertain {
            op_id: "op-1".into(),
            session_id: "s-send".into(),
            epoch: "ep-1".into(),
            prompt: "hello".into(),
            admission_id: None,
            reason: "timeout".into(),
        };
    });
    check_single_notice("Error: offline", |c| {
        c.last_error = Some("offline".into());
    });
}

fn check_single_notice(label: &str, configure: fn(&mut ChatSnapshot)) {
    let mut harness = window(SIX_LINES, false, 1.0, smallest(), true);
    let chat = harness.state_mut().chat.as_mut().expect("a chat");
    configure(chat);
    harness.run();
    harness.get_by_label(label);
    assert_send_row_inside(&harness, false);
}

#[test]
fn stacked_notices_still_keep_the_send_row_inside_the_smallest_window() {
    let mut harness = window(SIX_LINES, false, 1.25, smallest(), true);
    let chat = harness.state_mut().chat.as_mut().expect("a chat");
    chat.lifecycle = SessionLifecycle::Disconnected;
    chat.history_incomplete = true;
    chat.tool_activity_omitted = true;
    chat.unsaved_reply = Some("earlier".into());
    chat.submit = SubmitState::Uncertain {
        op_id: "op-1".into(),
        session_id: "s-send".into(),
        epoch: "ep-1".into(),
        prompt: "hello".into(),
        admission_id: None,
        reason: "timed out waiting for confirmation".into(),
    };
    harness.run();
    assert_send_row_inside(&harness, false);
    harness.step();
    assert_eq!(passes(&harness), 1, "stacked notices settle in one pass");
    harness.get_by_label("Dismiss").scroll_to_me();
    harness.run();
    assert_inside(&harness, &["Dismiss"]);
    harness.get_by_label("Dismiss").click();
    harness.run();
    assert_eq!(
        harness.state_mut().take_actions(),
        vec![UiAction::ResolveUncertainty]
    );
}

#[test]
fn restarting_toolbar_and_font_notice_keep_send_row_inside_the_smallest_window() {
    for (scale, draft, font_notice, restarting) in [
        (1.25, SIX_LINES, false, true),
        (1.0, SIX_LINES, true, false),
        (1.0, ONE_LINE, true, true),
    ] {
        let mut harness = window(draft, true, scale, smallest(), true);
        harness.state_mut().font_notice = font_notice;
        if restarting {
            harness.state_mut().engine_status = Some(Status::Restarting {
                retry_in: Duration::from_secs(2),
                reason: "reconnecting to local gateway after disconnect".into(),
            });
        }
        apply_notice_bits(&mut harness, 7);
        harness.run();
        assert_send_row_inside(&harness, true);
        harness.step();
        assert_eq!(
            passes(&harness),
            1,
            "tight toolbar settles in one pass (scale={scale}, font={font_notice}, restarting={restarting})"
        );
        harness.get_by_label("Dismiss warning").scroll_to_me();
        harness.run();
        assert_inside(&harness, &["Dismiss warning"]);
        harness.get_by_label("Dismiss warning").click();
        harness.run();
        assert_eq!(
            harness.state_mut().take_actions(),
            vec![UiAction::DismissUnsavedReply("earlier".into())]
        );
    }
}

#[test]
fn zero_remaining_middle_space_omits_empty_scroll_areas() {
    let mut harness = window("l1\nl2\nl3", true, 1.0, smallest(), true);
    harness.state_mut().font_notice = true;
    harness.state_mut().engine_status = Some(Status::Restarting {
        retry_in: Duration::from_secs(2),
        reason: "reconnecting to local gateway after disconnect".into(),
    });
    apply_notice_bits(&mut harness, 7);
    harness.run();
    assert_send_row_inside(&harness, true);
    assert!(
        harness.query_by_label("Dismiss warning").is_none(),
        "zero-height scroll areas are omitted when toolbar and draft already fill the viewport"
    );
    let restart_bottom = harness.get_by_label("Restart engine").rect().bottom();
    let composer = composer_top(&harness);
    assert!(
        composer - restart_bottom <= 50.0,
        "omitting the middle pane adds no extra scroll-area spacing ({restart_bottom} vs {composer})"
    );
}
