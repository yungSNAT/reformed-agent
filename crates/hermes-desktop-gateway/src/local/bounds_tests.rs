// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::loopback_origin;

#[test]
fn loopback_origin_enforces_ip_family_brackets_and_strict_port() {
    for valid in [
        "http://127.0.0.1:9000",
        "https://127.0.0.2:443",
        "http://[::1]:9000",
        "https://[0:0:0:0:0:0:0:1]:8443",
    ] {
        assert!(loopback_origin(valid), "expected valid origin: {valid}");
    }

    for invalid in [
        "http://127.0.0.1",
        "http://::1:9000",
        "http://[127.0.0.1]:9000",
        "http://[::1:9000",
        "http://::1]:9000",
        "http://127.0.0.1:+9000",
        "http://127.0.0.1:0",
        "http://127.0.0.1:65536",
        "http://127.0.0.1:9000/path",
        "http://10.0.0.1:9000",
        "http://[::ffff:127.0.0.1]:9000",
        "ftp://127.0.0.1:9000",
        "http://localhost:9000",
    ] {
        assert!(
            !loopback_origin(invalid),
            "expected invalid origin: {invalid}"
        );
    }
}

#[cfg(unix)]
mod unix_bounds {
    use std::io::Write;
    use std::sync::Arc;

    use tokio::sync::Semaphore;

    use super::super::{log_tail, record_pid, MAX_LOCK_RECORD_BYTES, MAX_LOG_TAIL_BYTES};

    #[test]
    fn record_pid_parses_valid_record_and_caps_oversized_input() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("gateway.lock");

        std::fs::write(&path, r#"{"pid":4242,"kind":"hermes-gateway"}"#).expect("write valid lock");
        let mut valid_file = std::fs::File::open(&path).expect("open valid lock");
        assert_eq!(record_pid(&mut valid_file), Some(4242));

        let mut exact = format!("{:>4096}", r#"{"pid":4242}"#);
        std::fs::write(&path, &exact).unwrap();
        assert_eq!(
            record_pid(&mut std::fs::File::open(&path).unwrap()),
            Some(4242)
        );
        for suffix in [' ', 'x'] {
            exact.push(suffix);
            std::fs::write(&path, &exact).unwrap();
            assert_eq!(record_pid(&mut std::fs::File::open(&path).unwrap()), None);
            exact.pop();
        }

        let mut huge = String::from(r#"{"pid":4242,"pad":""#);
        huge.extend(std::iter::repeat_n(
            'x',
            usize::try_from(MAX_LOCK_RECORD_BYTES).expect("usize"),
        ));
        huge.push_str(r#""}"#);
        std::fs::write(&path, huge).expect("write oversized lock");
        let mut oversized_file = std::fs::File::open(&path).expect("open oversized lock");
        assert_eq!(record_pid(&mut oversized_file), None);
    }

    #[test]
    fn log_tail_rejects_non_regular_files_and_caps_reads() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(log_tail(dir.path(), 0), "");

        let log_path = dir.path().join("gateway.log");
        let mut file = std::fs::File::create(&log_path).expect("create log");
        let cap = usize::try_from(MAX_LOG_TAIL_BYTES).expect("usize");
        let prefix = vec![b'a'; cap + 2048];
        file.write_all(&prefix).expect("write prefix");
        file.write_all(b"TAIL_MARKER").expect("write marker");
        file.flush().expect("flush");

        let tail = log_tail(&log_path, 0);
        // No Unix file offset can represent u64::MAX. Do not fall back to
        // reading from the start and exposing an earlier run's log.
        assert_eq!(log_tail(&log_path, u64::MAX), "");
        assert!(tail.ends_with("TAIL_MARKER"), "tail was: {tail}");
        assert!(tail.chars().count() <= crate::local::MAX_DETAIL);
    }

    #[test]
    fn log_tail_caps_reads_even_when_the_log_grows_after_stat() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[b'a'; 16_384]).unwrap();
        let observed_len = file.metadata().unwrap().len();
        file.write_all(b"appended").unwrap();
        let tail = super::super::read_log_tail(file, 0, observed_len);
        assert_eq!(tail, "a".repeat(crate::local::MAX_DETAIL));
    }

