// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `reformed debug` report generation, redaction, pruning, and optional upload.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use hermes_cli::cli::DebugArgs;
use hermes_core::AgentError;

#[cfg(target_os = "macos")]
use crate::gateway_service_status;
use crate::profile_store::{cfg_err, io_err};
use crate::{
    append_gateway_pid_debug, debug_redaction, hermes_state_root, load_config,
    oneshot_login_prompt_available, prompt_yes_no, Cli, Read, Seek, SeekFrom,
};

const DEBUG_LOG_SNAPSHOT_MAX_BYTES: usize = 512 * 1024;
const DEBUG_PENDING_PASTES_FILE: &str = "pending-pastes.json";

#[derive(Debug, Clone)]
pub(crate) struct DebugLogSnapshot {
    pub(crate) tail_text: String,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "verified by snapshot unit tests")
    )]
    pub(crate) full_text: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct PendingPasteDelete {
    pub(crate) url: String,
    pub(crate) expires_at_unix: i64,
}

pub(crate) fn debug_reports_dir_for_cli(cli: &Cli) -> PathBuf {
    hermes_state_root(cli).join("debug-reports")
}

pub(crate) fn debug_pending_pastes_path(reports_dir: &Path) -> PathBuf {
    reports_dir.join(DEBUG_PENDING_PASTES_FILE)
}

pub(crate) fn prune_old_debug_reports(path: &Path, expire_days: u32) -> Result<usize, AgentError> {
    if !path.exists() {
        return Ok(0);
    }
    let cutoff = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(expire_days as u64 * 86_400))
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    let mut removed = 0usize;
    for entry in std::fs::read_dir(path)
        .map_err(|e| io_err("read", path, e))?
        .flatten()
    {
        let p = entry.path();
        let modified = std::fs::metadata(&p)
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if p.is_file() && modified < cutoff && std::fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

fn write_pending_pastes(store: &Path, entries: &[PendingPasteDelete]) -> Result<(), AgentError> {
    let body = serde_json::to_string_pretty(entries)
        .map_err(|e| cfg_err(format!("serialize pending paste store: {e}")))?;
    std::fs::write(store, body).map_err(|e| io_err("write", store, e))
}

pub(crate) fn best_effort_sweep_expired_pending_pastes(dir: &Path, now_unix: i64) -> Vec<String> {
    sweep_expired_pending_pastes(dir, now_unix).unwrap_or_default()
}

/// Forgets the share links that are past their day, and returns them.
pub(crate) fn sweep_expired_pending_pastes(
    reports_dir: &Path,
    now_unix: i64,
) -> Result<Vec<String>, AgentError> {
    let store = debug_pending_pastes_path(reports_dir);
    if !store.exists() {
        return Ok(Vec::new());
    }
    let content = std::fs::read_to_string(&store).map_err(|e| io_err("read", &store, e))?;
    let entries: Vec<PendingPasteDelete> = serde_json::from_str(&content).unwrap_or_default();
    if entries.is_empty() {
        let _ = std::fs::remove_file(&store);
        return Ok(Vec::new());
    }
    let (expired, kept): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|e| e.expires_at_unix <= now_unix);
    let removed: Vec<String> = expired.into_iter().map(|e| e.url).collect();
    if !removed.is_empty() {
        if kept.is_empty() {
            std::fs::remove_file(&store).map_err(|e| io_err("remove", &store, e))?;
        } else {
            write_pending_pastes(&store, &kept)?;
        }
    }
    Ok(removed)
}

pub(crate) fn record_pending_paste(
    reports_dir: &Path,
    url: &str,
    expire_days: u32,
    now_unix: i64,
) -> Result<(), AgentError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let store = debug_pending_pastes_path(reports_dir);
    let mut entries: Vec<PendingPasteDelete> = std::fs::read_to_string(&store)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    entries.push(PendingPasteDelete {
        url: trimmed.to_owned(),
        expires_at_unix: now_unix.saturating_add((expire_days as i64).saturating_mul(86_400)),
    });
    write_pending_pastes(&store, &entries)
}

fn read_log_tail_bytes(log_file: &Path, max_bytes: usize) -> Result<(Vec<u8>, bool), String> {
    let err = |op| move |e: std::io::Error| format!("{op} {}: {e}", log_file.display());
    let mut file = std::fs::File::open(log_file).map_err(err("open"))?;
    let size = file.metadata().map_err(err("stat"))?.len();
    if size == 0 {
        return Ok((Vec::new(), false));
    }
    let hard_cap = (max_bytes as u64).saturating_mul(2).max(1);
    let read_len = size.min(hard_cap);
    let start = size - read_len;
    if start > 0 {
        file.seek(SeekFrom::Start(start)).map_err(err("seek"))?;
    }
    let mut raw = Vec::with_capacity(read_len as usize);
    file.take(read_len)
        .read_to_end(&mut raw)
        .map_err(err("read"))?;
    Ok((raw, size > max_bytes as u64))
}

