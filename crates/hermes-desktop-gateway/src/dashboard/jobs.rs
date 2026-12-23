//! Scheduled jobs: which jobs have stopped, and whether anything stops them all. It reads the job
//! files without the scheduler, which creates files and fails on 1 broken file.
//!
//! The prompt, last result, script, folder, shell, owner and delivery address stay off the page:
//! they can hold private text and answer neither question.

use axum::http::StatusCode;
use axum::response::Response;
use hermes_core::time::local_words;
use hermes_cron::persistence::{read_jobs, JobFiles};
use hermes_cron::scheduler::is_valid_context_job_ref;
use hermes_cron::{CronJob, DeliverTarget, JobStatus};
use hermes_intelligence::redact::redact_sensitive_text;
use hermes_tools::ansi_strip::strip_ansi;
use jiff::{SignedDuration, Timestamp};
use minijinja::{context, Value};
use serde::Serialize;

use super::Dashboard;
use crate::chat::catalog_mcp_rpc::platform_name;
use crate::chat::history::visible_words;

/// Most jobs shown.
const MAX_JOBS: usize = 100;
/// Most file names in 1 warning.
const MAX_FILE_NAMES: usize = 10;
/// Most characters shown of a name, schedule or file name.
const MAX_TEXT_CHARS: usize = 100;
/// How long past its due time a job is overdue. The scheduler looks at most 5 minutes apart.
const OVERDUE_AFTER: SignedDuration = SignedDuration::from_secs(6 * 60);

/// The page's groups, in the order it shows them and by the names it gives them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
enum Group {
    Stopped,
    Overdue,
    Active,
    Paused,
    Finished,
}

/// Whether the run due at `next_run` started and has no recorded end.
fn unfinished(job: &CronJob) -> bool {
    job.next_run.is_some() && job.scheduled_claim == job.next_run
}

fn group(job: &CronJob, now: Timestamp) -> Group {
    let late = |due| now.duration_since(due) > OVERDUE_AFTER;
    match job.status {
        JobStatus::Failed => Group::Stopped,
        JobStatus::Paused => Group::Paused,
        JobStatus::Completed => Group::Finished,
        JobStatus::Active if !unfinished(job) && job.next_run.is_some_and(late) => Group::Overdue,
        JobStatus::Active => Group::Active,
    }
}

/// Stored text as 1 short line: no terminal codes or invisible characters, and no secret that is
/// known or looks like one. It is masked before it is cut, as half a secret matches nothing.
fn one_line(text: &str) -> String {
    let mut line = redact_sensitive_text(visible_words(&strip_ansi(text)));
    if let Some((end, _)) = line.char_indices().nth(MAX_TEXT_CHARS) {
        line.truncate(end);
        line.push_str("… (cut)");
    }
    line
}

/// The platform `job`'s result goes to, by its product name.
fn platform(job: &CronJob) -> Option<&'static str> {
    job.deliver
        .as_ref()?
        .target
        .platform_name()
        .map(platform_name)
}

/// The job's ID for a command, if it is safe in one.
fn command_id(job: &CronJob) -> Option<&str> {
    Some(job.id.as_str()).filter(|id| is_valid_context_job_ref(id))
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
        script => job.script.is_some(),
        inbox => target == Some(&DeliverTarget::Inbox),
        platform => platform(job),
    }
}

fn file_names(names: &[String]) -> Value {
    let shown = names.iter().take(MAX_FILE_NAMES).map(|name| one_line(name));
    context! { count => names.len(), shown => shown.collect::<Vec<_>>() }
}

pub(super) fn listing(found: &JobFiles, now: Timestamp) -> Value {
    let mut jobs: Vec<(Group, &CronJob)> = found
        .jobs
        .iter()
        .map(|job| (group(job, now), job))
        .collect();
    jobs.sort_by_key(|&(group, job)| (group, job.next_run, &job.name, &job.id));
    let shown = &jobs[..jobs.len().min(MAX_JOBS)];
    let groups = shown.chunk_by(|a, b| a.0 == b.0).map(|chunk| {
        let group = chunk[0].0;
        context! {
            name => group,
            count => jobs.iter().filter(|(other, _)| *other == group).count(),
            jobs => chunk.iter().map(|(_, job)| job_view(job)).collect::<Vec<_>>(),
        }
    });
    context! {
        groups => groups.collect::<Vec<_>>(),
        total => jobs.len(),
        shown => shown.len(),
        has_commands => shown
            .iter()
            .any(|(group, job)| *group == Group::Stopped && command_id(job).is_some()),
        has_platform => shown.iter().any(|(_, job)| platform(job).is_some()),
        unreadable => file_names(&found.unreadable),
        too_large => file_names(&found.too_large),
        stopped_early => found.stopped_early,
    }
}

// The gateway process probe and the job files both use synchronous I/O.
pub(super) fn render(dashboard: &Dashboard) -> Response {
    let gateway = (dashboard.gateway)(&dashboard.home);
    let found = read_jobs(&dashboard.home.join("cron"));
    dashboard.page(
        StatusCode::OK,
        "jobs.html",
        context! {
            title => "Scheduled jobs",
            signed_in => true,
            home => dashboard.home.display().to_string(),
            gateway_checked => gateway.is_ok(),
            gateway_pid => gateway.ok().flatten(),
            folder_unreadable => found.is_err(),
            ..listing(&found.unwrap_or_default(), Timestamp::now())
        },
    )
}
