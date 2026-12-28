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
        while matches!(&self.saver.saving, Some(saving) if !saving.is_finished()) {
            std::thread::sleep(MILLI);
        }
        self.saver.saving.is_some()
    }

    /// Makes every save fail until the folder is removed.
    fn block(&self) -> std::path::PathBuf {
        let file = self.home.path().join("composer-drafts.json");
        std::fs::create_dir(&file).unwrap();
        file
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
        (!slow.save()).then_some(slow)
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
fn a_save_that_failed_is_tried_again() {
    let mut drafts = Drafts::new();
    let blocked = drafts.block();
    drafts.typed("a", "text", Duration::ZERO);
    assert!(drafts.tick(SAVE_AFTER));
    std::fs::remove_dir(&blocked).unwrap();
    assert!(!drafts.tick(2 * SAVE_AFTER), "the wait starts again");
    assert!(drafts.tick(3 * SAVE_AFTER));
    assert_eq!(drafts.saved("a").as_deref(), Some("text"));
    assert!(!drafts.tick(9 * SAVE_AFTER), "it is saved");
}

#[test]
fn newer_text_replaces_a_draft_that_was_not_saved() {
    let mut drafts = Drafts::new();
    let blocked = drafts.block();
    drafts.typed("a", "older", Duration::ZERO);
    assert!(drafts.tick(SAVE_AFTER));
    drafts.typed("a", "newer", SAVE_AFTER);
    std::fs::remove_dir(&blocked).unwrap();
    assert!(drafts.tick(2 * SAVE_AFTER));
    assert_eq!(drafts.saved("a").as_deref(), Some("newer"));
    assert!(!drafts.tick(9 * SAVE_AFTER), "the older text is gone");
}

#[test]
fn sent_text_goes_even_if_the_file_was_held() {
    let mut drafts = Drafts::new();
    let sent = drafts.draft("a", "sent");
    assert!(drafts.saver.save(&sent));
    let file = drafts.home.path().join("composer-drafts.json");
    let held = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    let blocked = drafts.block();
    let cleared = drafts.draft("a", "");
    assert!(!drafts.saver.save(&cleared));
    std::fs::remove_dir(&blocked).unwrap();
    std::fs::write(&file, held).unwrap();
    assert_eq!(drafts.saved("a").as_deref(), Some("sent"));
    assert!(drafts.tick(Duration::from_secs(60)));
    assert_eq!(drafts.saved("a"), None);
}

#[test]
fn a_save_that_keeps_failing_is_given_up() {
    let mut drafts = Drafts::new();
    drafts.block();
    // Each new text gets every try, and a failed one waits before the next.
    for text in ["one", "two"] {
        drafts.typed("a", text, Duration::ZERO);
        let saves = (1..100).filter(|&n| drafts.tick(n * SAVE_AFTER)).count();
        assert_eq!(saves, 1 + usize::from(MAX_RETRIES), "{text}");
    }
}

#[test]
fn a_draft_that_cannot_be_saved_is_reported() {
    let mut drafts = Drafts::new();
    std::fs::write(drafts.home.path().join("composer-drafts.json"), "{").unwrap();
    let draft = drafts.draft("a", "text");
    assert!(!drafts.saver.save(&draft));
    assert!(drafts.saver.typed.is_none(), "the caller keeps the text");
}
