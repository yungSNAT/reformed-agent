// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// ---------------------------------------------------------------------------
// Draft saver: keeps text that is not sent yet, without holding up typing
// ---------------------------------------------------------------------------
//
// A save reads the drafts file, writes a copy and swaps it in, which a busy disk can hold up for
// seconds. Typed text therefore waits for a save on another thread. Any other change is saved at
// once, after a save that runs has ended, so an older text never replaces a newer one. Each draft
// holds the conversation it was typed in, so it cannot reach another one.

use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::app::ComposerDraft;

/// How long typed text can wait before it is saved.
const SAVE_AFTER: Duration = Duration::from_millis(500);

#[derive(Default)]
pub(super) struct DraftSaver {
    /// Typed text that no save has yet, and when the first of it was typed.
    typed: Option<(Instant, ComposerDraft)>,
    saving: Option<JoinHandle<()>>,
}

impl DraftSaver {
    /// Keeps typed text for a later `tick`.
    pub(super) fn typed(&mut self, draft: ComposerDraft, now: Instant) {
        let since = self.drop_older(&draft).unwrap_or(now);
        if self.typed.is_some() {
            // The conversation changed. This is rare, so it may wait for the save.
            self.save_typed();
        }
        self.typed = Some((since, draft));
    }

    /// Starts to save typed text that has waited long enough, unless a save still runs.
    pub(super) fn tick(&mut self, now: Instant) {
        if matches!(&self.saving, Some(saving) if !saving.is_finished()) {
            return;
        }
        let due = |typed: &mut (Instant, _)| now.saturating_duration_since(typed.0) >= SAVE_AFTER;
        if let Some((_, draft)) = self.typed.take_if(due) {
            self.saving = Some(std::thread::spawn(move || {
                draft.save();
            }));
        }
    }

    /// Saves `draft` now, in place of typed text of the same conversation. Returns whether it is
    /// saved.
    pub(super) fn save(&mut self, draft: &ComposerDraft) -> bool {
        self.drop_older(draft);
        self.save_typed();
        draft.save()
    }

    /// Saves typed text now. No save runs afterwards.
    pub(super) fn save_typed(&mut self) {
        if let Some(saving) = self.saving.take() {
            let _ = saving.join();
        }
        if let Some((_, draft)) = self.typed.take() {
            draft.save();
        }
    }

    /// Drops typed text that `draft` replaces. Returns when the first of it was typed.
    fn drop_older(&mut self, draft: &ComposerDraft) -> Option<Instant> {
        self.typed
            .take_if(|(_, typed)| typed.is_of_same_conversation(draft))
            .map(|(since, _)| since)
    }
}

/// The interface can end anywhere, and typed text must outlive it.
impl Drop for DraftSaver {
    fn drop(&mut self) {
        self.save_typed();
    }
}

#[cfg(test)]
#[path = "tests/draft_saver_contract.rs"]
mod tests;
