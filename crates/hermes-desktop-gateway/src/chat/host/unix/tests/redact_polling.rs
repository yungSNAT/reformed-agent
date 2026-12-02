use std::pin::Pin;
use std::process::ExitStatus;
use std::sync::atomic::AtomicBool;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWriteExt, ReadBuf};
use tokio::sync::{oneshot, watch};

use super::super::redact::{read_capped, utf8_floor, RedactedCapture};
use super::super::supervise::{
    finish_exited_run, kill_group, kill_group_with, kill_run_with, resolve_cleanup_outcome,
    try_wait_unreaped_with, wait_leader_polling, wait_unreaped_until, Ended, WaitResult,
};
#[cfg(target_os = "linux")]
use super::super::supervise::{open_pidfd_for_wait_with, wait_leader_linux, wait_pidfd_exit};
use super::slot;

#[tokio::test]
async fn redacted_capture_masks_secret_spanning_8kib_chunk_boundary() {
    let (mut writer, reader) = tokio::io::duplex(4096);
    let (_stop, stopped) = watch::channel(());
    let task = tokio::spawn(read_capped(Some(reader), stopped));
    let prefix = format!("{} ", "safe ".repeat(1636));
    writer.write_all(prefix.as_bytes()).await.unwrap();
    writer.write_all(b"sk-proj-abc123").await.unwrap();
    writer.write_all(b"def456ghi789jkl012 ok\n").await.unwrap();
    drop(writer);
    let out = task.await.unwrap();
    assert!(!out.contains("abc123def456"), "{out}");
    assert!(out.contains("sk-pro"), "{out}");
    assert!(!out.contains("[output truncated]"), "{out}");
}

#[tokio::test]
async fn redacted_capture_drops_partial_secret_at_read_cap_truncation() {
    let (mut writer, reader) = tokio::io::duplex(16 * 1024);
    let (_stop, stopped) = watch::channel(());
    let task = tokio::spawn(read_capped(Some(reader), stopped));
    let line = b"safe output line\n";
    let pad = ((1 << 20) - 24) / line.len();
    for _ in 0..pad {
        writer.write_all(line).await.unwrap();
    }
    let rem = ((1 << 20) - 24) - pad * line.len();
    writer.write_all(&vec![b' '; rem]).await.unwrap();
    writer
        .write_all(b"https://user:supersecret@example.com/path\n")
        .await
        .unwrap();
    drop(writer);
    let out = task.await.unwrap();
    assert!(!out.contains("supersecret"), "{out}");
    assert!(out.contains("safe output line"), "{out}");
    assert!(out.ends_with("\n[output truncated]"), "{out}");
}

#[tokio::test]
async fn redacted_capture_drops_partial_secret_at_drain_cutoff() {
    let (mut writer, reader) = tokio::io::duplex(4096);
    let (stop, stopped) = watch::channel(());
    let task = tokio::spawn(read_capped(Some(reader), stopped));
    for _ in 0..64 {
        writer.write_all(b"safe output line\n").await.unwrap();
    }
    writer.write_all(b"password=mytopsecret").await.unwrap();
    writer.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(stop);
    let out = task.await.unwrap();
    assert!(!out.contains("mytopsecret"), "{out}");
    assert!(out.contains("safe output line"), "{out}");
    assert!(out.ends_with("\n[output truncated]"), "{out}");
}

#[test]
fn redacted_capture_drops_overlap_window_when_no_whitespace_before_cut() {
    let mut cap = RedactedCapture::with_cap(1000);
    assert!(cap.push(&vec![b'a'; 1100]));
    let out = cap.finish(true);
    assert!(out.starts_with(&"a".repeat(488)));
    assert!(out.ends_with("\n[output truncated]"));
    assert!(out.len() < 600);
}

struct ErrReader;

impl AsyncRead for ErrReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(std::io::Error::other("broken pipe")))
    }
}

