use super::*;
use hermes_core::{AgentError, CommandOutput};
use std::sync::atomic::{AtomicUsize, Ordering};

struct CountingBackend(AtomicUsize);

#[async_trait]
impl TerminalBackend for CountingBackend {
    async fn execute_command(
        &self,
        _cmd: &str,
        _timeout: Option<u64>,
        _workdir: Option<&str>,
        _bg: bool,
        _pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        unreachable!("read_file must not execute commands")
    }

    async fn read_file(
        &self,
        path: &str,
        _offset: Option<u64>,
        _limit: Option<u64>,
    ) -> Result<String, AgentError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(format!("read:{path}"))
    }

    async fn write_file(&self, _path: &str, _content: &str) -> Result<(), AgentError> {
        unreachable!()
    }

    async fn file_exists(&self, _path: &str) -> Result<bool, AgentError> {
        Ok(true)
    }
}

fn run_read(vars: &[(&str, Option<&Path>)], path: &str) -> (Result<String, ToolError>, usize) {
    let mut env = vars.to_vec();
    if !env.iter().any(|(key, _)| *key == "TERMINAL_BACKEND") {
        env.push(("TERMINAL_BACKEND", None));
    }
    crate::test_env::with_env(&env, || {
        let backend = Arc::new(CountingBackend(AtomicUsize::new(0)));
        let handler = ReadFileHandler::new(backend.clone());
        let result = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(handler.execute(json!({ "path": path })));
        (result, backend.0.load(Ordering::SeqCst))
    })
}

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, "fixture\n").expect("write");
}

#[test]
fn read_file_refuses_proc_and_device_paths_before_backend_io() {
    for path in [
        "/proc/self/environ",
        "/proc/self/maps",
        "/proc/self/mem",
        "/proc/1/environ",
        "/dev/full",
        "/dev/./urandom",
    ] {
        let (result, calls) = run_read(&[("TERMINAL_ENV", None)], path);
        let err = result.expect_err(&format!("{path} must be refused"));
        assert!(err.to_string().contains("Access denied"), "{path}: {err}");
        assert_eq!(calls, 0, "{path} touched backend");
    }
}

#[test]
fn read_file_refuses_nt_namespace_paths_before_backend_io() {
    for path in [
        r"\??\C:\notes.md",
        r"\\.\PhysicalDrive0",
        "//./pipe/fixture",
        r"\\?\UNC\fixture-host\share\notes.md",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\notes.md",
    ] {
        let (result, calls) = run_read(&[("TERMINAL_ENV", None)], path);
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

#[test]
fn read_file_refuses_hermes_home_stores_by_direct_tilde_and_relative_paths() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = home.join(".hermes-agent-ultra");
    for rel in [
        "auth.json",
        "mcp-tokens/server.json",
        "vault/secret.txt",
        "skills/.hub/index.json",
        "SOUL.md",
        "skills/mine/SKILL.md",
    ] {
        touch(&hermes_home.join(rel));
    }

    let env = [
        ("TERMINAL_ENV", None),
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
        ("TERMINAL_CWD", Some(hermes_home.as_path())),
    ];

    for rel in [
        "auth.json",
        "mcp-tokens/server.json",
        "vault/secret.txt",
        "skills/.hub/index.json",
        "mcp-tokens",
        "vault",
        "skills/.hub",
    ] {
        let direct = hermes_home.join(rel);
        let direct_str = direct.to_str().expect("utf-8");
        let tilde = format!("~/.hermes-agent-ultra/{rel}");
        for candidate in [direct_str, tilde.as_str(), rel] {
            let (result, calls) = run_read(&env, candidate);
            let err = result.expect_err(&format!("{candidate} must be refused"));
            assert!(
                err.to_string().contains("Access denied"),
                "{candidate}: {err}"
            );
            assert_eq!(calls, 0, "{candidate} touched backend");
        }
    }

    for allowed_rel in ["SOUL.md", "skills/mine/SKILL.md"] {
        let direct = hermes_home.join(allowed_rel);
        let (result, calls) = run_read(&env, direct.to_str().expect("utf-8"));
        assert!(
            result.is_ok(),
            "{allowed_rel} must remain readable: {result:?}"
        );
        assert_eq!(calls, 1);
    }
}

#[test]
fn read_file_refuses_non_local_tilde_and_proc_paths_before_backend_io() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = home.join(".hermes-agent-ultra");
    touch(&hermes_home.join("auth.json"));
    let docker = Path::new("docker");
    let env = [
        ("TERMINAL_ENV", Some(docker)),
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
    ];

    crate::test_env::with_env(&env, || {
        assert_eq!(expand_user_path("~"), Some(home.clone()));
        assert_eq!(expand_user_path("~/"), Some(home.clone()));
        assert_eq!(expand_user_path("~//"), Some(home.clone()));
        assert_eq!(
            expand_user_path("~//.hermes-agent-ultra/auth.json"),
            Some(hermes_home.join("auth.json"))
        );
    });

    let empty_home = [
        ("TERMINAL_ENV", Some(docker)),
        ("HOME", Some(Path::new(""))),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
    ];
    crate::test_env::with_env(&empty_home, || {
        assert_eq!(expand_user_path("~"), Some(home.clone()));
        assert_eq!(
            expand_user_path("~//.hermes-agent-ultra/auth.json"),
            Some(hermes_home.join("auth.json"))
        );
    });

    for candidate in [
        "~/.hermes-agent-ultra/auth.json",
        "~//.hermes-agent-ultra/auth.json",
        "/proc/self/environ",
        r"\\?\UNC\fixture-host\share\notes.md",
    ] {
        let (result, calls) = run_read(&env, candidate);
        let err = result.expect_err(&format!("{candidate} must be refused"));
        assert!(
            err.to_string().contains("Access denied"),
            "{candidate}: {err}"
        );
        assert_eq!(calls, 0, "{candidate} touched backend");
    }

    let alias_env = [
        ("TERMINAL_ENV", None),
        ("TERMINAL_BACKEND", Some(docker)),
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
    ];
    let (result, calls) = run_read(&alias_env, "~//.hermes-agent-ultra/auth.json");
    let err = result.expect_err("TERMINAL_BACKEND=docker must refuse ~// secret");
    assert!(err.to_string().contains("Access denied"), "{err}");
    assert_eq!(calls, 0);
}

