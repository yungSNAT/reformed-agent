// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use hermes_core::ToolHandler;
use serde_json::json;

use super::*;
use crate::tools::file::read_fast::cached_file_tool_config;
use crate::tools::file::{ReadFileHandler, WriteFileHandler, DEFAULT_MAX_READ_CHARS};

#[test]
fn config_cache_invalidates_same_tick_same_length_overwrites_and_settled_hits() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let cfg = home.join("config.yaml");

    std::fs::write(&cfg, "tool_output:\n  max_lines: 50\n").expect("write 50");
    assert_eq!(cached_file_tool_config(home).max_lines, 50);
    assert_eq!(cached_file_tool_config(home).max_lines, 50);

    // Same byte length (29 bytes) written within the same timestamp tick.
    std::fs::write(&cfg, "tool_output:\n  max_lines: 20\n").expect("write 20");
    assert_eq!(cached_file_tool_config(home).max_lines, 20);

    // Future mtime (clock skew) is treated as fresh and still reflects edits.
    let future = SystemTime::now() + Duration::from_secs(30);
    std::fs::File::options()
        .write(true)
        .open(&cfg)
        .expect("open")
        .set_modified(future)
        .expect("set future mtime");
    assert_eq!(cached_file_tool_config(home).max_lines, 20);
    std::fs::write(&cfg, "tool_output:\n  max_lines: 35\n").expect("write 35");
    assert_eq!(cached_file_tool_config(home).max_lines, 35);

    // Settled mtime (>2s old) takes the zero-read metadata fast path.
    let past = SystemTime::now() - Duration::from_secs(10);
    std::fs::File::options()
        .write(true)
        .open(&cfg)
        .expect("open")
        .set_modified(past)
        .expect("set past mtime");
    assert_eq!(cached_file_tool_config(home).max_lines, 35);
    assert_eq!(cached_file_tool_config(home).max_lines, 35);

    std::fs::write(&cfg, "tools_config:\n  hashline_edit: true\n").expect("write hashline");
    assert!(cached_file_tool_config(home).hashline_edit);
    assert!(crate::tools::file::configured_hashline_edit_enabled(Some(
        home.to_str().expect("utf8")
    )));
    std::fs::remove_file(&cfg).expect("remove config");
    assert!(!cached_file_tool_config(home).hashline_edit);
}

#[test]
fn safety_cache_hits_and_invalidates_on_env_and_directory_mutations() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_a = home.join(".reformed-agent");
    let profiles = hermes_a.join("profiles");
    std::fs::create_dir_all(hermes_a.join("skills")).expect("skills");
    std::fs::create_dir_all(home.join(".hermes-other")).expect("hermes_b");
    std::fs::create_dir_all(profiles.join("p1")).expect("p1");
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&project).expect("project");

    let env_a = [
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_a.as_path())),
    ];
    crate::test_env::with_env(&env_a, || {
        let first = cached_read_safety();
        assert!(Arc::ptr_eq(&first, &cached_read_safety()));
        assert!(!first.may_contain_protected_bases(&project));
        assert!(first.may_contain_protected_bases(&hermes_a));
        assert!(first.may_contain_protected_bases(&home));
        assert!(first.may_contain_protected_bases(&hermes_a.join("skills")));

        std::fs::create_dir_all(profiles.join("p2")).expect("p2");
        let after_profile = cached_read_safety();
        assert!(!Arc::ptr_eq(&first, &after_profile));

        std::fs::write(hermes_a.join("auth.json"), "{}").expect("auth.json");
        let after_file = cached_read_safety();
        assert!(!Arc::ptr_eq(&after_profile, &after_file));

        std::fs::create_dir_all(home.join(".hermes-extra")).expect("extra");
        assert!(!Arc::ptr_eq(&after_file, &cached_read_safety()));
    });

    let p1 = profiles.join("p1");
    let env_b = [
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(p1.as_path())),
    ];
    crate::test_env::with_env(&env_b, || {
        assert!(cached_read_safety().may_contain_protected_bases(&hermes_a));
    });
}