#[tokio::test]
async fn read_capped_marks_stream_error_and_pem_boundaries() {
    let (_stop, stopped) = watch::channel(());
    assert_eq!(
        read_capped(Some(ErrReader), stopped).await,
        "\n[output truncated]"
    );

    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    let mut closed_pem = RedactedCapture::new();
    let pem = format!(
        "safe\n{begin}\n{}\n{end}\n{}",
        "A".repeat(4500),
        "x\n".repeat(2100)
    );
    assert!(!closed_pem.push(pem.as_bytes()));
    let out = closed_pem.finish(false);
    assert!(out.contains("[REDACTED PRIVATE KEY]"), "{out}");
    assert!(!out.contains("AAAA"), "{out}");

    let mut unclosed = RedactedCapture::new();
    let body = format!("{begin}\n{}", "secret_".repeat(100));
    assert!(!unclosed.push(body.as_bytes()));
    assert_eq!(unclosed.finish(true), "\n[output truncated]");
}

#[test]
fn redacted_capture_no_newline_32kib_boundary_and_utf8_floor() {
    let mut auth = RedactedCapture::new();
    let pad = "x ".repeat(16_122);
    let line = format!(
        "{pad}authorization: bearer mysecret12345678901234567890 {}",
        "z".repeat(500)
    );
    assert!(!auth.push(line.as_bytes()));
    let out = auth.finish(false);
    assert!(!out.contains("mysecret123456"), "{out}");
    assert!(out.contains("mysecr...7890"), "{out}");

    let mut assign = RedactedCapture::new();
    let line = format!("{pad}password = mysecret1234567890 {}", "z".repeat(500));
    assert!(!assign.push(line.as_bytes()));
    let out = assign.finish(false);
    assert!(!out.contains("mysecret1234567890"), "{out}");
    assert!(out.contains("[REDACTED_PASSWORD]"), "{out}");

    let mut plain = RedactedCapture::new();
    assert!(!plain.push(&vec![b'a'; 33_000]));
    assert_eq!(plain.finish(false).len(), 33_000);

    let mut collapsed = RedactedCapture::new();
    let long_secret = format!("authorization: bearer {}", "s".repeat(33_000));
    assert!(!collapsed.push(long_secret.as_bytes()));
    let out = collapsed.finish(false);
    assert!(!out.contains(&"s".repeat(20)), "{out}");

    assert_eq!(utf8_floor("a€".as_bytes(), 2), 1);
    assert_eq!(utf8_floor(&[0x80; 6], 4), 1);
}

#[tokio::test]
async fn finish_exited_run_handles_ok_and_wait_error() {
    let (stop, stopped) = watch::channel(());
    let out = tokio::spawn(async move {
        drop(stopped);
        "ok".to_string()
    });
    let err_t = tokio::spawn(async { String::new() });
    let ended = finish_exited_run(
        Ok(ExitStatus::default()),
        out,
        err_t,
        stop,
        slot(9034).await,
    )
    .await;
    assert_eq!(
        ended,
        Ended::Exited {
            stdout: "ok".into(),
            stderr: String::new(),
            code: Some(0),
        }
    );

    let (stop2, _stopped2) = watch::channel(());
    let ended = finish_exited_run(
        Err(std::io::Error::from_raw_os_error(libc::ECHILD)),
        tokio::spawn(async { String::new() }),
        tokio::spawn(async { String::new() }),
        stop2,
        slot(9034).await,
    )
    .await;
    assert!(matches!(ended, Ended::WaitFailed(_)));
}

#[test]
fn resolve_cleanup_and_kill_helpers_surface_errors() {
    assert!(matches!(
        resolve_cleanup_outcome(Err("k".into()), WaitResult::TimedOut, Ok(())),
        Ended::CleanupIncomplete(m) if m == "k"
    ));
    assert!(matches!(
        resolve_cleanup_outcome(Ok(()), WaitResult::Failed("w".into()), Ok(())),
        Ended::WaitFailed(m) if m == "w"
    ));
    assert!(matches!(
        resolve_cleanup_outcome(Ok(()), WaitResult::TimedOut, Err("r".into())),
        Ended::WaitFailed(m) if m == "r"
    ));
    assert_eq!(
        resolve_cleanup_outcome(Ok(()), WaitResult::TimedOut, Ok(())),
        Ended::TimedOut
    );

    assert!(kill_group_with(42, |_| Err(std::io::Error::from_raw_os_error(libc::ESRCH))).is_ok());
    assert!(kill_group_with(42, |_| Err(std::io::Error::from_raw_os_error(libc::EPERM))).is_err());
    assert!(kill_run_with(42, |_| Err("g".into()), |_| Ok(())).is_err());
    assert!(kill_run_with(42, |_| Ok(()), |_| Err("s".into())).is_err());
}

