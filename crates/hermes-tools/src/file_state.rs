// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What each agent session has seen of each local file, so `write_file` can
//! refuse to replace content the session never saw whole, or that changed on
//! disk since it did, and `patch` can warn when its target changed since the
//! session's last read.
//!
//! A read counts only once the model has been given its text unaltered, and
//! each read is settled by its own call, never by another read of the file:
//!
//! 1. `read_file` notes the bytes it read under the call's id ([`note_read`]),
//!    checking that its text is exactly that version's text or page.
//! 2. The registry records whether it returned that text unaltered (not
//!    truncated, masked or redacted) and what it returned ([`delivered`]).
//!    For a caller that shows the registry's result as it is, that settles
//!    the read.
//! 3. When the agent loop called (its call id is in [`CALL_PARAM`]), the read
//!    is settled only once the loop hands over the result as the model will
//!    see it, after its own budget cut ([`settle_view`]); the read counts if
//!    that text is exactly what the registry returned.
//!
//! A file too large for one view counts once pages taken at one version cover
//! every line. A read never settled counts for nothing.
//!
//! State lives in this process only: a new process starts with none, so an
//! existing file is read again before `write_file` replaces it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use hermes_core::file_edit::{CALL_PARAM, SESSION_PARAM};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Sessions kept, files kept per session, page ranges kept per file and
/// unsettled reads kept; past these the least recently used session, file or
/// read is forgotten, or the pages start again.
const MAX_SESSIONS: usize = 1024;
const MAX_FILES: usize = 4096;
const MAX_PAGES: usize = 256;
const MAX_PENDING: usize = 1024;

/// Turns the refusal off, as upstream's variable of the same name does.
const DISABLE_ENV: &str = "HERMES_DISABLE_FILE_STATE_GUARD";

/// A file's bytes: their length and SHA-256.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Version {
    len: usize,
    sha256: [u8; 32],
}

impl Version {
    fn of(bytes: &[u8]) -> Self {
        Self {
            len: bytes.len(),
            sha256: Sha256::digest(bytes).into(),
        }
    }
}

#[derive(Default)]
struct Seen {
    /// The version the session last read, in any view.
    last_read: Option<Version>,
    /// The version whose every line the session was shown unaltered, or
    /// wrote itself.
    full: Option<Version>,
    /// Lines (from 0, end exclusive) shown unaltered at `pages_of`, merged.
    pages: Vec<(usize, usize)>,
    pages_of: Option<Version>,
    used: u64,
}

/// A read `read_file` returned that is yet to be settled.
struct Pending {
    session: String,
    file: PathBuf,
    version: Version,
    lines: usize,
    start: usize,
    end: usize,
    /// What the registry returned, once it has, for the agent loop to match.
    delivered: Option<Version>,
    used: u64,
}

#[derive(Default)]
struct Session {
    files: HashMap<PathBuf, Seen>,
    used: u64,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    /// Keyed by session and call id, as providers reuse call ids.
    pending: HashMap<(String, String), Pending>,
    clock: u64,
}

impl State {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn seen(&mut self, session: &str, file: PathBuf) -> &mut Seen {
        let now = self.tick();
        if !self.sessions.contains_key(session) && self.sessions.len() >= MAX_SESSIONS {
            forget_least_used(&mut self.sessions, |s| s.used);
        }
        let session = self.sessions.entry(session.to_string()).or_default();
        session.used = now;
        if !session.files.contains_key(&file) && session.files.len() >= MAX_FILES {
            forget_least_used(&mut session.files, |s| s.used);
        }
        let seen = session.files.entry(file).or_default();
        seen.used = now;
        seen
    }

    fn peek(&self, session: &str, file: &Path) -> (Option<Version>, Option<Version>) {
        self.sessions
            .get(session)
            .and_then(|s| s.files.get(file))
            .map_or((None, None), |seen| (seen.full, seen.last_read))
    }

