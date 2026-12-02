//! One test for each class of path upstream's `get_read_block_error` refuses.

use super::*;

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

#[test]
fn refuses_nt_namespace_prefixes_and_keeps_the_local_long_form() {
    let fx = fixture();
    for raw in [
        r"\??\C:\notes.md",
        r"\\.\PhysicalDrive0",
        "//./pipe/fixture",
        r"\\?\UNC\fixture-host\share\notes.md",
        r"\\?\unc\fixture-host\share\notes.md",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\notes.md",
    ] {
        let error = blocked(&fx, Path::new(raw));
        assert!(error.contains("NT or device namespace"), "{raw}: {error}");
    }
    allowed(&fx, Path::new(r"\\?\C:\fixture\notes.md"));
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
fn reads_a_loopback_admin_share_as_its_drive_path() {
    for (raw, expected) in [
        (
            r"\\localhost\C$\Users\me\auth.json",
            r"C:\Users\me\auth.json",
        ),
        (
            r"\\127.0.0.1\c$\Users\me\auth.json",
            r"c:\Users\me\auth.json",
        ),
        ("//[::1]/D$/me/auth.json", r"D:\me\auth.json"),
    ] {
        let local = local_drive_spelling(raw, true);
        assert_eq!(local, PathBuf::from(expected), "{raw}");
    }
    assert_eq!(
        local_drive_spelling(r"\\localhost\C$", true),
        PathBuf::from(r"C:\")
    );
    for raw in [
        r"\\fileserver\C$\notes.md",
        r"\\localhost\share\notes.md",
        r"\\localhost\1$\notes.md",
    ] {
        assert_eq!(local_drive_spelling(raw, true), PathBuf::from(raw), "{raw}");
    }
    let raw = r"\\localhost\C$\notes.md";
    assert_eq!(local_drive_spelling(raw, false), PathBuf::from(raw));
}

#[cfg(windows)]
#[test]
fn refuses_a_credential_store_named_through_a_loopback_admin_share() {
    let fx = fixture();
    let auth = touch(&fx.home.join("auth.json")).to_path_buf();
    let plain = std::fs::canonicalize(&auth).expect("canonical");
    let plain = plain.to_string_lossy();
    let plain = plain.strip_prefix(r"\\?\").unwrap_or(&plain);
    let (drive, rest) = plain.split_once(':').expect("drive path");
    let share = format!(r"\\localhost\{drive}${rest}");
    assert!(blocked(&fx, Path::new(&share)).contains("credential store"));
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
fn refuses_every_long_path_prefix_but_a_drive() {
    let fx = fixture();
    for raw in [
        r"\\?\GLOBAL\UNC\fixture-host\share\notes.md",
        r"\\?\global\unc\fixture-host\share\notes.md",
        r"\\?\PIPE\fixture",
        r"\\?\Volume{00000000-0000-0000-0000-000000000000}\notes.md",
        "//?/GLOBAL/UNC/fixture-host/share/notes.md",
    ] {
        let error = blocked(&fx, Path::new(raw));
        assert!(error.contains("NT or device namespace"), "{raw}: {error}");
    }
    allowed(&fx, Path::new(r"\\?\c:\fixture\notes.md"));
}

#[test]
fn reads_an_admin_share_on_this_computers_full_name_as_its_drive_path() {
    let _lock = crate::managed_gateway::test_lock::lock();
    let previous = std::env::var_os("COMPUTERNAME");
    std::env::set_var("COMPUTERNAME", "FIXTURE-PC");
    let full = local_drive_spelling(r"\\fixture-pc.corp.example\C$\me\auth.json", true);
    let other = local_drive_spelling(r"\\fixture-pc2.corp.example\C$\me\auth.json", true);
    match previous {
        Some(name) => std::env::set_var("COMPUTERNAME", name),
        None => std::env::remove_var("COMPUTERNAME"),
    }
    assert_eq!(full, PathBuf::from(r"C:\me\auth.json"));
    assert_eq!(
        other,
        PathBuf::from(r"\\fixture-pc2.corp.example\C$\me\auth.json")
    );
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
        deny_key(Path::new(r"\\?\C:\Users\Me\Auth.json"), true),
        r"c:\users\me\auth.json"
    );
    assert_eq!(
        deny_key(Path::new("/tmp/Auth.json"), false),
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

    std::fs::create_dir_all(fx.home.join("vault")).expect("vault");
    touch(&fx.home.join("vault-notes.md"));
    let vault_link = fx.outside.join("vault-link");
    std::os::unix::fs::symlink(fx.home.join("vault"), &vault_link).expect("vault link");
    allowed(&fx, &vault_link.join("..").join("vault-notes.md"));
    allowed(&fx, &vault_link.join(".").join("..").join("vault-notes.md"));
    assert!(blocked(&fx, &vault_link.join("secret.txt")).contains("credential store"));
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
    let guard = ReadSafetyGuard::for_home(&fx.home, cfg!(windows), FOLD_CASE);
    assert!(guard.is_resolved_entry_blocked(&fx.home.join("auth.json"), false));
    assert!(guard.is_resolved_entry_blocked(&fx.outside.join(".env"), false));
    assert!(!guard.is_resolved_entry_blocked(&fx.outside.join(".env"), true));
    assert!(guard.is_resolved_entry_blocked(Path::new("/dev/stdin"), false));
    assert!(!guard.is_resolved_entry_blocked(&fx.outside.join("notes.md"), false));
    assert_eq!(
        resolve_chain_from(PathBuf::from("./auth.json")),
        vec![PathBuf::from("auth.json")]
    );
}
