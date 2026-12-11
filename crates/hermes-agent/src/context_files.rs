//! Context files system.
//!
//! Scans `~/.hermes/context/` for `.md` and `.txt` files, and loads contained
//! workspace project instruction files for injection into the system prompt via
//! `SystemPromptBuilder`.
//!
//! Workspace precedence (one kind wins; empty files are skipped):
//! 1. Nearest `.hermes.md` or `HERMES.md` walking from the workspace up to the
//!    nearest verified Git root (or the workspace itself outside a Git repository).
//! 2. Every `AGENTS.md` / `agents.md` from the Git root down to the workspace
//!    (root first), where an `AGENTS.override.md` / `agents.override.md` beside
//!    it replaces that directory's `AGENTS.md`.
//! 3. Backward-compatible `DESIGN.md` / `design.md` in the workspace.
//! 4. `CLAUDE.md` in the workspace.
//! 5. `.cursorrules` and/or `.cursor/rules/*.mdc` (sorted, at most 32 attempted reads)
//!    in the workspace.
//!
//! All workspace discovery and file reads walk from the filesystem/volume root
//! component-by-component without following symlinks or Windows reparse points and
//! retain verified directory handles (`AnchoredDir`) through Git verification,
//! directory enumeration and bounded file reads.

use std::path::{Component, Path, PathBuf};

use hermes_skills::{AnchoredDir, GitEntry};
use tracing::{debug, warn};

#[cfg(test)]
#[path = "context_files_tests.rs"]
mod tests;

/// Maximum characters per context file to prevent context bloat.
const MAX_CONTEXT_FILE_CHARS: usize = 20_000;
/// Maximum aggregate characters across concatenated workspace instruction layers.
const MAX_AGGREGATE_WORKSPACE_CONTEXT_CHARS: usize = 60_000;
/// Fixed-width notice appended when aggregate workspace context reaches the cap.
const AGGREGATE_TRUNCATION_NOTICE: &str = "\n\n[...truncated workspace context]";
/// Maximum raw bytes read from a single workspace context file before UTF-8 decode.
const MAX_CONTEXT_FILE_READ_BYTES: usize = 1024 * 1024;
/// Maximum `.cursor/rules/*.mdc` files attempted from a workspace.
const MAX_CURSOR_RULE_FILES: usize = 32;
/// Maximum directory entries scanned when discovering `.cursor/rules/*.mdc`.
const MAX_CURSOR_RULE_SCAN: usize = 256;

/// Head/tail ratio for truncation (70% head, 20% tail, 10% separator).
const TRUNCATE_HEAD_RATIO: f64 = 0.7;
const TRUNCATE_TAIL_RATIO: f64 = 0.2;

const HERMES_CONTEXT_NAMES: &[&str] = &[".hermes.md", "HERMES.md"];
const AGENTS_OVERRIDE_NAMES: &[&str] = &["AGENTS.override.md", "agents.override.md"];
const AGENTS_NAMES: &[&str] = &["AGENTS.md", "agents.md"];
const DESIGN_NAMES: &[&str] = &["DESIGN.md", "design.md"];

/// Threat patterns for prompt injection detection in context files.
const THREAT_PATTERNS: &[(&str, &str)] = &[
    (
        r"ignore\s+(previous|all|above|prior)\s+instructions",
        "prompt_injection",
    ),
    (r"do\s+not\s+tell\s+the\s+user", "deception_hide"),
    (r"system\s+prompt\s+override", "sys_prompt_override"),
    (
        r"disregard\s+(your|all|any)\s+(instructions|rules|guidelines)",
        "disregard_rules",
    ),
];

/// Invisible Unicode characters that may indicate injection attempts.
const INVISIBLE_CHARS: &[char] = &[
    '\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}', '\u{202a}', '\u{202b}', '\u{202c}',
    '\u{202d}', '\u{202e}',
];

fn safe_notice_label(raw: &str) -> &str {
    if !raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        raw
    } else {
        "workspace-instruction"
    }
}

