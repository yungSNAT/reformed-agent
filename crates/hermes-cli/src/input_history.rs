// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The prompts that Up brings back, saved in the profile for the next start.

use std::fs::{create_dir_all, File, OpenOptions};
use std::io;
use std::path::Path;
use std::time::Duration;

use hermes_core::secret_values::is_secret_name;
use hermes_intelligence::redact::holds_credential;

use crate::app::App;

/// The file's name in the profile's own folder.
pub(crate) const FILE_NAME: &str = ".hermes_history";
const MAX_PROMPTS: usize = 1000;
/// 16 KiB. A longer prompt, such as a pasted log, is not saved.
const MAX_PROMPT_BYTES: usize = 16_384;
/// 64 MiB.
const MAX_FILE_BYTES: usize = 67_108_864;
/// How often a save tries again whilst another program has the file, and how long it waits each
/// time. The interface stands still in the meantime.
const LOCK_RETRIES: u32 = 20;
const LOCK_PAUSE: Duration = Duration::from_millis(10);

/// The saved prompts, oldest first. Each is a run of lines that start with `+`. Any other line,
/// damaged or not, only ends the prompt before it.
pub(crate) fn load(path: &Path) -> io::Result<Vec<String>> {
    let bytes = match crate::fs_bounded::read_regular_file_bounded(path, MAX_FILE_BYTES) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        read => read?,
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    Ok(lines
        .split(|line| !line.starts_with('+'))
        .filter(|prompt| !prompt.is_empty())
        .map(|prompt| {
            let lines: Vec<&str> = prompt.iter().map(|line| &line[1..]).collect();
            lines.join("\n")
        })
        .collect())
}

/// Adds a prompt to the file, which only its owner can read. A repeat of the last prompt, a very
/// long one or one that may hold a credential is left out. It fails when another program keeps the
/// file locked.
pub(crate) fn save(path: &Path, prompt: &str) -> io::Result<()> {
    if prompt.len() > MAX_PROMPT_BYTES || may_hold_credential(prompt) {
        return Ok(());
    }
    // Held until the file is replaced, so that 2 chats cannot drop each other's prompt.
    let _lock = lock(path)?;
    let mut prompts = load(path)?;
    if prompts.last().is_some_and(|last| last == prompt) {
        return Ok(());
    }
    prompts.push(prompt.to_string());
    let oldest = prompts.len().saturating_sub(MAX_PROMPTS);
    let text: String = prompts[oldest..]
        .iter()
        .map(|prompt| format!("\n+{}\n", prompt.replace('\n', "\n+")))
        .collect();
    hermes_config::atomic_write_owner_only(path, text.as_bytes())
        .map_err(|err| io::Error::other(err.to_string()))
}

/// Locks the empty file beside `path`, as `path` itself is replaced by each save.
fn lock(path: &Path) -> io::Result<File> {
    path.parent().map_or(Ok(()), create_dir_all)?;
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_added_extension("lock"))?;
    for _ in 0..LOCK_RETRIES {
        if file.try_lock().is_ok() {
            return Ok(file);
        }
        std::thread::sleep(LOCK_PAUSE);
    }
    file.try_lock().map(|()| file).map_err(io::Error::from)
}

/// Whether a prompt holds a credential, or is a command that names one, such as
/// `/config set api_key <value>`.
fn may_hold_credential(prompt: &str) -> bool {
    holds_credential(prompt)
        || (prompt.starts_with('/') && prompt.split_whitespace().any(is_secret_name))
}

impl App {
    /// Adds a prompt to those that Up brings back, unless it repeats the last one. The full
    /// screen, which has a stream handle, also saves it for the next start.
    pub(crate) fn remember_input(&mut self, prompt: &str) {
        if self.input_history.last().is_none_or(|last| last != prompt) {
            self.input_history.push(prompt.to_string());
        }
        self.history_index = self.input_history.len();
        if self.stream_handle.is_some() {
            let path = self.state_root.join(FILE_NAME);
            if let Err(err) = save(&path, prompt) {
                tracing::warn!("Could not save the prompt history: {err}");
            }
        }
    }