fn format_full_text(raw: &[u8], max_bytes: usize, truncated: bool) -> String {
    if !truncated {
        return String::from_utf8_lossy(raw).into_owned();
    }
    let cut = raw.len().saturating_sub(max_bytes);
    let tail = &raw[cut..];
    let slice = if cut > 0 && raw[cut - 1] != b'\n' {
        tail.iter()
            .position(|b| *b == b'\n')
            .map_or(tail, |idx| &tail[idx + 1..])
    } else {
        tail
    };
    let body = String::from_utf8_lossy(slice);
    format!(
        "[... truncated \u{2014} showing last ~{}KB ...]\n{body}",
        max_bytes / 1024
    )
}

pub(crate) fn capture_debug_log_snapshot(
    log_file: &Path,
    tail_lines: usize,
    max_bytes: usize,
) -> DebugLogSnapshot {
    let bare = |tail_text: String| DebugLogSnapshot {
        tail_text,
        full_text: None,
    };
    if !log_file.exists() {
        return bare("(file not found)".into());
    }
    let (raw, truncated) = match read_log_tail_bytes(log_file, max_bytes) {
        Ok(pair) => pair,
        Err(err) => return bare(format!("(error reading: {err})")),
    };
    let text = String::from_utf8_lossy(&raw);
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return bare("(file empty)".into());
    }
    DebugLogSnapshot {
        tail_text: lines[lines.len().saturating_sub(tail_lines)..].join("\n"),
        full_text: Some(format_full_text(&raw, max_bytes, truncated)),
    }
}

fn append_config_summary(report: &mut String, config_dir: Option<&str>) {
    let Ok(cfg) = load_config(config_dir) else {
        return;
    };
    let mut plats: Vec<String> = cfg
        .platforms
        .iter()
        .filter_map(|(k, v)| v.enabled.then_some(k.clone()))
        .collect();
    plats.sort();
    let enabled = if plats.is_empty() {
        "(none)".to_owned()
    } else {
        plats.join(", ")
    };
    let _ = write!(
        report,
        "\n## Config Summary\n- model: {}\n- personality: {}\n- enabled_platforms: {enabled}\n",
        cfg.model.as_deref().unwrap_or("gpt-5.5"),
        cfg.personality.as_deref().unwrap_or("default"),
    );
}

pub(crate) fn collect_debug_report(cli: &Cli, lines: u32) -> Result<String, AgentError> {
    let root = hermes_state_root(cli);
    let log_file = root.join("logs").join("hermes.log");
    let mut report = format!(
        "# Hermes Debug Report\n\n\
         - generated_at: {}\n- version: {}\n- os: {}\n- arch: {}\n\
         - state_root: {}\n- config_path: {}\n- log_path: {}\n",
        hermes_core::time::now_rfc3339(),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        root.display(),
        root.join("config.yaml").display(),
        log_file.display(),
    );
    #[cfg(target_os = "macos")]
    if let Some(svc) = gateway_service_status()? {
        let _ = writeln!(report, "- gateway_service: {}", svc.replace('\n', " | "));
    }
    append_gateway_pid_debug(&mut report, cli);
    append_config_summary(&mut report, cli.config_dir.as_deref());
    let snap = capture_debug_log_snapshot(&log_file, lines as usize, DEBUG_LOG_SNAPSHOT_MAX_BYTES);
    let _ = writeln!(report, "\n## Recent Logs\n\n```\n{}\n```", snap.tail_text);
    Ok(report)
}

pub(crate) fn debug_paste_upload_request() -> reqwest::RequestBuilder {
    reqwest::Client::new().post("https://paste.rs")
}

pub(crate) async fn save_debug_report(
    reports_dir: &Path,
    report: &str,
) -> Result<(PathBuf, String), AgentError> {
    let report = debug_redaction::redact_debug_report(report);
    let path = reports_dir.join(format!(
        "{}-debug-report.md",
        jiff::Timestamp::now().strftime("%Y%m%dT%H%M%SZ")
    ));
    tokio::fs::write(&path, &report)
        .await
        .map_err(|e| io_err("write", &path, e))?;
    println!("Debug report saved: {}", path.display());
    Ok((path, report))
}

async fn confirm_debug_upload(yes: bool, terminal: bool) -> Result<bool, AgentError> {
    if yes {
        Ok(true)
    } else if terminal {
        prompt_yes_no("Upload this report?", false).await
    } else {
        Err(cfg_err(
            "Nothing was uploaded. There is no terminal to ask in, so add --yes to upload the report.",
        ))
    }
}

fn paste_delete_command(link: &str) -> String {
    const CURL: &str = if cfg!(windows) { "curl.exe" } else { "curl" };
    format!("  {CURL} -X DELETE {link}")
}