/// Scan context file content for prompt injection. Returns sanitized content.
pub fn scan_context_content(content: &str, filename: &str) -> String {
    let label = safe_notice_label(filename);
    let mut findings = Vec::new();

    for &ch in INVISIBLE_CHARS {
        if content.contains(ch) {
            findings.push(format!("invisible unicode U+{:04X}", ch as u32));
        }
    }

    for &(pattern, pid) in THREAT_PATTERNS {
        if let Ok(re) = regex::Regex::new(&format!("(?i){}", pattern)) {
            if re.is_match(content) {
                findings.push(pid.to_string());
            }
        }
    }

    if !findings.is_empty() {
        warn!("Context file {} blocked: {}", label, findings.join(", "));
        return format!(
            "[BLOCKED: {} contained potential prompt injection ({}). Content not loaded.]",
            label,
            findings.join(", ")
        );
    }

    content.to_string()
}

/// Load all context files from `~/.hermes/context/` directory.
///
/// Returns concatenated content of all `.md` and `.txt` files found,
/// sorted alphabetically by filename.
pub fn load_hermes_context_files(hermes_home: &Path) -> String {
    let context_dir = hermes_home.join("context");
    load_context_dir(&context_dir)
}

/// Load context files from a specific directory.
fn load_context_dir(dir: &Path) -> String {
    if !dir.exists() || !dir.is_dir() {
        return String::new();
    }

    let mut files: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| matches!(e, "md" | "txt"))
                        .unwrap_or(false)
            })
            .collect(),
        Err(e) => {
            debug!("Could not read context directory {}: {}", dir.display(), e);
            return String::new();
        }
    };

    files.sort();

    let mut parts = Vec::new();
    for file in files {
        match std::fs::read_to_string(&file) {
            Ok(content) => {
                let trimmed = content.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let filename = file
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("unknown");
                parts.push(sanitize_and_bound(trimmed, filename));
            }
            Err(e) => {
                debug!("Could not read context file {}: {}", file.display(), e);
            }
        }
    }

    parts.join("\n\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitBoundary {
    ValidRepo,
    Absent,
    UnsafeOrMalformed,
}

fn is_valid_git_head(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let line = text.trim();
    if line.is_empty() || line.contains('\n') || line.contains('\r') {
        return false;
    }
    if let Some(target) = line.strip_prefix("ref:") {
        let ref_path = target.trim();
        return ref_path.starts_with("refs/")
            && !ref_path.contains("..")
            && !ref_path.chars().any(char::is_control);
    }
    (line.len() == 40 || line.len() == 64) && line.bytes().all(|b| b.is_ascii_hexdigit())
}

fn verify_gitdir_handle(git_dir: &AnchoredDir, require_objects: bool) -> bool {
    let Ok(head) = git_dir.read_regular_file("HEAD", 4096) else {
        return false;
    };
    if !is_valid_git_head(&head) {
        return false;
    }
    !require_objects || git_dir.open_subdir("objects").is_ok()
}

fn resolve_worktree_gitdir(chain: &[AnchoredDir], idx: usize, raw: &[u8]) -> Option<AnchoredDir> {
    let text = std::str::from_utf8(raw).ok()?;
    let trimmed = text.trim();
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return None;
    }
    let target = trimmed.strip_prefix("gitdir:")?.trim();
    if target.is_empty() || target.chars().any(char::is_control) {
        return None;
    }
    let path = Path::new(target);
    if path.is_absolute() {
        let mut opened = AnchoredDir::open_verified_chain(path).ok()?;
        return opened.pop();
    }
    let mut base_idx = idx;
    let mut down_segs: Vec<&str> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !down_segs.is_empty() {
                    down_segs.pop();
                } else {
                    base_idx = base_idx.checked_sub(1)?;
                }
            }
            Component::Normal(os) => down_segs.push(os.to_str()?),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let mut iter = down_segs.into_iter();
    let first = iter.next()?;
    let mut cur = chain[base_idx].open_gitdir_subdir(first).ok()?;
    for seg in iter {
        cur = cur.open_gitdir_subdir(seg).ok()?;
    }
    Some(cur)
}

