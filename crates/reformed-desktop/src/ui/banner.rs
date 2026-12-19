//! Chat status banner and vertical middle-pane layout between toolbar and composer.

use eframe::egui::{self, Ui};

use super::{button, UiAction};
use crate::chat::{ChatSnapshot, MessageStatus, SessionLifecycle, SubmitState};

enum SubmitNotice<'a> {
    Uncertain(&'a str),
    Failed(&'a str),
    Error(&'a str),
}

struct StatusNotices<'a> {
    lifecycle: Option<&'static str>,
    history_incomplete: bool,
    tool_activity_omitted: bool,
    unsaved_reply: Option<&'a str>,
    submit: Option<SubmitNotice<'a>>,
}

impl<'a> StatusNotices<'a> {
    fn from_chat(chat: &'a ChatSnapshot) -> Option<Self> {
        let lifecycle = match &chat.lifecycle {
            SessionLifecycle::Disconnected => Some("Session disconnected"),
            SessionLifecycle::CreatingSession { .. } => Some("Creating session..."),
            SessionLifecycle::Replaying { .. } => Some("Recovering session events..."),
            SessionLifecycle::Ready { .. } => None,
        };
        let submit = match &chat.submit {
            SubmitState::Uncertain { reason, .. } => Some(SubmitNotice::Uncertain(reason)),
            SubmitState::Failed { reason } => Some(SubmitNotice::Failed(reason)),
            _ => chat
                .last_error
                .as_deref()
                .filter(|s| *s != crate::chat::UNSAVED_REPLY)
                .map(SubmitNotice::Error),
        };
        let has_any = lifecycle.is_some()
            || chat.history_incomplete
            || chat.tool_activity_omitted
            || chat.unsaved_reply.is_some()
            || submit.is_some();
        has_any.then_some(Self {
            lifecycle,
            history_incomplete: chat.history_incomplete,
            tool_activity_omitted: chat.tool_activity_omitted,
            unsaved_reply: chat.unsaved_reply.as_deref(),
            submit,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum MiddleLayout<T = ()> {
    Omit,
    TranscriptOnly(f32),
    Combined { height: f32, banner: T },
    Split { banner_max: f32, banner: T },
}

fn plan_middle_layout<T>(
    middle: f32,
    banner: Option<T>,
    min_transcript: f32,
    min_banner: f32,
    spacing_y: f32,
) -> MiddleLayout<T> {
    if middle <= 0.0 {
        return MiddleLayout::Omit;
    }
    let Some(banner) = banner else {
        return MiddleLayout::TranscriptOnly(middle);
    };
    let banner_max = middle - min_transcript - spacing_y;
    if banner_max < min_banner {
        MiddleLayout::Combined {
            height: middle,
            banner,
        }
    } else {
        MiddleLayout::Split { banner_max, banner }
    }
}

/// Height of one button row: the label plus top and bottom padding.
fn button_height(text_height: f32, padding_y: f32) -> f32 {
    text_height + 2.0 * padding_y
}

fn min_transcript_height(chat: Option<&ChatSnapshot>, row_height: f32, button_height: f32) -> f32 {
    let finished = chat
        .and_then(|c| c.transcript.last())
        .is_some_and(|m| m.status != MessageStatus::Streaming);
    if finished {
        button_height
    } else {
        row_height
    }
}

/// Renders the status notices (if any) and the transcript within the space above the composer,
/// keeping the Send row inside compact windows without zero-height scroll areas.
pub(super) fn show_middle_pane(
    ui: &mut Ui,
    chat: Option<&ChatSnapshot>,
    actions: &mut Vec<UiAction>,
    reserved_composer_height: f32,
    show_transcript: impl FnOnce(&mut Ui),
) {
    let spacing_y = ui.spacing().item_spacing.y;
    let row_height = ui.text_style_height(&egui::TextStyle::Body);
    let button_height = button_height(
        ui.text_style_height(&egui::TextStyle::Button),
        ui.spacing().button_padding.y,
    );
    let min_transcript = min_transcript_height(chat, row_height, button_height);
    let notices = chat.and_then(StatusNotices::from_chat);
    let middle = ui.available_height() - reserved_composer_height;
    match plan_middle_layout(middle, notices, min_transcript, button_height, spacing_y) {
        MiddleLayout::Omit => {}
        MiddleLayout::TranscriptOnly(height) => {
            transcript_scroll(ui, height, row_height, show_transcript);
        }
        MiddleLayout::Combined { height, banner } => {
            egui::ScrollArea::vertical()
                .id_salt("chat_middle_scroll")
                .min_scrolled_height(row_height.min(height))
                .max_height(height)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    show_scoped_notices(ui, &banner, actions, spacing_y);
                    show_transcript(ui);
                });
        }
        MiddleLayout::Split { banner_max, banner } => {
            egui::ScrollArea::vertical()
                .id_salt("chat_status_banner")
                .min_scrolled_height(0.0)
                .max_height(banner_max)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    show_scoped_notices(ui, &banner, actions, spacing_y);
                });
            let remaining = (ui.available_height() - reserved_composer_height).max(0.0);
            transcript_scroll(ui, remaining, row_height, show_transcript);
        }
    }
}

fn transcript_scroll(
    ui: &mut Ui,
    available: f32,
    row_height: f32,
    show_transcript: impl FnOnce(&mut Ui),
) {
    egui::ScrollArea::vertical()
        // A wrapped toolbar, notices and a six-line draft can leave less than the
        // scroll area's default minimum. Keep Send visible on small windows.
        .min_scrolled_height(row_height.min(available))
        .max_height(available)
        .stick_to_bottom(true)
        .show(ui, show_transcript);
}

fn show_scoped_notices(
    ui: &mut Ui,
    notices: &StatusNotices<'_>,
    actions: &mut Vec<UiAction>,
    spacing_y: f32,
) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = spacing_y.min(4.0);
        show_notices(ui, notices, actions);
    });
}

