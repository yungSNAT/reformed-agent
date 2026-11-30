//! Session modes whose chat requests overlap in part, or whose sessions stand in a fixture
//! `/proc`.

use super::*;
use std::io::Write;

/// Above the kernel's largest pid (`PID_MAX_LIMIT`), so no real process has `PID_LIMIT + n`.
const PID_LIMIT: u32 = 4_194_304;

/// The fixture `/proc` of a `reuse` run, beside the session homes.
fn fixture_root(home: &Path) -> PathBuf {
    home.parent().unwrap().parent().unwrap().join("proc")
}

/// Writes running process `pid` into the fixture `/proc`, with parent `ppid`, group `pgrp`,
/// start time 1 and `rss_kib` of RSS and PSS.
fn fake_process(home: &Path, pid: u32, ppid: u32, pgrp: u32, rss_kib: u64) {
    let dir = fixture_root(home).join(pid.to_string());
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("smaps_rollup"),
        format!("Rss: {rss_kib} kB\nPss: {rss_kib} kB\n"),
    )
    .unwrap();
    // Written last, so a read never finds the process without its sizes.
    let zeros = " 0".repeat(16);
    fs::write(
        dir.join("stat"),
        format!("{pid} (fake) S {ppid} {pgrp}{zeros} 1 0"),
    )
    .unwrap();
}

/// The `reuse` session: stands in the fixture `/proc` as a process of its own group, and
/// leaves a helper that swaps it for an unrelated process once the session is reaped.
pub(super) fn reuse(home: &Path, base_url: &str) {
    let group = std::process::id();
    fake_process(home, PID_LIMIT + group, group, group, 100);
    spawn_role("ghost", true);
    chat(base_url);
}

/// The `ghost` helper: once its session is reaped, that pid, and so the group id, is free, so
/// an unrelated process in that group joins the fixture, then the session's own process leaves.
pub(super) fn ghost(home: &Path) {
    let group = std::os::unix::process::parent_id();
    let reaped = (0..1000).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        !Path::new(&format!("/proc/{group}")).exists()
    });
    assert!(reaped, "session {group} was not reaped");
    fake_process(home, 2 * PID_LIMIT + group, 1, group, 1_000_000);
    fs::remove_dir_all(fixture_root(home).join((PID_LIMIT + group).to_string())).unwrap();
}

/// The `early` sessions: s0 sends its chat request and exits without the reply; s1 sends its
/// own only once s0 has exited, so both requests are in flight whilst only s1 runs.
pub(super) fn early(home: &Path, base_url: &str) {
    let pid_file = home.parent().unwrap().parent().unwrap().join("s0.pid");
    if !home.ends_with("s0/.hermes") {
        wait_for(&pid_file);
        assert_ends(&pid_file);
        return chat(base_url);
    }
    let (address, path) = address_and_path(base_url);
    let request =
        format!("POST /{path}/chat/completions HTTP/1.1\r\ncontent-length: 2\r\n\r\n{{}}");
    std::net::TcpStream::connect(address)
        .unwrap()
        .write_all(request.as_bytes())
        .unwrap();
    // Renamed into place, so s1 never reads it half-written.
    let part = pid_file.with_extension("part");
    fs::write(&part, std::process::id().to_string()).unwrap();
    fs::rename(&part, &pid_file).unwrap();
}

/// The `burst` sessions: s0 sends 2 chat requests at once; s1 sends its own only after both
/// are answered.
pub(super) fn burst(home: &Path, base_url: &str) {
    let done = home.parent().unwrap().parent().unwrap().join("s0.done");
    if home.ends_with("s0/.hermes") {
        std::thread::scope(|scope| {
            scope.spawn(|| chat(base_url));
            chat(base_url);
        });
        fs::write(&done, "").unwrap();
    } else {
        wait_for(&done);
        chat(base_url);
    }
}

#[test]
fn marks_a_run_whose_sessions_never_overlapped_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let report = run_mode(dir.path(), "burst", &[]).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(
        report["chat_requests"],
        json!([2, 1]),
        "{}",
        explain(dir.path(), &report)
    );
    // Two requests were in flight at once, but from one session only.
    assert_eq!(report["peak_concurrent_requests"], 2, "{report}");
    assert_eq!(report["valid"], false, "{report}");
    assert_eq!(report["peak_concurrent_sessions"], 1, "{report}");
    assert!(
        report["invalid"].to_string().contains(
            "at most 1 sessions were measured with a chat request in flight at one sample"
        ),
        "{report}"
    );
}

#[test]
fn marks_a_run_invalid_when_a_session_exits_before_a_sample_counts_it() {
    let dir = tempfile::tempdir().unwrap();
    let report = run_mode(dir.path(), "early", &[]).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(
        report["chat_requests"],
        json!([1, 1]),
        "{}",
        explain(dir.path(), &report)
    );
    // Both requests were in flight at once, but s0 had exited and was never measured with s1.
    assert_eq!(report["peak_concurrent_requests"], 2, "{report}");
    assert_eq!(report["peak_concurrent_sessions"], 1, "{report}");
    assert_eq!(report["valid"], false, "{report}");
}
