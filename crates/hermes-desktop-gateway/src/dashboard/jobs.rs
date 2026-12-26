// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Scheduled jobs: which jobs have stopped, and whether anything stops them all. It reads the job
//! files without the scheduler, which creates files and fails on 1 broken file.
//!
//! The prompt, last result, script, folder, shell, owner and delivery address stay off the page:
//! they can hold private text and answer neither question.

use std::collections::HashSet;
use std::io;

use axum::http::StatusCode;
use axum::response::Response;
use hermes_core::secret_values::mask;
use hermes_core::time::local_words;
use hermes_cron::persistence::{read_jobs, JobFiles};
use hermes_cron::scheduler::is_valid_context_job_ref;
use hermes_cron::{CronJob, DeliverTarget, JobStatus};
use hermes_intelligence::redact::redact_sensitive_text;
use hermes_tools::ansi_strip::strip_ansi;
use jiff::{SignedDuration, Timestamp};
use minijinja::{context, Value};
use serde::Serialize;
use uuid::Uuid;

use super::Dashboard;
use crate::chat::catalog_mcp_rpc::platform_name;
use crate::chat::history::visible_words;

/// Most jobs shown.
const MAX_JOBS: usize = 100;
/// Most file names in 1 warning.
const MAX_FILE_NAMES: usize = 10;
/// Most characters shown of a name, schedule or file name.
const MAX_TEXT_CHARS: usize = 100;
/// Longest stored text that is cleaned, in bytes. A job file can hold 1 MiB of it, and removing
/// terminal codes can take time that grows with the square of the length.
const MAX_STORED_BYTES: usize = 1_000;
/// How long past its due time a job is overdue. The scheduler looks at most 5 minutes apart.
const OVERDUE_AFTER: SignedDuration = SignedDuration::from_secs(6 * 60);

/// The page's groups, in the order it shows them and by the names it gives them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
enum Group {
    Stopped,
    Overdue,
    #[serde(rename = "Needs a check")]
    Check,
    Active,
    Paused,
    Finished,
}

/// Whether the run due at `next_run` started and has no recorded end.
fn unfinished(job: &CronJob) -> bool {
    job.next_run.is_some() && job.scheduled_claim == job.next_run
}

/// The gateway starts most runs, so with it off a started run may have been interrupted.
fn group(job: &CronJob, now: Timestamp, gateway_off: bool) -> Group {
    let late = |due| now.duration_since(due) > OVERDUE_AFTER;
    match job.status {
        JobStatus::Failed => Group::Stopped,
        JobStatus::Paused => Group::Paused,
        JobStatus::Completed => Group::Finished,
        JobStatus::Active if job.next_run.is_none() || (gateway_off && unfinished(job)) => {
            Group::Check
        }
        JobStatus::Active if !unfinished(job) && job.next_run.is_some_and(late) => Group::Overdue,
        JobStatus::Active => Group::Active,
    }
}

/// Whether `c` draws nothing, besides the characters [`visible_words`] removes.
fn invisible(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{180b}'..='\u{180f}'
        | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{ffa0}' | '\u{e0000}'..='\u{e0fff}')
}

/// `text` without its secrets. Digits in a UUID can look like a phone number, and a job and its
/// file are named by one, so only known secrets are masked in it.
fn masked(text: &str) -> String {
    if Uuid::try_parse(text.strip_suffix(".json").unwrap_or(text)).is_ok() {
        mask(text).into_owned()
    } else {
        redact_sensitive_text(text)
    }
}

/// Stored text as 1 short line: no terminal codes or invisible characters, and no secret that is
/// known or looks like one. It is masked before it is cut, as half a secret matches nothing.
pub(super) fn one_line(text: &str) -> String {
    if text.len() > MAX_STORED_BYTES {
        return "Too long to show here".into();
    }
    let seen = strip_ansi(text).replace(invisible, "");
    let mut line = masked(&visible_words(&mask(&seen)));
    if let Some((end, _)) = line.char_indices().nth(MAX_TEXT_CHARS) {
        line.truncate(end);
        line.push_str("… (cut)");
    }
    line
}

