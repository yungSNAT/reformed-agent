// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::{
    build_config, capture_u32, exec_failure_code, parse_proc_self_euid, resolve_trusted_program,
    should_chown,
};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[test]
fn defaults_and_overrides_match_entrypoint_contract() {
    let def = build_config(None, None, None).expect("default config");
    assert_eq!(def.app_home, PathBuf::from("/data"));
    assert_eq!(def.target_uid, 10_000);
    assert_eq!(def.target_gid, 10_000);
    assert!(!def.explicit_non_default_uid);

    let custom = build_config(
        Some(OsStr::new("/srv/hermes")),
        Some(OsStr::new("1001")),
        None,
    )
    .expect("custom uid");
    assert_eq!(custom.app_home, PathBuf::from("/srv/hermes"));
    assert_eq!(custom.target_uid, 1001);
    assert_eq!(custom.target_gid, 1001);
    assert!(custom.explicit_non_default_uid);

    let split_gid = build_config(
        Some(OsStr::new("")),
        Some(OsStr::new("10000")),
        Some(OsStr::new("2000")),
    )
    .expect("split gid");
    assert_eq!(split_gid.app_home, PathBuf::from("/data"));
    assert_eq!(split_gid.target_uid, 10_000);
    assert_eq!(split_gid.target_gid, 2000);
    assert!(!split_gid.explicit_non_default_uid);
}

#[test]
fn preserves_non_empty_whitespace_home_and_rejects_bad_ids() {
    let ws = build_config(Some(OsStr::new(" /srv/hermes ")), None, None).expect("ws home");
    assert_eq!(ws.app_home, PathBuf::from(" /srv/hermes "));
    for bad in [
        "0",
        "000",
        "4294967295",
        "not-a-uid",
        "  ",
        " 1001 ",
        "+1000",
        "-1",
        "4294967296",
    ] {
        assert!(
            build_config(None, Some(OsStr::new(bad)), None).is_err(),
            "{bad:?}"
        );
    }
    assert!(build_config(None, Some(OsStr::new("1000")), Some(OsStr::new("0"))).is_err());
    assert!(build_config(None, Some(OsStr::new("1000")), Some(OsStr::new("bad-gid"))).is_err());
    let padded = build_config(None, Some(OsStr::new("010000")), None).expect("leading zero");
    assert_eq!(padded.target_uid, 10_000);
    assert!(
        padded.explicit_non_default_uid,
        "shell compares the text, not the number"
    );
}

#[test]
fn exec_failures_use_the_shell_status() {
    use std::io::{Error, ErrorKind};
    assert_eq!(exec_failure_code(&Error::from(ErrorKind::NotFound)), 127);
    assert_eq!(
        exec_failure_code(&Error::from(ErrorKind::PermissionDenied)),
        126
    );
}

#[cfg(unix)]
#[test]
fn non_utf8_ids_are_rejected_not_defaulted() {
    use std::os::unix::ffi::OsStrExt;
    let bad = OsStr::from_bytes(b"10\xff01");
    assert!(build_config(None, Some(bad), None).is_err());
    assert!(build_config(None, Some(OsStr::new("1000")), Some(bad)).is_err());
}

#[test]
fn chown_predicate_matches_shell_branches() {
    assert!(should_chown(true, Some(10_000), 10_000));
    assert!(should_chown(false, Some(0), 10_000));
    assert!(should_chown(false, None, 10_000));
    assert!(!should_chown(false, Some(10_000), 10_000));
}

#[test]
fn parses_proc_self_euid_and_fails_closed() {
    use super::read_euid_from;
    assert_eq!(
        parse_proc_self_euid("Name:\thermes\nUid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\n"),
        Ok(0)
    );
    assert_eq!(
        parse_proc_self_euid(
            "Uid:\t1000\t1001\t1001\t1001\nGid:\t1000\t1000\t1000\t1000\nGroups:\t1000 \n"
        ),
        Ok(1001)
    );
    let (uid, gid) = (
        "Uid:\t1000\t1000\t1000\t1000\n",
        "Gid:\t1000\t1000\t1000\t1000\nGroups:\t1000 \n",
    );
    assert_eq!(parse_proc_self_euid(&format!("{uid}{gid}")), Ok(1000));
    for bad in [
        "",
        "Name:\thermes\n",
        "Uid:extra\t1000\t1000\t1000\t1000\n",
        "Uid:\t1000\n",
        "Uid:\t1000\troot\t1000\t1000\n",
        "Uid:\t0\t1000\t1000\t1000\n",
        "Uid:\t1000\t1000\t0\t1000\n",
    ] {
        assert!(
            parse_proc_self_euid(&format!("{bad}{gid}")).is_err(),
            "{bad:?}"
        );
    }
    for (bad, needle) in [
        ("", "missing Gid: line"),
        ("Gid:\t1000\n", "incomplete Gid: line"),
        ("Gid:\t0\t1000\t1000\t1000\n", "root group"),
        ("Gid:\t1000\t0\t1000\t1000\n", "root group"),
        ("Gid:\t1000\t1000\t0\t1000\n", "root group"),
    ] {
        let err = parse_proc_self_euid(&format!("{uid}{bad}")).unwrap_err();
        assert!(err.contains(needle), "{bad:?} -> {err}");
    }
    let missing = std::env::temp_dir().join(format!(
        "hermes-entrypoint-missing-status-{}",
        std::process::id()
    ));
    assert!(read_euid_from(&missing).is_err());
    let ok_file =
        std::env::temp_dir().join(format!("hermes-entrypoint-status-{}", std::process::id()));
    std::fs::write(
        &ok_file,
        "Uid:\t1201\t1201\t1201\t1201\nGid:\t1301\t1301\t1301\t1301\nGroups:\t \n",
    )
    .expect("write fixture");
    assert_eq!(read_euid_from(&ok_file), Ok(1201));
    let _ = std::fs::remove_file(&ok_file);
}

