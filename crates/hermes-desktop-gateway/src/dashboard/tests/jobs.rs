// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use hermes_cron::persistence::JobFiles;
use hermes_cron::{CronJob, CronJobOwner, DeliverConfig, DeliverTarget, JobStatus};
use jiff::{SignedDuration, Timestamp};

use super::super::jobs::listing;
use super::*;

const NOW: &str = "2026-12-23T01:00:00Z";
const DELIVERY_NOTE: &str = "A run can succeed when its message did not arrive. This page cannot \
     tell, because delivery is not recorded. If a message is missing, check the platform and the \
     gateway's output. Only the gateway sends these messages. A run started by a terminal chat, an \
     editor session or reformed cron run does not.";

fn now() -> Timestamp {
    NOW.parse().unwrap()
}

/// A job last run a day ago and due `minutes` from [`now`].
pub(super) fn job(id: &str, status: JobStatus, minutes: i64) -> CronJob {
    let mut job = CronJob::new("0 9 * * *", "Say hello");
    job.id = id.into();
    job.name = Some(format!("Job {id}"));
    job.status = status;
    job.last_run = Some(now() - SignedDuration::from_hours(24));
    job.next_run = Some(now() + SignedDuration::from_mins(minutes));
    job
}

pub(super) fn named(mut job: CronJob, name: &str) -> CronJob {
    job.name = Some(name.into());
    job
}

fn sending(mut job: CronJob, target: DeliverTarget) -> CronJob {
    job.deliver = Some(DeliverConfig {
        target,
        platform: Some(CANARY.into()),
    });
    job
}

pub(super) fn files(jobs: Vec<CronJob>) -> JobFiles {
    JobFiles {
        jobs,
        ..JobFiles::default()
    }
}

/// The page for `found` at [`now`], as HTML, with the gateway running.
pub(super) fn drawn(found: &JobFiles) -> String {
    drawn_when(running, found)
}

fn drawn_when(probe: GatewayProbe, found: &JobFiles) -> String {
    let dashboard = Dashboard::new(".".into(), "127.0.0.1:9119".parse().unwrap(), probe);
    let template = dashboard.templates.get_template("jobs.html").unwrap();
    let listed = listing(found, &probe(Path::new(".")), now());
    template
        .render(context! { home => "made-up-home", folder => "made-up-home/cron", ..listed })
        .unwrap()
}

fn probe_failed(_: &Path) -> std::io::Result<Option<u32>> {
    Err(std::io::Error::other("fixture probe failed"))
}