/// The platform `job`'s result goes to, by its product name.
fn platform(job: &CronJob) -> Option<&'static str> {
    match &job.deliver.as_ref()?.target {
        DeliverTarget::Origin | DeliverTarget::Local | DeliverTarget::Inbox => None,
        target => Some(platform_name(target.name())),
    }
}

/// The job's ID for a command, if it is safe in one, is not read as an option and can be shown.
fn command_id(job: &CronJob) -> Option<&str> {
    Some(job.id.as_str())
        .filter(|id| is_valid_context_job_ref(id) && !id.starts_with('-') && one_line(id) == **id)
}

fn moment(at: Timestamp) -> Value {
    context! { utc => at.strftime("%FT%TZ").to_string(), words => local_words(at) }
}

fn job_view(job: &CronJob) -> Value {
    let target = job.deliver.as_ref().map(|deliver| &deliver.target);
    context! {
        name => job.name.as_deref().map(one_line),
        id => command_id(job),
        unfinished => unfinished(job),
        next_run => job.next_run.map(moment),
        last_run => job.last_run.map(moment),
        schedule => one_line(&job.schedule),
        run_count => job.run_count,
        repeat => job.repeat,
        inbox => target == Some(&DeliverTarget::Inbox),
        platform => platform(job),
    }
}

fn file_names(names: &[String]) -> Value {
    let shown = names.iter().take(MAX_FILE_NAMES).map(|name| one_line(name));
    context! { count => names.len(), shown => shown.collect::<Vec<_>>() }
}

pub(super) fn listing(
    found: &JobFiles,
    gateway: &io::Result<Option<u32>>,
    now: Timestamp,
) -> Value {
    let gateway_off = matches!(gateway, Ok(None));
    let mut jobs: Vec<(Group, &CronJob)> = found
        .jobs
        .iter()
        .map(|job| (group(job, now, gateway_off), job))
        .collect();
    jobs.sort_by_key(|&(group, job)| (group, job.next_run, &job.name, &job.id));
    let ids: HashSet<&str> = found.jobs.iter().map(|job| job.id.as_str()).collect();
    let mut room = MAX_JOBS;
    let groups = jobs.chunk_by(|a, b| a.0 == b.0).map(|chunk| {
        let shown = &chunk[..chunk.len().min(room)];
        room -= shown.len();
        context! {
            name => chunk[0].0,
            count => chunk.len(),
            jobs => shown.iter().map(|(_, job)| job_view(job)).collect::<Vec<_>>(),
        }
    });
    context! {
        groups => groups.collect::<Vec<_>>(),
        total => jobs.len(),
        most => MAX_JOBS,
        waiting => found.jobs.iter().any(|job| job.status == JobStatus::Active),
        has_commands => jobs
            .iter()
            .any(|(group, job)| *group == Group::Stopped && command_id(job).is_some()),
        has_platform => found.jobs.iter().any(|job| platform(job).is_some()),
        same_id => ids.len() < jobs.len(),
        unreadable => file_names(&found.unreadable),
        too_large => file_names(&found.too_large),
        stopped_early => found.stopped_early,
        gateway_checked => gateway.is_ok(),
        gateway_pid => gateway.as_ref().ok(),
    }
}

// The gateway process probe and the job files both use synchronous I/O.
pub(super) fn render(dashboard: &Dashboard) -> Response {
    let gateway = (dashboard.gateway)(&dashboard.home);
    let folder = dashboard.home.join("cron");
    let found = read_jobs(&folder);
    dashboard.page(
        StatusCode::OK,
        "jobs.html",
        context! {
            title => "Scheduled jobs",
            signed_in => true,
            home => dashboard.home.display().to_string(),
            folder => folder.display().to_string(),
            folder_unreadable => found.is_err(),
            ..listing(&found.unwrap_or_default(), &gateway, Timestamp::now())
        },
    )
}