#[tokio::test]
async fn wait_leader_polling_handles_exit_and_eintr() {
    let mut tries = 0;
    assert!(try_wait_unreaped_with(1, || {
        tries += 1;
        if tries == 1 {
            (-1, false, std::io::Error::from_raw_os_error(libc::EINTR))
        } else {
            (0, true, std::io::Error::from_raw_os_error(0))
        }
    })
    .unwrap());

    let mut fast = tokio::process::Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let fast_pid = i32::try_from(fast.id().unwrap()).unwrap();
    let (mut tx, _rx) = oneshot::channel();
    assert_eq!(
        wait_leader_polling(&mut tx, fast_pid, Duration::from_secs(5)).await,
        WaitResult::Exited
    );
    let _ = fast.wait().await;
}

#[tokio::test]
async fn wait_leader_polling_handles_timeout_cancel_and_error() {
    let mut slow = tokio::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let slow_pid = i32::try_from(slow.id().unwrap()).unwrap();
    assert!(!wait_unreaped_until(slow_pid, &AtomicBool::new(true)).unwrap());
    let (mut tx2, _rx2) = oneshot::channel();
    assert_eq!(
        wait_leader_polling(&mut tx2, slow_pid, Duration::from_millis(40)).await,
        WaitResult::TimedOut
    );
    let (mut tx3, rx3) = oneshot::channel();
    drop(rx3);
    assert_eq!(
        wait_leader_polling(&mut tx3, slow_pid, Duration::from_secs(5)).await,
        WaitResult::TimedOut
    );
    let _ = slow.kill().await;
    let _ = slow.wait().await;

    let (mut tx4, _rx4) = oneshot::channel();
    let self_pid = i32::try_from(std::process::id()).unwrap();
    assert!(matches!(
        wait_leader_polling(&mut tx4, self_pid, Duration::from_secs(5)).await,
        WaitResult::Failed(_)
    ));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn linux_pidfd_wait_error_and_fallback_paths() {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    assert!(open_pidfd_for_wait_with(1, |_| Ok(None)).is_err());
    assert!(
        open_pidfd_for_wait_with(1, |_| Err(std::io::Error::from_raw_os_error(libc::ENOSYS)))
            .unwrap()
            .is_none()
    );
    assert!(
        open_pidfd_for_wait_with(1, |_| Err(std::io::Error::from_raw_os_error(libc::EPERM)))
            .is_err()
    );

    let file_fd: OwnedFd = tempfile::tempfile().unwrap().into();
    assert!(wait_pidfd_exit(file_fd)
        .await
        .unwrap_err()
        .contains("register pidfd"));

    let (sock, _) = UnixStream::pair().unwrap();
    let non_pidfd: OwnedFd = sock.into();
    let (mut tx5, _rx5) = oneshot::channel();
    assert!(matches!(
        wait_leader_linux(&mut tx5, 1, Duration::from_secs(5), Ok(Some(non_pidfd))).await,
        WaitResult::Failed(_)
    ));
    let (mut tx6, _rx6) = oneshot::channel();
    assert!(matches!(
        wait_leader_linux(&mut tx6, 1, Duration::from_secs(5), Err("bad".into())).await,
        WaitResult::Failed(m) if m == "bad"
    ));
    let mut quick = tokio::process::Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let qpid = i32::try_from(quick.id().unwrap()).unwrap();
    let (mut tx7, _rx7) = oneshot::channel();
    assert_eq!(
        wait_leader_linux(&mut tx7, qpid, Duration::from_secs(5), Ok(None)).await,
        WaitResult::Exited
    );
    let _ = quick.wait().await;
}

#[test]
fn kill_group_ignores_esrch_for_reaped_group() {
    use std::os::unix::process::CommandExt;

    let mut child = std::process::Command::new("/bin/sh");
    child.args(["-c", "exit 0"]);
    child.process_group(0);
    let mut spawned = child.spawn().unwrap();
    let pgid = i32::try_from(spawned.id()).unwrap();
    assert!(spawned.wait().unwrap().success());
    assert!(kill_group(pgid).is_ok());
}
