// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! `reformed debug` uploads nothing, and `reformed debug share` uploads only after a yes.
//! A local proxy stands in for the network: it refuses every request and records where it was
//! going, so no test reaches the public site.

#[path = "support/isolated_hermes.rs"]
mod support;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use support::isolated_hermes;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const UPLOAD: &str = "CONNECT paste.rs:443";

struct RefusingProxy {
    address: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl RefusingProxy {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = [0; 1024];
                let read = stream.read(&mut request).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]).into_owned();
                let target = request
                    .split(" HTTP/")
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                seen.lock().unwrap().push(target);
                let refusal = b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n";
                let _ = stream.write_all(refusal).await;
            }
        });
        Self { address, requests }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn command(&self, sandbox: &Path, args: &[&str]) -> tokio::process::Command {
        let mut command = isolated_hermes(sandbox);
        command
            .env("HTTPS_PROXY", &self.address)
            .env("HTTP_PROXY", &self.address)
            .env("ALL_PROXY", &self.address)
            .stdin(Stdio::null())
            .args(args);
        command
    }

    async fn run(&self, sandbox: &Path, args: &[&str]) -> Output {
        finish(self.command(sandbox, args).output()).await
    }
}

async fn finish<T>(run: impl Future<Output = std::io::Result<T>>) -> T {
    tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("debug finishes")
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn only_report(sandbox: &Path) -> PathBuf {
    let mut reports: Vec<_> = std::fs::read_dir(sandbox.join("hermes").join("debug-reports"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(reports.len(), 1, "{reports:?}");
    reports.remove(0)
}

#[tokio::test]
async fn debug_saves_a_report_here_and_uploads_nothing() {
    let proxy = RefusingProxy::start().await;
    for args in [&["debug"][..], &["debug", "--yes"]] {
        let sandbox = tempfile::tempdir().unwrap();
        let output = proxy.run(sandbox.path(), args).await;
        assert_eq!(proxy.requests(), Vec::<String>::new(), "{args:?}");
        assert!(output.status.success(), "{args:?}: {output:?}");

        let report = only_report(sandbox.path());
        let stdout = text(&output.stdout);
        for expected in [
            &report.display().to_string(),
            "Nothing was uploaded.",
            "`reformed debug share`",
        ] {
            assert!(stdout.contains(expected), "{expected}: {stdout}");
        }
        let saved = std::fs::read_to_string(report).unwrap();
        assert!(saved.starts_with("# Hermes Debug Report"), "{saved}");
        assert!(!stdout.contains("# Hermes Debug Report"), "{stdout}");
    }
}

#[tokio::test]
async fn debug_share_without_a_terminal_refuses_unless_told_yes() {
    let proxy = RefusingProxy::start().await;
    let sandbox = tempfile::tempdir().unwrap();
    let output = proxy
        .run(sandbox.path(), &["debug", "share", "--lines", "37"])
        .await;
    assert_eq!(proxy.requests(), Vec::<String>::new());
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = text(&output.stderr);
    assert!(stderr.contains("Nothing was uploaded."), "{stderr}");
    assert!(stderr.contains("--yes"), "{stderr}");
    let stdout = text(&output.stdout);
    let report = only_report(sandbox.path()).display().to_string();
    for expected in [
        report.as_str(),
        "last 37 log lines",
        "paste.rs, a public page that anyone with the link can read or delete",
        "does not delete it for you",
    ] {
        assert!(stdout.contains(expected), "{expected}: {stdout}");
    }

    let agreed = tempfile::tempdir().unwrap();
    let output = proxy.run(agreed.path(), &["debug", "share", "--yes"]).await;
    assert_eq!(proxy.requests(), [UPLOAD]);
    let stdout = text(&output.stdout);
    let terms = stdout.find("a public page").expect("says where it goes");
    let upload = stdout.find("Debug share upload failed").expect("tries");
    assert!(terms < upload, "{stdout}");
    only_report(agreed.path());
}

#[tokio::test]
async fn debug_local_prints_the_report_and_uploads_nothing() {
    let proxy = RefusingProxy::start().await;
    for args in [
        &["debug", "--local"][..],
        &["debug", "share", "--local"],
        &["debug", "share", "--local", "--yes"],
    ] {
        let sandbox = tempfile::tempdir().unwrap();
        let output = proxy.run(sandbox.path(), args).await;
        assert_eq!(proxy.requests(), Vec::<String>::new(), "{args:?}");
        assert!(output.status.success(), "{args:?}: {output:?}");
        let saved = std::fs::read_to_string(only_report(sandbox.path())).unwrap();
        let stdout = text(&output.stdout);
        assert!(stdout.contains(&saved), "{args:?}: {stdout}");
    }
}

#[tokio::test]
async fn an_old_share_link_is_forgotten_without_claiming_the_page_is_gone() {
    let proxy = RefusingProxy::start().await;
    let sandbox = tempfile::tempdir().unwrap();
    let reports = sandbox.path().join("hermes").join("debug-reports");
    std::fs::create_dir_all(&reports).unwrap();
    let links = reports.join("pending-pastes.json");
    let old = r#"[{"url": "https://paste.example.invalid/old", "expires_at_unix": 1}]"#;
    std::fs::write(&links, old).unwrap();

    let output = proxy.run(sandbox.path(), &["debug", "list"]).await;
    assert!(output.status.success(), "{output:?}");
    let stdout = text(&output.stdout);
    let expected =
        "Removed 1 old share link(s) from this computer. This does not delete the shared pages.";
    assert!(stdout.contains(expected), "{stdout}");
    let command = " -X DELETE https://paste.example.invalid/old";
    assert!(stdout.contains(command), "{stdout}");
    assert!(!links.exists());
    assert_eq!(proxy.requests(), Vec::<String>::new());
}

#[cfg(unix)]
mod terminal {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;

    use super::*;

    fn open_terminal() -> (File, File) {
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: both descriptor pointers are valid for the call, and the null pointers ask
        // for the default name, settings and size.
        let opened = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(opened, 0, "{}", std::io::Error::last_os_error());
        // SAFETY: openpty succeeded, so each is an open descriptor that nothing else owns.
        unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) }
    }

    /// Runs `debug share` in a terminal with `answer` typed, and returns what it shows.
    async fn share_and_answer(proxy: &RefusingProxy, sandbox: &Path, answer: &str) -> String {
        let (mut master, slave) = open_terminal();
        master.write_all(answer.as_bytes()).unwrap();
        let mut command = proxy.command(sandbox, &["debug", "share"]);
        command
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave);
        // Not `output`, which would replace the terminal with a pipe.
        let status = finish(command.status()).await;
        // Closes this process's last copy of the terminal, which ends the read below.
        drop(command);
        let mut shown = Vec::new();
        // Linux reports the closed terminal as an error once everything is read.
        let _ = master.read_to_end(&mut shown);
        let shown = text(&shown);
        assert!(status.success(), "{answer:?}: {shown}");
        shown
    }

    #[tokio::test]
    async fn debug_share_asks_and_takes_only_yes_for_an_answer() {
        let proxy = RefusingProxy::start().await;
        for answer in ["\n", "n\n"] {
            let sandbox = tempfile::tempdir().unwrap();
            let shown = share_and_answer(&proxy, sandbox.path(), answer).await;
            assert_eq!(proxy.requests(), Vec::<String>::new(), "{answer:?}");
            let terms = shown.find("a public page").expect("says where it goes");
            let question = shown.find("Upload this report? [y/N]").expect("asks");
            assert!(terms < question, "{shown}");
            assert!(shown.contains("Nothing was uploaded."), "{shown}");
            only_report(sandbox.path());
        }

        let sandbox = tempfile::tempdir().unwrap();
        let shown = share_and_answer(&proxy, sandbox.path(), "y\n").await;
        assert_eq!(proxy.requests(), [UPLOAD]);
        assert!(!shown.contains("Nothing was uploaded."), "{shown}");
    }

    #[tokio::test]
    async fn debug_share_does_not_ask_where_the_question_cannot_be_seen() {
        let proxy = RefusingProxy::start().await;
        let sandbox = tempfile::tempdir().unwrap();
        let (mut master, slave) = open_terminal();
        master.write_all(b"y\n").unwrap();
        let mut command = proxy.command(sandbox.path(), &["debug", "share"]);
        let output = finish(command.stdin(slave).output()).await;
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(proxy.requests(), Vec::<String>::new());
    }
}
