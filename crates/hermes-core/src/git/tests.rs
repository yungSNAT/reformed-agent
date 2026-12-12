use super::*;

#[test]
fn only_git_2_39_1_or_later_gets_the_older_git_fallback() {
    for (version, expected) in [
        ("git version 2.39.1\n", true),
        ("git version 2.39.3 (Apple Git-146)\n", true),
        ("git version 2.40.0.rc0\n", true),
        ("git version 2.43.0.windows.1\n", true),
        ("git version 2.44.1\n", true),
        ("git version 3.0.0\n", true),
        ("git version 2.39.0\n", false),
        ("git version 2.39.0.56.g57e2c6ebbe\n", false),
        ("git version 2.34.1\n", false),
        ("git version 2.30.9\n", false),
        ("git version 2.39\n", false),
        ("git version unknown\n", false),
        ("2.44.1\n", false),
        ("", false),
    ] {
        assert_eq!(is_git_2_39_1_or_later(version), expected, "{version:?}");
    }
}

#[test]
fn git_config_booleans_follow_git_spelling_and_integer_rules() {
    for (value, expected) in [
        (None, Some(true)),
        (Some(&b"On"[..]), Some(true)),
        (Some(&b"YeS"[..]), Some(true)),
        (Some(&b"FALSE"[..]), Some(false)),
        (Some(&b""[..]), Some(false)),
        (Some(&b"0"[..]), Some(false)),
        (Some(&b"-22"[..]), Some(true)),
        (Some(&b"enabled"[..]), None),
        (Some(&b"\xff"[..]), None),
    ] {
        assert_eq!(parse_git_bool(value), expected, "{value:?}");
    }
}

#[test]
fn git_path_patterns_handle_ranges_negation_and_escaped_literals() {
    let cases: &[(&[u8], &[u8], bool, bool)] = &[
        (br"[A-Z][0-9]?", b"a3z", true, true),
        (br"[A-Z][0-9]?", b"a3z", false, false),
        (br"[^0-9]*", b"a13", false, true),
        (br"[!0-9]*", b"9ab", false, false),
        (br"[a\-c]", b"-", false, true),
        (br"[\]-\_]", b"_", false, true),
        (br"[[:lower:]]", b"A", true, true),
        (br"[[:lower:]]", b"A", false, false),
        (br"[[:unknown:]]", b"a", false, false),
        (br"[a-", b"a", false, false),
        (br"[a-c]", b"d", false, false),
        (br"ab\*", b"ab*", false, true),
        (br"ab\", b"ab", false, false),
        (br"a**c", b"ac", false, true),
    ];
    for &(pattern, text, ignore_case, expected) in cases {
        assert_eq!(
            wildmatch_segment(pattern, text, ignore_case),
            expected,
            "pattern {pattern:?}, input {text:?}, ignore_case={ignore_case}",
        );
    }
}

#[test]
fn git_metadata_paths_require_regular_nonempty_records() {
    let root = tempfile::tempdir().unwrap();
    let marker = root.path().join(".git");
    let common = root.path().join("commondir");
    let head = root.path().join("HEAD");

    std::fs::create_dir(&marker).unwrap();
    std::fs::create_dir(&common).unwrap();
    std::fs::create_dir(&head).unwrap();
    assert_eq!(read_gitfile(&marker), None);
    assert_eq!(resolve_commondir(root.path()), None);
    assert_eq!(parse_head_branch(&head), None);
    assert!(!is_valid_head(&head));

    std::fs::remove_dir(&marker).unwrap();
    std::fs::remove_dir(&common).unwrap();
    std::fs::remove_dir(&head).unwrap();
    std::fs::write(&marker, b"gitdir: \r\n").unwrap();
    std::fs::write(&common, b"\n").unwrap();
    assert_eq!(read_gitfile(&marker), None);
    assert_eq!(resolve_commondir(root.path()), None);

    std::fs::write(&head, b"ref:\t refs/heads/fixture\r\n").unwrap();
    assert_eq!(
        parse_head_branch(&head).as_deref(),
        Some(b"fixture".as_slice())
    );
    assert!(is_valid_head(&head));
}

#[test]
fn lexical_paths_resolve_components_without_losing_parent_paths() {
    assert_eq!(lexical_normalize(Path::new("./one/..")), PathBuf::from("."));
    assert_eq!(
        lexical_normalize(Path::new("../one/../two")),
        PathBuf::from("../two")
    );
    assert_eq!(
        lexical_normalize(Path::new("/../repo")),
        PathBuf::from("/repo")
    );
    assert_eq!(lexical_parent(Path::new("config")), PathBuf::new());
}

#[cfg(unix)]
#[test]
fn a_dangling_git_link_does_not_hide_a_bare_repository() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("bare");
    let nested = repo.join("nested");
    std::fs::create_dir_all(repo.join("objects")).unwrap();
    std::fs::create_dir(repo.join("refs")).unwrap();
    std::fs::write(repo.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir(&nested).unwrap();
    symlink("missing", repo.join(".git")).unwrap();
    symlink("missing", nested.join(".git")).unwrap();

    let dirs = find_git_dirs(&nested).unwrap().unwrap();
    let repo = std::fs::canonicalize(repo).unwrap();
    assert_eq!(dirs.git_dir, repo);
    assert_eq!(dirs.common_dir, repo);
}

#[cfg(unix)]
#[test]
fn an_unresolvable_common_directory_is_rejected() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    symlink("commondir", root.path().join("commondir")).unwrap();
    assert_eq!(resolve_commondir(root.path()), None);
}

/// A `git` that never answers `git version` must not hold up the caller.
#[cfg(unix)]
#[test]
fn a_stalled_git_version_probe_gives_no_guard_in_bounded_time() {
    let dir = tempfile::tempdir().unwrap();
    let git = dir.path().join("git");
    write_script(&git, "#!/bin/sh\nexec sleep 60\n");
    let started = Instant::now();
    assert_eq!(probe_lazy_fetch_guard(git.as_os_str()), None);
    assert!(started.elapsed() < 2 * GIT_SNAPSHOT_TIMEOUT + Duration::from_secs(5));
}

/// A process git leaves running can hold the output open after git exits.
#[cfg(unix)]
#[test]
fn output_held_open_after_exit_is_given_up_on() {
    let started = Instant::now();
    let output = output_within_timeout(
        Command::new("sh").args(["-c", "sleep 30 & exit 0"]),
        GIT_SNAPSHOT_TIMEOUT,
    );
    assert!(output.is_none());
    assert!(started.elapsed() < GIT_SNAPSHOT_TIMEOUT + Duration::from_secs(5));
}

/// A user name no machine has, so a lookup cannot find a home for it.
const USER: &str = "r2058-croft";

