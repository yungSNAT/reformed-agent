use super::*;

#[test]
fn read_file_refuses_nt_namespace_and_attacker_unc_paths_before_backend_io() {
    for path in [
        r"\??\C:\notes.md",
        r"\\.\PhysicalDrive0",
        "//./pipe/fixture",
        r"\\?\UNC\fixture-host\share\notes.md",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\notes.md",
        r"\Device\Mup\attacker\share\file",
        r"\Device\HarddiskVolume1\notes.md",
        r"\GLOBAL??\C:\notes.md",
        r"\\?\C:",
    ] {
        let (result, calls) = run_read(&[("TERMINAL_ENV", None)], path);
        let err = result.expect_err(&format!("{path} must be refused"));
        assert!(
            err.to_string().contains("NT or device namespace"),
            "{path}: {err}"
        );
        assert_eq!(calls, 0, "{path} touched backend");
    }

    for path in [
        r"\\fixture-pc.attacker.com\share\file",
        r"\\fixture-pc.attacker.com\C$\public.txt",
    ] {
        let (result, calls) = run_read(
            &[
                ("TERMINAL_ENV", None),
                ("COMPUTERNAME", Some(Path::new("FIXTURE-PC"))),
                ("USERDNSDOMAIN", Some(Path::new("corp.example"))),
            ],
            path,
        );
        let err = result.expect_err(&format!("{path} must be refused"));
        assert!(
            err.to_string().contains("NT or device namespace"),
            "{path}: {err}"
        );
        assert_eq!(calls, 0, "{path} touched backend");
    }

    let (ok, calls) = run_read(&[("TERMINAL_ENV", None)], r"\\?\C:\fixture\notes.md");
    assert!(ok.is_ok(), "drive long path was refused: {ok:?}");
    assert_eq!(calls, 1);
}

#[cfg(unix)]
#[test]
fn read_file_refuses_nt_reparse_and_over_limit_symlinks_before_backend_io() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    let public = outside.join("public.txt");
    touch(&public);

    for (name, target) in [
        ("mup-link", r"\Device\Mup\attacker\share\file"),
        ("global-link", r"\GLOBAL??\C:\notes.md"),
    ] {
        let link = outside.join(name);
        std::os::unix::fs::symlink(target, &link).expect("symlink");
        let (result, calls) = run_read(&[("TERMINAL_ENV", None)], link.to_str().expect("utf-8"));
        let err = result.expect_err(&format!("{name} must be refused"));
        assert!(
            err.to_string().contains("NT or device namespace"),
            "{name}: {err}"
        );
        assert_eq!(calls, 0, "{name} touched backend");
    }

    let mut next = public;
    for idx in (0..65).rev() {
        let link = outside.join(format!("hop-{idx}"));
        std::os::unix::fs::symlink(&next, &link).expect("chain symlink");
        next = link;
    }
    let (result, calls) = run_read(&[("TERMINAL_ENV", None)], next.to_str().expect("utf-8"));
    let err = result.expect_err("over-limit symlink chain must be refused");
    assert!(
        err.to_string().contains("symlink resolution limit"),
        "{err}"
    );
    assert_eq!(calls, 0);
}

#[cfg(unix)]
#[test]
fn read_file_refuses_over_limit_dotdot_symlinks_via_tilde_and_terminal_cwd() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let cwd = tmp.path().join("cwd");
    for base in [&home, &cwd] {
        std::fs::create_dir_all(base.join("real")).expect("real dir");
        touch(&base.join("public.txt"));
    }

    let make_chain = |base: &Path, prefix: &str| {
        let mut next = base.join("real");
        for idx in 1..=65 {
            let link = base.join(format!("{prefix}{idx}"));
            std::os::unix::fs::symlink(&next, &link).expect("chain symlink");
            next = link;
        }
    };
    make_chain(&home, "dir");
    make_chain(&cwd, "rel");

    let env = [
        ("TERMINAL_ENV", None),
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("TERMINAL_CWD", Some(cwd.as_path())),
    ];
    for candidate in ["~/dir65/../public.txt", "rel65/../public.txt"] {
        let (result, calls) = run_read(&env, candidate);
        let err = result.expect_err(&format!("{candidate} must be refused"));
        assert!(
            err.to_string().contains("symlink resolution limit"),
            "{candidate}: {err}"
        );
        assert_eq!(calls, 0, "{candidate} touched backend");
    }
}

