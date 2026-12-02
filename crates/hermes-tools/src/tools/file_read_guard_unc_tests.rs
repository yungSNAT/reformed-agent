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
