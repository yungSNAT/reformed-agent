// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! What `skills audit` and `skills quality` read, and how they judge it.
//!
//! Neither command follows a link inside a skill folder or reads more than
//! [`MAX_SCAN_BYTES`] of one file. A skill folder that is itself a link is
//! resolved once and read like any other, as the skills store loads it. The
//! audit reports everything it could not read as a critical finding, so its
//! verdict never rests on content it did not see.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use tokio::io::AsyncReadExt;

/// The per-file bound the skills guard already applies to installed skills.
const MAX_SCAN_BYTES: usize = hermes_skills::MAX_SINGLE_SKILL_FILE_BYTES;

/// Pattern, description and severity of every audit rule, in report order.
const AUDIT_RULES: &[(&str, &str, &str)] = &[
    // Shell injection (critical)
    (
        r"(?i)\b(rm\s+-rf|mkfs|dd\s+if=)",
        "Shell command injection (destructive command)",
        "critical",
    ),
    (
        r"(?i)(:\(\)\{.*;\}|fork\s+bomb)",
        "Fork bomb pattern",
        "critical",
    ),
    (
        r"(?i)\b(sudo\s+|su\s+-\s)",
        "Privilege escalation attempt",
        "critical",
    ),
    (
        r"(?i)(export\s+PATH|PATH\s*=\s*/)",
        "PATH environment manipulation",
        "critical",
    ),
    (
        r"(?i)chmod\s+[0-7]*777",
        "Overly permissive file permissions",
        "critical",
    ),
    (
        r"(?i)\beval\s*\(",
        "Dynamic code evaluation (eval)",
        "critical",
    ),
    (
        r"(?i)\bexec\s*\(",
        "Dynamic code execution (exec)",
        "critical",
    ),
    (
        r"(?i)(os\.system|subprocess\.call|subprocess\.run|subprocess\.Popen)",
        "Subprocess execution",
        "critical",
    ),
    // Path traversal (critical)
    (r"\.\.[\\/]", "Path traversal (../)", "critical"),
    // Internal network URLs (warning)
    (
        r"(?i)://127\.0\.0\.1",
        "Internal network URL (127.0.0.1)",
        "warning",
    ),
    (
        r"(?i)://localhost",
        "Internal network URL (localhost)",
        "warning",
    ),
    (
        r"(?i)://10\.\d+\.\d+\.\d+",
        "Internal network URL (10.x.x.x)",
        "warning",
    ),
    (
        r"(?i)://192\.168\.\d+\.\d+",
        "Internal network URL (192.168.x.x)",
        "warning",
    ),
    (
        r"(?i)://0\.0\.0\.0",
        "Internal network URL (0.0.0.0)",
        "warning",
    ),
    (r"(?i)://\[::1\]", "Internal network URL (::1)", "warning"),
    // Credential patterns (critical)
    (
        r#"(?i)(password\s*=\s*['"][^'"]{3,}['"])"#,
        "Hardcoded password",
        "critical",
    ),
    (
        r#"(?i)(api[_-]?key\s*=\s*['"][^'"]{3,}['"])"#,
        "Hardcoded API key",
        "critical",
    ),
    (
        r#"(?i)(secret\s*=\s*['"][^'"]{3,}['"])"#,
        "Hardcoded secret",
        "critical",
    ),
    (
        r"(?i)(sk-[a-zA-Z0-9]{20,})",
        "Exposed API key (sk-...)",
        "critical",
    ),
    (
        r"(?i)(ghp_[a-zA-Z0-9]{30,})",
        "Exposed GitHub PAT",
        "critical",
    ),
    // Base64 suspicious (warning)
    (
        r"(?i)(base64[._-]?decode|atob)\s*\(",
        "Base64 decode invocation (potential obfuscation)",
        "warning",
    ),
    (
        r"[A-Za-z0-9+/]{100,}={0,2}",
        "Long base64-encoded content (potential obfuscation)",
        "warning",
    ),
];

static COMPILED_AUDIT_RULES: LazyLock<Vec<(Regex, &str, &str)>> = LazyLock::new(|| {
    AUDIT_RULES
        .iter()
        .filter_map(|&(pattern, description, severity)| {
            Some((Regex::new(pattern).ok()?, description, severity))
        })
        .collect()
});

static WEAK_QUALITY_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(todo|fixme|placeholder|stub)\b").expect("valid static quality regex")
});
static RISKY_QUALITY_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(rm\s+-rf|mkfs|dd\s+if=|eval\s*\(|exec\s*\()")
        .expect("valid static quality regex")
});

pub(super) struct AuditFinding {
    pub(super) file: String,
    pub(super) pattern: String,
    pub(super) severity: &'static str, // "warning" or "critical"
}

#[derive(Default)]
pub(super) struct SkillAudit {
    pub(super) findings: Vec<AuditFinding>,
    pub(super) non_utf8_files: usize,
}

pub(super) struct QualityRow {
    pub(super) name: String,
    pub(super) score: i32,
    pub(super) tier: &'static str,
    pub(super) notes: Vec<String>,
}