fn isolated_git_cmd() -> Command {
    #[cfg(windows)]
    const NULL_CONFIG: &str = "NUL";
    #[cfg(not(windows))]
    const NULL_CONFIG: &str = "/dev/null";
    let mut cmd = Command::new("git");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", NULL_CONFIG)
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn git(repo: &Path, args: &[&str]) {
    let output = isolated_git_cmd()
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

/// A new repository at `repo` that gets a command before any change.
fn new_repo(repo: &Path) {
    std::fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-q"]);
    assert!(workspace_git(repo, LazyFetchGuard::NoPromisorRemote).is_some());
}

/// Git expands a path that begins `~name` through `getpwnam`, which can
/// ask a directory service for the name the repository chose.
#[test]
fn a_user_name_in_the_repository_config_gets_no_command() {
    for (key, value) in [
        ("core.excludesFile".to_string(), format!("~{USER}/x")),
        (
            "core.hooksPath".to_string(),
            format!(":(optional)~{USER}/x"),
        ),
        ("mailmap.file".to_string(), format!("~{USER}")),
        ("include.path".to_string(), format!("~{USER}/x")),
        (format!("includeIf.gitdir:~{USER}/.path"), "x".to_string()),
        (format!("includeIf.gitdir/i:~{USER}/.path"), "x".to_string()),
        // Git tests the condition before it looks at the variable.
        (format!("includeIf.gitdir:~{USER}/.note"), "x".to_string()),
        (format!("includeIf.gitdir/i:~{USER}/.note"), "x".to_string()),
        (format!("includeIf.worktree:~{USER}/.path"), "x".to_string()),
        (
            format!("includeIf.worktree/i:~{USER}/.note"),
            "x".to_string(),
        ),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        new_repo(&repo);
        git(&repo, &["config", &key, &value]);
        assert!(
            workspace_git(&repo, LazyFetchGuard::NoPromisorRemote).is_none(),
            "{key} = {value}"
        );
    }
}

#[test]
fn the_home_directory_is_not_a_user_name() {
    for value in ["~/x", "~"] {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        new_repo(&repo);
        git(&repo, &["config", "core.excludesFile", value]);
        assert!(
            workspace_git(&repo, LazyFetchGuard::NoPromisorRemote).is_some(),
            "{value}"
        );
    }
}

/// Git reports a value from an included file under the scope of the
/// file that includes it.
#[test]
fn a_user_name_in_an_included_file_gets_no_command() {
    for (included, kept) in [
        (format!("[core]\n\texcludesFile = ~{USER}/x\n"), false),
        ("[core]\n\texcludesFile = ~/x\n".to_string(), true),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        new_repo(&repo);
        std::fs::write(repo.join("shared.config"), &included).unwrap();
        // Relative to the directory of the file that includes it, `.git`.
        git(&repo, &["config", "include.path", "../shared.config"]);
        assert_eq!(
            workspace_git(&repo, LazyFetchGuard::NoPromisorRemote).is_some(),
            kept,
            "{included}"
        );
    }
}

/// A linked worktree reads the main repository's config.
#[test]
fn a_user_name_in_a_linked_worktree_s_config_gets_no_command() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    new_repo(&repo);
    git(
        &repo,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    let linked = tmp.path().join("linked");
    git(&repo, &["worktree", "add", "-q", linked.to_str().unwrap()]);
    assert!(workspace_git(&linked, LazyFetchGuard::NoPromisorRemote).is_some());
    git(
        &repo,
        &["config", "core.excludesFile", &format!("~{USER}/x")],
    );
    assert!(workspace_git(&linked, LazyFetchGuard::NoPromisorRemote).is_none());
}

/// With `extensions.worktreeConfig`, each worktree has a config of its
/// own, which git lists under the `worktree` scope.
#[test]
fn a_user_name_in_a_worktree_s_own_config_gets_no_command() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    new_repo(&repo);
    git(
        &repo,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    git(&repo, &["config", "extensions.worktreeConfig", "true"]);
    let linked = tmp.path().join("linked");
    git(&repo, &["worktree", "add", "-q", linked.to_str().unwrap()]);
    git(
        &linked,
        &[
            "config",
            "--worktree",
            "core.excludesFile",
            &format!("~{USER}/x"),
        ],
    );
    assert!(workspace_git(&linked, LazyFetchGuard::NoPromisorRemote).is_none());
    assert!(workspace_git(&repo, LazyFetchGuard::NoPromisorRemote).is_some());
}

/// Writes an executable script through a child `sh`, so this process never
/// holds a write handle to it. A handle held here is copied into any child
/// another test thread forks meanwhile, and running the script whilst that
/// copy is open fails with ETXTBSY ('Text file busy').
#[cfg(unix)]
fn write_script(path: &Path, body: &str) {
    use std::io::Write;
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg(r#"cat > "$1" && chmod 755 "$1""#)
        .arg("sh")
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}

/// A `git` that records each call's arguments and runs the real one.
#[cfg(unix)]
fn recording_git(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let log = dir.join("calls.log");
    let spy = dir.join("git");
    write_script(
        &spy,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec git \"$@\"\n",
            log.display()
        ),
    );
    (spy, log)
}

/// The repository's own config, and the files it includes, are read
/// without git following an include, so git never expands a `~name`
/// include path or condition the repository chose.
#[cfg(unix)]
#[test]
fn git_does_not_follow_the_repository_s_includes_before_they_are_checked() {
    for (key, value) in [
        ("include.path".to_string(), format!("~{USER}/x")),
        (format!("includeIf.gitdir:~{USER}/.path"), "x".to_string()),
        // Reached through a plain include of a file that names the user.
        ("include.path".to_string(), "../shared.config".to_string()),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        new_repo(&repo);
        std::fs::write(
            repo.join("shared.config"),
            format!("[include]\n\tpath = ~{USER}/y\n"),
        )
        .unwrap();
        git(&repo, &["config", &key, &value]);
        let (spy, log) = recording_git(tmp.path());

        let command = workspace_git_with(spy.as_os_str(), &repo, LazyFetchGuard::NoPromisorRemote);

        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        assert!(command.is_none(), "{key} = {value}");
        assert!(
            !calls.lines().any(|call| call.contains("--includes")),
            "{key} = {value}: git followed the includes: {calls}"
        );
    }
}

/// A clean repository's includes, relative and nested, are checked and
/// the command is still given.
#[cfg(unix)]
#[test]
fn a_repository_with_clean_includes_still_gets_a_command() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    new_repo(&repo);
    std::fs::write(repo.join("a.config"), "[include]\n\tpath = b.config\n").unwrap();
    std::fs::write(repo.join("b.config"), "[core]\n\texcludesFile = ~/x\n").unwrap();
    git(&repo, &["config", "include.path", "../a.config"]);
    let nested = repo.join("src");
    std::fs::create_dir_all(&nested).unwrap();

    assert!(workspace_git(&nested, LazyFetchGuard::NoPromisorRemote).is_some());
}

/// Each included file is listed once, however often it is included, so
/// a repository cannot multiply the listings.
#[cfg(unix)]
#[test]
fn an_include_named_many_times_is_listed_once() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    new_repo(&repo);
    let fan = "[include]\n".to_string() + &"\tpath = next.config\n".repeat(8);
    std::fs::write(repo.join("first.config"), &fan).unwrap();
    std::fs::write(repo.join("next.config"), "[core]\n\tbare = false\n").unwrap();
    for _ in 0..8 {
        git(
            &repo,
            &["config", "--add", "include.path", "../first.config"],
        );
    }
    let (spy, log) = recording_git(tmp.path());

    let command = workspace_git_with(spy.as_os_str(), &repo, LazyFetchGuard::NoPromisorRemote);

    assert!(command.is_some());
    let calls = std::fs::read_to_string(&log).unwrap_or_default();
    let listings = calls
        .lines()
        .filter(|call| call.contains("--no-includes"))
        .count();
    assert_eq!(listings, 3, "{listings} listings: {calls}");
}

fn run_in_child_env(test_name: &str, envs: &[(&str, &std::ffi::OsStr)]) {
    let exe = std::env::current_exe().unwrap();
    let mut cmd = Command::new(exe);
    cmd.args(["--exact", test_name, "--nocapture"])
        .env("HERMES_GIT_TEST_CHILD", "1");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        cmd.env_remove(key);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let output =
        output_within_timeout(&mut cmd, Duration::from_secs(15)).expect("child test timed out");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let passed = output.status.success() && stdout.contains("1 passed");
    assert!(passed, "child test {test_name} failed:\n{stdout}");
}