/// What `html` says, without its tags, each run of whitespace 1 space.
pub(super) fn text(html: &str) -> String {
    let words: String = html
        .split('<')
        .map(|part| part.split_once('>').map_or(part, |(_, after)| after))
        .collect();
    let words = words
        .replace("&#x2f;", "/")
        .replace("&#x27;", "'")
        .replace("&quot;", "\"");
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What the page says of the only job in `found`.
pub(super) fn said(only: CronJob) -> String {
    text(&drawn(&files(vec![only])))
}

pub(super) fn assert_says(page: &str, sentence: &str) {
    assert!(page.contains(sentence), "{sentence:?} not in {page:?}");
}

pub(super) fn assert_silent(page: &str, words: &str) {
    assert!(!page.contains(words), "{words:?} in {page:?}");
}

#[test]
fn a_stopped_job_says_how_to_get_it_going_again() {
    let page = said(job("job_1", JobStatus::Failed, -60));
    assert_says(
        &page,
        "Look at these jobs: Stopped (1). The gateway is running (PID 4242). Stopped (1) A stopped \
         job does not run again by itself. The reason is not stored here. Fix the cause, then use \
         the job's commands. Back on schedule skips the missed run. Run now repeats everything \
         the job does. These jobs are in made-up-home. If your terminal uses another home folder, \
         add -C and this folder to each command. Job job_1 State Stopped after a failed run. Back \
         on schedule reformed cron pause job_1 then reformed cron resume job_1 Run now reformed \
         cron run job_1 Was due",
    );
    assert_says(&page, "Sends to Not sent anywhere");
    for absent in ["interrupted", "does not send", "message", "Inbox"] {
        assert_silent(&page, absent);
    }

    let page = said(sending(
        job("a", JobStatus::Failed, -60),
        DeliverTarget::Telegram,
    ));
    assert_says(
        &page,
        "reformed cron run a This does not send the result to Telegram. Was due",
    );
    let page = said(sending(
        job("a", JobStatus::Failed, -60),
        DeliverTarget::Inbox,
    ));
    assert_says(
        &page,
        "State Stopped after a failed run or Inbox delivery. Back",
    );
    assert_says(&page, "reformed cron run a Was due");

    // The advice comes once, whatever the number of jobs.
    let page = text(&drawn(&files(vec![
        job("a", JobStatus::Failed, -60),
        job("b", JobStatus::Failed, -60),
    ])));
    for once in ["Fix the cause", "These jobs are in"] {
        assert_eq!(page.matches(once).count(), 1, "{once}");
    }
}

#[test]
fn an_interrupted_run_is_not_mistaken_for_a_whole_one() {
    let mut failed = job("a", JobStatus::Failed, -60);
    failed.scheduled_claim = failed.next_run;
    let warned = "State It may have been interrupted part way. Check what it did before you run \
                  it again. Stopped after a failed run. Back";
    assert_says(&said(failed.clone()), warned);
    // A claim on another due time is an earlier run's.
    failed.scheduled_claim = failed.last_run;
    assert_silent(&said(failed.clone()), "interrupted");
    failed.scheduled_claim = None;
    failed.next_run = None;
    let page = said(failed);
    assert_silent(&page, "interrupted");
    assert_silent(&page, "Was due");

    let mut active = job("a", JobStatus::Active, -60);
    active.scheduled_claim = active.next_run;
    let found = files(vec![active]);
    for probe in [running, probe_failed] {
        let page = text(&drawn_when(probe, &found));
        assert_says(
            &page,
            "Active (1) Job a State Started or waiting to start, and not finished. Was due",
        );
        assert_says(&page, "No job has stopped, is overdue or needs a check.");
    }
    let page = text(&drawn_when(stopped, &found));
    assert_says(&page, "Look at these jobs: Needs a check (1). Warning:");
    assert_says(
        &page,
        "Needs a check (1) Job a State Started or waiting to start, and not finished. It may have \
         been interrupted, unless a terminal chat or an editor session is running it. Was due",
    );
}

#[test]
fn an_active_job_is_overdue_only_after_6_minutes() {
    let mut late = job("a", JobStatus::Active, -6);
    for probe in [running, stopped] {
        let page = text(&drawn_when(probe, &files(vec![late.clone()])));
        assert_says(&page, "Active (1) Job a State Active Next run");
    }
    late.next_run = late.next_run.map(|due| due - SignedDuration::from_nanos(1));
    let page = said(late.clone());
    assert_says(&page, "Look at these jobs: Overdue (1). The gateway");
    assert_says(
        &page,
        "Overdue (1) Job a State It was due and has not started. Check the gateway's output. Was \
         due",
    );
    assert_silent(&page, "These jobs are in");
    let page = text(&drawn_when(stopped, &files(vec![late.clone()])));
    assert_says(&page, "State It was due and has not started. Was due");
    late.next_run = None;
    let page = said(late);
    assert_says(
        &page,
        "Needs a check (1) Job a State No next run. Check its schedule. Last recorded run",
    );
}

#[test]
fn a_gateway_that_is_off_is_a_warning_only_when_a_job_waits_for_it() {
    let off = "gateway is not running. Jobs run only whilst the gateway, a terminal chat or an \
               editor session (reformed acp) is open.";
    let start = "Start the gateway with reformed gateway run.";
    for (status, warned) in [
        (JobStatus::Active, "Warning: the"),
        (JobStatus::Paused, "The"),
    ] {
        let mut found = files(vec![job("a", status, 5)]);
        let page = text(&drawn_when(stopped, &found));
        let healthy = "Scheduled jobs No job has stopped, is overdue or needs a check.";
        assert_says(&page, &format!("{healthy} {warned} {off} {start}"));
        // The gateway cannot start whilst a job file is bad.
        found.unreadable = vec!["bad.json".into()];
        let page = text(&drawn_when(stopped, &found));
        assert_says(&page, &format!("{warned} {off} "));
        assert_silent(&page, start);
        assert_silent(&page, "No job has stopped");
    }
}

#[test]
fn the_groups_come_worst_first_and_each_has_its_count() {
    let mut no_next_run = job("odd", JobStatus::Active, 0);
    no_next_run.next_run = None;
    let page = text(&drawn(&files(vec![
        job("paused", JobStatus::Paused, -90),
        job("same", JobStatus::Active, 60),
        job("done", JobStatus::Completed, -90),
        job("sooner", JobStatus::Active, 30),
        job("late", JobStatus::Active, -90),
        job("stopped", JobStatus::Failed, -90),
        no_next_run,
        job("later", JobStatus::Active, 60),
    ])));
    let mut rest = page.as_str();
    for heading in [
        "Look at these jobs: Stopped (1), Overdue (1), Needs a check (1).",
        "Stopped (1) A stopped",
        "Job stopped",
        "Overdue (1) Job late",
        "Needs a check (1) Job odd",
        "Active (3) Job sooner",
        "Job later",
        "Job same",
        "Paused (1) Job paused State Paused Last recorded run",
        "Finished (1) Job done State Finished Last recorded run",
    ] {
        let at = rest.find(heading);
        assert!(at.is_some(), "{heading:?} not in {rest:?}");
        rest = &rest[at.unwrap() + heading.len()..];
    }
    let page = said(job("only", JobStatus::Paused, 5));
    for absent in ["Stopped (", "Overdue (", "Active (", "Finished ("] {
        assert_silent(&page, absent);
    }
}

#[test]
fn a_job_shows_its_times_schedule_and_runs() {
    let mut plain = job("a", JobStatus::Active, 60);
    plain.run_count = 12;
    let html = drawn(&files(vec![plain.clone()]));
    let words = hermes_core::time::local_words;
    let next = plain.next_run.unwrap();
    assert!(html.contains("<time datetime=\"2026-12-23T02:00:00Z\">"));
    let page = text(&html);
    assert_says(&page, &format!("Next run {} Last", words(next)));
    assert_says(
        &page,
        &format!(
            "Last recorded run {} Schedule 0 9 * * * (UTC) Scheduled runs 12 Sends to",
            words(plain.last_run.unwrap())
        ),
    );
    plain.repeat = Some(20);
    plain.last_run = None;
    plain.script = Some(CANARY.into());
    plain.name = None;
    let page = said(plain.clone());
    assert_says(&page, "Unnamed job State Active");
    assert_says(&page, "Last recorded run None Schedule");
    assert_says(&page, "Scheduled runs 12 of 20 Sends to");
    assert_silent(&page, CANARY);
    // A name with nothing to see is no name.
    assert_says(&said(named(plain, " \u{200b}")), "Unnamed job State");
}

#[test]
fn a_job_that_sends_to_a_platform_brings_the_delivery_note_once() {
    let active = |target| sending(job("a", JobStatus::Active, 5), target);
    for (target, shown) in [
        (DeliverTarget::Origin, "Not sent anywhere"),
        (DeliverTarget::Local, "Not sent anywhere"),
        (DeliverTarget::Inbox, "Inbox"),
    ] {
        let page = said(active(target));
        assert_says(&page, &format!("Sends to {shown} This page is"));
        assert_silent(&page, DELIVERY_NOTE);
    }
    let page = text(&drawn(&files(vec![
        active(DeliverTarget::Discord),
        active(DeliverTarget::HomeAssistant),
    ])));
    assert_says(&page, "Sends to Discord");
    assert_says(
        &page,
        &format!("Sends to Home Assistant {DELIVERY_NOTE} This page is"),
    );
    assert_eq!(page.matches(DELIVERY_NOTE).count(), 1);
    assert_silent(&page, CANARY);
}

#[test]
fn the_page_stops_at_100_jobs_and_says_so() {
    let mut jobs: Vec<CronJob> = (0..99)
        .map(|n| job(&n.to_string(), JobStatus::Active, n))
        .collect();
    jobs.push(job("stopped", JobStatus::Failed, 0));
    let page = drawn(&files(jobs.clone()));
    assert_eq!(page.matches("<h3>").count(), 100);
    assert_silent(&page, "jobs are shown");
    jobs.insert(0, job("last", JobStatus::Active, 200));
    jobs.push(job("resting", JobStatus::Paused, 0));
    let mut found = files(jobs);
    let page = drawn(&found);
    assert_eq!(page.matches("<h3>").count(), 100);
    let page = text(&page);
    let shown = "The first 100 of 102 jobs are shown, stopped jobs first.";
    let list = "reformed cron list --all prints every job.";
    assert_says(&page, &format!("{shown} {list} Stopped (1)"));
    assert_says(&page, "Active (100) Job 0");
    assert_says(&page, "Paused (1) Not shown.");
    assert_silent(&page, "Job last");
    found.unreadable = vec!["bad.json".into()];
    let page = text(&drawn(&found));
    assert_says(&page, &format!("{shown} Stopped (1)"));
    assert_silent(&page, list);
}

#[test]
fn files_that_were_not_read_are_named_up_to_10() {
    let names = |count| -> Vec<String> { (0..count).map(|n| format!("f{n}.json")).collect() };
    let page = |unreadable, too_large| {
        text(&drawn(&JobFiles {
            jobs: vec![job("a", JobStatus::Failed, -60)],
            unreadable: names(unreadable),
            too_large: names(too_large),
            ..JobFiles::default()
        }))
    };
    let blocked = "The commands do not work until you deal with the job file warning above.";
    let one = page(1, 0);
    assert_says(
        &one,
        "Warning: no scheduled job runs, because 1 job file cannot be read. Until you fix it or \
         move it out of made-up-home/cron, no reformed cron command works except reformed cron \
         inbox, and the gateway, terminal chats and editor sessions (reformed acp) cannot start. \
         The error from reformed cron list gives the reason. Cannot be read: f0.json.",
    );
    assert_says(&one, &format!("to each command. {blocked} Job a"));
    assert_silent(&one, "too large");
    let one = page(0, 1);
    assert_says(
        &one,
        "Warning: 1 job file is too large to show here, so stopped jobs may be missing. reformed \
         cron list shows them. Too large: f0.json. Look",
    );
    assert_silent(&one, "annot be read");
    assert_silent(&one, blocked);
    let ten = "f0.json, f1.json, f2.json, f3.json, f4.json, f5.json, f6.json, f7.json, f8.json, \
               f9.json";
    let page = page(10, 12);
    assert_says(
        &page,
        "because 10 job files cannot be read. Until you fix them or move them out of",
    );
    assert_says(&page, &format!("Cannot be read: {ten}. Warning"));
    assert_says(
        &page,
        &format!(
            "Warning: 12 job files are too large to show here, so stopped jobs may be missing. \
             Too large: {ten} and 2 more."
        ),
    );
}

#[test]
fn a_page_that_may_be_wrong_or_short_does_not_say_that_all_is_well() {
    let well = "No job has stopped, is overdue or needs a check.";
    let whole = || files(vec![job("a", JobStatus::Active, 5)]);
    assert_says(&text(&drawn(&whole())), well);
    let name = || vec!["odd.json".to_string()];
    for (found, warning) in [
        (
            JobFiles {
                stopped_early: true,
                ..whole()
            },
            "Warning: not every job file was read. Stopped jobs may be missing.",
        ),
        (
            JobFiles {
                too_large: name(),
                ..whole()
            },
            "Warning: 1 job file is too large",
        ),
        (
            files(vec![
                job("a", JobStatus::Active, 5),
                job("a", JobStatus::Paused, 5),
            ]),
            "Warning: 2 or more job files have the same job ID. Only 1 of them is used, and this \
             page cannot tell which. Keep 1 file for each job in made-up-home/cron.",
        ),
    ] {
        let page = text(&drawn(&found));
        assert_says(&page, warning);
        assert_silent(&page, well);
        let page = text(&drawn(&JobFiles {
            jobs: Vec::new(),
            ..found
        }));
        assert_silent(&page, well);
    }
    let early = JobFiles {
        stopped_early: true,
        ..JobFiles::default()
    };
    assert_silent(&text(&drawn(&early)), "No scheduled jobs yet");
}

/// A stopped job with [`CANARY`] in each field the page must not show.
pub(super) fn planted_job() -> String {
    let mut planted = sending(
        named(job("planted", JobStatus::Failed, -60), "Planted job"),
        DeliverTarget::Telegram,
    );
    planted.prompt = CANARY.into();
    planted.last_output = Some(CANARY.into());
    planted.script = Some(CANARY.into());
    planted.script_shell = Some(CANARY.into());
    planted.workdir = Some(CANARY.into());
    planted.owner = Some(CronJobOwner {
        platform: CANARY.into(),
        chat_id: Some(CANARY.into()),
        user_id: Some(CANARY.into()),
        tool_scope: vec![CANARY.into()],
    });
    serde_json::to_string(&planted).unwrap()
}