#[cfg(windows)]
fn loopback_share_paths(path: &Path) -> (String, String) {
    let canonical = std::fs::canonicalize(path).expect("canonical path");
    let plain = canonical.to_string_lossy();
    let plain = plain.strip_prefix("\\\\?\\").unwrap_or(&plain);
    let (drive, rest) = plain.split_once(':').expect("drive path");
    (
        format!(r"\\localhost\{drive}${rest}"),
        format!(r"\\?\UNC\localhost\{drive}${rest}"),
    )
}

#[cfg(windows)]
fn assert_windows_loopback_blocked(
    env: &[(&str, Option<&Path>)],
    blocked: &[&str],
    share_hermes: &str,
    share_skills: &str,
    share_public: &str,
) {
    crate::test_env::with_env(env, || {
        for candidate in blocked {
            let err = check_read_path_access(candidate, true)
                .expect_err(&format!("{candidate} must be blocked"));
            assert!(
                err.to_string().contains("Access denied"),
                "{candidate}: {err}"
            );
            assert_eq!(local_directory_listing(candidate), None, "{candidate}");
        }
        for allowed_dir in [share_hermes, share_skills] {
            let effective = check_read_path_access(allowed_dir, true).expect("loopback dir ok");
            assert_eq!(
                PathBuf::from(&effective),
                hermes_config::file_safety::canonical_local_io_path(Path::new(allowed_dir))
            );
            let listing = local_directory_listing(&effective).expect("loopback dir listing");
            for blocked_entry in ["auth.json", "vault", ".hub"] {
                assert!(
                    !listing.contains(blocked_entry),
                    "leaked {blocked_entry} in:\n{listing}"
                );
            }
        }
        let effective_pub = check_read_path_access(share_public, true).expect("public loopback");
        assert_eq!(
            PathBuf::from(&effective_pub),
            hermes_config::file_safety::canonical_local_io_path(Path::new(share_public))
        );
    });
}

#[cfg(windows)]
struct RecordingBackend(std::sync::Mutex<Vec<String>>);

#[cfg(windows)]
#[async_trait]
impl TerminalBackend for RecordingBackend {
    async fn execute_command(
        &self,
        _: &str,
        _: Option<u64>,
        _: Option<&str>,
        _: bool,
        _: bool,
    ) -> Result<CommandOutput, AgentError> {
        unreachable!()
    }
    async fn read_file(
        &self,
        path: &str,
        _: Option<u64>,
        _: Option<u64>,
    ) -> Result<String, AgentError> {
        self.0.lock().unwrap().push(path.to_owned());
        Ok(format!("read:{path}"))
    }
    async fn write_file(&self, _: &str, _: &str) -> Result<(), AgentError> {
        unreachable!()
    }
    async fn file_exists(&self, _: &str) -> Result<bool, AgentError> {
        Ok(true)
    }
}

#[cfg(windows)]
fn assert_windows_loopback_io_parity(
    env: &[(&str, Option<&Path>)],
    blocked: &[&str],
    share_public: &str,
) {
    for candidate in blocked {
        let (result, calls) = run_read(env, candidate);
        let err = result.expect_err(&format!("{candidate} must be refused"));
        assert!(
            err.to_string().contains("Access denied"),
            "{candidate}: {err}"
        );
        assert_eq!(calls, 0, "{candidate} touched backend");
        let local_err =
            run_local_backend_read(env, candidate).expect_err(&format!("{candidate} local err"));
        assert!(
            local_err.to_string().contains("Access denied"),
            "{local_err}"
        );
    }

    let expected_io = hermes_config::file_safety::canonical_local_io_path(Path::new(share_public))
        .to_string_lossy()
        .into_owned();
    crate::test_env::with_env(env, || {
        let backend = Arc::new(RecordingBackend(std::sync::Mutex::new(Vec::new())));
        let handler = ReadFileHandler::new(backend.clone());
        let res = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(handler.execute(json!({ "path": share_public })))
            .expect("recording backend read");
        assert_eq!(res, format!("read:{expected_io}"));
        assert_eq!(*backend.0.lock().unwrap(), vec![expected_io]);
    });
    assert_eq!(
        run_local_backend_read(env, share_public).expect("local backend public loopback"),
        "fixture\n"
    );
}

