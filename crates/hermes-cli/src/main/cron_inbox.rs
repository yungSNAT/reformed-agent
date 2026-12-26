// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! `cron inbox`: read the results that scheduled jobs deliver to the Inbox.

use std::io::Write;
use std::path::Path;

use hermes_core::AgentError;
use hermes_cron::{
    CronInboxStore, CronJobOwner, InboxDeliveryConfig, InboxError, InboxItem, InboxOwnerScope,
};
use hermes_tools::ansi_strip::strip_ansi;

fn store_error(error: InboxError) -> AgentError {
    super::cron_cli_error(error.into())
}

fn io_error(error: std::io::Error) -> AgentError {
    AgentError::Io(format!("cron inbox: {error}"))
}

fn unknown_id(id: &str) -> AgentError {
    AgentError::Config(format!("unknown inbox id: {id}"))
}

/// Results hold untrusted text from tools and models. Removing one escape
/// sequence can join the halves of another, so the control characters that
/// `strip_ansi` leaves are dropped too.
fn printable(text: &str) -> String {
    strip_ansi(text)
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// The job's name on one line, so that a name cannot forge a row of the list.
fn job_label(item: &InboxItem) -> String {
    printable(item.job_name.as_deref().unwrap_or(&item.job_id)).replace(['\n', '\t'], " ")
}

fn write_list(items: &[InboxItem], out: &mut impl Write) -> std::io::Result<()> {
    if items.is_empty() {
        return writeln!(out, "No results in the cron inbox.");
    }
    writeln!(out, "Cron inbox, newest first:")?;
    for item in items {
        let state = if item.unread { "[unread]" } else { "[read]" };
        let label = job_label(item);
        writeln!(
            out,
            "  {}  {state:<8}  {}  {label}",
            item.id, item.delivered_at
        )?;
    }
    Ok(())
}

fn write_item(item: &InboxItem, out: &mut impl Write) -> std::io::Result<()> {
    writeln!(out, "Job: {}", job_label(item))?;
    writeln!(out, "Time: {}", item.delivered_at)?;
    writeln!(out, "\n{}", printable(&item.output))?;
    out.flush()
}

/// List this profile's results, or print the one named `id` and mark it read.
pub(crate) fn show(
    cron_dir: &Path,
    id: Option<&str>,
    out: &mut impl Write,
) -> Result<(), AgentError> {
    let config = InboxDeliveryConfig::for_cron_dir(cron_dir);
    // Opening the store creates its file, so look for it first.
    if !config.db_path.try_exists().map_err(io_error)? {
        return match id {
            Some(id) => Err(unknown_id(id)),
            None => write_list(&[], out).map_err(io_error),
        };
    }
    let mut store = CronInboxStore::open(&config.db_path, config.limits).map_err(store_error)?;
    // The scope ignores the owner's tools, so none are listed.
    let owner = CronJobOwner::local_cli(Vec::new());
    let scope =
        InboxOwnerScope::from_validated_owner(&config.profile_id, &owner).map_err(store_error)?;
    // The store keeps no more than this for one owner, so nothing is left out.
    let items = store
        .list_for_owner(&scope, config.limits.max_rows_per_owner)
        .map_err(store_error)?;
    let Some(id) = id else {
        return write_list(&items, out).map_err(io_error);
    };
    let item = items
        .iter()
        .find(|item| item.id == id)
        .ok_or_else(|| unknown_id(id))?;
    write_item(item, out).map_err(io_error)?;
    // Marked last, so a result that could not be printed stays unread.
    store
        .mark_read_for_owner(&scope, &item.id)
        .map_err(store_error)?;
    Ok(())
}
