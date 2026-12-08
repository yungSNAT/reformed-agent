//! Holes an independent review found: each case fails without its fix.

use super::*;
use hermes_core::file_edit::{CALL_PARAM, SESSION_PARAM};

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Runtime::new().unwrap()
}

#[test]
fn a_secret_completed_across_a_hunk_edge_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let code = tmp.path().join("notes.txt");
    std::fs::write(&code, "key = sk-1234567890__SPLIT__").unwrap();

    let err = v4a(&[&header("Update", &code), "-__SPLIT__", "+abcdefghij"])
        .expect_err("the patched file holds a whole secret")
        .to_string();
    assert!(err.contains("detected secret"), "{err}");
    assert!(err.contains("no files were modified"), "{err}");
    assert_eq!(read(&code), "key = sk-1234567890__SPLIT__");

    // A secret the files already held is moved, not added.
    let (held, moved) = (tmp.path().join("held.txt"), tmp.path().join("moved.txt"));
    std::fs::write(&held, "key = sk-1234567890abcdefghij").unwrap();
    let header = format!("*** Move File: {} -> {}", held.display(), moved.display());
    v4a(&[&header]).expect("moving a file that holds a secret adds none");
    assert_eq!(read(&moved), "key = sk-1234567890abcdefghij");
}

#[test]
fn a_secret_spanning_two_files_cannot_hide_one_written_into_a_third() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b, c) = (
        tmp.path().join("a.txt"),
        tmp.path().join("b.txt"),
        tmp.path().join("c.txt"),
    );
    std::fs::write(&a, "password:").unwrap();
    std::fs::write(&b, "hunter2hunter2").unwrap();
    std::fs::write(&c, "password:\n__X__").unwrap();

    let err = v4a(&[
        &header("Delete", &a),
        &header("Delete", &b),
        &header("Update", &c),
        "-__X__",
        "+hunter2hunter2",
    ])
    .expect_err("c.txt gains a password assignment")
    .to_string();
    assert!(err.contains("detected secret"), "{err}");
    assert_eq!(read(&c), "password:\n__X__");
}

#[test]
fn a_secret_dropped_from_one_file_cannot_hide_it_written_into_another() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a.txt"), tmp.path().join("b.txt"));
    std::fs::write(&a, "key = sk-1234567890abcdefghij").unwrap();
    std::fs::write(&b, "key = sk-1234567890__SPLIT__").unwrap();

    let err = v4a(&[
        &header("Delete", &a),
        &header("Update", &b),
        "-__SPLIT__",
        "+abcdefghij",
    ])
    .expect_err("b.txt gains the key a.txt held")
    .to_string();
    assert!(err.contains("detected secret"), "{err}");
    assert_eq!(read(&a), "key = sk-1234567890abcdefghij");
    assert_eq!(read(&b), "key = sk-1234567890__SPLIT__");
}

#[test]
fn a_moved_secret_is_held_only_where_it_lands() {
    let tmp = tempfile::tempdir().unwrap();
    let (from, to) = (tmp.path().join("from.txt"), tmp.path().join("to.txt"));
    std::fs::write(&from, "key = sk-1234567890abcdefghij").unwrap();
    let moved = format!("*** Move File: {} -> {}", from.display(), to.display());

    // Completing the key again at the old name would hold it twice.
    let err = v4a(&[
        &moved,
        &header("Add", &from),
        "+key = sk-1234567890__SPLIT__",
        &header("Update", &from),
        "-__SPLIT__",
        "+abcdefghij",
    ])
    .expect_err("from.txt regains a key that moved away")
    .to_string();
    assert!(err.contains("detected secret"), "{err}");
    assert!(!to.exists());

    v4a(&[&moved, &header("Update", &to), "+note"])
        .expect("the moved key is one to.txt already holds");
    assert_eq!(read(&to), "key = sk-1234567890abcdefghij\nnote\n");
    assert!(!from.exists());
}

#[test]
fn a_relative_path_lands_under_the_terminal_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("proj");
    std::fs::create_dir(&work).unwrap();
    let operations = parse_v4a_patch("*** Add File: v4a-relative.txt\n+x").0;
    let mut written = Vec::new();

    crate::test_env::with_env(
        &[
            ("TERMINAL_CWD", Some(&work)),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || rt().block_on(LocalPatchBackend::new().apply_v4a(&operations, &mut written)),
    )
    .expect("a relative Add applies");

    let target = work.join("v4a-relative.txt");
    assert_eq!(read(&target), "x");
    assert_eq!(written, [target.to_str().unwrap()]);
}