#[cfg(unix)]
#[test]
fn read_file_refuses_symlinks_into_protected_or_hermes_stores_and_tilde_user() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = home.join(".hermes-agent-ultra");
    let outside = tmp.path().join("work");
    std::fs::create_dir_all(&outside).expect("work");
    touch(&hermes_home.join("auth.json"));
    touch(&hermes_home.join("vault/secret.txt"));
    touch(&home.join(".ssh/id_rsa"));

    let stdin_link = outside.join("stdin-link");
    let links = [
        ("auth-alias.txt", hermes_home.join("auth.json")),
        ("vault-alias", hermes_home.join("vault")),
        ("key-alias.txt", home.join(".ssh/id_rsa")),
        (
            "missing-key-alias.txt",
            tmp.path().join("missing-home/.ssh/id_rsa"),
        ),
        (
            "missing-token-alias.txt",
            hermes_home.join("mcp-tokens/missing.json"),
        ),
        ("proc-alias.txt", PathBuf::from("/proc/self/environ")),
        ("stdin-link", PathBuf::from("/dev/stdin")),
        ("stdin-hop-link", stdin_link),
    ];
    for (name, target) in &links {
        std::os::unix::fs::symlink(target, outside.join(name)).expect("symlink");
    }
    std::os::unix::fs::symlink(r"\\?\UNC\attacker\share\file", outside.join("unc-alias"))
        .expect("unc symlink");
    std::os::unix::fs::symlink(r"\\.\PhysicalDrive0", outside.join("dev-alias"))
        .expect("dev symlink");

    let env = [
        ("TERMINAL_ENV", None),
        ("HOME", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
        ("TERMINAL_CWD", Some(outside.as_path())),
    ];

    for (name, _) in &links {
        let link = outside.join(name);
        let (result, calls) = run_read(&env, link.to_str().expect("utf-8"));
        let err = result.expect_err(&format!("{name} symlink must be refused"));
        assert!(err.to_string().contains("Access denied"), "{name}: {err}");
        assert_eq!(calls, 0, "{name} touched backend");
    }
    for name in ["unc-alias", "dev-alias"] {
        let link = outside.join(name);
        let (result, calls) = run_read(&env, link.to_str().expect("utf-8"));
        let err = result.expect_err(&format!("{name} symlink must be refused"));
        assert!(
            err.to_string().contains("NT or device namespace"),
            "{name}: {err}"
        );
        assert_eq!(calls, 0, "{name} touched backend");
    }

    let (result, calls) = run_read(&env, "~root/.hermes/auth.json");
    let err = result.expect_err("~user must be refused locally");
    assert!(err.to_string().contains("Access denied"), "{err}");
    assert_eq!(calls, 0);
}

