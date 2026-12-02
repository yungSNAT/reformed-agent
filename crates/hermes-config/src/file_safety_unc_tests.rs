//! Windows UNC, NT namespace and symlink-hop boundary tests for `file_safety`.

use super::*;

struct EnvRestore {
    computername: Option<std::ffi::OsString>,
    userdnsdomain: Option<std::ffi::OsString>,
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        match self.computername.take() {
            Some(v) => std::env::set_var("COMPUTERNAME", v),
            None => std::env::remove_var("COMPUTERNAME"),
        }
        match self.userdnsdomain.take() {
            Some(v) => std::env::set_var("USERDNSDOMAIN", v),
            None => std::env::remove_var("USERDNSDOMAIN"),
        }
    }
}

fn with_unc_env(computername: Option<&str>, userdnsdomain: Option<&str>, run: impl FnOnce()) {
    let _lock = crate::managed_gateway::test_lock::lock();
    let _restore = EnvRestore {
        computername: std::env::var_os("COMPUTERNAME"),
        userdnsdomain: std::env::var_os("USERDNSDOMAIN"),
    };
    match computername {
        Some(v) => std::env::set_var("COMPUTERNAME", v),
        None => std::env::remove_var("COMPUTERNAME"),
    }
    match userdnsdomain {
        Some(v) => std::env::set_var("USERDNSDOMAIN", v),
        None => std::env::remove_var("USERDNSDOMAIN"),
    }
    run();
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
        r"\Device\Mup\attacker\share\file",
        r"\device\mup\attacker\share\file",
        r"/Device/HarddiskVolume1/Users/me/auth.json",
        r"\GLOBAL??\C:\notes.md",
        r"\global??\UNC\attacker\share\file",
        r"\\?\C:",
        r"//?/C:",
        r"\\?\C:notes.md",
    ] {
        let error = blocked(&fx, Path::new(raw));
        assert!(error.contains("NT or device namespace"), "{raw}: {error}");
    }
    allowed(&fx, Path::new(r"\\?\C:\fixture\notes.md"));
    allowed(&fx, Path::new(r"//?/c:/fixture/notes.md"));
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
fn reads_an_admin_share_on_this_computers_full_name_as_its_drive_path() {
    with_unc_env(Some("FIXTURE-PC"), None, || {
        assert_eq!(
            local_drive_spelling(r"\\fixture-pc.corp.example\C$\me\auth.json", true),
            PathBuf::from(r"C:\me\auth.json")
        );
        assert_eq!(
            local_drive_spelling(r"\\fixture-pc2.corp.example\C$\me\auth.json", true),
            PathBuf::from(r"\\fixture-pc2.corp.example\C$\me\auth.json")
        );
    });
}

