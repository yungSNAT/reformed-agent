// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::persistence::{FileJobPersistence, JobPersistence};

fn job_text(name: &str) -> String {
    let mut job = CronJob::new("0 9 * * *", "Say hello");
    job.name = Some(name.into());
    serde_json::to_string(&job).unwrap()
}

/// The names of `found`'s jobs, sorted.
fn names(found: &JobFiles) -> Vec<&str> {
    let mut names: Vec<&str> = found
        .jobs
        .iter()
        .map(|job| job.name.as_deref().unwrap())
        .collect();
    names.sort_unstable();
    names
}

#[tokio::test]
async fn jobs_the_scheduler_saved_read_the_same_as_it_loads_them() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileJobPersistence::with_dir(dir.path().to_path_buf());
    let mut ended = CronJob::new("0 9 * * *", "Say hello");
    ended.name = Some("Tide times".into());
    ended.last_output = Some("High at 6 am".into());
    ended.repeat = Some(1);
    ended.mark_executed(jiff::Timestamp::now());
    store
        .save_jobs(&[ended, CronJob::new("*/5 * * * *", "Check the queue")])
        .await
        .unwrap();
    // Neither reads these as jobs.
    for other in ["Suggestions.json", "notes.txt", ".half-written.json.tmp"] {
        std::fs::write(dir.path().join(other), "not a job").unwrap();
    }
    let mut loaded = store.load_jobs().await.unwrap();
    let mut found = read_jobs(dir.path()).unwrap();
    loaded.sort_by(|a, b| a.id.cmp(&b.id));
    found.jobs.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(found.jobs.len(), 2);
    assert_eq!(found.jobs, loaded);
    assert!(found.unreadable.is_empty(), "{found:?}");
    assert!(found.too_large.is_empty(), "{found:?}");
    assert!(!found.stopped_early);
}

#[test]
fn a_missing_folder_has_no_jobs_and_is_not_created() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("cron");
    let found = read_jobs(&dir).unwrap();
    assert!(found.jobs.is_empty() && found.unreadable.is_empty());
    assert!(!dir.exists());
    std::fs::write(&dir, "a file").unwrap();
    assert!(read_jobs(&dir).is_err());
}

#[tokio::test]
async fn each_file_the_scheduler_cannot_load_is_named_and_the_rest_still_read() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, contents: &[u8]| std::fs::write(dir.path().join(name), contents);
    write("good.json", job_text("good").as_bytes()).unwrap();
    write("empty.json", b"").unwrap();
    write("broken.json", b"{\"id\":").unwrap();
    // A field no job has, so only a check of the whole text finds the fault.
    let mut not_text = job_text("not text").into_bytes();
    not_text.truncate(not_text.len() - 1);
    not_text.extend_from_slice(b",\"note\":\"\xff\"}");
    write("not-text.json", &not_text).unwrap();
    std::fs::create_dir(dir.path().join("a-folder.json")).unwrap();
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut faults = vec![
        "a-folder.json",
        "broken.json",
        "empty.json",
        "not-text.json",
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("absent", dir.path().join("dangling.json")).unwrap();
        faults.insert(2, "dangling.json");
    }
    let found = read_jobs(dir.path()).unwrap();
    assert_eq!(names(&found), ["good"]);
    assert_eq!(found.unreadable, faults);
    for fault in faults {
        let alone = tempfile::tempdir().unwrap();
        std::fs::rename(dir.path().join(fault), alone.path().join(fault)).unwrap();
        let store = FileJobPersistence::with_dir(alone.path().to_path_buf());
        assert!(store.load_jobs().await.is_err(), "{fault}");
    }
}

/// Opening a pipe that nothing writes to would wait for ever.
#[cfg(unix)]
#[test]
fn a_named_pipe_is_a_fault_and_does_not_block() {
    let dir = tempfile::tempdir().unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(dir.path().join("pipe.json"))
        .status()
        .unwrap();
    assert!(made.success());
    assert_eq!(read_jobs(dir.path()).unwrap().unreadable, ["pipe.json"]);
}

#[test]
fn a_file_of_the_largest_size_is_read_and_1_byte_more_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let mut text = job_text("largest");
    text.extend(std::iter::repeat_n(' ', (1 << 20) - text.len()));
    std::fs::write(dir.path().join("b.json"), &text).unwrap();
    text.push(' ');
    std::fs::write(dir.path().join("c.json"), &text).unwrap();
    std::fs::write(dir.path().join("a.json"), &text).unwrap();
    let found = read_jobs(dir.path()).unwrap();
    assert_eq!(names(&found), ["largest"]);
    assert_eq!(found.too_large, ["a.json", "c.json"]);
    assert!(found.unreadable.is_empty());
}

#[test]
fn a_job_removed_after_the_listing_is_not_a_fault() {
    let dir = tempfile::tempdir().unwrap();
    let found = read_files([Ok(dir.path().join("gone.json"))].into_iter(), &LIMITS).unwrap();
    assert!(found.jobs.is_empty() && found.unreadable.is_empty());
    let failed = [Err(io::Error::other("fixture listing failed"))];
    assert!(read_files(failed.into_iter(), &LIMITS).is_err());
}

#[test]
fn a_read_stops_at_each_limit_only_when_a_job_file_is_left() {
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = ["1.json", "2.json", "3.txt"]
        .map(|name| dir.path().join(name))
        .to_vec();
    let text = job_text("counted");
    for path in &paths {
        std::fs::write(path, &text).unwrap();
    }
    let read = |files, bytes, time| {
        let limits = Limits { files, bytes, time };
        let found = read_files(paths.iter().cloned().map(Ok), &limits).unwrap();
        (found.jobs.len(), found.stopped_early)
    };
    let both = 2 * text.len();
    let minute = Duration::from_secs(60);
    assert_eq!(read(2, both, minute), (2, false));
    assert_eq!(read(1, both, minute), (1, true));
    // A file already open is read whole.
    assert_eq!(read(2, text.len() + 1, minute), (2, false));
    assert_eq!(read(2, text.len(), minute), (1, true));
    assert_eq!(read(2, both, Duration::ZERO), (0, true));

    assert_eq!(LIMITS.files, 1_000);
    assert_eq!(LIMITS.bytes, 33_554_432);
    assert_eq!(LIMITS.time, Duration::from_secs(5));
}
