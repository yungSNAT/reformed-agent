// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[test]
fn write_deny_refuses_tilde_user_paths() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    // The local backend expands `~user` to that account's home.
    assert!(is_write_denied_with_roots(
        Path::new("~someone/.ssh/authorized_keys"),
        Some(&home),
        None
    ));
    assert!(!is_write_denied_with_roots(
        &home.join("~draft.txt"),
        Some(&home),
        None
    ));
    // Not a user name, so the backend writes it as written.
    assert!(!is_write_denied_with_roots(
        Path::new("~draft!.txt"),
        Some(&home),
        None
    ));
}

#[test]
fn write_deny_expands_tilde_as_the_local_backend_does() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("home");
    // `~//` is the home itself.
    let denied = with_env(
        &[
            ("HOME", Some(&home)),
            ("TERMINAL_CWD", None),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || is_write_denied(Path::new("~//.ssh/authorized_keys")),
    );
    assert!(denied);
    // The backend skips an empty `HOME`, so `~/x` is `x` under `USERPROFILE`,
    // not under the process directory.
    let denied = with_env(
        &[
            ("HOME", Some(Path::new(""))),
            ("USERPROFILE", Some(&home)),
            ("TERMINAL_CWD", None),
            ("HERMES_WRITE_SAFE_ROOT", Some(&home)),
        ],
        || is_write_denied(Path::new("~/notes.txt")),
    );
    assert!(!denied);
}

#[test]
fn write_deny_does_not_take_an_expanded_tilde_path_for_a_user_name() {
    // The backend writes `~/~draft/notes.txt` to `~draft/notes.txt` under the
    // home: not a `~user` path.
    let home = tempfile::tempdir().expect("tempdir");
    let denied = with_env(
        &[
            ("HOME", Some(home.path())),
            ("TERMINAL_CWD", None),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || is_write_denied(Path::new("~/~draft/notes.txt")),
    );
    assert!(!denied);
}

#[test]
fn write_deny_expands_tilde_only_once() {
    // The backend writes `~/~/notes.txt` to `~/notes.txt` under the home, so a
    // safe root that holds only the home's own `notes.txt` must not admit it.
    let home = tempfile::tempdir().expect("tempdir");
    let denied = with_env(
        &[
            ("HOME", Some(home.path())),
            ("TERMINAL_CWD", None),
            (
                "HERMES_WRITE_SAFE_ROOT",
                Some(&home.path().join("notes.txt")),
            ),
        ],
        || is_write_denied(Path::new("~/~/notes.txt")),
    );
    assert!(denied);
}

#[test]
fn write_deny_keeps_home_rules_when_home_is_unset() {
    let _lock = hermes_config::managed_gateway::test_lock::lock();
    let saved = std::env::var_os("HOME");
    std::env::remove_var("HOME");
    let home = std::env::home_dir();
    let denied = home
        .as_ref()
        .map(|home| is_write_denied(&home.join(".ssh/authorized_keys")));
    if let Some(saved) = saved {
        std::env::set_var("HOME", saved);
    }
    let home = home.expect("the account's home directory");
    assert_eq!(denied, Some(true), "{}", home.display());
}

#[test]
fn write_deny_protects_the_selected_home_and_the_profile_folder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let selected = tmp.path().join("selected");
    let hermes_home = tmp.path().join("hermes");
    let (key, notes) = (
        selected.join(".aws/credentials"),
        selected.join("notes.txt"),
    );
    std::fs::create_dir_all(key.parent().unwrap()).expect("home");
    std::fs::write(&key, "fixture").expect("key");
    std::fs::write(&notes, "fixture").expect("notes");
    // `USERPROFILE` selects the home when `HOME` is unset. The Windows
    // profile folder ignores both variables, so it stays protected as well.
    for (home, profile) in [
        (Some(selected.as_path()), None),
        (None, Some(selected.as_path())),
    ] {
        let (key_kept, notes_kept, account_kept) = with_env(
            &[
                ("HOME", home),
                ("USERPROFILE", profile),
                ("HERMES_HOME", Some(&hermes_home)),
                ("TERMINAL_CWD", None),
                ("HERMES_WRITE_SAFE_ROOT", None),
            ],
            || {
                let protected = ProtectedPaths::current();
                let account = dirs::home_dir().map(|home| home.join(".ssh/authorized_keys"));
                (
                    is_write_denied(&key) && protected.contains(&key),
                    protected.contains(&notes),
                    account.map(|path| is_write_denied(&path) && protected.contains(&path)),
                )
            },
        );
        assert!(key_kept, "{home:?} {profile:?}");
        assert!(!notes_kept, "{home:?} {profile:?}");
        // Windows always has a profile folder; elsewhere HOME may be its only source.
        match account_kept {
            Some(kept) => assert!(kept, "{home:?} {profile:?}"),
            None if cfg!(windows) => panic!("no profile folder"),
            None => {}
        }
    }
}