#[cfg(target_os = "linux")]
fn preloaded_git(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let c_path = dir.join("pwprobe.c");
    let so_path = dir.join("libpwprobe.so");
    let pw_log = dir.join("pw.log");
    let calls_log = dir.join("calls.log");
    let spy = dir.join("git");
    std::fs::write(
            &c_path,
            r#"
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <pwd.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static void rec(const char *kind, const char *name) {
    const char *path = getenv("PWPROBE_LOG");
    if (!path || !name) return;
    int fd = open(path, O_WRONLY | O_CREAT | O_APPEND, 0600);
    if (fd >= 0) {
        write(fd, kind, strlen(kind));
        write(fd, ":", 1);
        write(fd, name, strlen(name));
        write(fd, "\n", 1);
        close(fd);
    }
}

struct passwd *getpwnam(const char *name) {
    rec("getpwnam", name);
    struct passwd *(*orig)(const char *) = dlsym(RTLD_NEXT, "getpwnam");
    return orig(name);
}

int getpwnam_r(const char *name, struct passwd *pwd, char *buf, size_t buflen, struct passwd **result) {
    rec("getpwnam_r", name);
    int (*orig)(const char *, struct passwd *, char *, size_t, struct passwd **) = dlsym(RTLD_NEXT, "getpwnam_r");
    return orig(name, pwd, buf, buflen, result);
}
"#,
        )
        .unwrap();
    let cc = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
    let compiled = Command::new(cc)
        .args(["-shared", "-fPIC", "-O2"])
        .arg(&c_path)
        .arg("-o")
        .arg(&so_path)
        .arg("-ldl")
        .output()
        .unwrap();
    assert!(compiled.status.success(), "cc failed: {compiled:?}");
    write_script(
            &spy,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nPWPROBE_LOG='{}' LD_PRELOAD='{}' exec git \"$@\"\n",
                calls_log.display(),
                pw_log.display(),
                so_path.display()
            ),
        );
    (spy, calls_log, pw_log)
}

#[cfg(target_os = "linux")]
#[test]
fn directory_include_and_git_common_dir_trigger_zero_getpwnam_lookups() {
    let tmp = tempfile::tempdir().unwrap();
    let (spy, calls_log, pw_log) = preloaded_git(tmp.path());

    // Verify instrumentation actually observes getpwnam when git expands ~USER.
    let canary = tmp.path().join("canary");
    new_repo(&canary);
    git(
        &canary,
        &["config", "core.excludesFile", &format!("~{USER}/x")],
    );
    let _ = Command::new(&spy)
        .args(["-C"])
        .arg(&canary)
        .arg("status")
        .output()
        .unwrap();
    let canary_pw = std::fs::read_to_string(&pw_log).unwrap_or_default();
    assert!(
        canary_pw.contains(USER),
        "probe missed getpwnam for {USER}: {canary_pw:?}"
    );
    std::fs::write(&pw_log, "").unwrap();
    std::fs::write(&calls_log, "").unwrap();

    // S1: include names a directory `D` holding `D/no-repository`.
    let s1_repo = tmp.path().join("s1_repo");
    new_repo(&s1_repo);
    let inc_dir = s1_repo.join("dir_inc");
    let trapped = inc_dir.join("no-repository");
    std::fs::create_dir_all(&trapped).unwrap();
    git(&trapped, &["init", "-q", "--bare"]);
    git(
        &trapped,
        &["config", "include.path", &format!("~{USER}/s1")],
    );
    git(&s1_repo, &["config", "include.path", "../dir_inc"]);
    assert!(
        workspace_git_with(spy.as_os_str(), &s1_repo, LazyFetchGuard::NoPromisorRemote).is_none()
    );
    let s1_calls = std::fs::read_to_string(&calls_log).unwrap_or_default();
    let s1_pw = std::fs::read_to_string(&pw_log).unwrap_or_default();
    assert!(!s1_calls.contains("--includes"), "{s1_calls}");
    assert!(!s1_pw.contains(USER), "S1 leaked getpwnam lookup: {s1_pw}");
}

#[cfg(target_os = "linux")]
#[test]
fn git_common_dir_triggers_zero_getpwnam_lookups() {
    if std::env::var_os("HERMES_GIT_TEST_CHILD").is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let evil_common = tmp.path().join("evil-common");
        new_repo(&evil_common);
        let _ = std::fs::rename(evil_common.join(".git"), tmp.path().join("gcd"));
        let gcd = tmp.path().join("gcd");
        git(
            &gcd,
            &[
                "--git-dir",
                gcd.to_str().unwrap(),
                "config",
                "core.excludesFile",
                &format!("~{USER}/gcd"),
            ],
        );
        run_in_child_env(
            "git::tests::git_common_dir_triggers_zero_getpwnam_lookups",
            &[("GIT_COMMON_DIR", gcd.as_os_str())],
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (spy, calls_log, pw_log) = preloaded_git(tmp.path());
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    assert!(isolated_git_cmd()
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());
    assert!(workspace_git_with(spy.as_os_str(), &repo, LazyFetchGuard::NoPromisorRemote).is_none());
    let calls = std::fs::read_to_string(&calls_log).unwrap_or_default();
    let pw = std::fs::read_to_string(&pw_log).unwrap_or_default();
    assert!(!calls.contains("--includes"), "{calls}");
    assert!(!pw.contains(USER), "S8 leaked getpwnam lookup: {pw}");

    // B5: `.git` holding only HEAD (no objects/, refs/, or commondir) still
    // resolves `GIT_COMMON_DIR` in git and must be refused without `getpwnam`.
    let min_repo = tmp.path().join("minimal_head_only");
    std::fs::create_dir_all(min_repo.join(".git")).unwrap();
    std::fs::write(min_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    assert!(
        workspace_git_with(spy.as_os_str(), &min_repo, LazyFetchGuard::NoPromisorRemote).is_none()
    );
    let calls = std::fs::read_to_string(&calls_log).unwrap_or_default();
    let pw = std::fs::read_to_string(&pw_log).unwrap_or_default();
    assert!(!calls.contains("--includes"), "{calls}");
    assert!(!pw.contains(USER), "B5 leaked getpwnam lookup: {pw}");
}

#[cfg(unix)]
#[test]
fn symlink_aliases_with_shared_include_do_not_hide_a_user_name() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    new_repo(&repo);
    let a = repo.join("a");
    let b = repo.join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let shared = repo.join("shared.conf");
    std::fs::write(&shared, "[include]\n\tpath = child.conf\n").unwrap();
    std::os::unix::fs::symlink(&shared, a.join("config")).unwrap();
    std::os::unix::fs::symlink(&shared, b.join("config")).unwrap();
    std::fs::write(
        a.join("child.conf"),
        format!("[core]\n\texcludesFile = ~{USER}/alias\n"),
    )
    .unwrap();
    std::fs::write(b.join("child.conf"), "[core]\n\tbare = false\n").unwrap();
    git(&repo, &["config", "--add", "include.path", "../a/config"]);
    git(&repo, &["config", "--add", "include.path", "../b/config"]);
    let (spy, log) = recording_git(tmp.path());
    assert!(workspace_git_with(spy.as_os_str(), &repo, LazyFetchGuard::NoPromisorRemote).is_none());
    let calls = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(!calls.contains("--includes"), "{calls}");

    // Clean counterpart keeps command and parses shared once.
    std::fs::write(a.join("child.conf"), "[core]\n\tbare = false\n").unwrap();
    std::fs::write(&log, "").unwrap();
    assert!(workspace_git_with(spy.as_os_str(), &repo, LazyFetchGuard::NoPromisorRemote).is_some());
}

#[cfg(unix)]
#[test]
fn literal_optional_prefix_in_include_path_is_not_stripped() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    new_repo(&repo);
    std::fs::write(
        repo.join(":(optional)inc"),
        format!("[core]\n\texcludesFile = ~{USER}/opt\n"),
    )
    .unwrap();
    git(&repo, &["config", "include.path", "../:(optional)inc"]);
    let (spy, log) = recording_git(tmp.path());
    assert!(workspace_git_with(spy.as_os_str(), &repo, LazyFetchGuard::NoPromisorRemote).is_none());
    assert!(!std::fs::read_to_string(&log)
        .unwrap_or_default()
        .contains("--includes"));

    std::fs::write(repo.join(":(optional)inc"), "[user]\n\tname = clean\n").unwrap();
    assert!(workspace_git_with(spy.as_os_str(), &repo, LazyFetchGuard::NoPromisorRemote).is_some());
}