    /// Counts `read` as shown unaltered.
    fn credit(&mut self, read: Pending) {
        let seen = self.seen(&read.session, read.file);
        if seen.pages_of != Some(read.version) || seen.pages.len() >= MAX_PAGES {
            seen.pages_of = Some(read.version);
            seen.pages.clear();
        }
        seen.pages.push((read.start, read.end));
        seen.pages.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(seen.pages.len());
        for &(start, end) in &seen.pages {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        if read.lines == 0 || merged.first() == Some(&(0, read.lines)) {
            seen.full = Some(read.version);
        }
        seen.pages = merged;
    }
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn forget_least_used<V>(
    map: &mut HashMap<impl Clone + Eq + std::hash::Hash, V>,
    used: fn(&V) -> u64,
) {
    if let Some(key) = map
        .iter()
        .min_by_key(|(_, v)| used(v))
        .map(|(k, _)| k.clone())
    {
        map.remove(&key);
    }
}

fn session(params: &Value) -> &str {
    session_key(params.get(SESSION_PARAM).and_then(Value::as_str))
}

fn session_key(id: Option<&str>) -> &str {
    id.map(str::trim)
        .filter(|key| !key.is_empty())
        .unwrap_or("default")
}

fn call(params: &Value) -> Option<&str> {
    params
        .get(CALL_PARAM)
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

async fn current(file: &Path) -> Option<Version> {
    tokio::fs::read(file).await.ok().map(|b| Version::of(&b))
}

/// Gives a `read_file` call its own id when the agent loop gave it none, so
/// the read is settled by this call alone. Returns whether the agent loop
/// settles it ([`settle_view`]) rather than the registry.
pub fn prepare_call(tool: &str, params: &mut Value) -> bool {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if tool != "read_file" {
        return false;
    }
    if call(params).is_some() {
        return true;
    }
    if let Some(args) = params.as_object_mut() {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        args.insert(CALL_PARAM.to_string(), Value::from(format!("registry:{n}")));
    }
    false
}

/// The file a local file tool's `path` names, links resolved, or None when the
/// terminal backend is not local (its files are not on this machine) or the
/// path cannot be resolved here.
pub async fn tracked_file(path: &str) -> Option<PathBuf> {
    if crate::terminal_requirements::non_local_terminal_backend().is_some() {
        return None;
    }
    let path = crate::credential_guard::local_write_path(Path::new(path))?;
    Some(hermes_core::file_edit::edited_file(&path).await)
}

/// Returns whether `params` carries a call id that can settle a read.
pub fn has_call(params: &Value) -> bool {
    call(params).is_some()
}

fn insert_pending(
    params: &Value,
    call_id: &str,
    file: PathBuf,
    version: Version,
    lines: usize,
    start: usize,
    end: usize,
) {
    let key = (session(params).to_string(), call_id.to_string());
    let mut state = state();
    state.pending.remove(&key);
    if state.pending.len() >= MAX_PENDING {
        forget_least_used(&mut state.pending, |p| p.used);
    }
    let used = state.tick();
    let read = Pending {
        session: key.0.clone(),
        file,
        version,
        lines,
        start,
        end,
        delivered: None,
        used,
    };
    state.pending.insert(key, read);
}

fn match_read_slice(
    text: &str,
    offset: Option<u64>,
    limit: Option<u64>,
    content: &str,
) -> (usize, usize, usize, bool) {
    if offset.is_none() && limit.is_none() {
        let total = text.lines().count();
        return (total, 0, total, content == text);
    }
    let req_start = usize::try_from(offset.unwrap_or(0)).unwrap_or(usize::MAX);
    let req_end = limit.map_or(usize::MAX, |l| {
        usize::try_from(l).map_or(usize::MAX, |n| req_start.saturating_add(n))
    });
    let (mut total, mut rest, mut matches, mut emitted) = (0usize, content, true, false);
    for line in text.lines() {
        if matches && total >= req_start && total < req_end {
            if emitted {
                match rest.strip_prefix('\n') {
                    Some(after_nl) => rest = after_nl,
                    None => matches = false,
                }
            }
            if matches {
                match rest.strip_prefix(line) {
                    Some(after_line) => rest = after_line,
                    None => matches = false,
                }
            }
            emitted = true;
        }
        total += 1;
    }
    (
        total,
        req_start.min(total),
        req_end.min(total),
        matches && rest.is_empty(),
    )
}

/// Records a pending read directly from bytes already read from `file`,
/// avoiding a redundant second disk read while preserving exact version,
/// line-span, and external-modification detection semantics.
pub fn note_read_snapshot(
    params: &Value,
    file: PathBuf,
    bytes: &[u8],
    lines: usize,
    start: usize,
    end: usize,
) {
    hermes_core::file_edit::set_view_settler(settle_view);
    if let Some(call_id) = call(params) {
        insert_pending(params, call_id, file, Version::of(bytes), lines, start, end);
    }
}

/// Notes that `read_file` call `params` returned `content` from `file`, read
/// from line `offset` (from 0) for `limit` lines. It counts only once settled,
/// and only if `content` is exactly the file's current text, or those lines.
pub async fn note_read(
    params: &Value,
    file: &Path,
    offset: Option<u64>,
    limit: Option<u64>,
    content: &str,
) {
    // Installed here, lazily: a read can be pending only once this has run.
    hermes_core::file_edit::set_view_settler(settle_view);
    let Some(call_id) = call(params) else {
        return;
    };
    let Ok(bytes) = tokio::fs::read(file).await else {
        return;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return;
    };
    let (lines, start, end, matches) = match_read_slice(text, offset, limit, content);
    if matches {
        insert_pending(
            params,
            call_id,
            file.to_path_buf(),
            Version::of(&bytes),
            lines,
            start,
            end,
        );
    } else {
        // Otherwise the file changed between the backend's read and this one:
        // the version the model saw is unknown, so the read counts for nothing.
        let key = (session(params).to_string(), call_id.to_string());
        state().pending.remove(&key);
    }
}

/// Records what dispatch returned for the `tool` call `params`: `intact` when
/// it is the handler's text unaltered, `returned` the exact string returned.
/// With `deferred` (see [`prepare_call`]) the agent loop settles the read;
/// otherwise this does. Any tool but `read_file` is ignored.
pub fn delivered(tool: &str, params: &Value, intact: bool, returned: &str, deferred: bool) {
    if tool != "read_file" {
        return;
    }
    let Some(call) = call(params) else {
        return;
    };
    let key = (session(params).to_string(), call.to_string());
    let mut state = state();
    let Some(mut read) = state.pending.remove(&key) else {
        return;
    };
    let file = read.file.clone();
    state.seen(&read.session, file).last_read = Some(read.version);
    if !intact {
        return;
    }
    if deferred {
        read.delivered = Some(Version::of(returned.as_bytes()));
        state.pending.insert(key, read);
    } else {
        state.credit(read);
    }
}

/// Settles session `session_id`'s call `call_id` with `shown`, its result as
/// the model will see it: the read counts only if `shown` is exactly what the
/// registry returned.
pub fn settle_view(session_id: Option<&str>, call_id: &str, shown: &str) {
    let key = (session_key(session_id).to_string(), call_id.to_string());
    let mut state = state();
    let Some(read) = state.pending.remove(&key) else {
        return;
    };
    if read.delivered == Some(Version::of(shown.as_bytes())) {
        state.credit(read);
    }
}

/// Why `write_file` must not replace `file` (named `path` by the model), or
/// None. Call it holding the file's edit lock. A file that does not exist, or
/// is not a regular file, is left to the backend.
pub async fn write_refusal(params: &Value, path: &str, file: &Path) -> Option<String> {
    if std::env::var(DISABLE_ENV).is_ok_and(|v| v.trim() == "1") {
        return None;
    }
    match tokio::fs::metadata(file).await {
        Ok(meta) if meta.is_file() => {}
        _ => return None,
    }
    let bytes = tokio::fs::read(file).await.ok();
    let current = bytes.as_deref().map(Version::of);
    let (full, last_read) = state().peek(session(params), file);
    if current.is_some() && full == current {
        return None;
    }
    if bytes
        .as_deref()
        .is_some_and(|b| std::str::from_utf8(b).is_err())
    {
        return Some(format!(
            "Refusing to overwrite {path}: it is not UTF-8 text, so read_file cannot show it and \
             this session cannot have seen it. The file was NOT modified. Replace it with the \
             terminal only if the user means its current content to be discarded."
        ));
    }
    let reason = unseen_reason(path, last_read, current);
    Some(format!(
        "Refusing to overwrite {path}: {reason} The file was NOT modified. Reload the current \
         contents with read_file (every page, for a file that needs offset/limit), merge the \
         requested change, then call write_file again. For small edits, prefer patch so existing \
         unrelated changes are preserved."
    ))
}

/// Why `write_file` must not replace `path`, UTF-8 text the session has not
/// seen whole: it changed since `last_read`, or was never fully read.
fn unseen_reason(path: &str, last_read: Option<Version>, current: Option<Version>) -> String {
    if last_read.is_some() && last_read != current {
        return format!(
            "{path} was modified since you last read it (external edit or concurrent agent). \
             Re-read the file before writing."
        );
    }
    // read_file shows a notebook as its cells, which earn no write credit.
    let notebook = crate::tools::doc_extract::document_kind(path)
        == Some(crate::tools::doc_extract::Kind::Notebook);
    let raw = if notebook {
        " read_file shows a notebook as its cells: read it with raw: true to see its JSON."
    } else {
        ""
    };
    format!(
        "{path} exists but this session has not seen its full current content (never read, \
         patched without a later full read, or only a partial, truncated or redacted view). \
         Read the file (every page of it, if it needs offset/limit) or use patch for a \
         targeted edit; a stale conversation copy must not overwrite the current disk \
         content. If read_file cannot show it whole (a secret is redacted from it, or a \
         line is too long), edit it with patch.{raw}"
    )
}

/// Notes the session's own successful `write_file` of `content` to `file`:
/// the session knows the whole file while the disk holds exactly that.
pub async fn note_write(params: &Value, file: &Path, content: &str) {
    let on_disk = current(file).await;
    let written = Version::of(content.as_bytes());
    let mut state = state();
    let seen = state.seen(session(params), file.to_path_buf());
    if on_disk == Some(written) {
        seen.full = Some(written);
        seen.last_read = Some(written);
    } else {
        seen.full = None;
    }
}

/// The warning for a `patch` of `file` (named `path`) that changed since the
/// session last read it, or None. A file never read gets none.
pub async fn patch_warning(params: &Value, path: &str, file: &Path) -> Option<String> {
    let (_, last_read) = state().peek(session(params), file);
    let last_read = last_read?;
    (current(file).await != Some(last_read)).then(|| {
        format!(
            "Warning: {path} was modified since you last read it (external edit or concurrent \
             agent). The content you read may be stale. Consider re-reading the file to verify \
             before writing."
        )
    })
}

/// Notes the session's own successful `patch` of `file`. The session saw only
/// what it replaced, so a later `write_file` needs a fresh full read.
pub async fn note_patch(params: &Value, file: &Path) {
    let now = current(file).await;
    let mut state = state();
    let seen = state.seen(session(params), file.to_path_buf());
    seen.full = None;
    seen.last_read = now;
}

#[cfg(test)]
#[path = "file_state_tests.rs"]
mod tests;