#[test]
fn a_selected_home_that_cannot_be_inventoried_protects_everything() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let file = tmp.path().join("home-is-a-file");
    std::fs::write(&file, "fixture").expect("file");
    let notes = tmp.path().join("notes.txt");
    // With HOME unset, USERPROFILE is a second home beside the profile folder
    // on every platform, so its failed inventory reaches the merged paths.
    let (contains, removed) = with_env(
        &[
            ("HOME", None),
            ("USERPROFILE", Some(&file)),
            ("HERMES_HOME", Some(tmp.path())),
        ],
        || {
            let protected = ProtectedPaths::current();
            (protected.contains(&notes), protected.removed_by(&notes))
        },
    );
    assert!(contains);
    assert!(removed.is_some());
}

/// Runs `check` with the given variables set (`None` removes one), under
/// the shared env lock, and restores them afterwards.
fn with_env<T>(vars: &[(&str, Option<&Path>)], check: impl FnOnce() -> T) -> T {
    let _lock = hermes_config::managed_gateway::test_lock::lock();
    let saved: Vec<_> = vars
        .iter()
        .map(|(key, _)| (*key, std::env::var_os(key)))
        .collect();
    for (key, value) in vars {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(check));
    for (key, value) in saved {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

#[test]
fn write_deny_judges_relative_paths_from_the_terminal_directory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let project = home.join("project");
    std::fs::create_dir_all(&project).expect("project");
    let denied = with_env(
        &[
            ("HOME", Some(&home)),
            ("TERMINAL_CWD", Some(&project)),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || {
            (
                is_write_denied(Path::new("../.ssh/authorized_keys")),
                is_write_denied(Path::new("src/main.rs")),
            )
        },
    );
    assert_eq!(denied, (true, false));
}

#[test]
fn write_deny_protects_the_default_home_env_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("home");
    let denied = with_env(
        &[
            ("HOME", Some(&home)),
            ("HERMES_HOME", None),
            ("REFORMED_AGENT_HOME", None),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || is_write_denied(&hermes_config::hermes_home().join(".env")),
    );
    assert!(denied);
}

#[test]
fn write_deny_protects_the_configured_auth_store() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("profile");
    let store = tmp.path().join("provider-state.json");
    let configured = PathBuf::from(format!("  {}  ", store.display()));

    with_env(
        &[
            ("HERMES_HOME", Some(&home)),
            ("HERMES_AUTH_FILE", Some(&configured)),
            ("HERMES_WRITE_SAFE_ROOT", Some(tmp.path())),
        ],
        || {
            assert!(is_write_denied(&store));
            assert!(is_link_target_write_denied(&store));
            // The safe root confines the file tools only.
            let outside = tmp
                .path()
                .with_file_name("hermes-outside-the-safe-root.txt");
            assert!(is_write_denied(&outside));
            assert!(!is_link_target_write_denied(&outside));
            assert!(is_write_denied(&home.join("auth.json")));
            assert!(!is_write_denied(
                &tmp.path().join("provider-state-notes.json")
            ));
            #[cfg(unix)]
            {
                let target = Path::new("linked-provider-state.json");
                std::os::unix::fs::symlink(target, &store).expect("store symlink");
                assert!(is_write_denied(&tmp.path().join(target)));
            }
        },
    );
}

#[test]
fn write_deny_resolves_relative_auth_override_from_the_process_directory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let relative_store = Path::new("relative-provider-state.json");
    let process_dir = std::env::current_dir().expect("process directory");
    let store = process_dir.join(relative_store);

    with_env(
        &[
            ("HERMES_AUTH_FILE", Some(relative_store)),
            ("TERMINAL_CWD", Some(tmp.path())),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ],
        || {
            assert!(is_write_denied(&store));
            assert!(is_link_target_write_denied(&store));
            assert!(!is_write_denied(relative_store));
        },
    );
}