#[test]
fn safety_cache_never_caches_incomplete_fail_closed_guard() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_ok = home.join(".reformed-agent");
    std::fs::create_dir_all(&hermes_ok).expect("ok");
    let bad_home = Path::new(r"\\attacker\share\hermes");

    let env_bad = [
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(bad_home)),
    ];
    crate::test_env::with_env(&env_bad, || {
        let first = cached_read_safety();
        assert!(!Arc::ptr_eq(&first, &cached_read_safety()));
        assert!(first.may_contain_protected_bases(tmp.path()));
    });

    let env_ok = [
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_ok.as_path())),
    ];
    crate::test_env::with_env(&env_ok, || {
        let root = tmp.path().ancestors().last().expect("fs root");
        assert!(cached_read_safety().may_contain_protected_bases(root));
    });
}

#[test]
fn safety_cache_handles_dollar_relative_env_and_linked_dirs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = home.join(".reformed-agent");
    let external = tmp.path().join("ext");
    let external_vault = external.join("vault");
    std::fs::create_dir_all(&hermes_home).expect("hermes");
    std::fs::create_dir_all(&external_vault).expect("vault");
    crate::backends::file::link_dir(&external_vault, &hermes_home.join("vault"));

    let dollar = Path::new("$HOME/.reformed-agent");
    let env_dollar = [
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(dollar)),
    ];
    crate::test_env::with_env(&env_dollar, || {
        let first = cached_read_safety();
        assert!(Arc::ptr_eq(&first, &cached_read_safety()));
        assert!(first.may_contain_protected_bases(&external));
    });

    let rel = Path::new("rel-hermes-home-test");
    let env_rel = [
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(rel)),
    ];
    crate::test_env::with_env(&env_rel, || {
        let first = cached_read_safety();
        assert!(Arc::ptr_eq(&first, &cached_read_safety()));
    });
}

#[cfg(unix)]
#[test]
fn safety_cache_tracks_symlinked_vault_targets_outside_hermes_home() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = home.join(".reformed-agent");
    let external = tmp.path().join("work");
    let external_vault = external.join("linked_vault");
    std::fs::create_dir_all(&hermes_home).expect("hermes");
    std::fs::create_dir_all(&external_vault).expect("vault");
    std::os::unix::fs::symlink(&external_vault, hermes_home.join("vault")).expect("symlink");

    let env = [
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
    ];
    crate::test_env::with_env(&env, || {
        let cached = cached_read_safety();
        assert!(cached.may_contain_protected_bases(&external));
        assert!(cached.may_contain_protected_bases(Path::new("/dev")));
    });
}

fn with_local_env<R>(tmp: &Path, f: impl FnOnce(Arc<dyn hermes_core::TerminalBackend>) -> R) -> R {
    let home = tmp.join("home");
    let hermes_home = home.join(".reformed-agent");
    std::fs::create_dir_all(&hermes_home).expect("hermes");
    let env = [
        ("TERMINAL_ENV", None),
        ("TERMINAL_BACKEND", None),
        ("HERMES_DISABLE_FILE_STATE_GUARD", None),
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
    ];
    crate::test_env::with_env(&env, || {
        let backend: Arc<dyn hermes_core::TerminalBackend> =
            Arc::new(hermes_environments::LocalBackend::new(30, 100_000));
        f(backend)
    })
}

#[test]
fn local_read_fast_path_preserves_paging_limits_tail_and_errors() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (file, huge) = (tmp.path().join("sample.txt"), tmp.path().join("huge.txt"));
    std::fs::write(&file, "l1\nl2\nl3\nl4\n").expect("write sample");
    std::fs::write(&huge, "x".repeat(DEFAULT_MAX_READ_CHARS + 5)).expect("write huge");
    let (path_str, missing) = (file.to_str().expect("utf8"), tmp.path().join("missing.txt"));
    with_local_env(tmp.path(), |backend| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let reader = ReadFileHandler::new(backend);
        rt.block_on(async {
            let full = reader.execute(json!({"path": path_str})).await.unwrap();
            assert_eq!(full, "l1\nl2\nl3\nl4\n");
            let page = reader
                .execute(json!({"path": path_str, "offset": 2, "limit": 2}))
                .await
                .unwrap();
            assert_eq!(page, "l2\nl3");
            let huge_err = reader
                .execute(json!({"path": huge.to_str().unwrap()}))
                .await
                .unwrap_err();
            assert!(huge_err.to_string().contains("Read safety limit exceeded"));
            let miss_err = reader
                .execute(json!({"path": missing.to_str().unwrap()}))
                .await
                .unwrap_err();
            assert!(miss_err.to_string().contains("Failed to read file"));
            let tail = reader
                .execute(json!({"path": path_str, "offset": -2}))
                .await
                .unwrap();
            assert_eq!(tail, "l3\nl4");
        });
    });
}

