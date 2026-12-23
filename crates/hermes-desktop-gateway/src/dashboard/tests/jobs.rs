use hermes_cron::persistence::JobFiles;
use hermes_cron::{CronJob, CronJobOwner, DeliverConfig, DeliverTarget, JobStatus};
use jiff::{SignedDuration, Timestamp};

use super::super::jobs::listing;
use super::*;

const NOW: &str = "2026-12-23T01:00:00Z";
const DELIVERY_NOTE: &str = "A run can succeed when its message did not arrive. This page cannot \
     tell, because delivery is not recorded. If a message is missing, check the platform and the \
     gateway's output. Only the gateway sends these messages. A run started by a terminal chat or \
     by reformed cron run does not.";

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

fn named(mut job: CronJob, name: &str) -> CronJob {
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

fn files(jobs: Vec<CronJob>) -> JobFiles {
    JobFiles {
        jobs,
        ..JobFiles::default()
    }
}

/// The page for `found` at [`now`], as HTML.
fn drawn(found: &JobFiles) -> String {
    let dashboard = Dashboard::new(".".into(), "127.0.0.1:9119".parse().unwrap(), stopped);
    let template = dashboard.templates.get_template("jobs.html").unwrap();
    template
        .render(context! { home => "made-up-home", ..listing(found, now()) })
        .unwrap()
}

/// What `html` says, without its tags, each run of whitespace 1 space.
pub(super) fn text(html: &str) -> String {
    let words: String = html
        .split('<')
        .map(|part| part.split_once('>').map_or(part, |(_, after)| after))
        .collect();
    let words = words.replace("&#x2f;", "/").replace("&#x27;", "'");
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What the page says of the only job in `found`.
fn said(only: CronJob) -> String {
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
        "Stopped (1) Job job_1 State Stopped after a failed run. It will not run again by itself. \
         The reason is not stored here. Fix the cause, then put it back on schedule with reformed \
         cron pause job_1 and then reformed cron resume job_1. The missed run is skipped. \
         To run it now instead, use reformed cron run job_1. This repeats everything the job does. \
         Was due",
    );
    assert_says(
        &page,
        "These jobs are in made-up-home. If your terminal uses another home folder, add -C and \
         this folder to each command.",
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
        "This repeats everything the job does. It does not send the result to Telegram. Was due",
    );
    let page = said(sending(
        job("a", JobStatus::Failed, -60),
        DeliverTarget::Inbox,
    ));
    assert_says(&page, "Stopped after a failed run or Inbox delivery. It");
    assert_says(&page, "everything the job does. Was due");

    // An ID that is not safe in a command is not shown at all.
    let page = said(named(job("a;b", JobStatus::Failed, -60), "Kept"));
    assert_says(
        &page,
        "Kept State Stopped after a failed run. It will not run again by itself. The reason is \
         not stored here. Was due",
    );
    for absent in ["reformed cron", "a;b", "These jobs are in"] {
        assert_silent(&page, absent);
    }
}

#[test]
fn an_interrupted_run_is_not_mistaken_for_a_whole_one() {
    let mut stopped = job("a", JobStatus::Failed, -60);
    stopped.scheduled_claim = stopped.next_run;
    let warned = "State It may have been interrupted part way. Check what it did before you run \
                  it again. Stopped after a failed run.";
    assert_says(&said(stopped.clone()), warned);
    // A claim on another due time is an earlier run's.
    stopped.scheduled_claim = stopped.last_run;
    assert_silent(&said(stopped.clone()), "interrupted");
    stopped.scheduled_claim = None;
    stopped.next_run = None;
    let page = said(stopped);
    assert_silent(&page, "interrupted");
    assert_silent(&page, "Was due");

    let mut active = job("a", JobStatus::Active, -60);
    active.scheduled_claim = active.next_run;
    let page = said(active);
    assert_says(
        &page,
        "Active (1) Job a State Started and not finished. Was due",
    );
    assert_silent(&page, "Overdue");
}

#[test]
fn an_active_job_is_overdue_only_after_6_minutes() {
    let mut late = job("a", JobStatus::Active, -6);
    let page = said(late.clone());
    assert_says(&page, "Active (1) Job a State Active Next run");
    late.next_run = late.next_run.map(|due| due - SignedDuration::from_nanos(1));
    let page = said(late.clone());
    assert_says(
        &page,
        "Overdue (1) Job a State It was due and has not started. Was due",
    );
    assert_silent(&page, "These jobs are in");
    late.next_run = None;
    let page = said(late);
    assert_says(
        &page,
        "Active (1) Job a State No next run. Check its schedule. Last recorded run",
    );
}

#[test]
fn the_groups_come_worst_first_and_each_has_its_count() {
    let page = text(&drawn(&files(vec![
        job("paused", JobStatus::Paused, -90),
        job("later", JobStatus::Active, 60),
        job("done", JobStatus::Completed, -90),
        job("sooner", JobStatus::Active, 30),
        job("late", JobStatus::Active, -90),
        job("stopped", JobStatus::Failed, -90),
        job("same", JobStatus::Active, 60),
    ])));
    let mut rest = page.as_str();
    for heading in [
        "Stopped (1) Job stopped",
        "Overdue (1) Job late",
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
fn a_job_shows_its_times_schedule_runs_and_kind() {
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
    assert_says(&page, "Scheduled runs 12 of 20 What it does Runs a script");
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
        assert_says(&page, &format!("Sends to {shown} This page"));
        assert_silent(&page, DELIVERY_NOTE);
    }
    let page = text(&drawn(&files(vec![
        active(DeliverTarget::Discord),
        active(DeliverTarget::HomeAssistant),
    ])));
    assert_says(&page, "Sends to Discord");
    assert_says(&page, "Sends to Home Assistant");
    assert_says(&page, &format!("{DELIVERY_NOTE} Active (2)"));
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
    let page = drawn(&files(jobs));
    assert_eq!(page.matches("<h3>").count(), 100);
    let page = text(&page);
    assert_says(&page, "The first 100 of 101 jobs are shown. Stopped (1)");
    assert_says(&page, "Active (100)");
    assert_silent(&page, "Job last");
}

#[test]
fn files_that_were_not_read_are_named_up_to_10() {
    let names = |count| -> Vec<String> { (0..count).map(|n| format!("f{n}.json")).collect() };
    let page = |unreadable, too_large| {
        text(&drawn(&JobFiles {
            unreadable: names(unreadable),
            too_large: names(too_large),
            ..JobFiles::default()
        }))
    };
    let one = page(1, 0);
    assert_says(
        &one,
        "Warning: 1 job file cannot be read: f0.json. No scheduled job runs and reformed cron \
         does not work until you fix or remove it.",
    );
    assert_silent(&one, "too large");
    let one = page(0, 1);
    assert_says(
        &one,
        "Warning: 1 job file is too large to show here: f0.json. The gateway",
    );
    assert_silent(&one, "cannot be read");
    let ten = "f0.json, f1.json, f2.json, f3.json, f4.json, f5.json, f6.json, f7.json, f8.json, \
               f9.json";
    let page = page(10, 12);
    assert_says(
        &page,
        &format!("Warning: 10 job files cannot be read: {ten}. No scheduled job"),
    );
    assert_says(&page, "until you fix or remove them.");
    assert_says(
        &page,
        &format!("Warning: 12 job files are too large to show here: {ten} and 2 more."),
    );
    assert_silent(&page, "No scheduled jobs yet");

    let early = JobFiles {
        stopped_early: true,
        ..JobFiles::default()
    };
    let page = text(&drawn(&early));
    assert_says(
        &page,
        "Warning: not every job file was read. Stopped jobs may be missing.",
    );
    assert_silent(&page, "No scheduled jobs yet");
}

#[test]
fn stored_text_is_cleaned_masked_cut_and_escaped() {
    let known = "quokka-4471-lantern-9920";
    hermes_core::secret_values::register("dashboard test", known);
    let shaped = "sk-Zq8vN3xK7mP2wR9tY4bL6cD1fG5hJ0";
    let heading = |name: &str| {
        let page = drawn(&files(vec![named(job("a", JobStatus::Active, 5), name)]));
        let start = page.find("<h3>").unwrap() + 4;
        page[start..page.find("</h3>").unwrap()].to_string()
    };
    assert_eq!(heading("\u{1b}[31mRed\u{1b}[0m \n line"), "Red line");
    assert_eq!(heading("ab\u{202e}cd"), "abcd");
    assert_eq!(heading("<script>'\"&"), "&lt;script&gt;&#x27;&quot;&amp;");
    assert_eq!(heading(&"é".repeat(100)), "é".repeat(100));
    assert_eq!(
        heading(&"é".repeat(101)),
        format!("{}… (cut)", "é".repeat(100))
    );
    assert_eq!(heading(known), "***");
    // Masked first, or the cut would leave the start of the secret.
    let across = heading(&format!("{} {known}", "a".repeat(89)));
    assert_eq!(across, format!("{} ***", "a".repeat(89)));
    for split in ["", "\u{200b}", "\u{202e}", "\u{1b}[0m"] {
        let shown = heading(&format!("{}{split}{}", &shaped[..15], &shaped[15..]));
        assert_eq!(shown, "sk-Zq8...5hJ0", "{split:?}");
    }

    // Schedules and file names go the same way.
    let mut odd = job("a", JobStatus::Active, 5);
    odd.schedule = format!("<b>\u{1b}[1m{known}</b>");
    let page = drawn(&JobFiles {
        jobs: vec![odd],
        unreadable: vec![format!("<i>{known}.json")],
        too_large: vec![format!("\u{202e}{shaped}.json")],
        ..JobFiles::default()
    });
    for shown in [
        "<code>&lt;b&gt;***&lt;&#x2f;b&gt;</code> (UTC)",
        "<code>&lt;i&gt;***.json</code>",
        "<code>sk-Zq8...5hJ0.json</code>",
    ] {
        assert_says(&page, shown);
    }
    for hidden in [known, shaped, "<b>", "<i>", "\u{1b}", "\u{202e}"] {
        assert_silent(&page, hidden);
    }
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