#[test]
fn write_deny_allows_the_temporary_directory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    // On macOS this resolves into /private/var/folders.
    assert!(!is_write_denied_with_roots(
        &std::env::temp_dir().join("scratch.txt"),
        Some(&home),
        None
    ));
}

#[test]
fn write_deny_allows_the_shared_temporary_directory_on_macos() {
    // macOS `/var/tmp` resolves to `/private/var/tmp`.
    assert!(!is_write_denied_with_roots(
        Path::new("/private/var/tmp/scratch.txt"),
        None,
        None
    ));
}

#[test]
fn write_deny_keeps_home_rules_when_home_is_empty() {
    let denied = with_env(&[("HOME", Some(Path::new("")))], || {
        dirs::home_dir().map(|home| is_write_denied(&home.join(".ssh/authorized_keys")))
    });
    assert_eq!(denied, Some(true));
}

// Windows sign-in discovery reads HOME, else USERPROFILE, before the profile folder.
#[cfg(windows)]
#[test]
fn write_deny_protects_the_login_home_beside_the_profile_folder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (home, userprofile) = (tmp.path().join("home"), tmp.path().join("userprofile"));
    let creds = Path::new(".qwen/oauth_creds.json");
    // The real profile folder is judged only by path, through a file that is not a sign-in.
    let profile_key = dirs::home_dir()
        .expect("profile folder")
        .join(".ssh/authorized_keys");
    let judge = |home_var: Option<&Path>| {
        let vars = [
            ("HOME", home_var),
            ("USERPROFILE", Some(userprofile.as_path())),
            ("HERMES_HOME", None),
            ("REFORMED_AGENT_HOME", None),
            ("HERMES_AUTH_FILE", None),
            ("HERMES_WRITE_SAFE_ROOT", None),
            ("TERMINAL_CWD", None),
        ];
        with_env(&vars, || {
            [&home, &userprofile, &tmp.path().join("unrelated")]
                .map(|root| is_write_denied(&root.join(creds)))
                .into_iter()
                .chain([is_write_denied(&profile_key)])
                .collect::<Vec<_>>()
        })
    };
    // [HOME folder, USERPROFILE folder, unrelated folder, profile folder]
    assert_eq!(judge(None), [false, true, false, true]);
    assert_eq!(judge(Some(&home)), [true, false, false, true]);
}

#[test]
fn write_safe_root_expands_tilde_and_ignores_absent_root() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");

    assert!(!is_write_denied_with_roots_and_safe_root(
        &workspace.join("file.txt"),
        Some(&home),
        None,
        Some(Path::new("~/workspace"))
    ));
    assert!(!is_write_denied_with_roots_and_safe_root(
        &tmp.path().join("regular.txt"),
        Some(&home),
        None,
        None
    ));
    assert!(is_write_denied_with_roots_and_safe_root(
        &tmp.path().join("regular.txt"),
        Some(&home),
        None,
        Some(Path::new("~otheruser/safe"))
    ));
}