pub(crate) async fn upload_debug_report(
    reports_dir: &Path,
    path: &Path,
    report: String,
    expire: u32,
    request: reqwest::RequestBuilder,
) -> String {
    let resp = request
        .header("Content-Type", "text/plain; charset=utf-8")
        .body(report)
        .send()
        .await;
    match resp {
        Ok(r) if r.status().is_success() => {
            let body = r.text().await.unwrap_or_default();
            let link = body.trim();
            let _ = record_pending_paste(
                reports_dir,
                link,
                expire,
                jiff::Timestamp::now().as_second(),
            );
            format!(
                "Shared debug report URL: {link}\nTo delete that page, run:\n{}",
                paste_delete_command(link)
            )
        }
        Ok(r) => format!(
            "Debug share upload failed with status {}. Local report kept at {}",
            r.status(),
            path.display()
        ),
        Err(e) => format!(
            "Debug share upload failed: {e}. Local report kept at {}",
            path.display()
        ),
    }
}

async fn share_or_save_report(
    cli: &Cli,
    reports_dir: &Path,
    args: &DebugArgs,
) -> Result<(), AgentError> {
    let report = collect_debug_report(cli, args.lines)?;
    let (path, redacted) = save_debug_report(reports_dir, &report).await?;
    if args.local {
        println!("{redacted}");
    } else if args.action.is_none() {
        println!("Nothing was uploaded. To put a report on a public page, run `reformed debug share`. It asks first.");
    } else {
        println!(
            "The report holds the Reformed version, your operating system, folder paths (which can show your user name), the model, personality and chat platforms you use, the gateway's process number and the last {} log lines (which can hold chat text). Keys that Reformed recognises are masked, but read the report first.\nIt goes to paste.rs, a public page that anyone with the link can read or delete. Reformed does not delete it for you. After the upload it shows the command that does.",
            args.lines
        );
        if confirm_debug_upload(args.yes, oneshot_login_prompt_available()).await? {
            let out = upload_debug_report(
                reports_dir,
                &path,
                redacted,
                args.expire,
                debug_paste_upload_request(),
            )
            .await;
            println!("{out}");
        } else {
            println!("Nothing was uploaded.");
        }
    }
    Ok(())
}

async fn delete_debug_report(url: Option<&str>) -> Result<(), AgentError> {
    let target =
        url.ok_or_else(|| cfg_err("debug delete requires a local report path or file:// URL"))?;
    let path = PathBuf::from(target.strip_prefix("file://").unwrap_or(target));
    if tokio::fs::try_exists(&path).await.unwrap_or(false) {
        tokio::fs::remove_file(&path)
            .await
            .map_err(|e| io_err("remove", &path, e))?;
        println!("Removed debug report {}", path.display());
    } else {
        println!("Debug report not found: {}", path.display());
    }
    Ok(())
}

fn list_report_files(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .collect()
        })
        .unwrap_or_default();
    entries.sort();
    entries
}

async fn list_debug_reports(reports_dir: &Path) {
    let dir = reports_dir.to_path_buf();
    let entries = tokio::task::spawn_blocking(move || list_report_files(&dir))
        .await
        .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
    if entries.is_empty() {
        println!("No debug reports in {}", reports_dir.display());
    } else {
        println!("Debug reports ({}):", reports_dir.display());
        for p in entries {
            println!("  {}", p.display());
        }
    }
}

fn sweep_and_prune_reports(reports_dir: &Path, expire: u32) -> Result<(), AgentError> {
    let pending =
        best_effort_sweep_expired_pending_pastes(reports_dir, jiff::Timestamp::now().as_second());
    if !pending.is_empty() {
        println!(
            "Removed {} old share link(s) from this computer. This does not delete the shared pages. To delete them, run:",
            pending.len()
        );
        for link in &pending {
            println!("{}", paste_delete_command(link));
        }
    }
    let removed = prune_old_debug_reports(reports_dir, expire)?;
    if removed > 0 {
        println!("Pruned {removed} expired debug report(s) older than {expire} day(s).");
    }
    Ok(())
}

pub(crate) async fn run_debug(cli: Cli, args: DebugArgs) -> Result<(), AgentError> {
    let reports_dir = debug_reports_dir_for_cli(&cli);
    tokio::fs::create_dir_all(&reports_dir)
        .await
        .map_err(|e| io_err("mkdir", &reports_dir, e))?;
    sweep_and_prune_reports(&reports_dir, args.expire)?;
    match args.action.as_deref() {
        None | Some("share") => share_or_save_report(&cli, &reports_dir, &args).await,
        Some("delete") => delete_debug_report(args.url.as_deref()).await,
        Some("list") => {
            list_debug_reports(&reports_dir).await;
            Ok(())
        }
        Some(other) => Err(cfg_err(format!(
            "Unknown debug action '{other}'. Use share|delete|list"
        ))),
    }
}