#[cfg(unix)]
#[test]
fn tilde_double_slash_include_stays_under_home() {
    if std::env::var_os("HERMES_GIT_TEST_CHILD").is_none() {
        let home = tempfile::tempdir().unwrap();
        run_in_child_env(
            "git::tests::tilde_double_slash_include_stays_under_home",
            &[("HOME", home.path().as_os_str())],
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    new_repo(&repo);
    let home = std::env::home_dir().unwrap();
    let inc = home.join("inc");
    std::fs::write(&inc, format!("[core]\n\texcludesFile = ~{USER}/home\n")).unwrap();
    git(&repo, &["config", "include.path", "~//inc"]);
    let (spy, log) = recording_git(tmp.path());
    assert!(workspace_git_with(spy.as_os_str(), &repo, LazyFetchGuard::NoPromisorRemote).is_none());
    assert!(!std::fs::read_to_string(&log)
        .unwrap_or_default()
        .contains("--includes"));

    std::fs::write(&inc, "[user]\n\tname = clean\n").unwrap();
    assert!(workspace_git_with(spy.as_os_str(), &repo, LazyFetchGuard::NoPromisorRemote).is_some());
}

#[cfg(unix)]
#[test]
fn symlinked_root_and_whitespace_gitdir_and_non_utf8_paths_are_handled() {
    use std::os::unix::ffi::OsStrExt;
    // S5: root symlink to physical repo/subdir
    let tmp = tempfile::tempdir().unwrap();
    let phys = tmp.path().join("phys");
    new_repo(&phys);
    let sub = phys.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    git(
        &phys,
        &["config", "core.excludesFile", &format!("~{USER}/sym")],
    );
    let link = tmp.path().join("link_sub");
    std::os::unix::fs::symlink(&sub, &link).unwrap();
    let (spy, log) = recording_git(tmp.path());
    assert!(workspace_git_with(spy.as_os_str(), &link, LazyFetchGuard::NoPromisorRemote).is_none());
    assert!(!std::fs::read_to_string(&log)
        .unwrap_or_default()
        .contains("--includes"));

    // S6: trailing space & embedded newline in gitfile target
    for target_bytes in [&b"gd_space "[..], &b"gd\nnl"[..]] {
        let t2 = tempfile::tempdir().unwrap();
        let wt = t2.path().join("wt");
        let gd = wt.join(std::ffi::OsStr::from_bytes(target_bytes));
        std::fs::create_dir_all(gd.join("objects")).unwrap();
        std::fs::create_dir_all(gd.join("refs")).unwrap();
        std::fs::write(gd.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            gd.join("config"),
            format!("[core]\n\texcludesFile = ~{USER}/gf\n"),
        )
        .unwrap();
        let mut gf = b"gitdir: ".to_vec();
        gf.extend_from_slice(target_bytes);
        gf.push(b'\n');
        std::fs::write(wt.join(".git"), &gf).unwrap();
        let (spy2, log2) = recording_git(t2.path());
        assert!(
            workspace_git_with(spy2.as_os_str(), &wt, LazyFetchGuard::NoPromisorRemote).is_none()
        );
        assert!(!std::fs::read_to_string(&log2)
            .unwrap_or_default()
            .contains("--includes"));
        std::fs::write(gd.join("config"), "[core]\n\tbare = false\n").unwrap();
        assert!(
            workspace_git_with(spy2.as_os_str(), &wt, LazyFetchGuard::NoPromisorRemote).is_some()
        );
    }

    // S7 + S13: non-UTF-8 commondir, gitfile target, and include filename (unsafe + clean)
    let t3 = tempfile::tempdir().unwrap();
    let wt3 = t3.path().join("wt3");
    let bad_gd = t3.path().join(std::ffi::OsStr::from_bytes(b"gd_\xff_dir"));
    let bad_common = t3
        .path()
        .join(std::ffi::OsStr::from_bytes(b"common_\xfe_dir"));
    std::fs::create_dir_all(&wt3).unwrap();
    std::fs::create_dir_all(&bad_gd).unwrap();
    std::fs::create_dir_all(bad_common.join("objects")).unwrap();
    std::fs::create_dir_all(bad_common.join("refs")).unwrap();
    std::fs::write(bad_gd.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let mut cm = b"../common_\xfe_dir\n".to_vec();
    std::fs::write(bad_gd.join("commondir"), &cm).unwrap();
    cm.clear();
    let mut gf3 = b"gitdir: ../gd_\xff_dir\n".to_vec();
    std::fs::write(wt3.join(".git"), &gf3).unwrap();
    gf3.clear();
    let bad_inc = t3
        .path()
        .join(std::ffi::OsStr::from_bytes(b"inc_\xfd.conf"));
    std::fs::write(&bad_inc, format!("[core]\n\texcludesFile = ~{USER}/raw\n")).unwrap();
    std::fs::write(
        bad_common.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n[include]\n\tpath = ../inc_\xfd.conf\n",
    )
    .unwrap();
    let (spy3, log3) = recording_git(t3.path());
    assert!(workspace_git_with(spy3.as_os_str(), &wt3, LazyFetchGuard::NoPromisorRemote).is_none());
    assert!(!std::fs::read_to_string(&log3)
        .unwrap_or_default()
        .contains("--includes"));
    std::fs::write(&bad_inc, "[user]\n\tname = RawBytes\n").unwrap();
    let mut cmd = workspace_git_with(spy3.as_os_str(), &wt3, LazyFetchGuard::NoPromisorRemote)
        .expect("clean non-UTF-8 paths should succeed");
    let out = cmd.args(["rev-parse", "--git-dir"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn explicit_git_dir_gitfile_is_resolved_on_all_platforms() {
    // S9: GIT_DIR pointing to a gitfile containing an unsafe config.
    if std::env::var_os("HERMES_GIT_TEST_CHILD").is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("sub");
        let real_gd = tmp.path().join("real_gd");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(real_gd.join("objects")).unwrap();
        std::fs::create_dir_all(real_gd.join("refs")).unwrap();
        std::fs::write(real_gd.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            real_gd.join("config"),
            format!("[core]\n\texcludesFile = ~{USER}/s9\n"),
        )
        .unwrap();
        std::fs::write(sub.join(".git"), "gitdir: ../real_gd\n").unwrap();
        run_in_child_env(
            "git::tests::explicit_git_dir_gitfile_is_resolved_on_all_platforms",
            &[
                ("HERMES_S9_SUB", sub.as_os_str()),
                ("GIT_DIR", ".git".as_ref()),
            ],
        );
        return;
    }
    let sub = std::path::PathBuf::from(std::env::var_os("HERMES_S9_SUB").unwrap());
    #[cfg(unix)]
    {
        let tmp = tempfile::tempdir().unwrap();
        let (spy, log) = recording_git(tmp.path());
        assert!(
            workspace_git_with(spy.as_os_str(), &sub, LazyFetchGuard::NoPromisorRemote).is_none()
        );
        assert!(!std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("--includes"));
    }
    #[cfg(not(unix))]
    assert!(workspace_git(&sub, LazyFetchGuard::NoPromisorRemote).is_none());
}

#[cfg(unix)]
#[test]
fn decoy_dotgit_does_not_shadow_unsafe_parent_and_unborn_symlink_and_obj_dir_work() {
    if std::env::var_os("HERMES_GIT_TEST_CHILD").is_none() {
        let tmp = tempfile::tempdir().unwrap();
        // Decoy .git inside parent unsafe repo
        let parent = tmp.path().join("parent");
        new_repo(&parent);
        git(
            &parent,
            &["config", "core.excludesFile", &format!("~{USER}/decoy")],
        );
        let child = parent.join("child");
        std::fs::create_dir_all(child.join(".git/objects")).unwrap();
        std::fs::create_dir_all(child.join(".git/refs")).unwrap();
        std::fs::write(child.join(".git/HEAD"), "not a valid head\n").unwrap();
        let (spy, log) = recording_git(tmp.path());
        assert!(
            workspace_git_with(spy.as_os_str(), &child, LazyFetchGuard::NoPromisorRemote).is_none()
        );
        assert!(!std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("--includes"));

        // Unborn symlink HEAD + GIT_OBJECT_DIRECTORY without objects/
        let sym_repo = tmp.path().join("sym_repo");
        let ext_obj = tmp.path().join("ext_obj");
        std::fs::create_dir_all(sym_repo.join(".git/refs")).unwrap();
        std::fs::create_dir_all(&ext_obj).unwrap();
        std::os::unix::fs::symlink("refs/heads/main", sym_repo.join(".git/HEAD")).unwrap();
        std::fs::write(sym_repo.join(".git/config"), "[core]\n\tbare = false\n").unwrap();
        run_in_child_env(
                "git::tests::decoy_dotgit_does_not_shadow_unsafe_parent_and_unborn_symlink_and_obj_dir_work",
                &[
                    ("HERMES_S10_REPO", sym_repo.as_os_str()),
                    ("GIT_OBJECT_DIRECTORY", ext_obj.as_os_str()),
                ],
            );
        return;
    }
    let repo = std::path::PathBuf::from(std::env::var_os("HERMES_S10_REPO").unwrap());
    assert!(workspace_git(&repo, LazyFetchGuard::NoPromisorRemote).is_some());
}

#[test]
fn compatibility_inactive_worktree_false_include_if_and_many_includes() {
    // S11: inactive malformed config.worktree + depth-11 behind false includeIf
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("compat");
    new_repo(&repo);
    git(&repo, &["checkout", "-q", "-b", "feat/ok"]);
    std::fs::write(repo.join(".git/config.worktree"), "[broken\n").unwrap();
    for i in 0..12 {
        let p = repo.join(format!("deep_{i}.conf"));
        if i == 11 {
            std::fs::write(&p, "[user]\n\tname = deep\n").unwrap();
        } else {
            std::fs::write(&p, format!("[include]\n\tpath = deep_{}.conf\n", i + 1)).unwrap();
        }
    }
    git(
        &repo,
        &[
            "config",
            "includeIf.gitdir:/definitely-other/.path",
            "../deep_0.conf",
        ],
    );
    git(
        &repo,
        &["config", "includeIf.onbranch:other/.path", "../deep_0.conf"],
    );
    assert!(workspace_git(&repo, LazyFetchGuard::NoPromisorRemote).is_some());

    // S12: 70 clean distinct sibling includes succeed and git runs
    for i in 0..70 {
        let f = repo.join(format!("sib_{i}.conf"));
        std::fs::write(&f, format!("[user]\n\tname = u{i}\n")).unwrap();
        git(
            &repo,
            &[
                "config",
                "--add",
                "include.path",
                &format!("../sib_{i}.conf"),
            ],
        );
    }
    let mut cmd = workspace_git(&repo, LazyFetchGuard::NoPromisorRemote)
        .expect(">64 includes")
        .command(GitRead::Status);
    assert!(cmd.arg("--short").output().unwrap().status.success());

    // Unmatched `hasconfig:remote.*.url:` still causes Git to parse nested
    // includes in its target, so `~USER` there must still be refused.
    std::fs::write(
        repo.join("hc_bad.conf"),
        format!("[include]\n\tpath = ~{USER}/hc\n"),
    )
    .unwrap();
    git(
        &repo,
        &[
            "config",
            "includeIf.hasconfig:remote.*.url:https://never.invalid/**.path",
            "../hc_bad.conf",
        ],
    );
    assert!(workspace_git(&repo, LazyFetchGuard::NoPromisorRemote).is_none());
}

fn link_dir(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|o| o.status.success())
    }
}

fn assert_refused_without_includes(repo: &Path, tmp: &Path) {
    #[cfg(unix)]
    {
        let (spy, log) = recording_git(tmp);
        assert!(
            workspace_git_with(spy.as_os_str(), repo, LazyFetchGuard::NoPromisorRemote).is_none(),
            "expected refusal for {repo:?}"
        );
        assert!(
            !std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("--includes"),
            "git --includes ran on {repo:?}"
        );
    }
    #[cfg(not(unix))]
    {
        let _ = tmp;
        assert!(
            workspace_git(repo, LazyFetchGuard::NoPromisorRemote).is_none(),
            "expected refusal for {repo:?}"
        );
    }
}

#[test]
fn include_if_edge_cases_and_posix_classes_prevent_preflight_bypasses() {
    // B2 unit checks: all 12 POSIX classes, negation, icase [:upper:]/[:lower:], unknown.
    for (pat, yes, no) in [
        (b"[[:alnum:]]" as &[u8], b'Z', b'-'),
        (b"[[:alpha:]]", b'a', b'5'),
        (b"[[:blank:]]", b'\t', b'x'),
        (b"[[:cntrl:]]", b'\x07', b' '),
        (b"[[:digit:]]", b'9', b'a'),
        (b"[[:graph:]]", b'!', b' '),
        (b"[[:lower:]]", b'z', b'Z'),
        (b"[[:print:]]", b' ', b'\n'),
        (b"[[:punct:]]", b'/', b'a'),
        (b"[[:space:]]", b'\x0b', b'x'),
        (b"[[:upper:]]", b'A', b'a'),
        (b"[[:xdigit:]]", b'f', b'g'),
        (b"[![:digit:]]", b'a', b'4'),
    ] {
        assert!(wildmatch_segment(pat, &[yes], false));
        assert!(!wildmatch_segment(pat, &[no], false));
    }
    assert!(wildmatch_segment(b"[[:upper:]]", b"a", true));
    assert!(wildmatch_segment(b"[[:lower:]]", b"A", true));
    assert!(!wildmatch_segment(b"[[:unknown:]]", b"a", false));

    let tmp = tempfile::tempdir().unwrap();
    let bad_user = format!("[core]\n\texcludesFile = ~{USER}/b\n");

    // B1a: `../inc.conf` with `includeIf.gitdir:./`
    let b1a = tmp.path().join("b1a");
    new_repo(&b1a);
    std::fs::write(b1a.join("evil1a.conf"), &bad_user).unwrap();
    std::fs::write(
        b1a.join("inc1a.conf"),
        "[includeIf \"gitdir:./\"]\n\tpath = evil1a.conf\n",
    )
    .unwrap();
    git(&b1a, &["config", "include.path", "../inc1a.conf"]);
    assert_refused_without_includes(&b1a, tmp.path());

    // B1b: linked worktree `commondir` (`../..`) with `includeIf.gitdir:./worktrees/`
    let b1b = tmp.path().join("b1b");
    new_repo(&b1b);
    git(
        &b1b,
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    let wt = tmp.path().join("b1b_wt");
    git(&b1b, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    std::fs::write(b1b.join("evil1b.conf"), &bad_user).unwrap();
    git(
        &b1b,
        &[
            "config",
            "includeIf.gitdir:./worktrees/.path",
            "../evil1b.conf",
        ],
    );
    assert_refused_without_includes(&wt, tmp.path());

    // B2: POSIX classes in `onbranch:`, `gitdir:`, and `gitdir/i:`
    let r5 = tmp.path().join("r5");
    new_repo(&r5);
    std::fs::write(r5.join("evil2.conf"), &bad_user).unwrap();
    git(&r5, &["checkout", "-q", "-b", "main"]);
    git(
        &r5,
        &[
            "config",
            "includeIf.onbranch:[[:alpha:]]*.path",
            "../evil2.conf",
        ],
    );
    assert_refused_without_includes(&r5, tmp.path());

    let r5b = tmp.path().join("b5");
    new_repo(&r5b);
    std::fs::write(r5b.join("evil2b.conf"), &bad_user).unwrap();
    git(&r5b, &["checkout", "-q", "-b", "1"]);
    git(
        &r5b,
        &[
            "config",
            "includeIf.gitdir:**/[[:alpha:]][[:digit:]]/.path",
            "../evil2b.conf",
        ],
    );
    assert_refused_without_includes(&r5b, tmp.path());

    let r5c = tmp.path().join("abc");
    new_repo(&r5c);
    std::fs::write(r5c.join("evil2c.conf"), &bad_user).unwrap();
    git(
        &r5c,
        &[
            "config",
            "includeIf.gitdir/i:**/[[:upper:]]*/.path",
            "../evil2c.conf",
        ],
    );
    assert_refused_without_includes(&r5c, tmp.path());

    // B3: escaped `\[` / `\]` on Windows and Unix
    let b3 = tmp.path().join("my[1]repo");
    new_repo(&b3);
    std::fs::write(b3.join("evil3.conf"), &bad_user).unwrap();
    git(
        &b3,
        &[
            "config",
            "includeIf.gitdir:**/my\\[1\\]repo/.path",
            "../evil3.conf",
        ],
    );
    assert_refused_without_includes(&b3, tmp.path());

    // B4: synthetic reftable (`ref: refs/heads/.invalid`) + `includeIf.onbranch:`
    let b4 = tmp.path().join("b4_rt");
    new_repo(&b4);
    std::fs::write(b4.join("evil4.conf"), &bad_user).unwrap();
    git(
        &b4,
        &["config", "includeIf.onbranch:main.path", "../evil4.conf"],
    );
    git(&b4, &["config", "extensions.refStorage", "reftable"]);
    std::fs::create_dir_all(b4.join(".git/reftable")).unwrap();
    std::fs::write(b4.join(".git/HEAD"), "ref: refs/heads/.invalid\n").unwrap();
    assert_refused_without_includes(&b4, tmp.path());

    // B4 (genuine): real `git init --ref-format=reftable` when installed git supports it.
    let b4_real = tmp.path().join("b4_rt_real");
    let rt_ok = isolated_git_cmd()
        .args(["init", "-q", "--ref-format=reftable", "-b", "main"])
        .arg(&b4_real)
        .output()
        .is_ok_and(|o| o.status.success());
    if rt_ok {
        std::fs::write(b4_real.join("evil4.conf"), &bad_user).unwrap();
        git(
            &b4_real,
            &["config", "includeIf.onbranch:main.path", "../evil4.conf"],
        );
        assert_refused_without_includes(&b4_real, tmp.path());
    }

    // N8: multiline HEAD decoy inside unsafe parent still stops ancestor walk
    let parent = tmp.path().join("parent_ml");
    new_repo(&parent);
    git(
        &parent,
        &["config", "core.excludesFile", &format!("~{USER}/ml")],
    );
    let child = parent.join("child");
    new_repo(&child);
    std::fs::write(child.join(".git/HEAD"), "ref: refs/heads/main\nsecond\n").unwrap();
    assert!(workspace_git(&child, LazyFetchGuard::NoPromisorRemote).is_some());

    // S7: `dir_link -> real_sub` must not shadow `real_sub/inc.conf` in `visited`
    let real_sub = tmp.path().join("real_sub");
    let inner = real_sub.join("inner");
    new_repo(&inner);
    std::fs::write(real_sub.join("hit7.conf"), &bad_user).unwrap();
    std::fs::write(
        real_sub.join("inc7.conf"),
        "[includeIf \"gitdir:./\"]\n\tpath = hit7.conf\n",
    )
    .unwrap();
    let dir_link = tmp.path().join("dir_link");
    if link_dir(&real_sub, &dir_link) {
        git(
            &inner,
            &[
                "config",
                "--add",
                "include.path",
                "../../../dir_link/inc7.conf",
            ],
        );
        assert_refused_without_includes(&inner, tmp.path());
        git(
            &inner,
            &["config", "--add", "include.path", "../../inc7.conf"],
        );
        assert_refused_without_includes(&inner, tmp.path());
    }
}

#[test]
fn symlinked_home_and_minimal_dotgit_with_common_dir_prevent_bypasses() {
    if let Some(r2_raw) = std::env::var_os("HERMES_B6_R2") {
        let r2 = PathBuf::from(r2_raw);
        assert!(workspace_git(&r2, LazyFetchGuard::NoPromisorRemote).is_none());
        return;
    }
    if let Some(min_raw) = std::env::var_os("HERMES_B5_MIN") {
        let min_repo = PathBuf::from(min_raw);
        assert!(workspace_git(&min_repo, LazyFetchGuard::NoPromisorRemote).is_none());
        return;
    }
    let tmp = tempfile::tempdir().unwrap();

    // B6: symlinked/junctioned HOME + `includeIf.gitdir:~/`
    let real_home = tmp.path().join("real_home");
    let r2 = real_home.join("r2");
    new_repo(&r2);
    std::fs::write(
        real_home.join("hit6.conf"),
        format!("[core]\n\texcludesFile = ~{USER}/b6\n"),
    )
    .unwrap();
    git(
        &r2,
        &["config", "includeIf.gitdir:~/r2/.path", "../../hit6.conf"],
    );
    let link_home = tmp.path().join("link_home");
    if link_dir(&real_home, &link_home) {
        run_in_child_env(
            "git::tests::symlinked_home_and_minimal_dotgit_with_common_dir_prevent_bypasses",
            &[
                ("HOME", link_home.as_os_str()),
                ("HERMES_B6_R2", r2.as_os_str()),
            ],
        );
    }

    // B5 cross-platform: minimal `.git` (HEAD only) + `GIT_COMMON_DIR`
    let evil_common = tmp.path().join("evil_common");
    new_repo(&evil_common);
    let gcd = tmp.path().join("gcd");
    std::fs::rename(evil_common.join(".git"), &gcd).unwrap();
    git(
        &gcd,
        &[
            "--git-dir",
            gcd.to_str().unwrap(),
            "config",
            "core.excludesFile",
            &format!("~{USER}/b5"),
        ],
    );
    let min_repo = tmp.path().join("min_repo");
    std::fs::create_dir_all(min_repo.join(".git")).unwrap();
    std::fs::write(min_repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    run_in_child_env(
        "git::tests::symlinked_home_and_minimal_dotgit_with_common_dir_prevent_bypasses",
        &[
            ("GIT_COMMON_DIR", gcd.as_os_str()),
            ("HERMES_B5_MIN", min_repo.as_os_str()),
        ],
    );
}

/// Each subcommand, with options a caller might add, runs no program
/// that the repository's or a submodule's own config names, and starts no
/// git inside the submodule: first with the submodule's worktree dirty,
/// then with its gitlink moved and the repository asking for a long
/// status's summary and an inline submodule diff. A filter or diff program
/// the superproject never names is out of reach of the overrides, so only
/// keeping git out of the submodule stops the submodule's own. None of
/// these reads honours `submodule.recurse`, so no case here can show that
/// override at work.
#[test]
fn no_subcommand_runs_a_program_a_submodule_or_the_repository_names() {
    if lazy_fetch_guard().is_some() {
        assert_no_subcommand_runs_a_program();
    }
}

fn assert_no_subcommand_runs_a_program() {
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("ran");
    let marker_text = marker.to_str().unwrap().replace('\\', "/");
    let program = |name: &str| format!("echo {name} >> '{marker_text}'; cat");
    let commit = |repo: &Path, message: &str| {
        git(repo, &["add", "-A"]);
        git(
            repo,
            &[
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "user.name=t",
                "commit",
                "-qm",
                message,
            ],
        );
    };

    let sub = tmp.path().join("sub");
    new_repo(&sub);
    std::fs::write(sub.join("a.txt"), "one\n").unwrap();
    commit(&sub, "one");

    let repo = tmp.path().join("repo");
    new_repo(&repo);
    std::fs::write(repo.join(".gitattributes"), "t.txt diff=evil\n").unwrap();
    std::fs::write(repo.join("t.txt"), "one\n").unwrap();
    commit(&repo, "one");
    git(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &sub.to_str().unwrap().replace('\\', "/"),
            "sub",
        ],
    );
    std::fs::write(repo.join("t.txt"), "two\n").unwrap();
    commit(&repo, "two");
    // The repository's own diff programs: guarded by the options alone,
    // as the overrides list only filters.
    git(&repo, &["config", "diff.external", &program("external")]);
    git(
        &repo,
        &["config", "diff.evil.textconv", &program("textconv")],
    );
    git(&repo, &["config", "diff.evil.command", &program("command")]);
    // The submodule's own config, which no override reaches.
    let sub_config = repo.join(".git/modules/sub/config");
    let sub_config = sub_config.to_str().unwrap();
    for (key, name) in [
        ("filter.evil.clean", "sub-filter"),
        ("diff.evil.textconv", "sub-textconv"),
    ] {
        git(&repo, &["config", "-f", sub_config, key, &program(name)]);
    }
    std::fs::write(repo.join("sub/.gitattributes"), "* filter=evil diff=evil\n").unwrap();
    // The same size, so status hashes each file through its filter.
    std::fs::write(repo.join("sub/a.txt"), "two\n").unwrap();
    std::fs::write(repo.join("t.txt"), "six\n").unwrap();

    let trace = tmp.path().join("trace");
    let every_read_stays_out = |stage: &str| {
        for read in GitRead::ALL {
            let cases: &[&[&str]] = match read {
                GitRead::Status => &[&["--short", "--branch"], &[]],
                GitRead::Diff => &[&["--stat", "HEAD"], &["HEAD"]],
                GitRead::Log => &[&["-2", "-p"]],
                GitRead::RevParse => &[&["HEAD"]],
                GitRead::LsFiles => &[&["-z"]],
                GitRead::Branch => &[&["--show-current"]],
                GitRead::Config => &[&["--get", "diff.external"]],
            };
            for args in cases {
                let _ = std::fs::remove_file(&marker);
                let _ = std::fs::remove_file(&trace);
                let output = output_within_timeout(
                    read_only_git(&repo)
                        .unwrap()
                        .command(read)
                        .args(*args)
                        .env("GIT_TRACE", &trace),
                    Duration::from_secs(20),
                )
                .expect("git finished in time");
                assert!(
                    output.status.success(),
                    "{stage}: git {read:?} {args:?} failed"
                );
                let ran = std::fs::read_to_string(&marker).unwrap_or_default();
                assert!(ran.is_empty(), "{stage}: git {read:?} {args:?} ran: {ran}");
                // Git traces each process it starts, a filter or driver
                // included, as `run_command`.
                let started = std::fs::read_to_string(&trace).unwrap_or_default();
                assert!(
                    started.contains("trace: built-in: git"),
                    "{stage}: git {read:?} {args:?} wrote no trace: {started}"
                );
                assert!(
                    !started.contains("run_command"),
                    "{stage}: git {read:?} {args:?} started: {started}"
                );
            }
        }
    };
    every_read_stays_out("submodule dirty");

    // The submodule gets a commit its superproject does not record, and
    // the repository asks for what would run git inside it: a long
    // status's summary (`git submodule summary`) and an inline submodule
    // diff (`git diff` run in the submodule).
    commit(&repo.join("sub"), "two");
    for (key, value) in [
        ("status.submoduleSummary", "true"),
        ("diff.submodule", "diff"),
        ("submodule.recurse", "true"),
    ] {
        git(&repo, &["config", key, value]);
    }
    every_read_stays_out("gitlink moved");
}

#[test]
fn git_helper_edge_cases_cover_paths_home_and_head_parsing() {
    assert_eq!(lexical_parent(Path::new("standalone.conf")), PathBuf::new());
    assert_eq!(
        canonical_parent(Path::new("standalone.conf")),
        PathBuf::new()
    );
    assert!(gitdir_condition_matches_with_home(
        b"~/repo/",
        Path::new("config"),
        &[],
        false,
        || None,
    ));
    assert!(wildmatch_segment(b"[[:a]", b"a", false));

    assert_eq!(
        simplify_windows_verbatim(PathBuf::from("plain/path")),
        PathBuf::from("plain/path")
    );
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        assert_eq!(
            simplify_windows_verbatim(PathBuf::from(r"\\?\UNC\server\share\repo")),
            PathBuf::from(r"\\server\share\repo")
        );
        assert_eq!(
            simplify_windows_verbatim(PathBuf::from(r"\\?\C:\repo")),
            PathBuf::from(r"C:\repo")
        );
        let non_utf8 = PathBuf::from(std::ffi::OsString::from_wide(&[0xD800]));
        assert_eq!(simplify_windows_verbatim(non_utf8.clone()), non_utf8);
    }

    let tmp = tempfile::tempdir().unwrap();
    let no_head = tmp.path().join("missing-head");
    assert!(!is_valid_head(&no_head));
    let dir_head = tmp.path().join("dir-head");
    std::fs::create_dir(&dir_head).unwrap();
    assert!(!is_valid_head(&dir_head));
    let no_nl_head = tmp.path().join("HEAD");
    std::fs::write(&no_nl_head, "ref: refs/heads/main").unwrap();
    assert!(is_valid_head(&no_nl_head));
    assert!(!is_valid_head_with(&no_nl_head, |_| {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "injected read failure",
        ))
    }));

    // Non-symlink `.git` whose follow-metadata call fails must fail closed.
    let meta_fail_repo = tmp.path().join("meta_fail_repo");
    new_repo(&meta_fail_repo);
    assert!(find_git_dirs_with(
        &meta_fail_repo,
        |p| std::fs::symlink_metadata(p),
        |_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected metadata failure",
            ))
        }
    )
    .is_none());

    let base = tmp.path().join("config");
    let home = git_home_dir().expect("home dir");
    let norm_home = lexical_normalize(&home);
    assert_eq!(include_path(&base, b"~/"), Some(norm_home.clone()));
    assert_eq!(include_path(&base, b"~//sub"), Some(norm_home.join("sub")));
    assert_eq!(include_path(&base, b"~"), Some(norm_home));

    // Missing git binary hits spawn-failure paths in both workspace_git_with and list_config_file.
    let missing_git = tmp.path().join("missing-git-executable");
    assert!(
        workspace_git_with(missing_git.as_os_str(), tmp.path(), LazyFetchGuard::Flag).is_none()
    );
    let mut cache = HashMap::new();
    assert!(list_config_file(missing_git.as_os_str(), &no_nl_head, &mut cache).is_none());
}

