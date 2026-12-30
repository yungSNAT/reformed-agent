// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A profile remembers only the identifier of its last successfully opened chat.
//! The transcript remains with the gateway. A slow request cannot replace a newer selection.

use std::fs;
use std::io::Write;
use std::path::Path;

use super::AppState;
use super::RpcClient;
use super::TurnLedger;
use super::record::is_plain_id;
use super::record::read_bounded;

const FILE: &str = "desktop-last-session";

impl TurnLedger {
    pub(crate) fn start_selection(&self) -> Option<u64> {
        let mut generation = self.selection.lock().ok()?;
        *generation = generation.wrapping_add(1);
        Some(*generation)
    }

    /// A late acknowledgement cannot retire recovery for a choice that never took effect.
    pub(crate) fn confirm_selection(
        &self,
        state: &AppState,
        client: &RpcClient,
        generation: Option<u64>,
        id: &str,
    ) {
        if self.remember(state.home_dir().as_deref(), generation, id) {
            client.note_selection();
        }
    }

    fn remember(&self, home: Option<&Path>, generation: Option<u64>, id: &str) -> bool {
        let (Some(home), Some(generation)) = (home.filter(|_| is_plain_id(id)), generation) else {
            return false;
        };
        // Preferences are best effort. A failed save must never turn an accepted
        // prompt into a submission error that invites a duplicate.
        let Ok(mut tmp) = tempfile::NamedTempFile::new_in(home) else {
            return false;
        };
        if tmp.write_all(id.as_bytes()).is_ok()
            && let Ok(current) = self.selection.lock()
            && *current == generation
        {
            return tmp.persist(home.join(FILE)).is_ok();
        }
        false
    }

    pub(crate) fn last_session(home: Option<&Path>) -> Option<String> {
        let path = home?.join(FILE);
        if !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let id = String::from_utf8(read_bounded(&path)?).ok()?;
        is_plain_id(&id).then_some(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_selection_wins_and_survives_a_restart_only_in_this_profile() {
        let home = tempfile::tempdir().expect("profile directory");
        let other = tempfile::tempdir().expect("profile directory");
        let profile = Some(home.path());
        let ledger = TurnLedger::default();
        let first = ledger.start_selection();
        let second = ledger.start_selection();
        assert!(ledger.remember(profile, second, "selected_2"));
        assert!(!ledger.remember(profile, first, "stale"));
        drop(ledger);
        assert_eq!(
            TurnLedger::last_session(profile).as_deref(),
            Some("selected_2")
        );
        assert_eq!(TurnLedger::last_session(Some(other.path())), None);
        assert_eq!(TurnLedger::last_session(None), None);
    }

    #[test]
    fn a_poisoned_selection_leaves_the_last_good_chat_in_place() {
        let home = tempfile::tempdir().expect("profile directory");
        let profile = Some(home.path());
        let ledger = TurnLedger::default();
        ledger.remember(profile, ledger.start_selection(), "saved");
        let pending = ledger.start_selection();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let _held = ledger.selection.lock().expect("clean selection");
                panic!("interrupt a selection");
            });
            assert!(worker.join().is_err());
        });
        assert!(ledger.selection.is_poisoned());
        assert!(!ledger.remember(profile, pending, "pending"));
        let next = ledger.start_selection();
        assert_eq!(next, None);
        assert!(!ledger.remember(profile, next, "next"));
        assert_eq!(TurnLedger::last_session(profile).as_deref(), Some("saved"));
    }

    #[test]
    fn invalid_ids_and_unreadable_preferences_do_not_replace_a_chat() {
        let home = tempfile::tempdir().expect("profile directory");
        let profile = Some(home.path());
        let ledger = TurnLedger::default();
        assert!(!ledger.remember(profile, ledger.start_selection(), "../bad"));
        assert_eq!(TurnLedger::last_session(profile), None);
        let path = home.path().join(FILE);
        fs::create_dir(&path).expect("directory where preference should be");
        assert!(!ledger.remember(profile, ledger.start_selection(), "valid"));
        assert_eq!(TurnLedger::last_session(profile), None);
        fs::remove_dir(&path).expect("remove empty test directory");
        assert!(!ledger.remember(Some(&path), ledger.start_selection(), "valid"));
        assert!(!path.exists());
        fs::write(&path, "invalid id").expect("write invalid preference");
        assert_eq!(TurnLedger::last_session(profile), None);
        fs::write(&path, vec![b'a'; 32_768]).expect("write oversized preference");
        assert_eq!(TurnLedger::last_session(profile), None);
    }
}
