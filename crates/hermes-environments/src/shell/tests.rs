use std::io;
use std::pin::Pin;
use std::process::Stdio;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, ReadBuf};
use tokio::process::Command;

use super::bounded_output::{
    collect_bounded_output, read_bounded_stream, take_pipe, write_all_and_close,
    MAX_SHELL_STREAM_BYTES,
};
use super::{output_with_stdin, quote_path, read_command};
#[cfg(unix)]
use super::{quote, write_command};
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::process::Output;
#[cfg(unix)]
use tokio::fs;

const SHELL_CHILD_MODE_ENV: &str = "HERMES_SHELL_OUTPUT_CHILD_MODE";
const SHELL_KILL_PROBE_ENV: &str = "HERMES_SHELL_OUTPUT_KILL_PROBE";

struct FailingReader(&'static [u8], usize);

impl AsyncRead for FailingReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.1 < self.0.len() {
            let take = (self.0.len() - self.1).min(buf.remaining());
            buf.put_slice(&self.0[self.1..self.1 + take]);
            self.1 += take;
            return Poll::Ready(Ok(()));
        }
        Poll::Ready(Err(io::Error::other("injected stream read failure")))
    }
}

#[cfg(unix)]
fn round_trip_cases(home: &str) -> Vec<(&'static str, String)> {
    const LITERALS: &str = concat!(
        ";\x1f&\x1f|\x1f(\x1f)\x1f<\x1f>\x1f*\x1f?\x1f[g]\x1f{a,b}\x1f#\x1f$\x1f`\x1f\"\x1f!\x1f",
        "=ls\x1f \x1f\t\x1f\n\x1f'\x1f\x1f\\\x1fa\\\\b\x1f\\' ; touch pwned ; echo \\\x1f",
        "café\x1fa~b\x1f~user/x\x1f~-\x1fnotes(1).txt\x1fa;b\x1fa@%+:,./-_b\x1f%self",
    );
    let mut rows: Vec<(&'static str, String)> =
        LITERALS.split('\x1f').map(|w| (w, w.to_owned())).collect();
    rows.extend([
        ("~", home.to_owned()),
        ("~/notes.txt", format!("{home}/notes.txt")),
        ("-", "./-".to_owned()),
        ("-e1e touch pwned", "./-e1e touch pwned".to_owned()),
    ]);
    rows
}

#[cfg(unix)]
fn assert_shell_round_trips(root: &Path, shell: &[&str], rows: &[(&str, String)]) {
    let run = |script: &str| {
        std::process::Command::new(shell[0])
            .args(&shell[1..])
            .args(["-c", script])
            .current_dir(root)
            .env("HOME", root)
            .output()
    };
    if !run("true").is_ok_and(|output| output.status.success()) {
        return;
    }
    for (word, expected) in rows {
        let quoted = quote_path(word);
        let out = run(&format!("printf '[%s]' {quoted}")).expect("run shell printf");
        let got = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(
            (out.status.success(), got),
            (true, format!("[{expected}]")),
            "{shell:?}"
        );
    }
    assert!(!root.join("pwned").exists(), "{shell:?}");
}

#[cfg(unix)]
#[test]
fn quote_path_round_trips_through_each_shell() {
    let root = tempfile::tempdir().expect("create tempdir");
    std::fs::write(root.path().join("glob-match"), "").expect("write glob-match");
    std::fs::write(root.path().join("g"), "").expect("write g");
    let rows = round_trip_cases(root.path().to_str().expect("tempdir UTF-8"));
    for shell in [&["sh"][..], &["zsh", "-f"], &["fish", "--no-config"]] {
        assert_shell_round_trips(root.path(), shell, &rows);
    }
}

#[test]
fn quote_path_forms() {
    assert_eq!(quote_path("simple"), "simple");
    assert_eq!(quote_path(""), "''");
    assert_eq!(quote_path("/path/with spaces"), "'/path/with spaces'");
    assert_eq!(quote_path("it's"), r"'it'\''s'");
    assert_eq!(quote_path(r"a\b"), r"'a'\\'b'");
    assert_eq!(quote_path("a=b"), "'a=b'");
    assert_eq!(quote_path("-e"), "./-e");
    assert_eq!(quote_path("~/a b"), "~/'a b'");
    assert_eq!(quote_path("~user"), "'~user'");
    assert_eq!(quote_path("%self"), "'%self'");
}

#[test]
fn read_command_with_a_zero_limit_prints_nothing() {
    assert_eq!(read_command("f", None, Some(0)), ":");
    assert_eq!(read_command("f", Some(4), Some(0)), ":");
}

#[test]
fn read_command_saturates_a_huge_offset() {
    let max = u64::MAX;
    assert_eq!(
        read_command("f", Some(max), None),
        format!("sed -n '{max},$p' f")
    );
    assert_eq!(
        read_command("f", Some(max - 1), Some(3)),
        format!("sed -n '{max},{max}p' f")
    );
}

#[cfg(unix)]
async fn write_in(dir: &Path, bin: Option<&Path>, path: &str, content: &str) -> Output {
    let search = bin.map_or_else(
        || "/usr/bin:/bin".to_owned(),
        |b| format!("{}:/usr/bin:/bin", b.display()),
    );
    let mut sh = Command::new("/bin/sh");
    sh.args(["-c", &write_command(path, content.len())])
        .current_dir(dir)
        .env("HOME", dir)
        .env("PATH", search);
    tokio::time::timeout(
        Duration::from_secs(5),
        output_with_stdin(&mut sh, content.as_bytes()),
    )
    .await
    .expect("the write finished")
    .expect("run write_command")
}

#[cfg(unix)]
fn assert_written(output: Output) {
    assert!(output.status.success(), "{output:?}");
}

#[cfg(unix)]
async fn seed_file(path: &Path, data: &str) {
    fs::write(path, data).await.expect("seed test file");
}

#[cfg(unix)]
async fn assert_file_bytes(path: &Path, expected: &[u8]) {
    let actual = fs::read(path).await.expect("read test file");
    assert_eq!(actual, expected, "{}", path.display());
}

#[cfg(unix)]
fn owner_exec_permissions() -> std::fs::Permissions {
    use std::os::unix::fs::PermissionsExt;

    std::fs::Permissions::from_mode(0o700)
}

#[cfg(unix)]
async fn stand_in(bin: &Path, name: &str, script: &str) {
    fs::create_dir_all(bin).await.expect("create stand-in dir");
    let target = bin.join(name);
    seed_file(&target, script).await;
    fs::set_permissions(&target, owner_exec_permissions())
        .await
        .expect("chmod");
}

#[cfg(unix)]
async fn staging_entries(dir: &Path) -> Vec<fs::DirEntry> {
    let mut reader = fs::read_dir(dir).await.expect("read tempdir");
    let mut entries = Vec::new();
    while let Some(entry) = reader.next_entry().await.expect("next dir entry") {
        if entry.file_name().to_string_lossy().contains(".hermes-tmp.") {
            entries.push(entry);
        }
    }
    entries
}

#[cfg(unix)]
#[tokio::test]
async fn write_command_fails_and_keeps_the_file_when_it_cannot_stage() {
    let root = tempfile::tempdir().expect("create tempdir");
    let refused = |output: Output| assert!(!output.status.success(), "{output:?}");

    let long = "a".repeat(250);
    seed_file(&root.path().join(&long), "old").await;
    refused(write_in(root.path(), None, &long, "new").await);
    assert_file_bytes(&root.path().join(&long), b"old").await;

    let no_dir = root.path().join("no-mkdir");
    stand_in(&no_dir, "mkdir", "#!/bin/sh\nexit 1\n").await;
    seed_file(&root.path().join("f"), "old").await;
    refused(write_in(root.path(), Some(&no_dir), "f", "new").await);
    assert_file_bytes(&root.path().join("f"), b"old").await;
    refused(write_in(root.path(), Some(&no_dir), "g", "new").await);
    assert!(fs::metadata(root.path().join("g")).await.is_err());
    assert_written(write_in(root.path(), Some(&no_dir), "/dev/null", "x").await);

    let no_cp = root.path().join("no-cp");
    stand_in(&no_cp, "cp", "#!/bin/sh\nexit 1\n").await;
    refused(write_in(root.path(), Some(&no_cp), "f", "new").await);
    assert_file_bytes(&root.path().join("f"), b"old").await;
    assert!(staging_entries(root.path()).await.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn write_command_writes_through_a_target_that_is_not_a_regular_file() {
    use std::os::unix::fs::FileTypeExt;

    let root = tempfile::tempdir().expect("create tempdir");
    assert_written(write_in(root.path(), None, "/dev/null", "x").await);
    assert!(fs::metadata("/dev/null")
        .await
        .expect("stat /dev/null")
        .file_type()
        .is_char_device());

    let fifo = root.path().join("fifo");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .await
        .expect("mkfifo")
        .success());
    let reader = {
        let fifo = fifo.clone();
        tokio::spawn(async move { fs::read(fifo).await })
    };
    assert_written(write_in(root.path(), None, "fifo", "through").await);
    assert_eq!(
        reader.await.expect("join fifo").expect("read fifo"),
        b"through"
    );
    assert!(fs::metadata(&fifo)
        .await
        .expect("stat fifo")
        .file_type()
        .is_fifo());
}

#[cfg(unix)]
#[tokio::test]
async fn write_command_copies_in_place_when_the_rename_fails() {
    let root = tempfile::tempdir().expect("create tempdir");
    let bin = root.path().join("bin");
    stand_in(&bin, "mv", "#!/bin/sh\nexit 1\n").await;
    seed_file(&root.path().join("f"), "old").await;
    assert_written(write_in(root.path(), Some(&bin), "f", "new content").await);
    assert_file_bytes(&root.path().join("f"), b"new content").await;
    assert!(staging_entries(root.path()).await.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn write_command_stages_in_a_private_directory() {
    let root = tempfile::tempdir().expect("create tempdir");
    let bin = root.path().join("bin");
    let script = "#!/bin/sh\nls -ld \"$(dirname \"$3\")\" > \"$HOME/stage-mode\"\nexit 1\n";
    stand_in(&bin, "mv", script).await;
    assert_written(write_in(root.path(), Some(&bin), "f", "new").await);
    let mode = fs::read_to_string(root.path().join("stage-mode"))
        .await
        .expect("read stage-mode");
    assert!(mode.starts_with("drwx------"), "{mode}");
    assert_file_bytes(&root.path().join("f"), b"new").await;
}

#[cfg(unix)]
#[tokio::test]
async fn write_command_fails_rather_than_follow_an_existing_staging_name() {
    let root = tempfile::tempdir().expect("create tempdir");
    let elsewhere = root.path().join("elsewhere");
    fs::create_dir(&elsewhere).await.expect("create elsewhere");
    seed_file(&root.path().join("f"), "old").await;
    let bin = root.path().join("bin");
    let target_arg = quote(elsewhere.to_str().expect("elsewhere UTF-8 path"));
    let script = format!("#!/bin/sh\nln -s {target_arg} \"$4\"\nexit 1\n");
    stand_in(&bin, "mkdir", &script).await;
    let output = write_in(root.path(), Some(&bin), "f", "new").await;
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(".hermes-tmp.") && stderr.contains("already exists"));
    assert_file_bytes(&root.path().join("f"), b"old").await;
    let mut entries = fs::read_dir(&elsewhere).await.expect("read elsewhere");
    assert!(entries.next_entry().await.expect("next entry").is_none());
    let links = staging_entries(root.path()).await;
    assert!(links.len() == 1 && links[0].file_type().await.expect("link type").is_symlink());
}

#[cfg(unix)]
#[tokio::test]
async fn write_command_expands_a_home_path() {
    let root = tempfile::tempdir().expect("create tempdir");
    assert_written(write_in(root.path(), None, "~/home.txt", "here").await);
    assert_file_bytes(&root.path().join("home.txt"), b"here").await;
}

#[tokio::test]
async fn take_pipe_and_writer_helpers_handle_ok_and_error() {
    assert_eq!(take_pipe(Some(7u8), "stdin").expect("present pipe"), 7);
    let missing = take_pipe::<u8>(None, "stdin").expect_err("missing pipe");
    assert_eq!(missing.kind(), io::ErrorKind::Other);
    assert!(missing.to_string().contains("stdin"));

    let mut sink = Vec::new();
    write_all_and_close(&mut sink, b"payload")
        .await
        .expect("write succeeds");
    assert_eq!(sink, b"payload");
    let (reader, writer) = tokio::io::duplex(8);
    drop(reader);
    let write_err = write_all_and_close(writer, b"payload")
        .await
        .expect_err("closed duplex must fail");
    assert_eq!(write_err.kind(), io::ErrorKind::BrokenPipe);
}

#[tokio::test]
async fn read_bounded_stream_caps_drains_and_propagates_errors() {
    let cases: &[(&[u8], usize, &[u8])] = &[
        (b"short", 16, b"short"),
        (b"exact123", 8, b"exact123"),
        (b"0123456789excess", 6, b"012345"),
        (b"drain-all", 0, b""),
    ];
    for &(input, cap, expected) in cases {
        let actual = read_bounded_stream(input, cap).await.expect("bounded read");
        assert_eq!(actual, expected);
    }
    let err_before = read_bounded_stream(FailingReader(b"hi", 0), 8)
        .await
        .expect_err("err before");
    assert_eq!(err_before.kind(), io::ErrorKind::Other);
    let err_drain = read_bounded_stream(FailingReader(b"01234567", 0), 4)
        .await
        .expect_err("drain");
    assert_eq!(err_drain.kind(), io::ErrorKind::Other);
}

fn child_command(mode: &str) -> Command {
    let exe = std::env::current_exe() // nosemgrep: rust.lang.security.current-exe.current-exe
        .expect("current test executable");
    let (_, module) = module_path!().split_once("::").expect("module path");
    let target = format!("{module}::output_with_stdin_child_dispatch");
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use hermes_core::subprocess::CommandNoWindowExt;
        cmd.suppress_windows_console();
    }
    cmd.env(SHELL_CHILD_MODE_ENV, mode).args([
        "--exact",
        &target,
        "--nocapture",
        "--color",
        "never",
    ]);
    cmd
}

fn write_repeated_bytes(writer: &mut impl io::Write, fill: u8, mut remaining: usize) {
    let block = vec![fill; 16 * 1024];
    while remaining > 0 {
        let step = remaining.min(block.len());
        let _ = writer.write_all(&block[..step]);
        remaining -= step;
    }
    let _ = writer.flush();
}

fn run_flood_child() {
    use std::io::Read;

    let mut incoming = Vec::new();
    let _ = io::stdin().read_to_end(&mut incoming);
    let total = MAX_SHELL_STREAM_BYTES + 128 * 1024;
    let err_thread = std::thread::spawn(move || {
        write_repeated_bytes(&mut io::stderr().lock(), b'E', total);
    });
    write_repeated_bytes(&mut io::stdout().lock(), b'O', total);
    let _ = err_thread.join();
}

#[test]
fn output_with_stdin_child_dispatch() {
    use std::io::{Read, Write};

    let Ok(mode) = std::env::var(SHELL_CHILD_MODE_ENV) else {
        return;
    };
    match mode.as_str() {
        "echo" => {
            let mut buf = Vec::new();
            io::stdin().read_to_end(&mut buf).expect("read child stdin");
            let _ = write!(io::stdout(), "ECHO:{}:END", String::from_utf8_lossy(&buf));
            let _ = io::stdout().flush();
            let _ = write!(io::stderr(), "ERR:ok");
            let _ = io::stderr().flush();
        }
        "flood" => run_flood_child(),
        "fail-early" => {
            let _ = write!(io::stderr(), "early-child-failure");
            let _ = io::stderr().flush();
            std::process::exit(7);
        }
        "ok-early" => std::process::exit(0),
        "sleep" => {
            let probe = std::env::var(SHELL_KILL_PROBE_ENV).expect("probe address");
            let _held = std::net::TcpStream::connect(probe).expect("connect probe");
            std::thread::sleep(Duration::from_secs(30));
        }
        _ => {}
    }
}

#[tokio::test]
async fn output_with_stdin_bounds_streams_and_avoids_pipe_deadlock() {
    // About 68 KiB: kept whole under the 1 MiB stream cap.
    let echo_input = "hello-shell-stdin".repeat(4096);
    let echo = output_with_stdin(&mut child_command("echo"), echo_input.as_bytes())
        .await
        .expect("echo child");
    assert!(echo.status.success());
    let expected_echo = format!("ECHO:{echo_input}:END");
    assert!(String::from_utf8_lossy(&echo.stdout).contains(&expected_echo));
    assert!(String::from_utf8_lossy(&echo.stderr).contains("ERR:ok"));

    let large_stdin = vec![b'I'; 96 * 1024];
    let flood = tokio::time::timeout(
        Duration::from_secs(15),
        output_with_stdin(&mut child_command("flood"), &large_stdin),
    )
    .await
    .expect("flood child must not deadlock")
    .expect("flood child output");
    assert!(flood.status.success());
    assert_eq!(flood.stdout.len(), MAX_SHELL_STREAM_BYTES);
    assert_eq!(flood.stderr.len(), MAX_SHELL_STREAM_BYTES);
    assert!(flood.stdout.windows(16).any(|w| w == [b'O'; 16]));
    assert!(flood.stderr.iter().all(|&byte| byte == b'E'));
}

#[tokio::test]
async fn output_with_stdin_handles_early_exit_and_missing_pipes() {
    let big_stdin = vec![b'X'; 2 * 1024 * 1024];
    let failed = output_with_stdin(&mut child_command("fail-early"), &big_stdin)
        .await
        .expect("non-zero early exit surfaces Output");
    assert_eq!(failed.status.code(), Some(7));
    assert!(String::from_utf8_lossy(&failed.stderr).contains("early-child-failure"));

    let write_err = output_with_stdin(&mut child_command("ok-early"), &big_stdin)
        .await
        .expect_err("zero exit with unread stdin must return write error");
    assert_eq!(write_err.kind(), io::ErrorKind::BrokenPipe);

    let mut unpiped = child_command("ok-early");
    unpiped
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = unpiped.spawn().expect("spawn unpiped child");
    let pipe_err = collect_bounded_output(&mut child, b"", 64)
        .await
        .expect_err("missing pipe");
    assert_eq!(pipe_err.kind(), io::ErrorKind::Other);
    let _ = child.wait().await;
}

#[tokio::test]
async fn dropping_output_with_stdin_kills_the_child() {
    use tokio::io::AsyncReadExt;

    let probe = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind probe");
    let mut sleeper = child_command("sleep");
    sleeper.env(
        SHELL_KILL_PROBE_ENV,
        probe.local_addr().expect("probe addr").to_string(),
    );
    let mut running = Box::pin(output_with_stdin(&mut sleeper, b""));
    let (mut held, _) = tokio::select! {
        accepted = probe.accept() => accepted.expect("child connects to the probe"),
        finished = &mut running => panic!("sleeping child exited early: {finished:?}"),
    };
    drop(running);
    // The child never writes, so the read ends only when the killed child's
    // socket closes; a surviving child keeps it open for 30 seconds.
    let closed = tokio::time::timeout(Duration::from_secs(10), held.read(&mut [0u8; 1])).await;
    assert!(closed.is_ok(), "dropping the future must kill the child");
}
