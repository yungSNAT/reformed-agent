use super::*;

struct FailingReader;

impl Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("simulated read failure"))
    }
}

struct FailingWriter {
    fail_on_flush: bool,
}

impl Write for FailingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.fail_on_flush {
            Ok(buf.len())
        } else {
            Err(io::Error::other("simulated write failure"))
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("simulated flush failure"))
    }
}

fn assert_corrupt(state: LockHolderState, context: &str) {
    assert!(
        matches!(state, LockHolderState::CorruptOrUnknown(_)),
        "expected CorruptOrUnknown for {context}, got {state:?}"
    );
}

#[test]
fn create_and_inspect_lock_writes_structured_metadata_and_cleans_up_on_drop() {
    let dir = tempfile::tempdir().expect("tempdir");
    let guard = super::super::lock(dir.path()).expect("initial lock succeeds");
    let lock_path = dir.path().join(UPDATE_LOCK_FILE);
    assert!(lock_path.is_file(), "lock file must be created");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::symlink_metadata(&lock_path)
            .expect("lock metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "lock file must be owner-only 0o600");
    }

    let now = current_unix_timestamp();
    assert!(
        now > 1_700_000_000,
        "current_unix_timestamp must be realistic"
    );
    let expected_pid = std::process::id();
    let expected_version = env!("CARGO_PKG_VERSION");
    let inspected = inspect_lock_holder(&lock_path, now);
    assert!(matches!(
        inspected,
        LockHolderState::Active(ref holder)
            if holder.pid == expected_pid
                && holder.version == expected_version
                && holder.started_at_unix >= now.saturating_sub(5)
                && holder.started_at_unix <= now.saturating_add(MAX_FUTURE_SKEW_SECS)
    ));

    let message = super::super::lock(dir.path())
        .err()
        .expect("second lock must fail")
        .to_string();
    assert!(
        message.contains("another update is running")
            && message.contains(&expected_pid.to_string())
            && message.contains(expected_version)
            && message.contains(UPDATE_LOCK_FILE),
        "unexpected refusal message: {message}"
    );
    assert!(lock_path.is_file(), "existing lock must remain untouched");
    drop(guard);
    assert_eq!(
        inspect_lock_holder(&lock_path, now),
        LockHolderState::Missing
    );
}