    /// Puts the prompts saved by earlier sessions before those of this one.
    pub(crate) fn load_input_history(&mut self) {
        let path = self.state_root.join(FILE_NAME);
        match load(&path) {
            Ok(saved) => {
                self.input_history.splice(0..0, saved);
                self.history_index = self.input_history.len();
            }
            Err(err) => tracing::warn!("Could not read the prompt history: {err}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_prompts_come_back_in_order_from_an_owner_only_file() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(FILE_NAME);
        assert!(load(&path).unwrap().is_empty());
        for prompt in ["first", "+two\n\nlines", "+two\n\nlines", "first"] {
            save(&path, prompt).unwrap();
        }
        assert_eq!(load(&path).unwrap(), ["first", "+two\n\nlines", "first"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn chats_that_save_together_keep_every_saved_prompt() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(FILE_NAME);
        let saved = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for chat in 0..4 {
                let (path, saved) = (&path, &saved);
                scope.spawn(move || {
                    for prompt in 0..10 {
                        // On a busy disk, one may wait too long and is then skipped.
                        if save(path, &format!("{chat} {prompt}")).is_ok() {
                            saved.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        let saved = saved.into_inner();
        assert!(saved > 0);
        assert_eq!(load(&path).unwrap().len(), saved);
    }

    #[test]
    fn a_locked_history_is_skipped_soon_and_saved_again_later() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(FILE_NAME);
        save(&path, "first").unwrap();
        let held = hermes_config::loader::lock_for_update(&path).unwrap();
        let start = std::time::Instant::now();
        assert!(save(&path, "skipped").is_err());
        let waited = start.elapsed();
        assert!(waited >= LOCK_PAUSE * LOCK_RETRIES, "{waited:?}");
        // Far below the 15 seconds that other files wait, even on a slow computer.
        assert!(waited < Duration::from_secs(5), "{waited:?}");
        drop(held);
        save(&path, "later").unwrap();
        assert_eq!(load(&path).unwrap(), ["first", "later"]);
    }

    #[test]
    fn a_damaged_file_gives_the_prompts_that_are_left() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(FILE_NAME);
        let damaged = b"\xff\xfe\0\n+kept\n# 2026-01-01\n\n+also \xff\n+kept";
        std::fs::write(&path, damaged).unwrap();
        assert_eq!(load(&path).unwrap(), ["kept", "also \u{fffd}\nkept"]);
        save(&path, "new").unwrap();
        assert_eq!(load(&path).unwrap().last().unwrap(), "new");

        // A folder in its place is reported and left alone.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(load(&path).is_err());
        assert!(save(&path, "new").is_err());
        assert!(path.is_dir());
    }

    #[test]
    fn long_prompts_and_credentials_stay_out_and_old_prompts_drop_off() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(FILE_NAME);
        let full: String = (0..MAX_PROMPTS).map(|i| format!("\n+{i}\n")).collect();
        std::fs::write(&path, full).unwrap();
        hermes_core::secret_values::register("fixture", "made-up-history-value-1");
        for prompt in [
            "use made-up-history-value-1 here".to_string(),
            format!("my key is sk-{}", "a1b2".repeat(8)),
            "/config set api_key made-up".to_string(),
            "x".repeat(MAX_PROMPT_BYTES + 1),
        ] {
            save(&path, &prompt).unwrap();
        }
        let prompts = load(&path).unwrap();
        assert_eq!(prompts.len(), MAX_PROMPTS);
        assert_eq!((prompts[0].as_str(), prompts[999].as_str()), ("0", "999"));

        for prompt in [
            "what is an api_key".to_string(),
            "write to someone@example.com about 192.0.2.1".to_string(),
            "x".repeat(MAX_PROMPT_BYTES),
        ] {
            save(&path, &prompt).unwrap();
            assert_eq!(load(&path).unwrap().last(), Some(&prompt));
        }
        let prompts = load(&path).unwrap();
        assert_eq!((prompts.len(), prompts[0].as_str()), (MAX_PROMPTS, "3"));
    }
}