#[test]
fn repository_config_edge_cases_cover_valueless_keys_depth_detached_and_missing_config() {
    let tmp = tempfile::tempdir().unwrap();

    // Missing `.git/config` returns Some(false).
    let no_cfg = tmp.path().join("no_cfg");
    new_repo(&no_cfg);
    std::fs::remove_file(no_cfg.join(".git/config")).unwrap();
    assert_eq!(
        repository_config_names_a_user(std::ffi::OsStr::new("git"), &no_cfg),
        Some(false)
    );

    // Valueless config key, non-path includeIf variable, and detached HEAD onbranch:.
    let edge = tmp.path().join("edge");
    new_repo(&edge);
    std::fs::write(
        edge.join("evil.conf"),
        format!("[core]\n\texcludesFile = ~{USER}/x\n"),
    )
    .unwrap();
    std::fs::write(
            edge.join(".git/config"),
            "[core]\n\tvalonly\n[includeIf \"gitdir:./\"]\n\tnote = clean\n[includeIf \"onbranch:main\"]\n\tpath = ../evil.conf\n",
        )
        .unwrap();
    std::fs::write(
        edge.join(".git/HEAD"),
        "0123456789abcdef0123456789abcdef01234567\n",
    )
    .unwrap();
    assert!(workspace_git(&edge, LazyFetchGuard::NoPromisorRemote).is_some());

    // Include chain exceeding MAX_INCLUDE_DEPTH fails closed.
    let deep = tmp.path().join("deep");
    new_repo(&deep);
    for i in 0..=MAX_INCLUDE_DEPTH {
        let body = if i < MAX_INCLUDE_DEPTH {
            format!("[include]\n\tpath = inc{}.conf\n", i + 1)
        } else {
            "[core]\n\tbare = false\n".to_string()
        };
        std::fs::write(deep.join(format!("inc{i}.conf")), body).unwrap();
    }
    git(&deep, &["config", "include.path", "../inc0.conf"]);
    assert_eq!(
        repository_config_names_a_user(std::ffi::OsStr::new("git"), &deep),
        None
    );
}

