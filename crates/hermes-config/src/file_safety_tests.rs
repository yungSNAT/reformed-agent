//! One test for each class of path upstream's `get_read_block_error` refuses.

use super::*;

#[path = "file_safety_unc_tests.rs"]
mod unc_tests;

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    outside: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let outside = dir.path().join("project");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&outside).expect("project");
    Fixture {
        _dir: dir,
        home,
        outside,
    }
}

fn touch(path: &Path) -> &Path {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("parents");
    std::fs::write(path, "fixture").expect("write");
    path
}

const FOLD_CASE: bool = cfg!(any(windows, target_os = "macos"));

fn check(fx: &Fixture, path: &Path, fold_case: bool) -> Option<String> {
    read_block_error_in(path, &fx.home, cfg!(windows), fold_case)
}

fn blocked(fx: &Fixture, path: &Path) -> String {
    check(fx, path, FOLD_CASE).unwrap_or_else(|| panic!("{} must be refused", path.display()))
}

fn allowed(fx: &Fixture, path: &Path) {
    let error = check(fx, path, FOLD_CASE);
    assert_eq!(error, None, "{} must stay readable", path.display());
}

#[cfg(unix)]
#[test]
fn refuses_device_and_process_files() {
    let fx = fixture();
    let paths = [
        "/dev/zero",
        "/dev/./urandom",
        "/dev/stdin",
        "/dev/fd/0",
        "/proc/1/environ",
        "/proc/1/task/1/mem",
        "/proc/self/cmdline",
    ];
    for raw in paths {
        let error = blocked(&fx, Path::new(raw));
        assert!(error.contains("device or process file"), "{raw}: {error}");
    }
    allowed(&fx, Path::new("/dev/null"));
}

#[test]
fn refuses_the_skills_hub_cache() {
    let fx = fixture();
    let cache = touch(&fx.home.join("skills").join(".hub").join("index.json")).to_path_buf();
    assert!(blocked(&fx, &cache).contains("skills hub cache"));
    allowed(
        &fx,
        touch(&fx.home.join("skills").join("mine").join("SKILL.md")),
    );
}

#[test]
fn refuses_each_credential_file_in_the_home_only() {
    let fx = fixture();
    for name in CREDENTIAL_FILES {
        let path = touch(&home_path(&fx.home, name)).to_path_buf();
        assert!(blocked(&fx, &path).contains("credential store"), "{name}");
        if !name.starts_with(".env") {
            allowed(&fx, touch(&home_path(&fx.outside, name)));
        }
    }
}

#[test]
fn refuses_each_credential_tree_and_its_files() {
    let fx = fixture();
    for name in CREDENTIAL_DIRS {
        let dir = home_path(&fx.home, name);
        let file = touch(&dir.join("tokens.json")).to_path_buf();
        assert!(blocked(&fx, &dir).contains("credential store"), "{name}");
        assert!(blocked(&fx, &file).contains("credential store"), "{name}");
    }
    allowed(&fx, touch(&fx.home.join("vault-notes.md")));
}

#[test]
fn refuses_project_env_files_anywhere_in_any_case() {
    let fx = fixture();
    let names = PROJECT_ENV_NAMES
        .iter()
        .copied()
        .chain([".ENV", ".env.ſtaging"]);
    for name in names {
        let path = fx.outside.join(name);
        assert!(blocked(&fx, &path).contains("environment file"), "{name}");
    }
    allowed(&fx, touch(&fx.outside.join(".env.example")));
}

#[test]
fn credential_names_match_without_case_only_where_the_file_system_ignores_it() {
    let fx = fixture();
    let path = fx.home.join("MCP-Tokens").join("server.json");
    let error = check(&fx, &path, true).expect("folded names match");
    assert!(error.contains("credential store"), "{error}");
    assert_eq!(check(&fx, &path, false), None);

    let parent_dot = fx.home.join("missing").join("..").join("auth.json");
    assert!(blocked(&fx, &parent_dot).contains("credential store"));
}

#[cfg(unix)]
#[test]
fn refuses_a_credential_store_reached_through_a_link() {
    let fx = fixture();
    touch(&fx.home.join("auth.json"));
    let link = fx.outside.join("home-link");
    std::os::unix::fs::symlink(&fx.home, &link).expect("symlink");
    assert!(blocked(&fx, &link.join("auth.json")).contains("credential store"));
    assert!(
        blocked(&fx, &link.join("mcp-tokens").join("missing.json")).contains("credential store")
    );
}

#[test]
fn a_missing_relative_path_is_allowed_through_the_default_home() {
    let relative = Path::new("notes-that-do-not-exist.md");
    assert_eq!(read_block_error(relative), None);
}