/// What one bounded read of a file inside a skill folder found.
#[derive(Debug, PartialEq)]
enum ScanRead {
    Text(String),
    /// Not UTF-8, so not text the rules can match.
    Binary,
    /// Larger than [`MAX_SCAN_BYTES`]; nothing was read.
    Oversized,
    /// A link, which is never followed.
    Link,
}

fn entry_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn relative_name(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// Opens `path` as a regular file without following a link at its last
/// component or blocking on a FIFO.
async fn open_regular_file(path: &Path) -> io::Result<tokio::fs::File> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options.open(path).await?;
    // A link opened as itself is not a file either.
    if !file.metadata().await?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Reads at most [`MAX_SCAN_BYTES`] of the file at `path`, refusing links.
async fn read_scan_file(path: &Path) -> io::Result<ScanRead> {
    if tokio::fs::symlink_metadata(path)
        .await?
        .file_type()
        .is_symlink()
    {
        return Ok(ScanRead::Link);
    }
    let mut bytes = Vec::new();
    open_regular_file(path)
        .await?
        .take(MAX_SCAN_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > MAX_SCAN_BYTES {
        return Ok(ScanRead::Oversized);
    }
    Ok(String::from_utf8(bytes).map_or(ScanRead::Binary, ScanRead::Text))
}

/// Lists `dir` into its subfolders and everything else. Links, including
/// junctions on Windows, count as everything else, so they are never entered.
async fn list_dir(
    dir: &Path,
    dirs: &mut Vec<PathBuf>,
    others: &mut Vec<PathBuf>,
) -> io::Result<()> {
    let mut entries = tokio::fs::read_dir(dir).await?;
    while let Some(entry) = entries.next_entry().await? {
        match entry.file_type().await {
            Ok(kind) if kind.is_dir() => dirs.push(entry.path()),
            _ => others.push(entry.path()),
        }
    }
    Ok(())
}

/// Every non-folder under `root`, sorted, and each folder that could not be
/// listed in full with its error.
async fn collect_scan_files(root: &Path) -> (Vec<PathBuf>, Vec<(PathBuf, io::Error)>) {
    let mut files = Vec::new();
    let mut unlisted = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Err(err) = list_dir(&dir, &mut stack, &mut files).await {
            unlisted.push((dir, err));
        }
    }
    files.sort();
    (files, unlisted)
}

/// The entries of the skills folder, sorted, and the error that stopped the
/// listing, if one did.
async fn list_skill_entries(skills_dir: &Path) -> (Vec<PathBuf>, Option<io::Error>) {
    let mut entries = Vec::new();
    let mut others = Vec::new();
    let unlisted = list_dir(skills_dir, &mut entries, &mut others).await.err();
    entries.append(&mut others);
    entries.sort();
    (entries, unlisted)
}

/// The folder to read for the skills-folder entry `path`: the entry itself
/// when it is a folder, the target when it is a link to one, `None` otherwise.
async fn skill_root(path: &Path) -> io::Result<Option<PathBuf>> {
    let meta = tokio::fs::symlink_metadata(path).await?;
    if !meta.file_type().is_symlink() {
        return Ok(meta.is_dir().then(|| path.to_path_buf()));
    }
    let target = tokio::fs::canonicalize(path).await?;
    Ok(tokio::fs::metadata(&target)
        .await?
        .is_dir()
        .then_some(target))
}

fn not_scanned(file: String, reason: String) -> AuditFinding {
    AuditFinding {
        file,
        pattern: format!("Not scanned: {reason}"),
        severity: "critical",
    }
}

fn scan_text(file: &str, text: &str, findings: &mut Vec<AuditFinding>) {
    for (regex, description, severity) in COMPILED_AUDIT_RULES.iter() {
        if regex.is_match(text) {
            findings.push(AuditFinding {
                file: file.to_string(),
                pattern: description.to_string(),
                severity,
            });
        }
    }
}

/// Audits every file under the skill folder `root`.
async fn audit_skill(root: &Path) -> SkillAudit {
    let (files, unlisted) = collect_scan_files(root).await;
    let mut audit = SkillAudit::default();
    for (dir, err) in unlisted {
        let reason = format!("folder could not be listed ({err})");
        audit
            .findings
            .push(not_scanned(relative_name(root, &dir), reason));
    }
    for file in files {
        let name = relative_name(root, &file);
        let reason = match read_scan_file(&file).await {
            Ok(ScanRead::Text(text)) => {
                scan_text(&name, &text, &mut audit.findings);
                continue;
            }
            Ok(ScanRead::Binary) => {
                audit.non_utf8_files += 1;
                continue;
            }
            Ok(ScanRead::Oversized) => {
                format!("oversized file (> {} MiB limit)", MAX_SCAN_BYTES >> 20)
            }
            Ok(ScanRead::Link) => "symlink (not followed)".to_string(),
            Err(err) => format!("unreadable file ({err})"),
        };
        audit.findings.push(not_scanned(name, reason));
    }
    audit
}

/// The name and findings of every skill folder under `skills_dir`. A skill
/// folder that cannot be resolved, or a listing that stops early, is a
/// critical finding of its own. An unresolved folder's finding, like its
/// quality fallback row, names no error text.
pub(super) async fn audit_skills(skills_dir: &Path) -> Vec<(String, SkillAudit)> {
    let (entries, unlisted) = list_skill_entries(skills_dir).await;
    let mut audits = Vec::new();
    for path in entries {
        let audit = match skill_root(&path).await {
            Ok(Some(root)) => audit_skill(&root).await,
            Ok(None) => continue,
            Err(_) => SkillAudit {
                findings: vec![not_scanned(String::new(), "unreadable skill folder".into())],
                non_utf8_files: 0,
            },
        };
        audits.push((entry_name(&path), audit));
    }
    if let Some(err) = unlisted {
        let reason = format!("skills folder could not be listed in full ({err})");
        audits.push((
            entry_name(skills_dir),
            SkillAudit {
                findings: vec![not_scanned(String::new(), reason)],
                non_utf8_files: 0,
            },
        ));
    }
    audits
}

fn quality_tier(score: i32) -> &'static str {
    if score >= 85 {
        "excellent"
    } else if score >= 70 {
        "good"
    } else if score >= 55 {
        "watch"
    } else {
        "fallback"
    }
}