#[cfg(windows)]
fn assert_windows_links_and_junctions_hidden(
    env: &[(&str, Option<&Path>)],
    hermes_home: &Path,
    outside: &Path,
    share_auth: &str,
    share_hub: &str,
) {
    let vault_junc = outside.join("vault-junc");
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&vault_junc)
        .arg(hermes_home.join("vault"))
        .stdout(std::process::Stdio::null())
        .status()
        .expect("mklink /J");
    assert!(made.success(), "mklink /J");
    let (res, calls) = run_read(env, vault_junc.join("secret.txt").to_str().expect("utf-8"));
    assert!(res.is_err());
    assert_eq!(calls, 0);

    let mut hidden_names = vec!["vault-junc"];
    let unc_link = outside.join("unc-link");
    if let Err(err) = std::os::windows::fs::symlink_file(r"\\?\UNC\attacker\share\file", &unc_link)
    {
        assert!(std::env::var_os("CI").is_none(), "symlink_file: {err}");
    } else {
        let dev_link = outside.join("dev-link");
        std::os::windows::fs::symlink_file(r"\\.\PhysicalDrive0", &dev_link).expect("dev link");
        let loop_auth_link = outside.join("loop-auth-link");
        std::os::windows::fs::symlink_file(share_auth, &loop_auth_link).expect("loop auth link");
        let loop_hub_link = outside.join("loop-hub-link");
        std::os::windows::fs::symlink_file(share_hub, &loop_hub_link).expect("loop hub link");
        for link in [&unc_link, &dev_link, &loop_auth_link, &loop_hub_link] {
            let (result, calls) = run_read(env, link.to_str().expect("utf-8"));
            let err = result.expect_err(&format!("{} must be refused", link.display()));
            assert!(err.to_string().contains("Access denied"), "{err}");
            assert_eq!(calls, 0);
        }
        hidden_names.extend(["unc-link", "dev-link", "loop-auth-link", "loop-hub-link"]);
    }
    let (listing_res, calls) = run_read(env, outside.to_str().expect("utf-8"));
    let listing = listing_res.expect("outside listing");
    assert_eq!(calls, 0);
    assert!(listing.contains("public.md"), "{listing}");
    for hidden in hidden_names {
        assert!(!listing.contains(hidden), "leaked {hidden} in:\n{listing}");
    }
}

#[cfg(windows)]
#[test]
fn windows_read_guard_and_listings_refuse_loopback_unc_and_link_hops() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = home.join(".hermes-agent-ultra");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    touch(&hermes_home.join("auth.json"));
    touch(&hermes_home.join("vault").join("secret.txt"));
    touch(&hermes_home.join("skills").join(".hub").join("index.json"));
    touch(&outside.join("public.md"));

    let (share_hermes, unc_hermes) = loopback_share_paths(&hermes_home);
    let (share_outside, _) = loopback_share_paths(&outside);
    let share_skills = format!(r"{share_hermes}\skills");
    let share_auth = format!(r"{share_hermes}\auth.json");
    let share_vault = format!(r"{share_hermes}\vault");
    let share_vault_secret = format!(r"{share_hermes}\vault\secret.txt");
    let share_hub = format!(r"{share_hermes}\skills\.hub\index.json");
    let share_public = format!(r"{share_outside}\public.md");
    let unc_skills = format!(r"{unc_hermes}\skills");
    let env = [
        ("TERMINAL_ENV", None),
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
    ];
    let blocked = [
        share_auth.as_str(),
        share_vault.as_str(),
        share_vault_secret.as_str(),
        share_hub.as_str(),
        unc_hermes.as_str(),
        unc_skills.as_str(),
        r"\\attacker\share\dir",
    ];
    assert_windows_loopback_blocked(&env, &blocked, &share_hermes, &share_skills, &share_public);
    assert_windows_loopback_io_parity(&env, &blocked[..6], &share_public);
    assert_windows_links_and_junctions_hidden(
        &env,
        &hermes_home,
        &outside,
        &share_auth,
        &share_hub,
    );
}