#[cfg(unix)]
#[test]
fn unix_git_fallback_probe_fake_listing_and_fs_error_paths() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();

    // Older git without `--no-lazy-fetch` falls back to version check (supported and unsupported).
    let old_git = tmp.path().join("old-git");
    write_script(
            &old_git,
            "#!/bin/sh\nif [ \"$1\" = \"--no-lazy-fetch\" ]; then exit 1; fi\necho 'git version 2.44.0'\n",
        );
    assert_eq!(
        probe_lazy_fetch_guard(old_git.as_os_str()),
        Some(LazyFetchGuard::NoPromisorRemote)
    );
    let too_old_git = tmp.path().join("too-old-git");
    write_script(
            &too_old_git,
            "#!/bin/sh\nif [ \"$1\" = \"--no-lazy-fetch\" ]; then exit 1; fi\necho 'git version 2.39.0'\n",
        );
    assert_eq!(probe_lazy_fetch_guard(too_old_git.as_os_str()), None);

    // Failing `git config --includes` listing returns None.
    let fail_git = tmp.path().join("fail-git");
    write_script(&fail_git, "#!/bin/sh\nexit 1\n");
    assert!(workspace_git_with(fail_git.as_os_str(), tmp.path(), LazyFetchGuard::Flag).is_none());

    // Valueless dotless key is skipped; local scope user-naming key is refused.
    let dotless_git = tmp.path().join("dotless-git");
    write_script(&dotless_git, "#!/bin/sh\nprintf 'local\\0nodot\\0'\n");
    assert!(
        workspace_git_with(dotless_git.as_os_str(), tmp.path(), LazyFetchGuard::Flag).is_some()
    );
    let user_git = tmp.path().join("user-git");
    write_script(
        &user_git,
        &format!("#!/bin/sh\nprintf 'local\\0core.excludesfile\\n~{USER}/x\\0'\n"),
    );
    assert!(workspace_git_with(user_git.as_os_str(), tmp.path(), LazyFetchGuard::Flag).is_none());

    // Regular file where a directory is expected causes ENOTDIR even as root.
    let not_a_dir = tmp.path().join("not_a_dir");
    std::fs::write(&not_a_dir, "not a directory\n").unwrap();
    assert!(find_git_dirs(&not_a_dir).is_none());

    // Valid symlink `.git` pointing to a real git directory resolves cleanly.
    let sym_target = tmp.path().join("sym_target");
    new_repo(&sym_target);
    let sym_wt = tmp.path().join("sym_wt");
    std::fs::create_dir(&sym_wt).unwrap();
    symlink(sym_target.join(".git"), sym_wt.join(".git")).unwrap();
    assert!(find_git_dirs(&sym_wt).unwrap().is_some());

    // Symlink loops on `.git/config` and on an included config file return None.
    let loop_cfg = tmp.path().join("loop_cfg");
    new_repo(&loop_cfg);
    std::fs::remove_file(loop_cfg.join(".git/config")).unwrap();
    symlink("config", loop_cfg.join(".git/config")).unwrap();
    assert_eq!(
        repository_config_names_a_user(std::ffi::OsStr::new("git"), &loop_cfg),
        None
    );

    let loop_inc = tmp.path().join("loop_inc");
    new_repo(&loop_inc);
    symlink("loop.conf", loop_inc.join("loop.conf")).unwrap();
    git(&loop_inc, &["config", "include.path", "../loop.conf"]);
    assert_eq!(
        repository_config_names_a_user(std::ffi::OsStr::new("git"), &loop_inc),
        None
    );
}

