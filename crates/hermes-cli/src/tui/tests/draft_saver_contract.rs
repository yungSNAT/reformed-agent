// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

struct Drafts {
    home: tempfile::TempDir,
    saver: DraftSaver,
    start: Instant,
}

impl Drafts {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().unwrap(),
            saver: DraftSaver::default(),
            start: Instant::now(),
        }
    }

    fn draft(&self, conversation: &str, text: &str) -> ComposerDraft {
        ComposerDraft::new(self.home.path().into(), conversation, text.to_string())
    }

    /// Types `text` once `after` has passed since the start.
    fn typed(&mut self, conversation: &str, text: &str, after: Duration) {
        let draft = self.draft(conversation, text);
        self.saver.typed(draft, self.start + after);
    }

    /// Ticks once `after` has passed since the start, and waits for a save that this starts.
    fn tick(&mut self, after: Duration) -> bool {
        self.saver.tick(self.start + after);
        let saving = self.saver.saving.take();
        saving.map(|saving| saving.join().unwrap()).is_some()
    }

    fn saved(&self, conversation: &str) -> Option<String> {
        self.draft(conversation, "").saved().unwrap()
    }
}

const MILLI: Duration = Duration::from_millis(1);

#[test]
fn typed_text_is_saved_soon_however_long_typing_goes_on() {
    let mut drafts = Drafts::new();
    assert!(!drafts.tick(SAVE_AFTER), "nothing was typed");
    drafts.typed("a", "h", Duration::ZERO);
    drafts.typed("a", "hello", SAVE_AFTER - MILLI);
    assert!(!drafts.tick(SAVE_AFTER - MILLI));
    assert_eq!(drafts.saved("a"), None);

    assert!(drafts.tick(SAVE_AFTER));
    assert_eq!(drafts.saved("a").as_deref(), Some("hello"));
    assert!(!drafts.tick(3 * SAVE_AFTER), "nothing new was typed");

    // The wait starts with the first key after a save.
    drafts.typed("a", "hello you", 3 * SAVE_AFTER);
    assert!(!drafts.tick(4 * SAVE_AFTER - MILLI));
    assert!(drafts.tick(4 * SAVE_AFTER));
    assert_eq!(drafts.saved("a").as_deref(), Some("hello you"));
}

#[test]
fn typed_text_does_not_come_back_once_it_is_sent() {
    let mut drafts = Drafts::new();
    drafts.typed("a", "sent", Duration::ZERO);
    let cleared = drafts.draft("a", "");
    assert!(drafts.saver.save(&cleared));
    assert!(!drafts.tick(SAVE_AFTER));
    assert_eq!(drafts.saved("a"), None);
}

#[test]
fn a_save_that_runs_ends_before_the_next_one() {
    let mut drafts = Drafts::new();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let slow = drafts.draft("a", "slow");
    drafts.saver.saving = Some(std::thread::spawn(move || {
        wait.recv().unwrap();
        slow.save();
    }));
    // Typing does not wait for it.
    drafts.typed("a", "newer", Duration::ZERO);
    drafts.saver.tick(drafts.start + 2 * SAVE_AFTER);
    assert!(drafts.saver.typed.is_some(), "the text waits its turn");

    // The older text lands first, so it cannot replace what comes after it.
    go.send(()).unwrap();
    let last = drafts.draft("a", "last");
    assert!(drafts.saver.save(&last));
    assert_eq!(drafts.saved("a").as_deref(), Some("last"));
}

#[test]
fn text_stays_with_the_conversation_it_was_typed_in() {
    let mut drafts = Drafts::new();
    drafts.typed("a", "for a", Duration::ZERO);
    drafts.typed("b", "for b", MILLI);
    assert_eq!(drafts.saved("a").as_deref(), Some("for a"));
    assert!(!drafts.tick(SAVE_AFTER), "b waits from its own first key");

    let now = drafts.draft("a", "for a again");
    assert!(drafts.saver.save(&now));
    assert_eq!(drafts.saved("a").as_deref(), Some("for a again"));
    assert_eq!(drafts.saved("b").as_deref(), Some("for b"));
}

#[test]
fn typed_text_outlives_the_interface() {
    let mut drafts = Drafts::new();
    drafts.typed("a", "half a thought", Duration::ZERO);
    drafts.saver = DraftSaver::default();
    assert_eq!(drafts.saved("a").as_deref(), Some("half a thought"));
}

#[test]
fn a_draft_that_cannot_be_saved_is_reported() {
    let mut drafts = Drafts::new();
    std::fs::write(drafts.home.path().join("composer-drafts.json"), "{").unwrap();
    let draft = drafts.draft("a", "text");
    assert!(!drafts.saver.save(&draft));
}