#[test]
fn local_read_fast_path_handles_directories_and_extractable_documents() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("sub");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let nb = dir.join("note.ipynb");
    std::fs::write(
        &nb,
        r#"{"cells":[{"cell_type":"markdown","source":["nb-hello"]}],"metadata":{},"nbformat":4,"nbformat_minor":5}"#,
    )
    .expect("write ipynb");

    with_local_env(tmp.path(), |backend| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let reader = ReadFileHandler::new(backend);
        rt.block_on(async {
            let listing = reader
                .execute(json!({"path": dir.to_str().unwrap()}))
                .await
                .unwrap();
            assert!(listing.contains("note.ipynb"));
            let extracted = reader
                .execute(json!({"path": nb.to_str().unwrap()}))
                .await
                .unwrap();
            assert!(extracted.contains("nb-hello"));
        });
    });
}

#[test]
fn local_read_fast_path_preserves_file_state_credit_and_external_edit_refusal() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let file = tmp.path().join("tracked.txt");
    std::fs::write(&file, "l1\nl2\nl3\nl4\n").expect("write tracked");
    let path_str = file.to_str().expect("utf8");

    with_local_env(tmp.path(), |backend| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let (reader, writer) = (
            ReadFileHandler::new(backend.clone()),
            WriteFileHandler::new(backend),
        );
        rt.block_on(async {
            for offset in [1, 3] {
                let mut p = json!({"path": path_str, "offset": offset, "limit": 2, "_hermes_session": "fast-s1"});
                crate::file_state::prepare_call("read_file", &mut p);
                let out = reader.execute(p.clone()).await.unwrap();
                crate::file_state::delivered("read_file", &p, true, &out, false);
            }
            writer
                .execute(json!({"path": path_str, "content": "updated\n", "_hermes_session": "fast-s1"}))
                .await
                .expect("full paged read authorizes write");

            let mut full_p = json!({"path": path_str, "_hermes_session": "fast-s2"});
            crate::file_state::prepare_call("read_file", &mut full_p);
            let full = reader.execute(full_p.clone()).await.unwrap();
            crate::file_state::delivered("read_file", &full_p, true, &full, false);
            std::fs::write(&file, "external\n").expect("external write");
            let err = writer
                .execute(json!({"path": path_str, "content": "clobber\n", "_hermes_session": "fast-s2"}))
                .await
                .unwrap_err();
            assert!(err.to_string().contains("Refusing to overwrite"));
        });
    });
}

fn write_fixture(path: &Path, content: &str) -> String {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(path, content).expect("write");
    path.to_str().expect("utf8").to_owned()
}

fn rejected_path_fixtures(root: &Path) -> Vec<String> {
    let sep = std::path::MAIN_SEPARATOR;
    vec![
        "".into(),
        "relative/file.rs".into(),
        "~/notes.txt".into(),
        "/dev/zero".into(),
        r"\\attacker\share\file.txt".into(),
        format!("{}/../clean_file.rs", root.display()),
        format!("{}{sep}..{sep}clean_file.rs", root.display()),
        write_fixture(&root.join(".env"), "K=V\n"),
        write_fixture(&root.join("my_secret.txt"), "s\n"),
        write_fixture(&root.join(".ssh").join("note.txt"), "k\n"),
        write_fixture(&root.join(".config").join("gcloud").join("cfg.txt"), "g\n"),
        write_fixture(&root.join("café.txt"), "c\n"),
        root.join("missing.rs").to_str().unwrap().to_owned(),
    ]
}

#[test]
fn fast_clean_read_path_accepts_plain_files_and_rejects_every_unsafe_form() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let plain = write_fixture(&tmp.path().join("clean_file.rs"), "ok\n");
    let mut rejected = rejected_path_fixtures(tmp.path());
    with_local_env(tmp.path(), |_| {
        let safety = cached_read_safety();
        assert!(
            crate::tools::file::read_fast::try_fast_clean_local_read_path(&plain, &safety)
                .is_some()
        );
        rejected.push(write_fixture(
            &tmp.path()
                .join("home")
                .join(".reformed-agent")
                .join("note.txt"),
            "h\n",
        ));
        for path in &rejected {
            assert!(
                crate::tools::file::read_fast::try_fast_clean_local_read_path(path, &safety)
                    .is_none(),
                "expected fallback for '{path}'"
            );
        }
    });
}