fn show_notices(ui: &mut Ui, notices: &StatusNotices<'_>, actions: &mut Vec<UiAction>) {
    if let Some(note) = notices.lifecycle {
        ui.label(note);
    }
    if notices.history_incomplete {
        ui.label("Some earlier messages are missing from this view.");
    }
    if notices.tool_activity_omitted {
        ui.label("This view omits earlier tool activity.");
    }
    if let Some(id) = notices.unsaved_reply {
        ui.horizontal_wrapped(|ui| {
            ui.label(crate::chat::UNSAVED_REPLY);
            if button(ui, "Dismiss warning").clicked() {
                actions.push(UiAction::DismissUnsavedReply(id.to_owned()));
            }
        });
    }
    match notices.submit {
        Some(SubmitNotice::Uncertain(reason)) => {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "Outcome unknown. {reason} Dismiss only after checking the result."
                ));
                if button(ui, "Dismiss").clicked() {
                    actions.push(UiAction::ResolveUncertainty);
                }
            });
        }
        Some(SubmitNotice::Failed(reason)) => {
            ui.label(format!("Submission failed: {reason}"));
        }
        Some(SubmitNotice::Error(err)) => {
            ui.label(format!("Error: {err}"));
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{button_height, plan_middle_layout, MiddleLayout};

    #[test]
    fn button_height_adds_padding_above_and_below() {
        assert_eq!(button_height(16.0, 8.0), 32.0);
        assert_eq!(button_height(16.0, 0.0), 16.0);
    }

    #[test]
    fn plan_middle_layout_covers_all_boundaries() {
        assert_eq!(
            plan_middle_layout(-5.0, Some(()), 32.0, 32.0, 12.0),
            MiddleLayout::Omit
        );
        assert_eq!(
            plan_middle_layout(0.0, Some(()), 32.0, 32.0, 12.0),
            MiddleLayout::Omit
        );
        assert_eq!(
            plan_middle_layout(0.5, None::<()>, 32.0, 32.0, 12.0),
            MiddleLayout::TranscriptOnly(0.5)
        );
        assert_eq!(
            plan_middle_layout(75.5, Some(()), 32.0, 32.0, 12.0),
            MiddleLayout::Combined {
                height: 75.5,
                banner: (),
            }
        );
        assert_eq!(
            plan_middle_layout(76.0, Some(()), 32.0, 32.0, 12.0),
            MiddleLayout::Split {
                banner_max: 32.0,
                banner: (),
            }
        );
        assert_eq!(
            plan_middle_layout(100.0, Some(()), 16.0, 32.0, 12.0),
            MiddleLayout::Split {
                banner_max: 72.0,
                banner: (),
            }
        );
    }
}