#[test]
fn refuses_computername_subdomain_spoofs_and_allows_exact_domain_and_loopback() {
    let fx = fixture();
    let guard = ReadSafetyGuard::for_home(&fx.home, true, true);
    with_unc_env(Some("FIXTURE-PC"), Some("corp.example"), || {
        for blocked_unc in [
            r"\\fixture-pc.attacker.com\share\file",
            r"\\fixture-pc.attacker.com\C$\public.txt",
            r"\\fixture-pc.corp.example.attacker.com\C$\public.txt",
            r"\\fixture-pc.\C$\public.txt",
            "//fixture-pc.attacker.com/C$/public.txt",
        ] {
            let err = guard
                .read_block_error(Path::new(blocked_unc))
                .unwrap_or_else(|| panic!("{blocked_unc} must be blocked"));
            assert!(
                err.contains("NT or device namespace"),
                "{blocked_unc}: {err}"
            );
            assert!(guard.is_resolved_entry_blocked(Path::new(blocked_unc), false));
        }

        for allowed_unc in [
            r"\\127.0.0.1\C$\public.txt",
            r"\\0--1.ipv6-literal.net\C$\public.txt",
            r"\\fixture-pc\C$\public.txt",
            r"\\fixture-pc.corp.example\C$\public.txt",
            r"\\fixture-pc.corp.example.\C$\public.txt",
        ] {
            assert_eq!(
                guard.read_block_error(Path::new(allowed_unc)),
                None,
                "{allowed_unc}"
            );
        }
        assert!(!guard.is_resolved_entry_blocked(
            Path::new(r"\\fixture-pc.corp.example\C$\public.txt"),
            false
        ));

        let win_guard = ReadSafetyGuard {
            windows: true,
            fold_case: true,
            hub_bases: vec![],
            credential_bases: vec![r"c:\users\me\auth.json".into()],
            unreadable_profile_roots: vec![],
        };
        for admin in [
            r"\\127.0.0.1\C$\Users\me\auth.json",
            r"\\fixture-pc.corp.example\C$\Users\me\auth.json",
        ] {
            assert!(win_guard.is_resolved_entry_blocked(Path::new(admin), false));
        }
        assert_eq!(
            local_drive_spelling(r"\\127.0.0.1\C$\project\.env", true),
            PathBuf::from(r"C:\project\.env")
        );
        assert_eq!(
            local_drive_spelling(r"\\fixture-pc.corp.example\C$\project\.env", true),
            PathBuf::from(r"C:\project\.env")
        );
        #[cfg(windows)]
        {
            let auth = touch(&fx.home.join("auth.json")).to_path_buf();
            let canonical = std::fs::canonicalize(&auth).expect("canonical auth");
            let plain = canonical.to_string_lossy();
            let plain = plain.strip_prefix(r"\\?\").unwrap_or(&plain);
            let (drive, rest) = plain.split_once(':').expect("drive path");
            for admin in [
                format!(r"\\127.0.0.1\{drive}${rest}"),
                format!(r"\\fixture-pc.corp.example\{drive}${rest}"),
                r"\\127.0.0.1\C$\project\.env".to_string(),
                r"\\fixture-pc.corp.example\C$\project\.env".to_string(),
            ] {
                let err = guard
                    .read_block_error(Path::new(&admin))
                    .unwrap_or_else(|| panic!("{admin} must be blocked"));
                assert!(!err.contains("NT or device namespace"), "{admin}: {err}");
            }
        }
    });

    with_unc_env(Some("FIXTURE-PC"), None, || {
        assert_eq!(
            guard.read_block_error(Path::new(r"\\fixture-pc\C$\public.txt")),
            None
        );
        for spoofs in [
            r"\\fixture-pc.corp.example\C$\public.txt",
            r"\\fixture-pc.attacker.com\C$\public.txt",
        ] {
            let err = guard.read_block_error(Path::new(spoofs)).expect("blocked");
            assert!(err.contains("NT or device namespace"), "{spoofs}: {err}");
        }
    });

    with_unc_env(None, Some("corp.example"), || {
        for raw in [
            r"\\fixture-pc\C$\public.txt",
            r"\\fixture-pc.corp.example\C$\public.txt",
        ] {
            let err = guard.read_block_error(Path::new(raw)).expect("blocked");
            assert!(err.contains("NT or device namespace"), "{raw}: {err}");
        }
    });
}

#[test]
fn refuses_loopback_unc_canonical_entries_and_remote_unc_paths() {
    let fx = fixture();
    let guard = ReadSafetyGuard {
        windows: true,
        fold_case: true,
        hub_bases: vec![r"c:\home\.hermes\skills\.hub".into()],
        credential_bases: vec![r"c:\home\.hermes\auth.json".into()],
        unreadable_profile_roots: vec![],
    };
    assert!(
        guard.is_resolved_entry_blocked(Path::new(r"\\localhost\C$\home\.hermes\auth.json"), false)
    );
    assert!(guard.is_resolved_entry_blocked(
        Path::new(r"\\?\UNC\localhost\C$\home\.hermes\auth.json"),
        false
    ));
    assert!(guard.is_resolved_entry_blocked(
        Path::new(r"\\?\UNC\127.0.0.1\C$\home\.hermes\skills\.hub\index.json"),
        false
    ));
    assert!(
        !guard.is_resolved_entry_blocked(Path::new(r"\\localhost\C$\home\.hermes\SOUL.md"), false)
    );
    assert!(!guard.is_resolved_entry_blocked(Path::new(r"\\?\C:\home\.hermes\SOUL.md"), false));
    assert!(guard.is_resolved_entry_blocked(
        Path::new(r"\\?\UNC\localhost\C$\home\.hermes\SOUL.md"),
        false
    ));
    assert!(
        !guard.is_resolved_entry_blocked(Path::new(r"c:\home\.hermes\skills\.hub-other"), false)
    );

    let unix_guard = ReadSafetyGuard {
        windows: false,
        fold_case: false,
        hub_bases: vec![],
        credential_bases: vec!["/home/.hermes/vault".into()],
        unreadable_profile_roots: vec![],
    };
    assert!(
        unix_guard.is_resolved_entry_blocked(Path::new("/home/.hermes/vault/secret.txt"), false)
    );
    assert!(!unix_guard.is_resolved_entry_blocked(Path::new("/home/.hermes/vault-notes.md"), false));

    for raw in [
        r"\\?\UNC\attacker\share\file",
        r"\\.\PhysicalDrive0",
        r"\\attacker\share\file",
        r"\Device\Mup\attacker\share\file",
        r"\GLOBAL??\C:\notes.md",
    ] {
        assert_eq!(resolve_path_chain(Path::new(raw)), vec![PathBuf::from(raw)]);
    }
    for raw in [r"\\attacker\share\file", "//attacker/share/file"] {
        let err = read_block_error_in(Path::new(raw), &fx.home, true, true)
            .expect("remote UNC must be blocked");
        assert!(err.contains("NT or device namespace"), "{raw}: {err}");
    }
}

#[cfg(unix)]
#[test]
fn refuses_symlinks_targeting_nt_namespace_and_remote_unc_without_resolving() {
    let fx = fixture();
    let outside = std::fs::canonicalize(&fx.outside).expect("canonical outside");
    for (name, target) in [
        ("unc-link", r"\\?\UNC\attacker\share\file"),
        ("dev-link", r"\\.\PhysicalDrive0"),
        ("smb-link", r"\\attacker\share\file"),
        ("mup-link", r"\Device\Mup\attacker\share\file"),
        ("vol-link", r"\Device\HarddiskVolume1\Users\me\auth.json"),
        ("global-link", r"\GLOBAL??\C:\notes.md"),
        ("bare-drive-link", r"\\?\C:"),
    ] {
        let link = fx.outside.join(name);
        std::os::unix::fs::symlink(target, &link).expect("symlink");
        assert_eq!(
            resolve_path_chain(&link),
            vec![outside.join(name), PathBuf::from(target)]
        );
        let err = blocked(&fx, &link);
        assert!(err.contains("NT or device namespace"), "{name}: {err}");
    }

    for (name, target) in [
        ("unc-dir-link", r"\\?\UNC\attacker\share"),
        ("mup-dir-link", r"\Device\Mup\attacker\share"),
        ("bare-drive-dir-link", r"\\?\C:"),
    ] {
        let dir_link = fx.outside.join(name);
        std::os::unix::fs::symlink(target, &dir_link).expect("dir symlink");
        for probe in [
            dir_link.join("secret.txt"),
            dir_link.join("..").join("public.txt"),
        ] {
            let err = blocked(&fx, &probe);
            assert!(err.contains("NT or device namespace"), "{name}: {err}");
        }
    }

    let fwd_link = fx.outside.join("fwd-unc-link");
    std::os::unix::fs::symlink("//attacker/share/file", &fwd_link).expect("fwd unc symlink");
    let win_err = read_block_error_in(&fwd_link, &fx.home, true, true).expect("windows UNC");
    assert!(win_err.contains("NT or device namespace"), "{win_err}");
    assert_eq!(read_block_error_in(&fwd_link, &fx.home, false, true), None);
}

#[cfg(windows)]
fn loopback_share_parts(path: &Path) -> (String, String, String) {
    let canonical = std::fs::canonicalize(path).expect("canonical path");
    let plain = canonical.to_string_lossy();
    let plain = plain.strip_prefix(r"\\?\").unwrap_or(&plain);
    let (drive, rest) = plain.split_once(':').expect("drive path");
    (
        format!(r"\\localhost\{drive}${rest}"),
        format!(r"\\127.0.0.1\{drive}${rest}"),
        format!(r"\\?\UNC\localhost\{drive}${rest}"),
    )
}

#[cfg(windows)]
#[test]
fn refuses_loopback_admin_share_homes_canonical_unc_entries_and_junctions() {
    let fx = fixture();
    let canonical_home = std::fs::canonicalize(&fx.home).expect("canonical home");
    touch(&fx.home.join("auth.json"));
    touch(&fx.home.join("skills").join(".hub").join("index.json"));
    touch(&fx.home.join("SOUL.md"));
    let (share_home, ip_home, verbatim_unc_home) = loopback_share_parts(&fx.home);

    assert!(
        blocked(&fx, &PathBuf::from(&share_home).join("auth.json")).contains("credential store")
    );
    assert!(blocked(&fx, &PathBuf::from(&ip_home).join("auth.json")).contains("credential store"));
    assert!(blocked(
        &fx,
        &PathBuf::from(&share_home)
            .join("skills")
            .join(".hub")
            .join("index.json")
    )
    .contains("skills hub cache"));
    assert!(blocked(&fx, Path::new(&verbatim_unc_home)).contains("NT or device namespace"));
    assert!(
        blocked(&fx, &PathBuf::from(&verbatim_unc_home).join("skills"))
            .contains("NT or device namespace")
    );

    let share_guard = ReadSafetyGuard::for_home(Path::new(&share_home), true, true);
    assert!(share_guard.is_resolved_entry_blocked(&canonical_home.join("auth.json"), false));
    assert!(share_guard.is_resolved_entry_blocked(
        &canonical_home
            .join("skills")
            .join(".hub")
            .join("index.json"),
        false
    ));

    let local_guard = ReadSafetyGuard::for_home(&fx.home, true, true);
    assert!(local_guard
        .is_resolved_entry_blocked(&PathBuf::from(&verbatim_unc_home).join("auth.json"), false));
    assert!(local_guard.is_resolved_entry_blocked(
        &PathBuf::from(&verbatim_unc_home)
            .join("skills")
            .join(".hub")
            .join("index.json"),
        false
    ));

    let junc = fx.outside.join("home-junction");
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junc)
        .arg(&fx.home)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("mklink /J");
    assert!(made.success(), "mklink /J");
    assert!(blocked(&fx, &junc.join("auth.json")).contains("credential store"));
    assert!(
        blocked(&fx, &junc.join("skills").join(".hub").join("index.json"))
            .contains("skills hub cache")
    );
}

#[cfg(windows)]
#[test]
fn refuses_windows_symlinks_to_nt_namespace_unc_and_loopback_shares() {
    let fx = fixture();
    touch(&fx.home.join("auth.json"));
    touch(&fx.home.join("skills").join(".hub").join("index.json"));
    let (share_home, _, _) = loopback_share_parts(&fx.home);

    let unc_link = fx.outside.join("unc-link");
    if let Err(err) = std::os::windows::fs::symlink_file(r"\\?\UNC\attacker\share\file", &unc_link)
    {
        assert!(std::env::var_os("CI").is_none(), "symlink_file: {err}");
        return;
    }
    for (name, target) in [
        ("dev-link", r"\\.\PhysicalDrive0"),
        ("mup-link", r"\Device\Mup\attacker\share\file"),
        ("global-link", r"\GLOBAL??\C:\notes.md"),
        ("bare-drive-link", r"\\?\C:"),
    ] {
        let link = fx.outside.join(name);
        std::os::windows::fs::symlink_file(target, &link).expect("nt symlink");
        assert!(
            blocked(&fx, &link).contains("NT or device namespace"),
            "{name}"
        );
        if target == r"\\?\C:" {
            assert!(
                blocked(&fx, &link.join("public.txt")).contains("NT or device namespace"),
                "{name}/public.txt"
            );
        }
    }
    let bare_dir_link = fx.outside.join("bare-drive-dir-link");
    std::os::windows::fs::symlink_dir(r"\\?\C:", &bare_dir_link).expect("bare drive dir symlink");
    assert!(blocked(&fx, &bare_dir_link.join("public.txt")).contains("NT or device namespace"));
    let loop_auth_link = fx.outside.join("loop-auth-link");
    std::os::windows::fs::symlink_file(format!(r"{share_home}\auth.json"), &loop_auth_link)
        .expect("loop auth symlink");
    let loop_hub_link = fx.outside.join("loop-hub-link");
    std::os::windows::fs::symlink_file(
        format!(r"{share_home}\skills\.hub\index.json"),
        &loop_hub_link,
    )
    .expect("loop hub symlink");
    let loop_home_link = fx.outside.join("loop-home-link");
    std::os::windows::fs::symlink_dir(&share_home, &loop_home_link).expect("loop home dir symlink");

    assert!(blocked(&fx, &unc_link).contains("NT or device namespace"));
    for blocked_unc_link in [
        loop_auth_link,
        loop_hub_link,
        loop_home_link.join("auth.json"),
        loop_home_link
            .join("skills")
            .join(".hub")
            .join("index.json"),
        loop_home_link.join("skills"),
    ] {
        assert!(
            blocked(&fx, &blocked_unc_link).contains("NT or device namespace"),
            "{}",
            blocked_unc_link.display()
        );
    }

    let (unc_chain, unc_limit) =
        resolve_path_chain_for(Path::new(&format!(r"{share_home}\auth.json")), true);
    assert!(!unc_limit);
    let stopped = unc_chain.last().expect("stopped unc hop");
    assert!(
        is_nt_namespace_or_remote_unc(&stopped.to_string_lossy(), true),
        "{}",
        stopped.display()
    );
    assert!(
        !stopped.to_string_lossy().ends_with("auth.json"),
        "must stop at first canonical \\\\?\\UNC component: {}",
        stopped.display()
    );

    let drive_auth_link = fx.outside.join("drive-auth-link");
    std::os::windows::fs::symlink_file(fx.home.join("auth.json"), &drive_auth_link)
        .expect("drive auth symlink");
    let drive_hub_link = fx.outside.join("drive-hub-link");
    std::os::windows::fs::symlink_file(
        fx.home.join("skills").join(".hub").join("index.json"),
        &drive_hub_link,
    )
    .expect("drive hub symlink");
    assert!(blocked(&fx, &drive_auth_link).contains("credential store"));
    assert!(blocked(&fx, &drive_hub_link).contains("skills hub cache"));
}

#[test]
fn canonicalize_forbidden_unc_stops_before_probing_remaining_components() {
    let mut read_link_probes = Vec::new();
    let mut canonicalize_probes = Vec::new();
    let input = PathBuf::from("//localhost/C$/mount/secret/auth.json");
    let (chain, hit_limit) = resolve_chain_with(
        input,
        true,
        &mut |path| {
            read_link_probes.push(path.to_path_buf());
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "not a link",
            ))
        },
        &mut |path| {
            canonicalize_probes.push(path.to_path_buf());
            let text = path.to_string_lossy();
            assert!(
                !text.contains("secret") && !text.contains("auth.json"),
                "probed component after canonical \\\\?\\UNC: {text}"
            );
            if text.ends_with("mount") {
                Ok(PathBuf::from(r"\\?\UNC\localhost\C$\mount"))
            } else {
                Ok(path.to_path_buf())
            }
        },
    );
    assert!(!hit_limit);
    assert_eq!(chain, vec![PathBuf::from(r"\\?\UNC\localhost\C$\mount")]);
    assert!(
        !read_link_probes
            .iter()
            .chain(canonicalize_probes.iter())
            .any(|p| {
                let s = p.to_string_lossy();
                s.contains("secret") || s.contains("auth.json")
            }),
        "probes leaked past forbidden canonical prefix: rl={read_link_probes:?} canon={canonicalize_probes:?}"
    );
}

#[test]
fn step_symlink_halts_bare_nt_drive_prefix_before_attaching_tail() {
    let mut read_link_probes = Vec::new();
    let mut canonicalize_probes = Vec::new();
    let input = PathBuf::from("//localhost/C$/outside/bare-drive-link/public.txt");
    let (chain, hit_limit) = resolve_chain_with(
        input,
        true,
        &mut |path| {
            read_link_probes.push(path.to_path_buf());
            if path.ends_with("bare-drive-link") {
                Ok(PathBuf::from(r"\\?\C:"))
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "not a link",
                ))
            }
        },
        &mut |path| {
            canonicalize_probes.push(path.to_path_buf());
            Ok(path.to_path_buf())
        },
    );
    assert!(!hit_limit);
    assert_eq!(
        chain,
        vec![
            PathBuf::from("//localhost/C$/outside/bare-drive-link"),
            PathBuf::from(r"\\?\C:")
        ]
    );
    assert!(
        !read_link_probes
            .iter()
            .chain(canonicalize_probes.iter())
            .any(|p| p.to_string_lossy().contains("public.txt")),
        "bare NT drive target must halt before probing tail: rl={read_link_probes:?} canon={canonicalize_probes:?}"
    );
}