#[test]
fn parent_folders_are_refused_in_every_spelling() {
    let paths = ["a/../b", "a\\..\\b", ".."];
    // Rust reads both as drive, parent folder, name.
    #[cfg(windows)]
    let paths = [paths.as_slice(), &["C:..\\x", "C:../x"]].concat();
    for path in paths {
        let err = guarded_path(path, "").expect_err(path).to_string();
        assert!(err.contains("'..' traversal"), "{path}: {err}");
    }
}

#[test]
fn commit_touches_only_the_files_the_plan_saw() {
    let tmp = tempfile::tempdir().unwrap();

    // An Add planned on a free path never replaces a file made since.
    let fresh = tmp.path().join("fresh.txt");
    let mut planned = read_planned(&fresh, fresh.to_str().unwrap()).unwrap();
    planned.content = Some("ours".into());
    std::fs::write(&fresh, "theirs").unwrap();
    let err = commit(planned).expect_err("a file appeared after the plan");
    assert!(err.contains("appeared there"), "{err}");
    assert_eq!(read(&fresh), "theirs");

    // A Delete removes only the file it read.
    let doomed = tmp.path().join("doomed.txt");
    std::fs::write(&doomed, "read").unwrap();
    let mut planned = read_planned(&doomed, doomed.to_str().unwrap()).unwrap();
    planned.content = None;
    let swap = tmp.path().join("swap.txt");
    std::fs::write(&swap, "swapped in").unwrap();
    std::fs::rename(&swap, &doomed).unwrap();
    let err = commit(planned).expect_err("the file was swapped after the read");
    assert!(err.contains("changed concurrently"), "{err}");
    assert_eq!(read(&doomed), "swapped in");
}

#[cfg(unix)]
#[test]
fn two_spellings_of_one_file_refuse_the_patch() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let file = real.join("a.txt");
    std::fs::write(&file, "x\nz\n").unwrap();

    let err = v4a(&[
        &header("Update", &file),
        "-x",
        "+y",
        &header("Update", &link.join("a.txt")),
        "-z",
        "+q",
    ])
    .expect_err("one file under 2 spellings")
    .to_string();
    assert!(err.contains("name the same file"), "{err}");
    assert!(err.contains("no files were modified"), "{err}");
    assert_eq!(read(&file), "x\nz\n");
}

#[cfg(windows)]
#[test]
fn two_cases_of_one_file_refuse_the_patch() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "x\nz\n").unwrap();

    let err = v4a(&[
        &header("Update", &file),
        "-x",
        "+y",
        &header("Update", &tmp.path().join("A.TXT")),
        "-z",
        "+q",
    ])
    .expect_err("one file under 2 spellings")
    .to_string();
    assert!(err.contains("name the same file"), "{err}");
    assert_eq!(read(&file), "x\nz\n");
}