#[test]
fn refuses_this_forks_own_credential_stores() {
    let fx = fixture();
    for name in [
        "mcp_auth.json",
        "hub_token",
        "pairing.json",
        "honcho.json",
        "mem0.json",
        "supermemory.json",
        "openviking.json",
        "weixin/accounts/fixture.json",
    ] {
        let path = touch(&home_path(&fx.home, name)).to_path_buf();
        assert!(blocked(&fx, &path).contains("credential store"), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn refuses_a_store_whose_folder_in_the_home_links_elsewhere() {
    let fx = fixture();
    for (name, file) in [("mcp-tokens", "server.json"), ("skills", ".hub/index.json")] {
        let target = fx.outside.join(format!("{name}-target"));
        touch(&target.join(file));
        std::os::unix::fs::symlink(&target, fx.home.join(name)).expect("symlink");
        let error = blocked(&fx, &fx.home.join(name).join(file));
        assert!(error.contains("Access denied"), "{name}: {error}");
    }
}

#[test]
fn normalize_path_lexical_handles_dots_and_empty_paths() {
    assert_eq!(
        normalize_path_lexical(Path::new("a/./b/../c")),
        PathBuf::from("a/c")
    );
    assert_eq!(normalize_path_lexical(Path::new("")), PathBuf::from("."));
    assert_eq!(normalize_path_lexical(Path::new("./.")), PathBuf::from("."));
    assert_eq!(
        normalize_path_lexical(Path::new("/x/../..")),
        PathBuf::from("/")
    );
}

#[test]
fn deny_key_strips_windows_long_drive_prefix_and_folds_case_when_requested() {
    assert_eq!(
        deny_key(Path::new(r"\\?\C:\Users\Me\Auth.json"), true, true),
        r"c:\users\me\auth.json"
    );
    assert_eq!(deny_key(Path::new(r"\\?\C:"), true, true), r"\\?\c:");
    assert_eq!(
        deny_key(
            Path::new(r"\\?\UNC\localhost\C$\Users\Me\Auth.json"),
            true,
            true
        ),
        r"c:\users\me\auth.json"
    );
    assert_eq!(
        deny_key(
            Path::new(r"\\?\unc\127.0.0.1\c$\Users\Me\Auth.json"),
            true,
            true
        ),
        r"c:\users\me\auth.json"
    );
    assert_eq!(
        deny_key(
            Path::new(r"\\?\UNC\[::1]\C$\Users\Me\Auth.json"),
            true,
            true
        ),
        r"c:\users\me\auth.json"
    );
    assert_eq!(
        deny_key(Path::new(r"\\?\UNC\fileserver\share\Auth.json"), true, true),
        r"\\fileserver\share\auth.json"
    );
    assert_eq!(
        deny_key(Path::new("/tmp/Auth.json"), false, false),
        "/tmp/Auth.json"
    );
}

#[test]
fn project_env_names_fold_as_python_casefold() {
    let fx = fixture();
    for name in [".env.teﬆ", ".ENV.ﬆaging"] {
        let error = blocked(&fx, &fx.outside.join(name));
        assert!(error.contains("environment file"), "{name}: {error}");
    }
}

#[test]
fn a_directory_with_a_project_env_name_is_allowed() {
    let fx = fixture();
    let venv = fx.outside.join(".env");
    std::fs::create_dir_all(&venv).expect("venv");
    allowed(&fx, &venv);
}

fn check_in(home: &Path, path: &Path) -> Option<String> {
    read_block_error_in(path, home, cfg!(windows), FOLD_CASE)
}

#[test]
fn refuses_the_roots_and_a_siblings_stores_whilst_a_profile_is_active() {
    let fx = fixture();
    let active = fx.home.join("profiles").join("work");
    std::fs::create_dir_all(&active).expect("active profile");
    for relative in [
        "auth.json",
        "profiles/other/auth.json",
        "profiles/other/auth/tokens.json",
    ] {
        let path = touch(&home_path(&fx.home, relative)).to_path_buf();
        let error = check_in(&active, &path);
        assert!(
            error.is_some_and(|e| e.contains("credential store")),
            "{relative}"
        );
    }
    let notes = touch(&fx.home.join("profiles").join("other").join("SOUL.md")).to_path_buf();
    assert_eq!(check_in(&active, &notes), None);
}

#[test]
fn refuses_every_profiles_stores_whilst_the_root_is_active() {
    let fx = fixture();
    for relative in [
        "profiles/work/auth.json",
        "profiles/other/mcp_auth.json",
        "profiles/other/weixin/accounts/fixture.json",
    ] {
        let path = touch(&home_path(&fx.home, relative)).to_path_buf();
        let error = check_in(&fx.home, &path);
        assert!(
            error.is_some_and(|e| e.contains("credential store")),
            "{relative}"
        );
    }
}

#[cfg(unix)]
#[test]
fn refuses_the_roots_and_a_siblings_stores_whilst_the_active_profile_folder_links_elsewhere() {
    let fx = fixture();
    let elsewhere = fx.outside.join("work");
    std::fs::create_dir_all(&elsewhere).expect("profile target");
    std::fs::create_dir_all(fx.home.join("profiles")).expect("profiles");
    let active = fx.home.join("profiles").join("work");
    std::os::unix::fs::symlink(&elsewhere, &active).expect("symlink");
    for relative in [
        "auth.json",
        "profiles/other/auth/tokens.json",
        "profiles/other/auth.json",
    ] {
        let path = touch(&home_path(&fx.home, relative)).to_path_buf();
        let error = check_in(&active, &path);
        assert!(
            error.is_some_and(|e| e.contains("credential store")),
            "{relative}"
        );
    }
}

#[test]
fn refuses_the_roots_and_a_siblings_stores_whilst_the_home_is_spelt_through_a_dot_dot() {
    let fx = fixture();
    let work = fx.home.join("profiles").join("work");
    std::fs::create_dir_all(&work).expect("work profile");
    std::fs::create_dir_all(fx.home.join("profiles").join("other")).expect("other profile");
    let spelt = work.join("..").join("other");
    for relative in [
        "auth.json",
        "profiles/work/auth.json",
        "profiles/other/auth.json",
    ] {
        let path = touch(&home_path(&fx.home, relative)).to_path_buf();
        let error = check_in(&spelt, &path);
        assert!(
            error.is_some_and(|e| e.contains("credential store")),
            "{relative}"
        );
    }
    let notes = touch(&fx.home.join("profiles").join("other").join("SOUL.md")).to_path_buf();
    assert_eq!(check_in(&spelt, &notes), None);
}

#[test]
fn refuses_every_credential_name_in_each_home_whilst_a_profile_is_active() {
    let fx = fixture();
    let active = fx.home.join("profiles").join("work");
    std::fs::create_dir_all(&active).expect("active profile");
    let homes = [&active, &fx.home, &fx.home.join("profiles").join("other")];
    let files = CREDENTIAL_FILES
        .iter()
        .map(|name| (*name, name.to_string()));
    let trees = CREDENTIAL_DIRS
        .iter()
        .map(|name| (*name, format!("{name}/tokens.json")));
    for (name, relative) in files.chain(trees) {
        for home in homes {
            let path = touch(&home_path(home, &relative)).to_path_buf();
            let error = check_in(&active, &path);
            assert!(
                error.is_some_and(|e| e.contains("credential store")),
                "{name} in {}",
                home.display()
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn refuses_dangling_protected_symlinks_and_intermediate_device_hops() {
    let fx = fixture();
    let missing_token_link = fx.outside.join("missing-token");
    std::os::unix::fs::symlink(
        fx.home.join("mcp-tokens").join("missing.json"),
        &missing_token_link,
    )
    .expect("dangling store link");
    assert!(blocked(&fx, &missing_token_link).contains("credential store"));

    let dangling_dir_link = fx.outside.join("missing-tokens-dir");
    std::os::unix::fs::symlink(fx.home.join("mcp-tokens"), &dangling_dir_link)
        .expect("dangling dir link");
    assert!(blocked(&fx, &dangling_dir_link.join("missing.json")).contains("credential store"));

    let rel_dot_link = fx.outside.join("rel-dot-auth");
    std::os::unix::fs::symlink("./../home/auth.json", &rel_dot_link).expect("rel dot link");
    assert!(blocked(&fx, &rel_dot_link).contains("credential store"));

    let stdin_link = fx.outside.join("stdin-link");
    std::os::unix::fs::symlink("/dev/stdin", &stdin_link).expect("stdin link");
    let hop_stdin = fx.outside.join("hop-stdin");
    std::os::unix::fs::symlink(&stdin_link, &hop_stdin).expect("hop stdin link");
    for candidate in [&stdin_link, &hop_stdin] {
        assert!(
            blocked(&fx, candidate).contains("device or process file"),
            "{}",
            candidate.display()
        );
    }

    let proc_link = fx.outside.join("proc-environ");
    std::os::unix::fs::symlink("/proc/self/environ", &proc_link).expect("proc link");
    assert!(blocked(&fx, &proc_link).contains("device or process file"));
}

#[cfg(unix)]
#[test]
fn symlink_loops_and_parent_escapes_from_protected_links_terminate_cleanly() {
    let fx = fixture();
    let loop_a = fx.outside.join("loop-a");
    let loop_b = fx.outside.join("loop-b");
    std::os::unix::fs::symlink(&loop_b, &loop_a).expect("loop a");
    std::os::unix::fs::symlink(&loop_a, &loop_b).expect("loop b");
    allowed(&fx, &loop_a);
    let loop_home = loop_a.join("..").join("hermes");
    assert!(!resolve_for(&loop_home, false).as_os_str().is_empty());
    let loop_guard = ReadSafetyGuard::for_home(&loop_home, false, false);
    assert!(loop_guard
        .read_block_error(&loop_home.join("auth.json"))
        .is_some());

    std::fs::create_dir_all(fx.home.join("vault")).expect("vault");
    touch(&fx.home.join("vault-notes.md"));
    let vault_link = fx.outside.join("vault-link");
    std::os::unix::fs::symlink(fx.home.join("vault"), &vault_link).expect("vault link");
    allowed(&fx, &vault_link.join("..").join("vault-notes.md"));
    allowed(&fx, &vault_link.join(".").join("..").join("vault-notes.md"));
    assert!(blocked(&fx, &vault_link.join("secret.txt")).contains("credential store"));
}

#[cfg(unix)]
#[test]
fn refuses_symlink_chains_at_and_beyond_64_hops_without_canonicalize() {
    let fx = fixture();
    let canonical_outside = std::fs::canonicalize(&fx.outside).expect("canonical outside");
    let public = touch(&fx.outside.join("public.txt")).to_path_buf();
    let auth = touch(&fx.home.join("auth.json")).to_path_buf();

    let build_chain = |prefix: &str, hops: usize, final_target: &Path| -> PathBuf {
        let mut next = final_target.to_path_buf();
        for idx in (0..hops).rev() {
            let link = fx.outside.join(format!("{prefix}-{idx}"));
            std::os::unix::fs::symlink(&next, &link).expect("chain symlink");
            next = link;
        }
        next
    };

    let within_public = build_chain("ok63", 63, &public);
    allowed(&fx, &within_public);
    let within_auth = build_chain("auth63", 63, &auth);
    assert!(blocked(&fx, &within_auth).contains("credential store"));

    let over_public = build_chain("over65", 65, &public);
    let chain = resolve_path_chain(&over_public);
    assert_eq!(chain.len(), 65);
    assert_eq!(chain.last(), Some(&canonical_outside.join("over65-64")));
    assert!(blocked(&fx, &over_public).contains("symlink resolution limit"));

    let over_mup = build_chain("mup65", 65, Path::new(r"\Device\Mup\attacker\share\file"));
    let mup_chain = resolve_path_chain(&over_mup);
    assert_eq!(
        mup_chain.last(),
        Some(&PathBuf::from(r"\Device\Mup\attacker\share\file"))
    );
    assert!(blocked(&fx, &over_mup).contains("NT or device namespace"));

    let dot_home = build_chain("dot65", 65, &fx.outside)
        .join("..")
        .join("hermes");
    assert!(!resolve_for(&dot_home, false).as_os_str().is_empty());
    let dot_guard = ReadSafetyGuard::for_home(&dot_home, false, false);
    assert!(dot_guard.read_block_error(&dot_home).is_some());
}

#[test]
fn install_homes_folds_profiles_directory_name_only_when_case_insensitive() {
    let fx = fixture();
    let root = fx.outside.join("root");
    let active = root.join("Profiles").join("work");
    std::fs::create_dir_all(&active).expect("Profiles/work");
    let root_auth = touch(&root.join("auth.json")).to_path_buf();

    let folded = read_block_error_in(&root_auth, &active, false, true);
    assert!(
        folded.is_some_and(|e| e.contains("credential store")),
        "Profiles must fold when fold_case is true"
    );
    assert_eq!(read_block_error_in(&root_auth, &active, false, false), None);
}

#[test]
fn prepared_guard_matches_resolved_directory_entries() {
    let fx = fixture();
    let canonical_home = std::fs::canonicalize(&fx.home).expect("canonical home");
    let canonical_outside = std::fs::canonicalize(&fx.outside).expect("canonical outside");
    let guard = ReadSafetyGuard::for_home(&fx.home, cfg!(windows), FOLD_CASE);
    assert!(guard.is_resolved_entry_blocked(&canonical_home.join("auth.json"), false));
    assert!(guard.is_resolved_entry_blocked(&canonical_outside.join(".env"), false));
    assert!(!guard.is_resolved_entry_blocked(&canonical_outside.join(".env"), true));
    assert!(guard.is_resolved_entry_blocked(Path::new("/dev/stdin"), false));
    assert!(guard.is_resolved_entry_blocked(Path::new(r"\\?\UNC\attacker\share\file"), false));
    assert!(!guard.is_resolved_entry_blocked(&canonical_outside.join("notes.md"), false));
    assert_eq!(
        resolve_chain_from(fx.outside.join("./auth.json"), cfg!(windows)).0,
        vec![canonical_outside.join("auth.json")]
    );
    assert_eq!(
        resolve_chain_from(
            PathBuf::from("./hermes-nonexistent-read-safety-fixture/auth.json"),
            cfg!(windows)
        )
        .0,
        vec![PathBuf::from(
            "hermes-nonexistent-read-safety-fixture/auth.json"
        )]
    );
}

struct MockInstallFs {
    chains: std::collections::HashMap<PathBuf, (Vec<PathBuf>, bool)>,
    dirs: std::collections::HashMap<PathBuf, std::io::Result<Vec<ProfileDirEntry>>>,
    is_dirs: std::collections::HashMap<PathBuf, std::io::Result<bool>>,
    resolve_probes: Vec<PathBuf>,
    read_dir_probes: Vec<PathBuf>,
    is_dir_probes: Vec<PathBuf>,
}

impl MockInstallFs {
    fn new() -> Self {
        Self {
            chains: std::collections::HashMap::new(),
            dirs: std::collections::HashMap::new(),
            is_dirs: std::collections::HashMap::new(),
            resolve_probes: Vec::new(),
            read_dir_probes: Vec::new(),
            is_dir_probes: Vec::new(),
        }
    }
}

impl InstallFs for MockInstallFs {
    fn resolve_chain(&mut self, path: &Path, windows: bool) -> (Vec<PathBuf>, bool) {
        self.resolve_probes.push(path.to_path_buf());
        self.chains
            .get(path)
            .cloned()
            .unwrap_or_else(|| resolve_path_chain_for(path, windows))
    }

    fn read_dir(&mut self, dir: &Path) -> std::io::Result<Vec<ProfileDirEntry>> {
        self.read_dir_probes.push(dir.to_path_buf());
        match self.dirs.remove(dir) {
            Some(Ok(entries)) => Ok(entries),
            Some(Err(err)) => Err(err),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "not mocked",
            )),
        }
    }

    fn is_dir(&mut self, path: &Path) -> std::io::Result<bool> {
        self.is_dir_probes.push(path.to_path_buf());
        match self.is_dirs.remove(path) {
            Some(Ok(v)) => Ok(v),
            Some(Err(err)) => Err(err),
            None => Ok(false),
        }
    }
}

#[test]
fn install_homes_skips_remote_unc_and_hop_limited_profiles_without_probing() {
    let unc_home = Path::new(r"\\attacker\share\.hermes");
    let mut mock_unc_home = MockInstallFs::new();
    let unc_guard = ReadSafetyGuard::for_home_with(unc_home, true, true, &mut mock_unc_home);
    assert!(mock_unc_home.resolve_probes.is_empty());
    assert!(mock_unc_home.read_dir_probes.is_empty());
    assert!(mock_unc_home.is_dir_probes.is_empty());
    assert!(unc_guard
        .read_block_error(Path::new(r"\\attacker\share\.hermes\auth.json"))
        .is_some());

    let fx = fixture();
    let profiles_dir = fx.home.join("profiles");
    let mut mock_unc_profiles = MockInstallFs::new();
    mock_unc_profiles.chains.insert(
        profiles_dir.clone(),
        (
            vec![
                profiles_dir.clone(),
                PathBuf::from(r"\\attacker\share\profiles"),
            ],
            false,
        ),
    );
    let _ = ReadSafetyGuard::for_home_with(&fx.home, true, true, &mut mock_unc_profiles);
    assert!(mock_unc_profiles.read_dir_probes.is_empty());
    assert!(mock_unc_profiles.is_dir_probes.is_empty());

    let mut mock_hop_profiles = MockInstallFs::new();
    mock_hop_profiles
        .chains
        .insert(profiles_dir.clone(), (vec![profiles_dir.clone()], true));
    let hop_guard =
        ReadSafetyGuard::for_home_with(&fx.home, cfg!(windows), FOLD_CASE, &mut mock_hop_profiles);
    assert!(mock_hop_profiles.read_dir_probes.is_empty());
    assert!(mock_hop_profiles.is_dir_probes.is_empty());
    assert!(
        hop_guard.is_resolved_entry_blocked(&profiles_dir.join("work").join("auth.json"), false)
    );
}

#[test]
fn unreadable_profile_errors_fail_closed_deterministically() {
    let win_roots = vec![r"c:\win-root\profiles".to_string()];
    for rel in [
        r"c:\win-root\profiles\sibling\auth.json",
        r"c:\win-root\profiles\sibling\mcp_auth.json",
        r"c:\win-root\profiles\sibling\auth\tokens.json",
        r"c:\win-root\profiles\sibling\weixin\accounts\bot.json",
    ] {
        assert!(
            is_under_unreadable_profile_root(rel, &win_roots, true),
            "{rel} must match unreadable Windows profile root"
        );
    }
    for allowed in [
        r"c:\win-root\profiles\sibling\notes.txt",
        r"c:\win-root\profiles\sibling\auth-notes.md",
        r"c:\win-root\profiles\sibling",
        r"c:\win-root\profiles\\auth.json",
        r"c:\win-root\profiles-other\auth.json",
    ] {
        assert!(
            !is_under_unreadable_profile_root(allowed, &win_roots, true),
            "{allowed} must stay allowed"
        );
    }

    let fx = fixture();
    let profiles = fx.home.join("profiles");
    let child_entry = profiles.join("child");
    let cases = [
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "read_dir denied",
        )),
        Ok(vec![Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "entry iter err",
        ))]),
        Ok(vec![Ok((
            child_entry.clone(),
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "lstat err",
            )),
        ))]),
        Ok(vec![Ok((child_entry.clone(), Ok(ProfileEntryKind::Dir)))]),
    ];
    for dir_result in cases {
        let is_dir_err = dir_result.as_ref().is_ok_and(|entries| {
            entries.len() == 1 && entries[0].as_ref().is_ok_and(|(_, k)| k.is_ok())
        });
        let mut fs = MockInstallFs::new();
        fs.chains
            .insert(profiles.clone(), (vec![profiles.clone()], false));
        fs.dirs.insert(profiles.clone(), dir_result);
        if is_dir_err {
            fs.chains
                .insert(child_entry.clone(), (vec![child_entry.clone()], false));
            fs.is_dirs.insert(
                child_entry.clone(),
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "stat err",
                )),
            );
        }
        let guard = ReadSafetyGuard::for_home_with(&fx.home, cfg!(windows), FOLD_CASE, &mut fs);
        for rel in [
            "sibling/auth.json",
            "sibling/mcp_auth.json",
            "sibling/auth/tokens.json",
        ] {
            let err = guard
                .read_block_error(&home_path(&profiles, rel))
                .expect("unexpected enumeration failure must fail closed");
            assert!(err.contains("credential store"), "{rel}: {err}");
        }
        assert_eq!(
            guard.read_block_error(&profiles.join("sibling").join("notes.txt")),
            None
        );
    }

    let mut not_dir_fs = MockInstallFs::new();
    not_dir_fs
        .chains
        .insert(profiles.clone(), (vec![profiles.clone()], false));
    not_dir_fs.dirs.insert(
        profiles.clone(),
        Err(std::io::Error::new(
            std::io::ErrorKind::NotADirectory,
            "regular file",
        )),
    );
    let not_dir_guard =
        ReadSafetyGuard::for_home_with(&fx.home, cfg!(windows), FOLD_CASE, &mut not_dir_fs);
    assert_eq!(
        not_dir_guard.read_block_error(&profiles.join("sibling").join("auth.json")),
        None
    );
}