fn run_local_backend_read(vars: &[(&str, Option<&Path>)], path: &str) -> Result<String, ToolError> {
    let mut env = vars.to_vec();
    if !env.iter().any(|(key, _)| *key == "TERMINAL_BACKEND") {
        env.push(("TERMINAL_BACKEND", None));
    }
    crate::test_env::with_env(&env, || {
        let backend = Arc::new(hermes_environments::LocalBackend::new_with_shell_init(
            30,
            100_000,
            vec![],
            false,
            vec![],
        ));
        let handler = ReadFileHandler::new(backend);
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(handler.execute(json!({ "path": path })))
    })
}

#[cfg(unix)]
#[test]
fn local_backend_read_file_parity_allows_resolved_public_and_denies_escaped_credentials() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = home.join(".hermes-agent-ultra");
    let cwd = tmp.path().join("cwd");
    let outside = tmp.path().join("outside");
    for dir in [
        home.join("dir/sub"),
        home.join("sub"),
        home.join("real"),
        cwd.clone(),
        outside.join("nested"),
    ] {
        std::fs::create_dir_all(&dir).expect("mkdir");
    }
    std::fs::write(home.join("public.txt"), "home-public-ok\n").expect("home public");
    std::fs::write(outside.join("public.txt"), "outside-public-ok\n").expect("outside public");
    std::fs::create_dir_all(&hermes_home).expect("hermes_home");
    std::fs::write(hermes_home.join("auth.json"), "SECRET-AUTH-TOKEN").expect("auth");
    std::fs::write(outside.join(".env"), "SECRET-ENV-VALUE").expect("env");

    std::os::unix::fs::symlink(outside.join("nested"), home.join("link_dir")).expect("link_dir");
    std::os::unix::fs::symlink(outside.join("nested"), cwd.join("rel_link")).expect("rel_link");
    std::os::unix::fs::symlink(home.join("sub"), home.join("link_to_sub")).expect("link_to_sub");

    let mut hop = home.join("real");
    for idx in 1..=65 {
        let link = home.join(format!("dir{idx}"));
        std::os::unix::fs::symlink(&hop, &link).expect("chain symlink");
        hop = link;
    }

    let env = [
        ("TERMINAL_ENV", None),
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
        ("TERMINAL_CWD", Some(cwd.as_path())),
    ];

    assert_eq!(
        run_local_backend_read(&env, "~/dir/sub/../../public.txt").expect("dotdot public"),
        "home-public-ok\n"
    );
    assert_eq!(
        run_local_backend_read(&env, "~/link_dir/../public.txt").expect("symlink-parent public"),
        "outside-public-ok\n"
    );
    assert_eq!(
        run_local_backend_read(&env, "rel_link/../public.txt").expect("cwd symlink-parent public"),
        "outside-public-ok\n"
    );

    let auth_err = run_local_backend_read(&env, "~/link_to_sub/../.hermes-agent-ultra/auth.json")
        .expect_err("escaped auth.json must be refused");
    assert!(auth_err.to_string().contains("Access denied"), "{auth_err}");
    assert!(!auth_err.to_string().contains("SECRET-AUTH-TOKEN"));

    let env_err =
        run_local_backend_read(&env, "rel_link/../.env").expect_err("escaped .env must be refused");
    assert!(env_err.to_string().contains("Access denied"), "{env_err}");
    assert!(!env_err.to_string().contains("SECRET-ENV-VALUE"));

    let hop_err = run_local_backend_read(&env, "~/dir65/../public.txt")
        .expect_err("over-64-hop path must be refused");
    assert!(
        hop_err.to_string().contains("symlink resolution limit"),
        "{hop_err}"
    );
}