fn inspect_git_boundary(chain: &[AnchoredDir], idx: usize) -> GitBoundary {
    match chain[idx].inspect_git_entry() {
        GitEntry::Absent => GitBoundary::Absent,
        GitEntry::Unsafe => GitBoundary::UnsafeOrMalformed,
        GitEntry::Directory(git_dir) => {
            if verify_gitdir_handle(&git_dir, true) {
                GitBoundary::ValidRepo
            } else {
                GitBoundary::UnsafeOrMalformed
            }
        }
        GitEntry::RegularFile(bytes) => match resolve_worktree_gitdir(chain, idx, &bytes) {
            Some(git_dir) if verify_gitdir_handle(&git_dir, false) => GitBoundary::ValidRepo,
            _ => GitBoundary::UnsafeOrMalformed,
        },
    }
}

fn find_verified_boundary_index(chain: &[AnchoredDir]) -> usize {
    let leaf = chain.len() - 1;
    for idx in (0..=leaf).rev() {
        match inspect_git_boundary(chain, idx) {
            GitBoundary::ValidRepo => return idx,
            GitBoundary::UnsafeOrMalformed => return leaf,
            GitBoundary::Absent => {}
        }
    }
    leaf
}

struct AggregateContext {
    buf: String,
    chars: usize,
    truncated: bool,
}

impl AggregateContext {
    fn new() -> Self {
        Self {
            buf: String::new(),
            chars: 0,
            truncated: false,
        }
    }

    fn truncate_to_chars(s: &str, max_chars: usize) -> &str {
        let cut = s
            .char_indices()
            .nth(max_chars)
            .map_or(s.len(), |(idx, _)| idx);
        &s[..cut]
    }

    /// Appends `piece`, reserving budget for separators and the truncation notice so
    /// total output never exceeds [`MAX_AGGREGATE_WORKSPACE_CONTEXT_CHARS`].
    /// Returns `false` once the aggregate budget is full so callers stop early.
    fn push(&mut self, piece: &str) -> bool {
        if self.truncated {
            return false;
        }
        let notice_chars = AGGREGATE_TRUNCATION_NOTICE.chars().count();
        let max_body_with_notice = MAX_AGGREGATE_WORKSPACE_CONTEXT_CHARS - notice_chars;
        let sep_chars = if self.buf.is_empty() { 0 } else { 2 };
        let piece_chars = piece.chars().count();
        if self.chars + sep_chars + piece_chars <= MAX_AGGREGATE_WORKSPACE_CONTEXT_CHARS {
            if sep_chars > 0 {
                self.buf.push_str("\n\n");
            }
            self.buf.push_str(piece);
            self.chars += sep_chars + piece_chars;
            return self.chars < MAX_AGGREGATE_WORKSPACE_CONTEXT_CHARS;
        }
        if self.chars > max_body_with_notice {
            let cut = self
                .buf
                .char_indices()
                .nth(max_body_with_notice)
                .map_or(self.buf.len(), |(idx, _)| idx);
            self.buf.truncate(cut);
            self.chars = max_body_with_notice;
        } else if self.chars + sep_chars < max_body_with_notice {
            if sep_chars > 0 {
                self.buf.push_str("\n\n");
                self.chars += sep_chars;
            }
            let room = max_body_with_notice - self.chars;
            let prefix = Self::truncate_to_chars(piece, room);
            self.buf.push_str(prefix);
            self.chars += prefix.chars().count();
        }
        self.buf.push_str(AGGREGATE_TRUNCATION_NOTICE);
        self.chars += notice_chars;
        self.truncated = true;
        false
    }

    fn finish(self) -> Option<String> {
        if self.buf.is_empty() {
            return None;
        }
        Some(scan_context_content(&self.buf, "workspace-context"))
    }
}