#[cfg(unix)]
struct SpyInstallFs {
    real: RealInstallFs,
    probed_read_dir: Vec<PathBuf>,
    probed_is_dir: Vec<PathBuf>,
}

#[cfg(unix)]
impl InstallFs for SpyInstallFs {
    fn resolve_chain(&mut self, path: &Path, windows: bool) -> (Vec<PathBuf>, bool) {
        self.real.resolve_chain(path, windows)
    }

    fn read_dir(&mut self, dir: &Path) -> std::io::Result<Vec<ProfileDirEntry>> {
        self.probed_read_dir.push(dir.to_path_buf());
        self.real.read_dir(dir)
    }

    fn is_dir(&mut self, path: &Path) -> std::io::Result<bool> {
        self.probed_is_dir.push(path.to_path_buf());
        self.real.is_dir(path)
    }
}

#[cfg(unix)]
#[test]
fn install_homes_never_probes_unc_or_nt_profiles_on_real_filesystem() {
    let fx = fixture();
    let link_root = fx.outside.join("unc-profiles-root");
    std::fs::create_dir_all(&link_root).expect("link_root");
    std::os::unix::fs::symlink(r"\\attacker\share\profiles", link_root.join("profiles"))
        .expect("profiles symlink");
    let mut spy_root = SpyInstallFs {
        real: RealInstallFs,
        probed_read_dir: Vec::new(),
        probed_is_dir: Vec::new(),
    };
    let _ = ReadSafetyGuard::for_home_with(&link_root, true, true, &mut spy_root);
    assert!(spy_root.probed_read_dir.is_empty());
    assert!(spy_root.probed_is_dir.is_empty());

    let profiles = fx.home.join("profiles");
    let good = profiles.join("good");
    touch(&good.join("auth.json"));
    touch(&profiles.join("README.md"));
    let notes = touch(&fx.outside.join("notes.txt")).to_path_buf();
    std::os::unix::fs::symlink(&notes, profiles.join("file-link")).expect("file symlink");
    std::os::unix::fs::symlink(fx.outside.join("missing-dir"), profiles.join("dangling"))
        .expect("dangling symlink");
    std::os::unix::fs::symlink(r"\\attacker\share\evil", profiles.join("evil-unc"))
        .expect("unc symlink");
    std::os::unix::fs::symlink(r"\??\C:\evil", profiles.join("evil-nt")).expect("nt symlink");
    std::os::unix::fs::symlink(
        r"\Device\Mup\attacker\share\evil",
        profiles.join("evil-mup"),
    )
    .expect("mup symlink");

    let mut spy = SpyInstallFs {
        real: RealInstallFs,
        probed_read_dir: Vec::new(),
        probed_is_dir: Vec::new(),
    };
    let guard = ReadSafetyGuard::for_home_with(&fx.home, true, true, &mut spy);
    let canonical_profiles = std::fs::canonicalize(&profiles).expect("canonical profiles");
    assert_eq!(spy.probed_read_dir, vec![canonical_profiles]);
    for probed in &spy.probed_is_dir {
        let text = probed.to_string_lossy();
        assert!(!text.contains("attacker"), "probed remote UNC: {text}");
        assert!(!text.contains(r"\??\"), "probed NT prefix: {text}");
        assert!(!text.contains("Mup"), "probed MUP prefix: {text}");
        assert!(!text.ends_with("README.md"), "probed regular file: {text}");
    }
    assert!(guard
        .read_block_error(&good.join("auth.json"))
        .is_some_and(|e| e.contains("credential store")));
    for evil in ["evil-unc", "evil-nt", "evil-mup"] {
        assert!(guard
            .read_block_error(&profiles.join(evil).join("auth.json"))
            .is_some_and(|e| e.contains("NT or device namespace")));
    }
}

#[cfg(unix)]
#[test]
fn chmod_execute_only_and_unlistable_profiles_still_protect_sibling_credentials() {
    use std::os::unix::fs::PermissionsExt;

    let fx = fixture();
    let profiles = fx.home.join("profiles");
    let active = profiles.join("active");
    let sibling = profiles.join("sibling");
    let nested_sibling = profiles.join("nested-sibling");
    let linked_target = fx.outside.join("linked-profile");
    let unrelated = fx.outside.join("unrelated");
    let sibling_vault_target = fx.outside.join("sibling-vault-target");
    let sibling_platforms_target = fx.outside.join("sibling-platforms-target");
    let sibling_notes_target = fx.outside.join("sibling-notes-target");
    std::fs::create_dir_all(&active).expect("active");
    std::fs::create_dir_all(&nested_sibling).expect("nested-sibling");
    for rel in [
        "auth.json",
        "mcp_auth.json",
        "hub_token",
        "vault/secret.txt",
        "auth/tokens.json",
        "notes.txt",
    ] {
        touch(&sibling.join(rel));
        touch(&linked_target.join(rel));
    }
    touch(&unrelated.join("public.txt"));
    touch(&unrelated.join("auth.json"));
    touch(&sibling_vault_target.join("secret.txt"));
    touch(&sibling_platforms_target.join("pairing/secret.txt"));
    touch(&sibling_platforms_target.join("notes.txt"));
    touch(&sibling_notes_target.join("ok.txt"));
    std::os::unix::fs::symlink(&linked_target, profiles.join("sym-sibling")).expect("sym-sibling");
    std::os::unix::fs::symlink(&sibling_vault_target, nested_sibling.join("vault"))
        .expect("vault link");
    std::os::unix::fs::symlink(&sibling_platforms_target, nested_sibling.join("platforms"))
        .expect("platforms link");
    std::os::unix::fs::symlink(&sibling_notes_target, nested_sibling.join("notes-link"))
        .expect("notes link");
    std::os::unix::fs::symlink(r"\??\C:\bad", profiles.join("nt-sibling")).expect("nt-sibling");
    let mut hop = linked_target.clone();
    for idx in 0..65 {
        let next = fx.outside.join(format!("prof-hop-{idx}"));
        std::os::unix::fs::symlink(&hop, &next).expect("hop");
        hop = next;
    }
    std::os::unix::fs::symlink(&hop, profiles.join("hop-sibling")).expect("hop-sibling");

    std::fs::set_permissions(&profiles, std::fs::Permissions::from_mode(0o111))
        .expect("chmod 0111");
    let execute_only_enforced = std::fs::read_dir(&profiles).is_err();
    let guard_0111 = ReadSafetyGuard::for_home(&active, false, false);

    std::fs::set_permissions(&profiles, std::fs::Permissions::from_mode(0o444))
        .expect("chmod 0444");
    let guard_0444 = ReadSafetyGuard::for_home(&active, false, false);

    std::fs::set_permissions(&profiles, std::fs::Permissions::from_mode(0o755)).expect("restore");
    if !execute_only_enforced {
        return;
    }

    let canonical_profiles = std::fs::canonicalize(&profiles).expect("canonical profiles");
    for guard in [&guard_0111, &guard_0444] {
        for base in ["sibling", "sym-sibling"] {
            for rel in ["auth.json", "mcp_auth.json", "auth/tokens.json"] {
                let err = guard
                    .read_block_error(&profiles.join(base).join(rel))
                    .unwrap_or_else(|| panic!("{base}/{rel} must be denied"));
                assert!(err.contains("credential store"), "{base}/{rel}: {err}");
            }
            assert_eq!(
                guard.read_block_error(&profiles.join(base).join("notes.txt")),
                None
            );
        }
        for rel in [
            "auth.json",
            "mcp_auth.json",
            "hub_token",
            "vault/secret.txt",
            "auth/tokens.json",
        ] {
            for escaped in [
                profiles.join("sym-sibling/../linked-profile").join(rel),
                profiles.join("sym-sibling/./../linked-profile").join(rel),
            ] {
                let err = guard
                    .read_block_error(&escaped)
                    .unwrap_or_else(|| panic!("{} must be denied", escaped.display()));
                assert!(
                    err.contains("credential store"),
                    "{}: {err}",
                    escaped.display()
                );
            }
        }
        for allowed in [
            profiles.join("sym-sibling/../linked-profile/notes.txt"),
            profiles.join("sym-sibling/../unrelated/public.txt"),
            profiles.join("sym-sibling/../unrelated/auth.json"),
            nested_sibling.join("platforms/../sibling-platforms-target/notes.txt"),
            nested_sibling.join("notes-link/../sibling-notes-target/ok.txt"),
            nested_sibling.join("vault/../unrelated/public.txt"),
        ] {
            assert_eq!(
                guard.read_block_error(&allowed),
                None,
                "{} must stay readable",
                allowed.display()
            );
        }
        for escaped_nested in [
            nested_sibling.join("vault/../sibling-vault-target/secret.txt"),
            nested_sibling.join("platforms/../sibling-platforms-target/pairing/secret.txt"),
        ] {
            let err = guard
                .read_block_error(&escaped_nested)
                .unwrap_or_else(|| panic!("{} must be denied", escaped_nested.display()));
            assert!(err.contains("credential store"), "{err}");
        }
        assert!(guard
            .read_block_error(&profiles.join("nt-sibling/../public.txt"))
            .is_some_and(|e| e.contains("NT or device namespace")));
        assert!(guard
            .read_block_error(&profiles.join("hop-sibling/../linked-profile/auth.json"))
            .is_some_and(|e| e.contains("symlink resolution limit")));
        let (dir_err, _, empty_bases) = guard.check_read_dir(&profiles.join("sym-sibling/vault"));
        assert!(dir_err.is_some_and(|e| e.contains("credential store")));
        assert!(empty_bases.is_empty());
        let (sym_dir_err, _, sym_bases) = guard.check_read_dir(&profiles.join("sym-sibling/."));
        assert_eq!(sym_dir_err, None);
        let canonical_linked = std::fs::canonicalize(&linked_target).expect("canonical linked");
        assert!(guard.is_resolved_entry_blocked_with(
            &canonical_linked.join("mcp_auth.json"),
            false,
            &sym_bases
        ));
        assert!(guard.is_resolved_entry_blocked_with(
            &canonical_linked.join("vault"),
            true,
            &sym_bases
        ));
        assert!(!guard.is_resolved_entry_blocked_with(
            &canonical_linked.join("notes.txt"),
            false,
            &sym_bases
        ));
        assert!(guard
            .read_block_error(&profiles.join("nt-sibling/auth.json"))
            .is_some_and(|e| e.contains("NT or device namespace")));
        assert!(guard
            .read_block_error(&profiles.join("hop-sibling/auth.json"))
            .is_some_and(|e| e.contains("symlink resolution limit")));
        assert!(
            guard.is_resolved_entry_blocked(&canonical_profiles.join("sibling/auth.json"), false)
        );
        assert!(
            !guard.is_resolved_entry_blocked(&canonical_profiles.join("sibling/notes.txt"), false)
        );
        assert!(!guard.is_resolved_entry_blocked(&canonical_profiles.join("sibling"), true));
    }
}