#[test]
fn parse_accepts_valid_boundaries_and_escaped_strings() {
    let now = 1_750_000_000_u64;
    let escaped_version = "1.2.3-{{{{{{{{{{}}\\\"-end";
    let escaped_json = serde_json::json!({
        "pid": u32::MAX,
        "started_at_unix": now + MAX_FUTURE_SKEW_SECS,
        "version": escaped_version,
    })
    .to_string();
    let boundary_cases = [
        (
            r#"{"pid":1,"started_at_unix":0,"version":"0.1.0","pad":[[[[[[[]]]]]]]}"#.to_string(),
            1_u32,
            0_u64,
            "0.1.0".to_string(),
        ),
        (
            escaped_json,
            u32::MAX,
            now + MAX_FUTURE_SKEW_SECS,
            escaped_version.to_string(),
        ),
    ];
    for (raw, expected_pid, expected_ts, expected_ver) in boundary_cases {
        let state = parse_lock_holder_bytes(raw.as_bytes(), now);
        assert_eq!(
            state,
            LockHolderState::Active(LockHolderMetadata {
                pid: expected_pid,
                started_at_unix: expected_ts,
                version: expected_ver,
            }),
            "raw={raw}"
        );
    }

    let base = format!(r#"{{"pid":42,"started_at_unix":{now},"version":"1.0.0"}}"#);
    let padding = MAX_LOCK_FILE_BYTES - base.len();
    let exact_cap = format!("{base}{}", " ".repeat(padding));
    assert_eq!(exact_cap.len(), MAX_LOCK_FILE_BYTES);
    assert_eq!(
        parse_lock_holder_bytes(exact_cap.as_bytes(), now),
        LockHolderState::Active(LockHolderMetadata {
            pid: 42,
            started_at_unix: now,
            version: "1.0.0".to_string(),
        })
    );
}

#[test]
fn parse_rejects_invalid_pid_values_fail_closed() {
    let now = 1_750_000_000_u64;
    let cases = [
        format!(r#"{{"started_at_unix":{now},"version":"1.0.0"}}"#),
        format!(r#"{{"pid":0,"started_at_unix":{now},"version":"1.0.0"}}"#),
        format!(r#"{{"pid":-1,"started_at_unix":{now},"version":"1.0.0"}}"#),
        format!(r#"{{"pid":1.5,"started_at_unix":{now},"version":"1.0.0"}}"#),
        format!(r#"{{"pid":1.0,"started_at_unix":{now},"version":"1.0.0"}}"#),
        format!(r#"{{"pid":1e3,"started_at_unix":{now},"version":"1.0.0"}}"#),
        format!(r#"{{"pid":"42","started_at_unix":{now},"version":"1.0.0"}}"#),
        format!(r#"{{"pid":true,"started_at_unix":{now},"version":"1.0.0"}}"#),
        format!(r#"{{"pid":null,"started_at_unix":{now},"version":"1.0.0"}}"#),
        format!(r#"{{"pid":4294967296,"started_at_unix":{now},"version":"1.0.0"}}"#),
        format!(r#"{{"pid":99999999999999999999999,"started_at_unix":{now},"version":"1.0.0"}}"#),
    ];
    for raw in cases {
        assert_corrupt(parse_lock_holder_bytes(raw.as_bytes(), now), &raw);
    }
}

#[test]
fn parse_rejects_invalid_timestamps_versions_and_roots_fail_closed() {
    let now = 1_750_000_000_u64;
    let over_i64_max = (i64::MAX as u64) + 1;
    let too_future = now + MAX_FUTURE_SKEW_SECS + 1;
    let long_version = "a".repeat(MAX_VERSION_BYTES + 1);
    let cases = [
        r#"{"pid":1,"version":"1.0.0"}"#.to_string(),
        r#"{"pid":1,"started_at_unix":-5,"version":"1.0.0"}"#.to_string(),
        r#"{"pid":1,"started_at_unix":100.5,"version":"1.0.0"}"#.to_string(),
        r#"{"pid":1,"started_at_unix":1e20,"version":"1.0.0"}"#.to_string(),
        r#"{"pid":1,"started_at_unix":"100","version":"1.0.0"}"#.to_string(),
        r#"{"pid":1,"started_at_unix":null,"version":"1.0.0"}"#.to_string(),
        format!(r#"{{"pid":1,"started_at_unix":{over_i64_max},"version":"1.0.0"}}"#),
        format!(
            r#"{{"pid":1,"started_at_unix":{},"version":"1.0.0"}}"#,
            u64::MAX
        ),
        format!(r#"{{"pid":1,"started_at_unix":{too_future},"version":"1.0.0"}}"#),
        format!(r#"{{"pid":1,"started_at_unix":{now}}}"#),
        format!(r#"{{"pid":1,"started_at_unix":{now},"version":""}}"#),
        format!(r#"{{"pid":1,"started_at_unix":{now},"version":123}}"#),
        format!(r#"{{"pid":1,"started_at_unix":{now},"version":"1.0\n0"}}"#),
        format!("{{\"pid\":1,\"started_at_unix\":{now},\"version\":\"1.0\u{009b}0\"}}"),
        format!("{{\"pid\":1,\"started_at_unix\":{now},\"version\":\"1.0\u{202e}0\"}}"),
        format!(r#"{{"pid":1,"started_at_unix":{now},"version":"{long_version}"}}"#),
        "null".to_string(),
        "[]".to_string(),
        "42".to_string(),
        "{not-json".to_string(),
        String::new(),
    ];
    for raw in cases {
        assert_corrupt(parse_lock_holder_bytes(raw.as_bytes(), now), &raw);
    }
}

#[test]
fn lock_metadata_accepts_exact_limits_and_rejects_one_more_byte() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(UPDATE_LOCK_FILE);
    let now = 1_750_000_000;
    let holder = LockHolderMetadata {
        pid: 1,
        started_at_unix: now + MAX_FUTURE_SKEW_SECS,
        version: "a".repeat(MAX_VERSION_BYTES),
    };
    let mut bytes = serialize_lock_holder(&holder);
    bytes.resize(MAX_LOCK_FILE_BYTES, b' ');
    fs::write(&path, &bytes).expect("write exact-limit lock");
    assert_eq!(
        inspect_lock_holder(&path, now),
        LockHolderState::Active(holder)
    );
    bytes.push(b' ');
    fs::write(&path, &bytes).expect("write oversized lock");
    assert_corrupt(inspect_lock_holder(&path, now), "oversized_lock_file");
    let metadata = fs::metadata(&path).expect("oversized lock metadata");
    assert!(validate_lock_file_metadata(&metadata).is_err());
}

#[test]
fn parse_rejects_deep_nesting_and_oversized_payloads() {
    let now = 1_750_000_000_u64;
    // Far past serde_json's recursion limit yet well under the 16 KiB cap.
    let deep = format!(
        r#"{{"pid":1,"started_at_unix":{now},"version":"1.0.0","d":{}{}}}"#,
        "[".repeat(1000),
        "]".repeat(1000)
    );
    assert!(deep.len() < MAX_LOCK_FILE_BYTES);
    assert_corrupt(
        parse_lock_holder_bytes(deep.as_bytes(), now),
        "deep_nesting",
    );

    let oversized = vec![b' '; MAX_LOCK_FILE_BYTES + 1];
    assert_corrupt(parse_lock_holder_bytes(&oversized, now), "oversized_bytes");

    let dir = tempfile::tempdir().expect("tempdir");
    let lock_path = dir.path().join(UPDATE_LOCK_FILE);
    fs::write(&lock_path, &oversized).expect("write oversized lock");
    assert_corrupt(inspect_lock_holder(&lock_path, now), "oversized_file");
    let err = super::super::lock(dir.path())
        .err()
        .expect("oversized lock must refuse");
    assert!(err.to_string().contains("another update is running"));
    assert!(lock_path.is_file(), "oversized lock must never be deleted");
}

#[test]
fn corrupt_existing_lock_fails_closed_without_deleting_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let lock_path = dir.path().join(UPDATE_LOCK_FILE);
    fs::write(&lock_path, b"{not-json").expect("write corrupt lock");

    let err = super::super::lock(dir.path())
        .err()
        .expect("corrupt lock must refuse");
    let message = err.to_string();
    assert!(
        message.contains("another update is running") && message.contains(UPDATE_LOCK_FILE),
        "unexpected message: {message}"
    );
    assert_eq!(
        fs::read(&lock_path).expect("read corrupt lock"),
        b"{not-json",
        "corrupt lock must stay intact"
    );

    let vanished = describe_existing_lock_at(&dir.path().join("absent.lock"), 1_750_000_000);
    assert!(
        vanished.contains("vanished during check"),
        "unexpected missing lock description: {vanished}"
    );
}

#[test]
fn bounded_reader_and_writer_helpers_enforce_limits_and_cleanup() {
    let exact = vec![b'x'; 16];
    let read_ok = read_bounded_lock_reader(exact.as_slice(), 16).expect("exact cap passes");
    assert_eq!(read_ok.len(), 16);

    let too_large = vec![b'x'; 17];
    let over_err = read_bounded_lock_reader(too_large.as_slice(), 16).expect_err("over cap fails");
    assert!(over_err.contains("exceeds 16 byte limit"), "{over_err}");

    let io_err = read_bounded_lock_reader(FailingReader, 16).expect_err("failing reader errors");
    assert!(io_err.contains("simulated read failure"), "{io_err}");

    let dir = tempfile::tempdir().expect("tempdir");
    for (fail_on_flush, expected) in [
        (false, "simulated write failure"),
        (true, "simulated flush failure"),
    ] {
        let partial = dir.path().join(UPDATE_LOCK_FILE);
        fs::write(&partial, b"").expect("create partial file");
        let mut writer = FailingWriter { fail_on_flush };
        #[cfg(unix)]
        let write_err = {
            let dir_fd = open_lock_dir_unix(dir.path()).expect("open temp dir");
            write_new_lock_payload_in_dir(&dir_fd, &mut writer, b"payload")
                .expect_err("failing writer errors")
        };
        #[cfg(not(unix))]
        let write_err = write_new_lock_payload(&partial, &mut writer, b"payload")
            .expect_err("failing writer errors");
        assert!(write_err.to_string().contains(expected), "{write_err}");
        assert!(
            !partial.exists(),
            "failed payload write must remove partial lock file"
        );
    }
}

#[test]
fn parent_and_lock_file_safety_checks_refuse_non_dirs_and_invalid_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing_dir = dir.path().join("missing");
    let missing_err = super::super::lock(&missing_dir)
        .err()
        .expect("missing parent must fail");
    assert!(missing_err.to_string().contains("cannot write to"));

    let regular_file = dir.path().join("not-a-dir");
    fs::write(&regular_file, b"file").expect("write regular file");
    let file_parent_err = super::super::lock(&regular_file)
        .err()
        .expect("non-dir parent must fail");
    assert!(file_parent_err.to_string().contains("cannot write to"));
    assert_corrupt(
        inspect_lock_holder(&regular_file.join(UPDATE_LOCK_FILE), 1_750_000_000),
        "non_dir_parent",
    );

    assert_corrupt(
        inspect_lock_holder(Path::new("bad\0lock"), 1_750_000_000),
        "nul_path",
    );

    let lock_as_dir = dir.path().join(UPDATE_LOCK_FILE);
    fs::create_dir(&lock_as_dir).expect("create dir at lock path");
    assert_corrupt(
        inspect_lock_holder(&lock_as_dir, 1_750_000_000),
        "dir_at_lock_path",
    );
    let dir_meta = fs::symlink_metadata(&lock_as_dir).expect("dir metadata");
    let meta_err =
        validate_lock_file_metadata(&dir_meta).expect_err("directory metadata must fail");
    assert!(meta_err.contains("not a regular file"), "{meta_err}");

    assert!(!is_reparse_point_attr(0));
    assert!(is_reparse_point_attr(0x0400));
    assert!(is_reparse_point_attr(0x0410));
}

#[cfg(unix)]
#[test]
fn unix_symlink_parent_dir_is_refused_fail_closed() {
    let root = tempfile::tempdir().expect("tempdir");
    let real_dir = root.path().join("real");
    fs::create_dir(&real_dir).expect("create real dir");
    let linked_dir = root.path().join("linked-dir");
    std::os::unix::fs::symlink(&real_dir, &linked_dir).expect("symlink dir");

    let parent_err = super::super::lock(&linked_dir)
        .err()
        .expect("symlink parent must refuse");
    assert!(
        parent_err.to_string().contains("symbolic link or junction"),
        "{parent_err}"
    );
    let trailing_slash = PathBuf::from(format!("{}/", linked_dir.display()));
    assert!(super::super::lock(&trailing_slash)
        .err()
        .expect("trailing-slash symlink parent must refuse")
        .to_string()
        .contains("symbolic link or junction"));
    assert_corrupt(
        inspect_lock_holder(&linked_dir.join(UPDATE_LOCK_FILE), 1_750_000_000),
        "symlink_parent",
    );

    let file_parent = root.path().join("not-a-dir");
    fs::write(&file_parent, b"file").expect("create regular file");
    let file_err = super::super::lock(&file_parent)
        .err()
        .expect("file parent must refuse");
    assert!(
        !file_err.to_string().contains("symbolic link or junction"),
        "{file_err}"
    );

    let loop_a = root.path().join("loop-a");
    let loop_b = root.path().join("loop-b");
    std::os::unix::fs::symlink(&loop_b, &loop_a).expect("symlink loop a");
    std::os::unix::fs::symlink(&loop_a, &loop_b).expect("symlink loop b");
    let loop_err = super::super::lock(&loop_a.join("child"))
        .err()
        .expect("symlink loop parent must refuse");
    assert!(
        loop_err.to_string().contains("symbolic link or junction"),
        "{loop_err}"
    );
}

#[cfg(unix)]
#[test]
fn unix_symlink_lock_file_is_refused_fail_closed() {
    let root = tempfile::tempdir().expect("tempdir");
    let real_dir = root.path().join("real");
    fs::create_dir(&real_dir).expect("create real dir");
    let victim = root.path().join("victim");
    fs::write(&victim, b"original-victim").expect("write victim");
    let lock_link = real_dir.join(UPDATE_LOCK_FILE);
    std::os::unix::fs::symlink(&victim, &lock_link).expect("symlink lock");
    assert!(open_lock_for_read(&lock_link).is_err());
    let regular = open_lock_for_read(&victim).expect("open regular lock");
    assert!(rustix::fs::fcntl_getfl(&regular)
        .expect("fcntl_getfl")
        .contains(rustix::fs::OFlags::NONBLOCK));

    let lock_err = super::super::lock(&real_dir)
        .err()
        .expect("symlink lock must refuse");
    assert!(lock_err.to_string().contains("another update is running"));
    assert_eq!(
        fs::read(&victim).expect("read victim"),
        b"original-victim",
        "symlink target must never be modified"
    );
    let link_meta = fs::symlink_metadata(&lock_link).expect("lock symlink metadata");
    assert!(
        link_meta.file_type().is_symlink(),
        "symlink lock must not be deleted"
    );
    let link_err = validate_lock_file_metadata(&link_meta).expect_err("symlink metadata must fail");
    assert!(
        link_err.contains("symbolic link or reparse point"),
        "{link_err}"
    );
}

#[cfg(windows)]
#[test]
fn windows_junction_parent_and_lock_reparse_are_refused_fail_closed() {
    let root = tempfile::tempdir().expect("tempdir");
    let real_dir = root.path().join("real");
    fs::create_dir(&real_dir).expect("create real dir");
    let junction_dir = root.path().join("junction-dir");
    crate::source_tree::tests::make_junction(&junction_dir, &real_dir);

    let parent_err = super::super::lock(&junction_dir)
        .err()
        .expect("junction parent must refuse");
    assert!(
        parent_err.to_string().contains("symbolic link or junction"),
        "{parent_err}"
    );
    let trailing_backslash = PathBuf::from(format!("{}\\", junction_dir.display()));
    assert!(validate_lock_parent(&trailing_backslash).is_err());
    assert_corrupt(
        inspect_lock_holder(&junction_dir.join(UPDATE_LOCK_FILE), 1_750_000_000),
        "junction_parent",
    );

    let target_dir = root.path().join("target");
    fs::create_dir(&target_dir).expect("create target dir");
    let lock_junction = real_dir.join(UPDATE_LOCK_FILE);
    crate::source_tree::tests::make_junction(&lock_junction, &target_dir);

    assert!(
        super::super::lock(&real_dir).is_err(),
        "creating lock over Windows reparse point must refuse"
    );
    assert_corrupt(
        inspect_lock_holder(&lock_junction, 1_750_000_000),
        "junction_lock",
    );
    let meta = fs::symlink_metadata(&lock_junction).expect("junction metadata");
    let meta_err = validate_lock_file_metadata(&meta).expect_err("junction metadata must fail");
    assert!(
        meta_err.contains("symbolic link or reparse point"),
        "{meta_err}"
    );
}