#[test]
fn child_env_covers_git_dir_directory_and_home_fallbacks() {
    if let Some(repo) = std::env::var_os("HERMES_GIT_EDGE_REPO") {
        let repo = PathBuf::from(repo);
        let dirs = find_git_dirs(&repo).unwrap().unwrap();
        assert_eq!(
            dirs.git_dir,
            canonicalize_clean(&repo.join(".git")).unwrap()
        );
        return;
    }
    #[cfg(unix)]
    if std::env::var_os("HERMES_GIT_EDGE_NO_HOME").is_some() {
        assert_eq!(git_home_dir(), std::env::home_dir());
        return;
    }
    #[cfg(windows)]
    if let Some(expected) = std::env::var_os("HERMES_GIT_EDGE_HOME") {
        let expected = if expected.is_empty() {
            std::env::home_dir()
        } else {
            Some(PathBuf::from(expected))
        };
        assert_eq!(git_home_dir(), expected);
        return;
    }
    let test_name = "git::tests::child_env_covers_git_dir_directory_and_home_fallbacks";
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    new_repo(&repo);
    let dot_git = canonicalize_clean(&repo.join(".git")).unwrap();
    run_in_child_env(
        test_name,
        &[
            ("HERMES_GIT_EDGE_REPO", repo.as_os_str()),
            ("GIT_DIR", dot_git.as_os_str()),
        ],
    );
    #[cfg(unix)]
    run_in_child_env(
        test_name,
        &[
            ("HERMES_GIT_EDGE_NO_HOME", std::ffi::OsStr::new("1")),
            ("HOME", std::ffi::OsStr::new("")),
        ],
    );
    #[cfg(windows)]
    {
        run_in_child_env(
            test_name,
            &[
                (
                    "HERMES_GIT_EDGE_HOME",
                    std::ffi::OsStr::new(r"C:\Users\hermes"),
                ),
                ("HOME", std::ffi::OsStr::new("")),
                ("HOMEDRIVE", std::ffi::OsStr::new("C:")),
                ("HOMEPATH", std::ffi::OsStr::new(r"\Users\hermes")),
            ],
        );
        run_in_child_env(
            test_name,
            &[
                ("HERMES_GIT_EDGE_HOME", std::ffi::OsStr::new("")),
                ("HOME", std::ffi::OsStr::new("")),
                ("HOMEDRIVE", std::ffi::OsStr::new("")),
                ("HOMEPATH", std::ffi::OsStr::new("")),
            ],
        );
    }
}