#[test]
fn a_failure_part_way_names_and_tracks_what_it_changed() {
    struct FailSecond;
    #[async_trait::async_trait]
    impl PatchBackend for FailSecond {
        async fn patch_file(
            &self,
            _path: &str,
            _old: &str,
            _new: &str,
            _all: bool,
        ) -> Result<String, ToolError> {
            Ok(String::new())
        }

        async fn apply_v4a(
            &self,
            operations: &[PatchOperation],
            written: &mut Vec<String>,
        ) -> Result<String, ToolError> {
            let mut count = 0usize;
            apply_planned_with_commit(operations, written, |file| {
                count += 1;
                if count == 2 {
                    return Err("simulated second commit failure".into());
                }
                commit(file)
            })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let (first, second) = (tmp.path().join("a.txt"), tmp.path().join("b.txt"));
    std::fs::write(&first, "first\n").unwrap();
    let mut session = json!({});
    session[SESSION_PARAM] = Value::from("v4a-part-way");
    session[CALL_PARAM] = Value::from("v4a-part-way-read");
    let rt = rt();
    assert_eq!(
        rt.block_on(FailSecond.patch_file("", "", "", false))
            .unwrap(),
        ""
    );
    crate::test_env::with_env(
        &[("HERMES_WRITE_SAFE_ROOT", None), ("TERMINAL_BACKEND", None)],
        || {
            let tracked = rt
                .block_on(crate::file_state::tracked_file(first.to_str().unwrap()))
                .unwrap();
            rt.block_on(crate::file_state::note_read(
                &session, &tracked, None, None, "first\n",
            ));
            crate::file_state::delivered("read_file", &session, true, "first\n", false);

            let body = [
                header("Update", &first),
                "-first".into(),
                "+second".into(),
                header("Update", &second),
                "-old".into(),
                "+new".into(),
            ]
            .join("\n");
            std::fs::write(&second, "old\n").unwrap();
            let mut params = session.clone();
            params["patch"] = Value::from(body);
            let handler = PatchHandler::new(Arc::new(FailSecond));
            let err = rt
                .block_on(handler.execute(params))
                .expect_err("the second write fails")
                .to_string();

            assert!(err.contains("Apply phase failed"), "{err}");
            let changed = [first.to_str().unwrap()];
            assert!(
                err.contains(&format!("Already changed: {changed:?}")),
                "{err}"
            );
            assert_eq!(read(&first), "second\n");
            assert_eq!(read(&second), "old\n");
            let warning = rt.block_on(crate::file_state::patch_warning(
                &session, "a.txt", &tracked,
            ));
            assert_eq!(warning, None, "the session's own write is tracked");
        },
    );
}

#[test]
fn creations_run_before_overwrites_so_moved_content_is_not_lost_on_failure() {
    let tmp = tempfile::tempdir().unwrap();
    // `a.txt` sorts before `z.txt` in BTreeMap, so path order would overwrite
    // `a.txt` before creating `z.txt`.
    let (src, dst) = (tmp.path().join("a.txt"), tmp.path().join("z.txt"));
    std::fs::write(&src, "original\n").unwrap();
    let body = [
        format!("*** Move File: {} -> {}", src.display(), dst.display()),
        header("Add", &src),
        "+replacement".into(),
    ]
    .join("\n");
    let (ops, parse_err) = parse_v4a_patch(&body);
    assert!(parse_err.is_none());

    let mut order = Vec::new();
    let mut written = Vec::new();
    let err = apply_planned_with_commit(&ops, &mut written, |file| {
        order.push(file.path.clone());
        Err("simulated destination failure".into())
    })
    .expect_err("destination create fails")
    .to_string();

    assert!(err.contains("Apply phase failed"), "{err}");
    assert_eq!(order, vec![dst.to_str().unwrap()]);
    assert!(written.is_empty());
    assert_eq!(read(&src), "original\n");
    assert!(!dst.exists());

    // Happy path: both succeed and carry the expected contents.
    v4a(&[
        &format!("*** Move File: {} -> {}", src.display(), dst.display()),
        &header("Add", &src),
        "+replacement",
    ])
    .expect("move then add succeeds");
    assert_eq!(read(&dst), "original\n");
    assert_eq!(read(&src), "replacement");

    // Delete `b.txt`, Move `a.txt` -> `b.txt`, Add replacement at `a.txt`:
    // both final writes are overwrites, so `b.txt` (move destination) must run
    // before `a.txt` so original `a.txt` is not lost if `b.txt` fails.
    let (a, b) = (tmp.path().join("aa.txt"), tmp.path().join("bb.txt"));
    std::fs::write(&a, "orig-a\n").unwrap();
    std::fs::write(&b, "orig-b\n").unwrap();
    let body = [
        header("Delete", &b),
        format!("*** Move File: {} -> {}", a.display(), b.display()),
        header("Add", &a),
        "+new-a".into(),
    ]
    .join("\n");
    let (ops, parse_err) = parse_v4a_patch(&body);
    assert!(parse_err.is_none());

    let mut order = Vec::new();
    let mut written = Vec::new();
    let err = apply_planned_with_commit(&ops, &mut written, |file| {
        order.push(file.path.clone());
        Err("simulated move-overwrite failure".into())
    })
    .expect_err("move destination overwrite fails")
    .to_string();
    assert!(err.contains("Apply phase failed"), "{err}");
    assert_eq!(order, vec![b.to_str().unwrap()]);
    assert!(written.is_empty());
    assert_eq!(read(&a), "orig-a\n");
    assert_eq!(read(&b), "orig-b\n");

    // Chained moves (`Delete c` + `Move b -> c` + `Move a -> b`): topological
    // ordering must write `c` before `b` so a failure on the 2nd write (`b`)
    // leaves `c` with `b`'s original content and `a` intact.
    let (ca, cb, cc) = (
        tmp.path().join("chain_a.txt"),
        tmp.path().join("chain_b.txt"),
        tmp.path().join("chain_c.txt"),
    );
    std::fs::write(&ca, "content-a\n").unwrap();
    std::fs::write(&cb, "content-b\n").unwrap();
    std::fs::write(&cc, "content-c\n").unwrap();
    let body = [
        header("Delete", &cc),
        format!("*** Move File: {} -> {}", cb.display(), cc.display()),
        format!("*** Move File: {} -> {}", ca.display(), cb.display()),
    ]
    .join("\n");
    let (ops, parse_err) = parse_v4a_patch(&body);
    assert!(parse_err.is_none());

    let mut order = Vec::new();
    let mut written = Vec::new();
    let err = apply_planned_with_commit(&ops, &mut written, |file| {
        order.push(file.path.clone());
        if order.len() == 2 {
            return Err("simulated second chain write failure".into());
        }
        commit(file)
    })
    .expect_err("second chain write fails")
    .to_string();
    assert!(err.contains("Apply phase failed"), "{err}");
    assert_eq!(order, vec![cc.to_str().unwrap(), cb.to_str().unwrap()]);
    assert_eq!(read(&cc), "content-b\n");
    assert_eq!(read(&cb), "content-b\n");
    assert_eq!(read(&ca), "content-a\n");

    // Cyclic move swap (`Move a -> tmp` + `Move b -> a` + `Move tmp -> b`) is
    // rejected before any mutation.
    let (sa, sb, stmp) = (
        tmp.path().join("swap_a.txt"),
        tmp.path().join("swap_b.txt"),
        tmp.path().join("swap_tmp.txt"),
    );
    std::fs::write(&sa, "swap-a\n").unwrap();
    std::fs::write(&sb, "swap-b\n").unwrap();
    let err = v4a(&[
        &format!("*** Move File: {} -> {}", sa.display(), stmp.display()),
        &format!("*** Move File: {} -> {}", sb.display(), sa.display()),
        &format!("*** Move File: {} -> {}", stmp.display(), sb.display()),
    ])
    .expect_err("cyclic move swap must be rejected")
    .to_string();
    assert!(err.contains("cyclic move dependency"), "{err}");
    assert_eq!(read(&sa), "swap-a\n");
    assert_eq!(read(&sb), "swap-b\n");
    assert!(!stmp.exists());
}

#[test]
fn aborting_apply_local_keeps_file_locks_held_until_blocking_commit_finishes() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("locked.txt");
    std::fs::write(&file, "before\n").unwrap();
    let body = [header("Update", &file), "-before".into(), "+after".into()].join("\n");
    let (ops, parse_err) = parse_v4a_patch(&body);
    assert!(parse_err.is_none());

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();

    crate::test_env::with_env(&[("HERMES_WRITE_SAFE_ROOT", None)], || {
        rt().block_on(async {
            let handle = tokio::spawn(async move {
                let mut written = Vec::new();
                let _ = apply_local_with(&ops, &mut written, move |planned| {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    commit(planned)
                })
                .await;
            });

            entered_rx.recv().unwrap();
            handle.abort();
            assert!(handle.await.unwrap_err().is_cancelled());

            let lock = file_edit_lock(&file).await;
            assert!(
                lock.try_lock().is_err(),
                "file lock must remain held while spawn_blocking is still mutating"
            );

            release_tx.send(()).unwrap();
            let _guard = lock.lock().await;
            assert_eq!(read(&file), "after\n");
        });
    });
}

#[test]
fn plan_rejects_ancestor_collisions_and_trailing_separators() {
    let tmp = tempfile::tempdir().unwrap();
    let first = tmp.path().join("a.txt");
    let blocker = tmp.path().join("b");
    std::fs::write(&first, "first\n").unwrap();

    // In-patch file-vs-directory collision (`Add b` + `Add b/new.txt`) fails in validation.
    let err = v4a(&[
        &header("Update", &first),
        "-first",
        "+second",
        &header("Add", &blocker),
        "+blocker",
        &header("Add", &blocker.join("new.txt")),
        "+x",
    ])
    .expect_err("ancestor collision must fail validation")
    .to_string();
    assert!(err.contains("Patch validation failed"), "{err}");
    assert!(err.contains("collides with file"), "{err}");
    assert_eq!(read(&first), "first\n");
    assert!(!blocker.exists());

    // Existing file on disk as an ancestor (`b` is a file, `Add b/new.txt`) fails in validation.
    std::fs::write(&blocker, "existing\n").unwrap();
    let err = v4a(&[&header("Add", &blocker.join("new.txt")), "+x"])
        .expect_err("non-directory ancestor must fail validation")
        .to_string();
    assert!(err.contains("Patch validation failed"), "{err}");
    assert!(err.contains("is not a directory"), "{err}");

    // Delete `b` + Add `b/new.txt` is also refused in validation because `b` is a file on disk.
    let err = v4a(&[
        &header("Delete", &blocker),
        &header("Add", &blocker.join("new.txt")),
        "+x",
    ])
    .expect_err("delete+create ancestor collision must fail validation")
    .to_string();
    assert!(err.contains("Patch validation failed"), "{err}");
    assert!(err.contains("is not a directory"), "{err}");
    assert_eq!(read(&blocker), "existing\n");

    // Trailing directory separators and dot-directory paths are refused in both `guarded_path` and `load`.
    for dir_path in [
        format!("{}/", tmp.path().join("dir").display()),
        format!("{}\\", tmp.path().join("dir").display()),
        format!("{}/.", tmp.path().join("dir").display()),
        format!("{}\\.", tmp.path().join("dir").display()),
        ".".to_string(),
    ] {
        let err = v4a(&[&format!("*** Add File: {dir_path}"), "+x"])
            .expect_err("directory-like path must be refused")
            .to_string();
        assert!(err.contains("names a directory"), "{err}");

        let (ops, parse_err) = parse_v4a_patch(&format!("*** Add File: {dir_path}\n+x"));
        assert!(parse_err.is_none());
        let err = apply_planned(&ops, &mut Vec::new())
            .expect_err("direct apply_planned refuses directory-like path")
            .to_string();
        assert!(err.contains("names a directory"), "{err}");
    }
}

#[test]
fn a_move_onto_a_denied_path_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let (safe, env) = (tmp.path().join("safe.txt"), tmp.path().join(".env"));
    std::fs::write(&safe, "keep\n").unwrap();
    let header = format!("*** Move File: {} -> {}", safe.display(), env.display());

    let err = v4a(&[&header]).expect_err("the tool refuses the destination");
    assert!(err.to_string().contains("Write denied"), "{err}");
    let err = crate::test_env::with_env(&[("HERMES_WRITE_SAFE_ROOT", None)], || {
        rt().block_on(apply_local(&parse_v4a_patch(&header).0, &mut Vec::new()))
    })
    .expect_err("the backend refuses the destination");
    assert!(err.to_string().contains("Write denied"), "{err}");
    assert_eq!(read(&safe), "keep\n");
    assert!(!env.exists());
}

#[test]
fn a_backend_without_v4a_support_refuses_the_patch() {
    struct Remote;
    #[async_trait::async_trait]
    impl PatchBackend for Remote {
        async fn patch_file(
            &self,
            _path: &str,
            _old: &str,
            _new: &str,
            _all: bool,
        ) -> Result<String, ToolError> {
            Ok("remote".into())
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let fresh = tmp.path().join("fresh.txt");
    let handler = PatchHandler::new(Arc::new(Remote));
    let replace = json!({"path": fresh, "old_string": "a", "new_string": "b"});
    let patch = json!({"patch": format!("{}\n+x", header("Add", &fresh))});

    let (replaced, patched) =
        crate::test_env::with_env(&[("HERMES_WRITE_SAFE_ROOT", None)], || {
            let rt = rt();
            (
                rt.block_on(handler.execute(replace)),
                rt.block_on(handler.execute(patch)),
            )
        });
    assert!(replaced.unwrap().contains("remote"));
    let err = patched.expect_err("V4A needs a backend that applies it");
    assert!(
        err.to_string().contains("does not support V4A patches"),
        "{err}"
    );
    assert!(!fresh.exists());
}