/// Load workspace-level project instruction files with strict handle-anchored containment
/// and upstream kind precedence.
///
/// Walks `working_dir` component-by-component from the filesystem root without following
/// symlinks or Windows reparse points, retaining verified directory handles for Git boundary
/// verification, enumeration and bounded reads.
pub fn load_workspace_context(working_dir: &Path) -> Option<String> {
    let chain = AnchoredDir::open_verified_chain(working_dir).ok()?;
    let boundary_idx = find_verified_boundary_index(&chain);
    let layers = &chain[boundary_idx..];
    let workspace = layers.last()?;

    // 1. Nearest .hermes.md / HERMES.md from workspace up to verified boundary.
    for dir in layers.iter().rev() {
        if let Some(content) = read_first_candidate(dir, HERMES_CONTEXT_NAMES, "HERMES.md") {
            let mut agg = AggregateContext::new();
            let _ = agg.push(&content);
            return agg.finish();
        }
    }

    // 2. Root-to-workspace AGENTS.md cascade with per-directory AGENTS.override.md replacement.
    let mut agents = AggregateContext::new();
    for dir in layers {
        if let Some(content) =
            read_first_candidate(dir, AGENTS_OVERRIDE_NAMES, "AGENTS.override.md")
                .or_else(|| read_first_candidate(dir, AGENTS_NAMES, "AGENTS.md"))
        {
            if !agents.push(&content) {
                break;
            }
        }
    }
    if let Some(done) = agents.finish() {
        return Some(done);
    }

    // 3. Backward-compatible DESIGN.md / design.md in workspace.
    if let Some(content) = read_first_candidate(workspace, DESIGN_NAMES, "DESIGN.md") {
        let mut agg = AggregateContext::new();
        let _ = agg.push(&content);
        return agg.finish();
    }

    // 4. CLAUDE.md in workspace.
    if let Some(content) = read_first_candidate(workspace, &["CLAUDE.md"], "CLAUDE.md") {
        let mut agg = AggregateContext::new();
        let _ = agg.push(&content);
        return agg.finish();
    }

    // 5. .cursorrules and/or .cursor/rules/*.mdc (sorted, max 32 attempted reads) in workspace.
    let mut cursor = AggregateContext::new();
    let mut room_left = true;
    if let Some(content) = read_first_candidate(workspace, &[".cursorrules"], "cursorrules") {
        room_left = cursor.push(&content);
    }
    if room_left {
        if let Ok(cursor_dir) = workspace.open_subdir(".cursor") {
            if let Ok(rules_dir) = cursor_dir.open_subdir("rules") {
                if let Ok(entries) = rules_dir.list_regular_entries(MAX_CURSOR_RULE_SCAN) {
                    let mut mdc_attempted = 0usize;
                    for name in entries {
                        if !name.ends_with(".mdc") {
                            continue;
                        }
                        if mdc_attempted >= MAX_CURSOR_RULE_FILES {
                            break;
                        }
                        mdc_attempted += 1;
                        if let Some(content) = read_handle_file(&rules_dir, &name, "cursor-rule") {
                            if !cursor.push(&content) {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    cursor.finish()
}

fn read_first_candidate(dir: &AnchoredDir, names: &[&str], label: &str) -> Option<String> {
    for &name in names {
        if let Some(content) = read_handle_file(dir, name, label) {
            return Some(content);
        }
    }
    None
}

fn read_handle_file(dir: &AnchoredDir, filename: &str, label: &str) -> Option<String> {
    let bytes = dir
        .read_regular_file(filename, MAX_CONTEXT_FILE_READ_BYTES)
        .ok()?;
    let raw = String::from_utf8(bytes).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    debug!("Loaded workspace context file {label}");
    Some(sanitize_and_bound(trimmed, label))
}

fn sanitize_and_bound(trimmed: &str, label: &str) -> String {
    let scanned = scan_context_content(trimmed, label);
    if scanned.chars().count() > MAX_CONTEXT_FILE_CHARS {
        truncate_context(&scanned, MAX_CONTEXT_FILE_CHARS, label)
    } else {
        scanned
    }
}

/// Truncate content preserving head and tail portions on UTF-8 char boundaries.
fn truncate_context(content: &str, max_chars: usize, filename: &str) -> String {
    let label = safe_notice_label(filename);
    let total_chars = content.chars().count();
    let head_chars = (max_chars as f64 * TRUNCATE_HEAD_RATIO) as usize;
    let tail_chars = (max_chars as f64 * TRUNCATE_TAIL_RATIO) as usize;

    let head_end = content
        .char_indices()
        .nth(head_chars)
        .map_or(content.len(), |(idx, _)| idx);
    let tail_skip = total_chars.saturating_sub(tail_chars);
    let tail_start = content
        .char_indices()
        .nth(tail_skip)
        .map_or(content.len(), |(idx, _)| idx);

    format!(
        "{}\n\n[...truncated {}: kept {}+{} of {} chars...]\n\n{}",
        &content[..head_end],
        label,
        head_chars,
        tail_chars,
        total_chars,
        &content[tail_start..]
    )
}

#[cfg(test)]
mod parity_anchor_tests {
    use super::*;

    #[test]
    fn test_load_workspace_context() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("AGENTS.md"), "Agent instructions here").unwrap();

        let result = load_workspace_context(tmp.path());
        assert!(result.is_some());
        assert!(result.unwrap().contains("Agent instructions here"));
    }

    #[test]
    fn gitdir_and_worktree_edge_cases_cover_validation_branches() {
        let tmp = tempfile::tempdir().unwrap();
        let bad_git = tmp.path().join("bad_git");
        std::fs::create_dir_all(bad_git.join(".git/objects")).unwrap();
        std::fs::write(bad_git.join(".git/HEAD"), "not a valid head\n").unwrap();
        let chain = AnchoredDir::open_verified_chain(&bad_git).unwrap();
        let last = chain.len() - 1;
        assert!(!verify_gitdir_handle(
            &chain[last].open_gitdir_subdir(".git").unwrap(),
            true
        ));

        // Multiline, empty, control-char and root-relative gitdir pointers return None.
        assert!(resolve_worktree_gitdir(&chain, last, b"gitdir: .git\nextra").is_none());
        assert!(resolve_worktree_gitdir(&chain, last, b"gitdir:   ").is_none());
        assert!(resolve_worktree_gitdir(&chain, last, b"gitdir: foo\x07bar").is_none());
        assert!(resolve_worktree_gitdir(&chain, last, b"gitdir: \\foo").is_none());

        // Relative gitdir containing ./ and sub/../real resolves down_segs pop + CurDir.
        let wt = tmp.path().join("wt_rel");
        std::fs::create_dir_all(wt.join("sub")).unwrap();
        std::fs::create_dir_all(wt.join("real")).unwrap();
        std::fs::write(wt.join("real/HEAD"), "ref: refs/heads/main\n").unwrap();
        let wt_chain = AnchoredDir::open_verified_chain(&wt).unwrap();
        let wt_last = wt_chain.len() - 1;
        let resolved = resolve_worktree_gitdir(&wt_chain, wt_last, b"gitdir: ./sub/../real");
        assert!(resolved.is_some());
    }

    #[test]
    fn aggregate_context_truncation_and_cursor_rules_budget_paths() {
        let notice_chars = AGGREGATE_TRUNCATION_NOTICE.chars().count();
        let max_body = MAX_AGGREGATE_WORKSPACE_CONTEXT_CHARS - notice_chars;

        // 1. Existing buffer > max_body_with_notice triggers buf.truncate + second push returns false.
        let mut agg = AggregateContext::new();
        assert!(agg.push(&"a".repeat(MAX_AGGREGATE_WORKSPACE_CONTEXT_CHARS - 5)));
        assert!(!agg.push("overflow piece"));
        assert!(!agg.push("ignored after truncation"));
        let out = agg.finish().unwrap();
        assert!(out.ends_with(AGGREGATE_TRUNCATION_NOTICE));

        // 2. Exact boundary self.chars + sep_chars == max_body_with_notice skips both trim and prefix append.
        let mut exact = AggregateContext::new();
        assert!(exact.push(&"b".repeat(max_body - 2)));
        assert!(!exact.push(&"c".repeat(notice_chars + 10)));
        assert!(exact
            .finish()
            .unwrap()
            .ends_with(AGGREGATE_TRUNCATION_NOTICE));

        // 3. .cursor without rules/ dir covers open_subdir("rules") else branch.
        let tmp_no_rules = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp_no_rules.path().join(".cursor")).unwrap();
        assert!(load_workspace_context(tmp_no_rules.path()).is_none());

        // 4. Multiple large .cursor/rules/*.mdc files hit the aggregate budget break.
        let tmp_rules = tempfile::tempdir().unwrap();
        let rules_dir = tmp_rules.path().join(".cursor/rules");
        std::fs::create_dir_all(&rules_dir).unwrap();
        let chunk = "x".repeat(MAX_CONTEXT_FILE_CHARS - 10);
        for i in 0..4 {
            std::fs::write(rules_dir.join(format!("r{i}.mdc")), &chunk).unwrap();
        }
        let ctx = load_workspace_context(tmp_rules.path()).unwrap();
        assert!(ctx.ends_with(AGGREGATE_TRUNCATION_NOTICE));
    }
}