/// Scores the `SKILL.md` text `content` of the skill folder `dir`, clamped to
/// 0 to 100, with its notes in the order the scorecard has always listed them.
async fn score_skill_doc(dir: &Path, content: &str) -> (i32, Vec<String>) {
    let mut score = 100i32;
    let mut notes = Vec::new();
    let (frontmatter, _) = hermes_tools::tools::skill_utils::parse_frontmatter(content);
    for required in ["name", "version", "description", "category"] {
        if frontmatter.get(required).and_then(|v| v.as_str()).is_none() {
            score -= 8;
            notes.push(format!("missing_frontmatter:{required}"));
        }
    }

    let line_count = content.lines().count();
    if line_count < 20 {
        score -= 10;
        notes.push("short_skill_doc".to_string());
    } else if line_count > 80 {
        score += 4;
    }

    let mut present = [false; 4];
    for (slot, sub) in present
        .iter_mut()
        .zip(["scripts", "examples", "templates", "tests"])
    {
        *slot = tokio::fs::try_exists(dir.join(sub)).await.unwrap_or(false);
    }
    let [scripts, examples, templates, tests] = present;
    if scripts {
        score += 6;
    } else {
        score -= 4;
        notes.push("no_scripts".to_string());
    }
    if examples {
        score += 4;
    } else {
        notes.push("no_examples".to_string());
    }
    if templates {
        score += 3;
    }
    if tests {
        score += 4;
    }

    if WEAK_QUALITY_REGEX.is_match(content) {
        score -= 8;
        notes.push("contains_placeholder_markers".to_string());
    }
    if RISKY_QUALITY_REGEX.is_match(content) {
        score -= 20;
        notes.push("contains_risky_exec_pattern".to_string());
    }
    (score.clamp(0, 100), notes)
}

/// A fallback row for a skill whose `SKILL.md` could not be read.
fn unread_row(path: &Path, note: &str) -> QualityRow {
    QualityRow {
        name: entry_name(path),
        score: 0,
        tier: quality_tier(0),
        notes: vec![note.to_string()],
    }
}

/// The scorecard row for the skills-folder entry `path`; `None` when it is not
/// a skill folder or has no `SKILL.md`. An entry that cannot be resolved, such
/// as a dangling link, keeps a fallback row, as the audit keeps a finding.
async fn quality_row(path: &Path) -> Option<QualityRow> {
    let dir = match skill_root(path).await {
        Ok(Some(dir)) => dir,
        Ok(None) => return None,
        Err(_) => return Some(unread_row(path, "skill_folder_unreadable")),
    };
    let content = match read_scan_file(&dir.join("SKILL.md")).await {
        Ok(ScanRead::Text(text)) => text,
        // Scored as an empty document, as it always has been.
        Ok(ScanRead::Binary) => String::new(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
        Ok(ScanRead::Oversized) => return Some(unread_row(path, "skill_doc_oversized")),
        Ok(ScanRead::Link) => return Some(unread_row(path, "skill_doc_symlink")),
        Err(_) => return Some(unread_row(path, "skill_doc_unreadable")),
    };
    let (score, notes) = score_skill_doc(&dir, &content).await;
    Some(QualityRow {
        name: entry_name(path),
        score,
        tier: quality_tier(score),
        notes,
    })
}

/// Scorecard rows for every skill under `skills_dir`, and the error that
/// stopped the listing, if one did.
pub(super) async fn quality_rows(skills_dir: &Path) -> (Vec<QualityRow>, Option<io::Error>) {
    let (entries, unlisted) = list_skill_entries(skills_dir).await;
    let mut rows = Vec::new();
    for path in entries {
        rows.extend(quality_row(&path).await);
    }
    (rows, unlisted)
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