#[test]
fn non_root_start_refuses_a_supplementary_root_group() {
    let status = |uid: u32, groups: &str| {
        format!("Uid:\t{uid}\t{uid}\t{uid}\t{uid}\nGid:\t{uid}\t{uid}\t{uid}\t{uid}\n{groups}")
    };
    for good in ["Groups:\t \n", "Groups:\t1000 \n", "Groups:\t10 1000 \n"] {
        assert_eq!(
            parse_proc_self_euid(&status(1000, good)),
            Ok(1000),
            "{good:?}"
        );
    }
    for (bad, needle) in [
        ("Groups:\t0 \n", "supplementary group"),
        ("Groups:\t0 1000 \n", "supplementary group"),
        ("Groups:\t1000 0 \n", "supplementary group"),
        ("Groups:\t1000 root \n", "supplementary group"),
        ("", "missing Groups: line"),
    ] {
        let err = parse_proc_self_euid(&status(1000, bad)).unwrap_err();
        assert!(err.contains(needle), "{bad:?} -> {err}");
    }
    // Root drops its groups through gosu.
    assert_eq!(parse_proc_self_euid(&status(0, "Groups:\t0 \n")), Ok(0));
}

#[cfg(unix)]
struct TempFixture(PathBuf);

#[cfg(unix)]
impl TempFixture {
    fn new() -> Self {
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "hermes-entrypoint-unit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .expect("fixture dir");
        std::fs::create_dir(root.join("bin")).expect("bin dir");
        std::fs::create_dir(root.join("state")).expect("state dir");
        Self(root)
    }

    fn stub(&self, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let p = self.0.join("bin").join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}")).expect("stub");
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    }
}

#[cfg(unix)]
impl Drop for TempFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
#[test]
fn root_reconcile_prepares_gosu_and_refuses_bad_identity() {
    use super::{prepare_command_for, EntryConfig};
    use std::ffi::OsString;
    use std::os::unix::fs::symlink;

    let fx = TempFixture::new();
    let (bin, state, home) = (fx.0.join("bin"), fx.0.join("state"), fx.0.join("home"));
    fx.stub(
        "id",
        "d=$(dirname \"$0\")/../state\ncase \"$*\" in\n  \"-u hermes\") [ -f \"$d/u\" ] && printf '1201\\n' ;;\n  \"-g hermes\") [ -f \"$d/g\" ] && printf '1301\\n' ;;\n  *) exit 1 ;;\nesac\n",
    );
    fx.stub("getent", "exit 2\n");
    fx.stub(
        "groupadd",
        "d=$(dirname \"$0\")/../state\nn=${0##*/}\nprintf '%s %s\\n' \"$n\" \"$*\" >> \"$d/calls\"\ncase \"$n\" in groupmod) : > \"$d/g\" ;; usermod) : > \"$d/u\" ;; esac\n",
    );
    for name in ["useradd", "groupmod", "usermod", "chown"] {
        symlink("groupadd", bin.join(name)).expect("alias");
    }
    let cfg = EntryConfig {
        app_home: home.clone(),
        target_uid: 1201,
        target_gid: 1301,
        explicit_non_default_uid: true,
    };
    let argv = vec![OsString::from("reformed"), OsString::from("gateway")];
    let cmd = prepare_command_for(&argv, &cfg, 0, Some(&bin)).expect("root prepare");
    assert_eq!(
        cmd,
        Some((
            bin.join("gosu").into_os_string(),
            vec![
                OsString::from("1201:1301"),
                argv[0].clone(),
                argv[1].clone()
            ]
        ))
    );
    let calls = std::fs::read_to_string(state.join("calls")).expect("calls");
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        [
            "groupadd -o -g 1301 hermes",
            "useradd -m -o -u 1201 -g 1301 -s /bin/sh hermes",
            "groupmod -o -g 1301 hermes",
            "usermod -o -u 1201 -g 1301 hermes",
            &format!("chown -RP -- 1201:1301 {}", home.display()),
        ]
    );
    for (uid, gid, needle) in [
        (0, 1301, "refusing to run as root"),
        (1201, 0, "refusing to run as root"),
        (10_000, 1301, "does not match requested"),
    ] {
        fx.stub(
            "id",
            &format!("case \"$*\" in \"-u hermes\") printf '{uid}\\n' ;; \"-g hermes\") printf '{gid}\\n' ;; *) exit 1 ;; esac\n"),
        );
        let err = prepare_command_for(&argv, &cfg, 0, Some(&bin)).unwrap_err();
        assert!(err.contains(needle), "{uid}:{gid} -> {err}");
    }
}

#[cfg(unix)]
#[test]
fn current_euid_matches_the_owner_of_a_new_directory() {
    use super::{current_euid, dir_owner_uid};
    let fx = TempFixture::new();
    let owner = dir_owner_uid(&fx.0).expect("fixture owner");
    assert_eq!(current_euid(), Ok(owner));
}

#[test]
fn missing_tools_are_never_searched_for_on_path() {
    assert_eq!(
        resolve_trusted_program("__nonexistent_entrypoint_tool__", None),
        Path::new("/usr/bin/__nonexistent_entrypoint_tool__")
    );
}

#[test]
fn missing_id_command_returns_none() {
    assert_eq!(
        capture_u32("__nonexistent_entrypoint_tool__", &[OsStr::new("-u")], None),
        None
    );
}