#[cfg(unix)]
fn assert_unreadable_profile_files(
    env: &[(&str, Option<&Path>)],
    profiles: &Path,
    linked_profile: &Path,
    unrelated: &Path,
) {
    for rel in [
        "auth.json",
        "mcp_auth.json",
        "hub_token",
        "vault/secret.txt",
        "vault",
    ] {
        for candidate in [
            profiles.join("sym-sibling/../linked-profile").join(rel),
            linked_profile.join(rel),
        ] {
            let err = run_local_backend_read(env, candidate.to_str().expect("utf-8"))
                .expect_err(&format!("{} must be refused", candidate.display()));
            assert!(err.to_string().contains("Access denied"), "{err}");
        }
    }
    for (readable, expected) in [
        (
            profiles.join("sym-sibling/../linked-profile/notes.txt"),
            "profile-notes-ok\n",
        ),
        (linked_profile.join("notes.txt"), "profile-notes-ok\n"),
        (
            profiles.join("sym-sibling/../unrelated/notes.txt"),
            "unrelated-notes-ok\n",
        ),
        (unrelated.join("notes.txt"), "unrelated-notes-ok\n"),
    ] {
        assert_eq!(
            run_local_backend_read(env, readable.to_str().expect("utf-8")).expect("readable"),
            expected
        );
    }
}

#[cfg(unix)]
fn assert_clean_profile_listing(source: &str, text: &str) {
    assert!(text.contains("notes.txt"), "{source}:\n{text}");
    for blocked_entry in ["auth.json", "mcp_auth.json", "hub_token", "vault"] {
        assert!(
            !text.contains(blocked_entry),
            "{source} leaked {blocked_entry}:\n{text}"
        );
    }
}

#[cfg(unix)]
fn assert_unreadable_profile_listings(
    env: &[(&str, Option<&Path>)],
    profiles: &Path,
    linked_profile: &Path,
) {
    for listing_dir in [
        profiles.join("sym-sibling/."),
        profiles.join("sym-sibling/sub/.."),
        profiles.join("sym-sibling/../linked-profile"),
        linked_profile.to_path_buf(),
        profiles.join("sibling/."),
        profiles.join("sibling/sub/.."),
    ] {
        let dir_str = listing_dir.to_str().expect("utf-8");
        crate::test_env::with_env(env, || {
            let listing = local_directory_listing(dir_str)
                .unwrap_or_else(|| panic!("{dir_str} listing must succeed"));
            assert_clean_profile_listing(dir_str, &listing);
        });
        let backend_listing = run_local_backend_read(env, dir_str).expect("local backend listing");
        assert_clean_profile_listing(&format!("backend {dir_str}"), &backend_listing);
    }
    let unrelated = profiles.join("sym-sibling/../unrelated");
    let unrelated_listing =
        run_local_backend_read(env, unrelated.to_str().expect("utf-8")).expect("unrelated");
    assert!(
        unrelated_listing.contains("notes.txt"),
        "{unrelated_listing}"
    );
    for secret_dir in [
        profiles.join("sym-sibling/vault/."),
        profiles.join("sym-sibling/vault/sub/.."),
        linked_profile.join("vault"),
    ] {
        let dir_str = secret_dir.to_str().expect("utf-8");
        crate::test_env::with_env(env, || {
            assert_eq!(local_directory_listing(dir_str), None, "{dir_str}");
        });
        assert!(run_local_backend_read(env, dir_str).is_err(), "{dir_str}");
    }
}

#[cfg(unix)]
fn setup_unreadable_profiles_tree(tmp: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    let home = tmp.join("home");
    let hermes_home = home.join(".hermes-agent-ultra");
    let profiles = hermes_home.join("profiles");
    let active = profiles.join("active");
    let sibling = profiles.join("sibling");
    let linked_profile = tmp.join("outside").join("linked-profile");
    let unrelated = tmp.join("outside").join("unrelated");
    for dir in [
        active.clone(),
        sibling.join("sub"),
        sibling.join("vault"),
        linked_profile.join("sub"),
        linked_profile.join("vault"),
        unrelated.clone(),
    ] {
        std::fs::create_dir_all(&dir).expect("mkdir");
    }
    for base in [&sibling, &linked_profile] {
        std::fs::write(base.join("auth.json"), "SECRET-AUTH").expect("auth");
        std::fs::write(base.join("mcp_auth.json"), "SECRET-MCP").expect("mcp_auth");
        std::fs::write(base.join("hub_token"), "SECRET-HUB").expect("hub_token");
        std::fs::write(base.join("vault/secret.txt"), "SECRET-VAULT").expect("vault secret");
        std::fs::write(base.join("notes.txt"), "profile-notes-ok\n").expect("notes");
    }
    std::fs::write(unrelated.join("notes.txt"), "unrelated-notes-ok\n").expect("unrelated notes");
    std::os::unix::fs::symlink(&linked_profile, profiles.join("sym-sibling")).expect("sym-sibling");
    (home, profiles, active, linked_profile, unrelated)
}