#[test]
fn covers_credential_guard_edge_helpers() {
    let _ = CredentialGuard::default();
    assert!(is_protected_file_with_extra(
        Path::new("/tmp/custom.key"),
        &["custom.key".to_string()]
    ));
    assert_eq!(store_key(Path::new(":stream")), PathBuf::from(":stream"));
    assert!(judge_write(Path::new("~otheruser/file"), None, StoreScope::All));
    assert_eq!(
        expand_home(Path::new("~"), Some(Path::new("/home/u"))),
        Some(PathBuf::from("/home/u"))
    );
    assert_eq!(
        expand_home(Path::new("~/x"), None),
        Some(PathBuf::from("~/x"))
    );
    assert_eq!(fold_dots(Path::new("/a/./b")), PathBuf::from("/a/b"));
    assert!(resolve_components(Path::new("./file.txt")).is_some());

    let tmp = tempfile::tempdir().unwrap();
    let (_, unlisted) = collect_profile_homes(
        vec![tmp.path().to_path_buf()],
        tmp.path().join("profiles"),
        [Err(std::io::Error::other("io"))].into_iter(),
    );
    assert!(unlisted.is_some());

    let protected = ProtectedPaths::with_roots(Some(tmp.path()), Some(tmp.path()));
    #[cfg(unix)]
    {
        let dangling = tmp.path().join("dangling");
        std::os::unix::fs::symlink(tmp.path().join("missing-target"), &dangling).unwrap();
        assert!(protected.contains(&dangling));
        assert!(protected.removed_by(&dangling).is_some());
    }
    #[cfg(not(unix))]
    let _ = protected;

    assert_eq!(decode_mountinfo_path(r"\777"), PathBuf::from(r"\777"));
    assert_eq!(decode_mountinfo_path(r"\xyz"), PathBuf::from(r"\xyz"));
    assert_eq!(fold_dots(Path::new("./a/./b")), PathBuf::from("a/b"));
    assert!(is_protected_file_with_extra(
        Path::new("custom.cfg"),
        &["custom.cfg".to_string()]
    ));
    assert!(!is_protected_file_with_extra(
        Path::new("other.txt"),
        &["custom.cfg".to_string()]
    ));
    assert!(parse_linux_mounts("").is_none());
    #[cfg(target_os = "linux")]
    {
        assert!(may_have_single_link_alias(
            tmp.path(),
            &tmp.path().join("missing-store"),
            Some(&[]),
        ));
        assert!(may_have_single_link_alias(
            Path::new("/proc/self/fd/0"),
            tmp.path(),
            Some(&[]),
        ));
        assert!(may_have_single_link_alias(
            Path::new("/tmp/x"),
            tmp.path(),
            None,
        ));
    }
    #[cfg(not(target_os = "linux"))]
    {
        assert!(may_have_single_link_alias(
            tmp.path(),
            &tmp.path().join("missing-store"),
        ));
    }
    #[cfg(windows)]
    {
        assert!(may_have_single_link_alias(
            Path::new(r"\\localhost\C$\foo"),
            tmp.path(),
        ));
        assert!(may_have_single_link_alias(
            Path::new("relative.txt"),
            tmp.path(),
        ));
    }
}

/// The terminal tool runs Git Bash on Windows, so a file tool must write, and
/// the guard must judge, the file which that shell finds at the same path.
#[cfg(windows)]
#[test]
fn git_bash_paths_are_judged_and_written_where_the_shell_has_them() {
    use hermes_core::ToolHandler;

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join(".ssh")).expect("home");
    let native = home.to_str().expect("UTF-8 path").replace('\\', "/");
    // `tempdir` makes its folder in the one that Git Bash calls `/tmp`.
    let name = tmp.path().file_name().expect("name").to_string_lossy();
    let bash_home = format!("/{}{}", native[..1].to_lowercase(), &native[2..]);
    let env = [
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("TERMINAL_CWD", Some(home.as_path())),
        ("HERMES_WRITE_SAFE_ROOT", None),
    ];
    with_env(&env, || {
        let backend = std::sync::Arc::new(hermes_environments::LocalBackend::new(30, 100_000));
        let handler = crate::tools::file::WriteFileHandler::new(backend.clone());
        let reader = crate::tools::file::ReadFileHandler::new(backend);
        let searcher = crate::tools::file::SearchFilesHandler::new(std::sync::Arc::new(
            crate::backends::file::LocalSearchBackend::new(),
        ));
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let write = |path: &str| {
            let call = serde_json::json!({"path": path, "content": "hello"});
            runtime.block_on(handler.execute(call))
        };
        let read = |path: &str| runtime.block_on(reader.execute(serde_json::json!({"path": path})));
        let search = |path: &str| {
            let call = serde_json::json!({"pattern": "hello", "path": path});
            runtime.block_on(searcher.execute(call))
        };
        for (path, file) in [
            (format!("{bash_home}/drive.txt"), home.join("drive.txt")),
            (format!("/tmp/{name}/note.txt"), tmp.path().join("note.txt")),
            (r"~\tilde.txt".into(), home.join("tilde.txt")),
        ] {
            assert_eq!(local_write_path(Path::new(&path)).as_ref(), Some(&file));
            write(&path).expect("write");
            assert_eq!(std::fs::read_to_string(&file).expect(&path), "hello");
            assert_eq!(read(&path).expect("read"), "hello");
            assert!(search(&path).expect("search").contains("\"total\":1"));
        }
        std::fs::write(home.join(".ssh").join("key"), "hello").expect("key");
        for path in [format!("{bash_home}/.ssh/key"), r"~\.ssh\key".into()] {
            read(&path).expect_err(&path);
            search(&path).expect_err(&path);
        }
        for path in [format!("{bash_home}/.ssh/config"), r"~\.ssh\config".into()] {
            assert!(is_write_denied(Path::new(&path)), "{path}");
            write(&path).expect_err(&path);
        }
        assert!(!home.join(".ssh").join("config").exists());
    });
}