    #[test]
    fn log_tail_does_not_follow_a_symlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, "NOT_THE_LOG").expect("write target");
        let link = dir.path().join("gateway.log");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert_eq!(log_tail(&link, 0), "");
    }

    #[test]
    fn log_tail_refuses_an_endless_device() {
        // Seekable and readable without end, unlike a FIFO, which fails the seek anyway.
        assert_eq!(log_tail(std::path::Path::new("/dev/zero"), 0), "");
    }

    #[test]
    fn discovery_retries_temporary_rejections_but_rejects_bad_data() {
        use crate::local::{discovery_from_reply, Discovery};
        use std::io::ErrorKind;
        let home = std::path::Path::new("/tmp");
        for reply in [
            Ok(Vec::new()),
            Err(ErrorKind::ConnectionReset.into()),
            Err(ErrorKind::BrokenPipe.into()),
        ] {
            assert!(matches!(
                discovery_from_reply(reply, home),
                Discovery::Starting
            ));
        }
        assert!(matches!(
            discovery_from_reply(Ok(b"bad".to_vec()), home),
            Discovery::Found(verdict) if verdict.reason_code == Some("invalid_control_peer")
        ));
    }

    #[tokio::test]
    async fn control_connection_without_a_permit_is_dropped_unanswered() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().expect("tempdir");
        let (_web, webapp) = crate::webapp::bind_with(
            dir.path(),
            crate::webapp::settings::Settings::default(),
            None,
        )
        .expect("bind webapp");
        let control = Arc::new(crate::local::Control {
            home: dir.path().to_path_buf(),
            instance_id: "i".into(),
            api_origin: "http://127.0.0.1:1".into(),
            tickets: Arc::default(),
            webapp,
        });
        let socket = dir.path().join("c");
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind control");
        let permits = Arc::new(Semaphore::new(0));
        for answered in [false, true] {
            let mut client = tokio::net::UnixStream::connect(&socket)
                .await
                .expect("connect");
            client
                .write_all(b"{\"verb\":\"identify\"}\n")
                .await
                .expect("send request");
            crate::local::handle_accepted(listener.accept().await, &control, &permits).await;
            let mut reply = Vec::new();
            let read = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                client.read_to_end(&mut reply),
            )
            .await
            .expect("connection settled within 5 s");
            let reset = read
                .as_ref()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionReset);
            assert!(read.is_ok() || reset, "unexpected read result: {read:?}");
            let text = String::from_utf8_lossy(&reply);
            assert_eq!(
                text.contains("\"instance_id\":\"i\""),
                answered,
                "reply: {text}"
            );
            // Freeing a permit lets the next connection through.
            permits.add_permits(1);
        }
    }

    #[tokio::test]
    async fn control_listener_enforces_the_64_connection_limit() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{UnixListener, UnixStream};
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let (_web, webapp) = crate::webapp::bind_with(
            dir.path(),
            crate::webapp::settings::Settings::default(),
            None,
        )
        .unwrap();
        let socket = dir.path().join("c");
        let listener = UnixListener::bind(&socket).unwrap();
        let control = Arc::new(crate::local::Control {
            home: dir.path().to_path_buf(),
            instance_id: "i".into(),
            api_origin: "http://127.0.0.1:1".into(),
            tickets: Arc::default(),
            webapp,
        });
        let server = tokio::spawn(crate::local::serve_control(listener, control));
        let mut held = Vec::new();
        for _ in 0..64 {
            held.push(UnixStream::connect(&socket).await.unwrap());
        }
        let mut extra = UnixStream::connect(&socket).await.unwrap();
        let read = tokio::time::timeout(std::time::Duration::from_secs(1), extra.read_u8())
            .await
            .unwrap();
        assert!(matches!(
            read.unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
        ));
        let mut last = held.pop().unwrap();
        last.write_all(b"{\"verb\":\"identify\"}\n").await.unwrap();
        let mut reply = String::new();
        last.read_to_string(&mut reply).await.unwrap();
        assert!(reply.contains("\"instance_id\":\"i\""));
        server.abort();
    }
}