#[cfg(unix)]
#[test]
fn directory_listing_hides_protected_children_and_link_targets() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let hermes_home = home.join(".hermes-agent-ultra");
    touch(&hermes_home.join("auth.json"));
    touch(&hermes_home.join("vault/secret.txt"));
    touch(&hermes_home.join("skills/.hub/index.json"));
    touch(&hermes_home.join("public.md"));
    touch(&home.join(".ssh/id_rsa"));
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    std::os::unix::fs::symlink(hermes_home.join("auth.json"), outside.join("nested-secret"))
        .expect("nested link");
    std::os::unix::fs::symlink(outside.join("nested-secret"), hermes_home.join("hop-link"))
        .expect("hop link");
    std::os::unix::fs::symlink(
        tmp.path().join("missing-home/.ssh/id_rsa"),
        outside.join("dangling-nested"),
    )
    .expect("dangling nested");
    std::os::unix::fs::symlink(
        outside.join("dangling-nested"),
        hermes_home.join("dangling-hop-link"),
    )
    .expect("dangling hop link");
    std::os::unix::fs::symlink(
        hermes_home.join("mcp-tokens/missing.json"),
        hermes_home.join("dangling-store-link"),
    )
    .expect("dangling store link");
    std::os::unix::fs::symlink("/dev/stdin", hermes_home.join("stdin-link")).expect("stdin link");
    std::os::unix::fs::symlink("public.md", hermes_home.join("safe-link")).expect("safe link");
    std::os::unix::fs::symlink("auth.json", hermes_home.join("secret-link")).expect("secret link");
    std::os::unix::fs::symlink(home.join(".ssh/id_rsa"), hermes_home.join("ssh-link"))
        .expect("ssh link");
    std::os::unix::fs::symlink(home.join(".ssh"), outside.join("ssh-dir-link"))
        .expect("ssh dir link");
    std::os::unix::fs::symlink(r"\\?\UNC\attacker\share\file", hermes_home.join("unc-link"))
        .expect("unc link");
    std::os::unix::fs::symlink(r"\\.\PhysicalDrive0", hermes_home.join("dev-link"))
        .expect("dev link");

    let env = [
        ("TERMINAL_ENV", None),
        ("HOME", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
    ];
    let (result, calls) = run_read(&env, hermes_home.to_str().expect("utf-8"));
    let listing = result.expect("hermes home listing");
    assert_eq!(calls, 0);
    assert!(listing.contains("public.md"), "{listing}");
    assert!(listing.contains("safe-link -> public.md"), "{listing}");
    for leaked in [
        "auth.json",
        "vault",
        "secret-link",
        "hop-link",
        "dangling-hop-link",
        "dangling-store-link",
        "stdin-link",
        "unc-link",
        "dev-link",
        "nested-secret",
        "ssh-link",
        ".ssh",
        "id_rsa",
    ] {
        assert!(!listing.contains(leaked), "leaked {leaked} in:\n{listing}");
    }

    let (skills_res, _) = run_read(&env, hermes_home.join("skills").to_str().expect("utf-8"));
    let skills_listing = skills_res.expect("skills listing");
    assert!(!skills_listing.contains(".hub"), "{skills_listing}");

    crate::test_env::with_env(&env, || {
        assert_eq!(
            local_directory_listing(hermes_home.join("vault").to_str().expect("utf-8")),
            None
        );
        assert_eq!(
            local_directory_listing(outside.join("ssh-dir-link").to_str().expect("utf-8")),
            None
        );
    });
}

#[cfg(unix)]
#[test]
fn directory_listing_truncation_notice_stays_within_read_budget() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // 192 large escaped rows (200 * 5 + 36 = ~1,036 bytes each) plus 30 small escaped rows
    // (~61 bytes each) step within 61 bytes of DEFAULT_MAX_READ_CHARS across any temp path length.
    let big = "\u{1}".repeat(200);
    for i in 0..192 {
        std::fs::write(tmp.path().join(format!("a{i:03}{big}")), "").expect("write");
    }
    let small = "\u{1}".repeat(5);
    for i in 0..30 {
        std::fs::write(tmp.path().join(format!("z{i:02}{small}")), "").expect("write");
    }
    let (result, calls) = run_read(
        &[("TERMINAL_ENV", None)],
        tmp.path().to_str().expect("utf-8"),
    );
    let listing = result.expect("truncated listing must fit DEFAULT_MAX_READ_CHARS");
    assert_eq!(calls, 0);
    assert!(
        listing.len() <= DEFAULT_MAX_READ_CHARS,
        "len {} exceeded {}",
        listing.len(),
        DEFAULT_MAX_READ_CHARS
    );
    assert!(listing.chars().count() <= DEFAULT_MAX_READ_CHARS);
    assert!(listing.contains("Showing "), "{listing}");
}