#[cfg(unix)]
#[test]
fn unreadable_profiles_block_dotdot_symlink_escapes_and_dot_listings_on_local_backend() {
    use std::os::unix::fs::PermissionsExt;

    struct RestoreDirMode(PathBuf);
    impl Drop for RestoreDirMode {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let (home, profiles, active, linked_profile, unrelated) =
        setup_unreadable_profiles_tree(tmp.path());
    std::fs::set_permissions(&profiles, std::fs::Permissions::from_mode(0o111))
        .expect("chmod 0111");
    let _restore = RestoreDirMode(profiles.clone());
    if std::fs::read_dir(&profiles).is_ok() {
        return;
    }

    let env = [
        ("TERMINAL_ENV", None),
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(active.as_path())),
    ];
    assert_unreadable_profile_files(&env, &profiles, &linked_profile, &unrelated);
    assert_unreadable_profile_listings(&env, &profiles, &linked_profile);
}

#[test]
fn check_read_path_access_rejects_nt_and_remote_unc_before_mapping_and_maps_loopback() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = home.join(".hermes-agent-ultra");
    std::fs::create_dir_all(&hermes_home).expect("hermes_home");
    let env = [
        ("TERMINAL_ENV", None),
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
    ];
    crate::test_env::with_env(&env, || {
        for bad in [
            r"\??\C:\notes.md",
            r"\\?\UNC\localhost\C$\notes.md",
            r"\\attacker\share\notes.md",
        ] {
            let err = check_read_path_access(bad, true).expect_err(bad);
            assert!(err.to_string().contains("NT or device namespace"), "{err}");
        }
        let loopback = r"\\localhost\C$\fixture\notes.md";
        assert_eq!(
            check_read_path_access_for(loopback, true, true).expect("loopback windows ok"),
            r"C:\fixture\notes.md"
        );
        assert_eq!(
            check_read_path_access_for(loopback, true, false).expect("loopback non-win ok"),
            loopback
        );
        assert_eq!(
            check_read_path_access(loopback, false).expect("non-local unmapped"),
            loopback
        );
    });
    let unc_home = Path::new("//localhost/C$/Users/me");
    let unc_env = [
        ("TERMINAL_ENV", None),
        ("HOME", Some(unc_home)),
        ("USERPROFILE", Some(unc_home)),
        ("HERMES_HOME", Some(hermes_home.as_path())),
    ];
    crate::test_env::with_env(&unc_env, || {
        let mapped_home =
            check_read_path_access_for("~/notes.txt", true, true).expect("mapped unc home");
        assert!(mapped_home.starts_with(r"C:\Users\me"), "{mapped_home}");
    });
}

#[test]
fn local_directory_listing_with_blocks_protected_canonical_targets() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = home.join(".hermes-agent-ultra");
    let safe_dir = tmp.path().join("safe");
    std::fs::create_dir_all(hermes_home.join("vault")).expect("vault");
    std::fs::create_dir_all(home.join(".ssh")).expect("ssh");
    std::fs::create_dir_all(&safe_dir).expect("safe");
    let env = [
        ("TERMINAL_ENV", None),
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
    ];
    crate::test_env::with_env(&env, || {
        let safe_str = safe_dir.to_str().expect("utf-8");
        assert_eq!(
            local_directory_listing_with(safe_str, |_| Ok(hermes_home.join("vault"))),
            None
        );
        assert_eq!(
            local_directory_listing_with(safe_str, |_| Ok(home.join(".ssh"))),
            None
        );
    });
}