#[cfg(unix)]
#[test]
fn directory_listing_escapes_control_characters_in_header_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let weird = tmp.path().join("bad\ndir");
    std::fs::create_dir(&weird).expect("mkdir");
    std::fs::write(weird.join("a.txt"), "hi").expect("write");

    let (result, calls) = run_read(&[("TERMINAL_ENV", None)], weird.to_str().expect("utf-8"));
    let listing = result.expect("listing");
    assert_eq!(calls, 0);
    let rows: Vec<&str> = listing.lines().collect();
    assert_eq!(rows.len(), 2, "{listing}");
    assert!(rows[0].contains(r"bad\ndir"), "{listing}");
    assert!(
        rows[0].ends_with(": 1 entries (0 dirs, 1 other). size  mtime  name"),
        "{listing}"
    );
    assert!(rows[1].ends_with("  a.txt"), "{listing}");
}

#[cfg(windows)]
fn loopback_share_paths(path: &Path) -> (String, String) {
    let canonical = std::fs::canonicalize(path).expect("canonical path");
    let plain = canonical.to_string_lossy();
    let plain = plain.strip_prefix(r"\\?\").unwrap_or(&plain);
    let (drive, rest) = plain.split_once(':').expect("drive path");
    (
        format!(r"\\localhost\{drive}${rest}"),
        format!(r"\\?\UNC\localhost\{drive}${rest}"),
    )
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
    let share_skills = format!(r"{share_hermes}\skills");
    let share_auth = format!(r"{share_hermes}\auth.json");
    let share_hub = format!(r"{share_hermes}\skills\.hub\index.json");
    let unc_skills = format!(r"{unc_hermes}\skills");

    let env = [
        ("TERMINAL_ENV", None),
        ("HOME", Some(home.as_path())),
        ("USERPROFILE", Some(home.as_path())),
        ("HERMES_HOME", Some(hermes_home.as_path())),
    ];

    crate::test_env::with_env(&env, || {
        for candidate in [
            share_hermes.as_str(),
            share_skills.as_str(),
            share_auth.as_str(),
            share_hub.as_str(),
            unc_hermes.as_str(),
            unc_skills.as_str(),
            r"\\attacker\share\dir",
        ] {
            let err = check_read_path_access(candidate, true)
                .expect_err(&format!("{candidate} must be blocked"));
            assert!(
                err.to_string().contains("Access denied"),
                "{candidate}: {err}"
            );
            assert_eq!(local_directory_listing(candidate), None, "{candidate}");
        }
    });

    for candidate in [
        share_hermes.as_str(),
        share_skills.as_str(),
        share_auth.as_str(),
        unc_hermes.as_str(),
        unc_skills.as_str(),
    ] {
        let (result, calls) = run_read(&env, candidate);
        let err = result.expect_err(&format!("{candidate} must be refused"));
        assert!(
            err.to_string().contains("Access denied"),
            "{candidate}: {err}"
        );
        assert_eq!(calls, 0, "{candidate} touched backend");
    }

    let vault_junc = outside.join("vault-junc");
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&vault_junc)
        .arg(hermes_home.join("vault"))
        .stdout(std::process::Stdio::null())
        .status()
        .expect("mklink /J");
    assert!(made.success(), "mklink /J");
    let (res, calls) = run_read(&env, vault_junc.join("secret.txt").to_str().expect("utf-8"));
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
        std::os::windows::fs::symlink_file(&share_auth, &loop_auth_link).expect("loop auth link");
        let loop_hub_link = outside.join("loop-hub-link");
        std::os::windows::fs::symlink_file(&share_hub, &loop_hub_link).expect("loop hub link");
        for link in [&unc_link, &dev_link, &loop_auth_link, &loop_hub_link] {
            let (result, calls) = run_read(&env, link.to_str().expect("utf-8"));
            let err = result.expect_err(&format!("{} must be refused", link.display()));
            assert!(err.to_string().contains("Access denied"), "{err}");
            assert_eq!(calls, 0);
        }
        hidden_names.extend(["unc-link", "dev-link", "loop-auth-link", "loop-hub-link"]);
    }

    let (listing_res, calls) = run_read(&env, outside.to_str().expect("utf-8"));
    let listing = listing_res.expect("outside listing");
    assert_eq!(calls, 0);
    assert!(listing.contains("public.md"), "{listing}");
    for hidden in hidden_names {
        assert!(!listing.contains(hidden), "leaked {hidden} in:\n{listing}");
    }
}
