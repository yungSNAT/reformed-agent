use std::time::{Duration, Instant};

use super::super::git::{open_repo, repo_dir, repo_status_pinned_until_with};
use super::super::git_validate::load_mount_snapshot;
use super::{at, commit_all, roots, run, tree};

fn init_r5_repo(dir: &std::path::Path) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub fn r5() {}\n").unwrap();
    run(dir, &["init", "-q", "-b", "main"]);
    commit_all(dir);
}

#[test]
fn repo_status_pinned_until_rejects_expired_deadline_after_default_branch() {
    let t = tree();
    let repo = t.root.join("proj");
    init_r5_repo(&repo);
    let r = roots(&t);
    let dir = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();
    let pinned = open_repo(&dir, &r.refused).unwrap();
    let mounts = load_mount_snapshot(&[]);
    assert!(pinned.verified_dirs_with(&[], &mounts).is_some());

    let deadline = Instant::now() + Duration::from_millis(250);
    let out = repo_status_pinned_until_with(&pinned, &r.refused, deadline, || {
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    assert!(out.is_none());
}

#[cfg(target_os = "linux")]
mod linux_r5_tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use super::super::super::fs::open_dir_walk;
    use super::super::super::git::{open_repo, repo_dir};
    use super::super::super::git_mount::{
        mount_overlaps_refused, parse_mountinfo, read_self_mountinfo, MountInfo,
    };
    use super::super::super::git_sandbox::resolve_git_binary;
    use super::super::super::git_sandbox_linux::{
        allow_system_path_with, create_ruleset_for_abi, dir_shares_device, elf_deps,
        hardlinked_refused_file_ids, landlock_abi, multiarch, musl_path_file, runtime_files,
        ElfDeps,
    };
    use super::super::super::git_validate::discover_repo_with_mounts;
    use super::super::super::git_walk::dir_clean_of_refused_files;
    use super::super::super::roots::RefusedEntry;
    use super::super::{at, roots, tree};
    use super::init_r5_repo;

    /// The mountinfo device of the mount covering `path`. On btrfs it differs from `st_dev`, and
    /// a submount whose device is a refused file's `st_dev` is refused as a possible alias.
    fn covering_mount_dev(path: &std::path::Path, mounts: &[MountInfo]) -> u64 {
        mounts
            .iter()
            .filter(|m| path.starts_with(&m.mount_point))
            .max_by_key(|m| m.mount_point.as_os_str().len())
            .unwrap()
            .dev
    }

    fn mi(mount_id: u64, parent_id: u64, dev: u64, root: PathBuf, mp: PathBuf) -> MountInfo {
        MountInfo {
            mount_id,
            parent_id,
            dev,
            root,
            mount_point: mp,
        }
    }

    #[test]
    fn parse_mountinfo_reads_ids_and_guards_high_octal_escapes() {
        let raw = b"10 1 8:16 / / rw - ext4 /dev/sda rw\n\
            11 10 8:17 /sub\\400\\777\\040ok /mnt/x rw - ext4 /dev/sdb rw\n";
        let mounts = parse_mountinfo(raw).unwrap();
        assert_eq!(mounts[0].mount_id, 10);
        assert_eq!(mounts[0].parent_id, 1);
        assert_eq!(mounts[1].mount_id, 11);
        assert_eq!(mounts[1].parent_id, 10);
        assert_eq!(mounts[1].root, PathBuf::from("/sub\\400\\777 ok"));

        for bad in [
            &b"bad 1 8:16 / / rw - ext4 none rw\n"[..],
            &b"1 bad 8:16 / / rw - ext4 none rw\n"[..],
        ] {
            assert!(parse_mountinfo(bad).is_none());
        }
    }

    #[test]
    fn mount_overlaps_refused_catches_refused_side_submounts() {
        let t = tree();
        let d_main = rustix::fs::makedev(8, 16);
        let d_vault = rustix::fs::makedev(0, 99);
        let r = vec![RefusedEntry {
            path: t.hermes.clone(),
            dev_ino: Some((i128::from(d_main), 42)),
            case_insensitive: false,
            is_file: false,
        }];
        let mounts = vec![
            mi(1, 0, d_main, PathBuf::from("/"), PathBuf::from("/")),
            mi(
                2,
                1,
                d_vault,
                PathBuf::from("/vault_sub"),
                t.hermes.join("vault"),
            ),
            mi(
                3,
                1,
                d_vault,
                PathBuf::from("/vault_sub/inner"),
                PathBuf::from("/mnt/inner_alias"),
            ),
            mi(
                4,
                1,
                d_vault,
                PathBuf::from("/"),
                PathBuf::from("/mnt/parent_vault"),
            ),
        ];
        assert!(mount_overlaps_refused(
            std::path::Path::new("/mnt/inner_alias"),
            true,
            &r,
            Some(&mounts),
        ));
        assert!(mount_overlaps_refused(
            std::path::Path::new("/mnt/parent_vault"),
            true,
            &r,
            Some(&mounts),
        ));
    }

    #[test]
    fn longest_covering_mount_handles_stacked_mounts_and_dev_mismatch() {
        let t = tree();
        let dir = t.root.join("stacked");
        std::fs::create_dir_all(&dir).unwrap();
        let real_dev = std::fs::metadata(&dir).unwrap().dev();
        let other_dev = real_dev ^ 1;
        let r = vec![RefusedEntry::from_existing(t.hermes.clone())];

        let stacked_ok = vec![
            mi(1, 0, real_dev, PathBuf::from("/"), PathBuf::from("/")),
            mi(2, 1, other_dev, t.hermes.clone(), dir.clone()),
            mi(3, 2, real_dev, PathBuf::from("/clean"), dir.clone()),
        ];
        assert!(!mount_overlaps_refused(&dir, true, &r, Some(&stacked_ok)));

        let stacked_wrong_dev = vec![
            mi(1, 0, real_dev, PathBuf::from("/"), PathBuf::from("/")),
            mi(2, 1, real_dev, PathBuf::from("/a"), dir.clone()),
            mi(3, 2, other_dev, PathBuf::from("/b"), dir.clone()),
        ];
        assert!(mount_overlaps_refused(
            &dir,
            true,
            &r,
            Some(&stacked_wrong_dev)
        ));

        let ambig = vec![
            mi(1, 0, real_dev, PathBuf::from("/"), PathBuf::from("/")),
            mi(2, 1, real_dev, PathBuf::from("/a"), dir.clone()),
            mi(3, 1, real_dev, PathBuf::from("/b"), dir.clone()),
        ];
        assert!(mount_overlaps_refused(&dir, true, &r, Some(&ambig)));
    }

    #[test]
    fn runtime_files_are_the_loader_and_git_libraries_only() {
        let git_bin = resolve_git_binary().unwrap();
        let files = runtime_files(&git_bin);
        assert!(files.iter().all(|f| !f.is_dir()), "{files:?}");
        assert!(
            files
                .iter()
                .any(|f| f.file_name().is_some_and(|n| n == "libc.so.6")),
            "{files:?}"
        );
        let cache_only = [PathBuf::from("/etc/ld.so.cache")];
        assert_eq!(
            runtime_files(std::path::Path::new("/nonexistent")),
            cache_only
        );

        assert!(elf_deps(b"#!/bin/sh").is_none());
        let git = std::fs::read(&git_bin).unwrap();
        assert!(elf_deps(&git[..64]).is_none());
        let mut img = vec![0u8; 64 + 56];
        img[..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1]);
        assert_eq!(elf_deps(&img[..64]), Some(ElfDeps::default()));
        img[0x20] = 64;
        img[0x38] = 1;
        img[64] = 2;
        assert!(elf_deps(&img).is_none());
    }

    /// A little-endian ELF64 image with a loader, one `PT_LOAD` mapped at 0x1000 and the given
    /// dynamic entries, each naming a string in the string table.
    fn synthetic_elf(interp: &str, dynamic: &[(u64, &str)]) -> Vec<u8> {
        let strs_at = 64 + 3 * 56;
        let mut strs = vec![0u8];
        let mut intern = |s: &str| {
            let at = strs.len() as u64;
            strs.extend_from_slice(s.as_bytes());
            strs.push(0);
            at
        };
        let interp_at = strs_at as u64 + intern(interp);
        let mut dyns: Vec<(u64, u64)> = dynamic.iter().map(|&(t, s)| (t, intern(s))).collect();
        dyns.extend([(5, 0x1000 + strs_at as u64), (0, 0)]);
        let dyn_at = strs_at + strs.len();
        let dyn_len = (dyns.len() * 16) as u64;
        let mut img = vec![0u8; 64];
        img[..6].copy_from_slice(b"\x7fELF\x02\x01");
        img[0x20] = 64;
        img[0x38] = 3;
        for (p_type, offset, vaddr, filesz) in [
            (3u32, interp_at, 0u64, interp.len() as u64 + 1),
            (1, 0, 0x1000, dyn_at as u64 + dyn_len),
            (2, dyn_at as u64, 0, dyn_len),
        ] {
            let mut ph = [0u8; 56];
            ph[..4].copy_from_slice(&p_type.to_le_bytes());
            ph[8..16].copy_from_slice(&offset.to_le_bytes());
            ph[16..24].copy_from_slice(&vaddr.to_le_bytes());
            ph[32..40].copy_from_slice(&filesz.to_le_bytes());
            img.extend_from_slice(&ph);
        }
        img.extend_from_slice(&strs);
        for (tag, val) in dyns {
            img.extend_from_slice(&tag.to_le_bytes());
            img.extend_from_slice(&val.to_le_bytes());
        }
        img
    }

    #[test]
    fn elf_deps_reads_needed_and_search_paths_of_a_synthetic_image() {
        let img = synthetic_elf(
            "/lib/ld-musl-x86_64.so.1",
            &[
                (1, "libz.so.1"),
                (29, "$ORIGIN/../lib:/opt/rt"),
                (15, "/opt/old"),
            ],
        );
        let want = ElfDeps {
            interp: Some("/lib/ld-musl-x86_64.so.1".into()),
            needed: vec!["libz.so.1".into()],
            search: vec!["$ORIGIN/../lib:/opt/rt".into()],
        };
        assert_eq!(elf_deps(&img), Some(want));
        // DT_RPATH counts only without DT_RUNPATH, as for the loader.
        let rpath_only = synthetic_elf("/lib/ld.so", &[(15, "/opt/old")]);
        let search = elf_deps(&rpath_only).unwrap().search;
        assert_eq!(search, ["/opt/old"]);

        assert_eq!(multiarch("x86_64", true), "x86_64-linux-gnu");
        assert_eq!(multiarch("powerpc64", true), "powerpc64le-linux-gnu");
        assert_eq!(multiarch("powerpc64", false), "powerpc64-linux-gnu");
        assert_eq!(
            musl_path_file("/lib/ld-musl-aarch64.so.1"),
            Some(PathBuf::from("/etc/ld-musl-aarch64.path"))
        );
        assert_eq!(musl_path_file("/lib64/ld-linux-x86-64.so.2"), None);
    }

    #[test]
    fn runtime_files_resolve_runpath_and_skip_unsafe_or_missing_names() {
        let t = tree();
        let lib_dir = t.outside.join("rt");
        std::fs::create_dir_all(&lib_dir).unwrap();
        // Not an ELF: granted, then skipped without a closure of its own.
        std::fs::write(lib_dir.join("libfake.so"), "not an ELF").unwrap();
        std::fs::write(lib_dir.join("escape.so"), "").unwrap();
        let runpath = format!("$ORIGIN/lib:relative:{}", lib_dir.display());
        let bin = t.outside.join("git");
        let musl_loader = "/lib/ld-musl-x86_64.so.1";
        std::fs::write(
            &bin,
            synthetic_elf(
                musl_loader,
                &[
                    (1, "libfake.so"),
                    (1, "libmissing.so.9"),
                    (1, "/etc/passwd"),
                    (1, "../rt/escape.so"),
                    (29, &runpath),
                ],
            ),
        )
        .unwrap();
        let files = runtime_files(&bin);
        assert!(files.contains(&lib_dir.join("libfake.so")), "{files:?}");
        let musl_loader = PathBuf::from(musl_loader);
        assert_eq!(files.contains(&musl_loader), musl_loader.is_file());
        for refused in ["/etc/passwd", "escape.so", "libmissing.so.9", "relative"] {
            assert!(
                !files.iter().any(|f| f.to_string_lossy().contains(refused)),
                "{refused}: {files:?}"
            );
        }
        let musl_path = PathBuf::from("/etc/ld-musl-x86_64.path");
        assert_eq!(files.contains(&musl_path), musl_path.is_file());

        // A loader that is a directory or a relative path is never granted.
        for interp in [lib_dir.to_str().unwrap(), "Cargo.toml"] {
            std::fs::write(&bin, synthetic_elf(interp, &[])).unwrap();
            let cache_only = [PathBuf::from("/etc/ld.so.cache")];
            assert_eq!(runtime_files(&bin), cache_only, "{interp}");
        }
    }

    #[test]
    fn dir_shares_device_compares_submount_st_dev_and_fails_closed() {
        let t = tree();
        let real = t.outside.clone();
        let sub = real.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let sub_dev = i128::from(std::fs::metadata(&sub).unwrap().dev());
        let other_dev = sub_dev + 1;
        // No real device: only the mount point's `st_dev` can match, as on btrfs.
        let no_dev = u64::MAX;
        let elsewhere = mi(
            1,
            0,
            no_dev,
            PathBuf::from("/"),
            PathBuf::from("/nonexistent"),
        );
        let at_sub = mi(2, 0, no_dev, PathBuf::from("/"), sub.clone());
        let at_missing = mi(3, 0, no_dev, PathBuf::from("/"), real.join("missing"));
        let shares = |dev: i128, mounts: &[MountInfo]| {
            dir_shares_device(&real, other_dev + 1, &[(dev, 1)], Some(mounts))
        };
        assert!(shares(sub_dev, &[elsewhere.clone(), at_sub.clone()]));
        assert!(!shares(other_dev, &[elsewhere.clone(), at_sub]));
        assert!(shares(other_dev, &[elsewhere.clone(), at_missing]));
        assert!(!shares(other_dev, &[elsewhere]));
    }

    #[test]
    fn allow_system_path_with_refuses_a_dir_given_no_dir_access() {
        let fd: std::os::fd::OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let dir = std::path::Path::new("/usr");
        assert!(allow_system_path_with(&fd, dir, 0, 1, &[], None).is_none());
    }

    #[test]
    fn allow_system_path_with_reads_mounts_when_the_dir_is_on_another_device() {
        let abi = landlock_abi();
        let shm = tempfile::tempdir_in("/dev/shm").ok().filter(|_| abi >= 1);
        if let Some(shm) = shm {
            let t = tree();
            let ruleset = setup_ruleset(&t, abi).unwrap();
            let secret = t.outside.join("secret.txt");
            std::fs::hard_link(&secret, t.outside.join("other.txt")).unwrap();
            let secret_dev = std::fs::metadata(&secret).unwrap().dev();
            let dir = std::fs::canonicalize(shm.path()).unwrap();
            if std::fs::metadata(&dir).unwrap().dev() != secret_dev {
                std::fs::write(dir.join("first"), "").unwrap();
                let linked = RefusedEntry::from_existing(secret);
                let mut mounts = read_self_mountinfo().unwrap();
                mounts.push(mi(
                    999,
                    1,
                    covering_mount_dev(&linked.path, &mounts),
                    PathBuf::from("/unrelated_subroot"),
                    dir.join("first"),
                ));
                assert!(allow_system_path_with(
                    &ruleset,
                    &dir,
                    1,
                    1,
                    std::slice::from_ref(&linked),
                    Some(&mounts),
                )
                .is_some());
            }
        }
    }

    fn setup_ruleset(t: &super::super::Tree, abi: i64) -> Option<std::os::fd::OwnedFd> {
        let repo = t.root.join("proj");
        init_r5_repo(&repo);
        let r = roots(t);
        let dir = repo_dir(&at(t, "proj"), &r, Some(&t.root)).unwrap();
        let pinned = open_repo(&dir, &r.refused).unwrap();
        create_ruleset_for_abi(&resolve_git_binary().unwrap(), &pinned, abi, &r.refused)
            .map(|(rs, _)| rs)
    }

    #[test]
    fn hardlinked_refused_file_ids_and_clean_runtime_dirs() {
        let abi = landlock_abi();
        if abi >= 1 {
            let t = tree();
            let ruleset = setup_ruleset(&t, abi).unwrap();
            let secret = t.outside.join("secret.txt");
            let runtime_dir = t.outside.join("rt");
            std::fs::create_dir_all(&runtime_dir).unwrap();
            let single = RefusedEntry::from_existing(secret.clone());
            assert!(hardlinked_refused_file_ids(std::slice::from_ref(&single)).is_empty());

            let rt_fd = open_dir_walk(&runtime_dir).unwrap();
            let dl = Instant::now() + Duration::from_secs(2);
            assert!(dir_clean_of_refused_files(&rt_fd, &[], dl));

            std::fs::hard_link(&secret, runtime_dir.join("leak.so")).unwrap();
            let linked = RefusedEntry::from_existing(secret.clone());
            let linked_ids = hardlinked_refused_file_ids(std::slice::from_ref(&linked));
            assert_eq!(linked_ids.len(), 1);
            assert!(!dir_clean_of_refused_files(&rt_fd, &linked_ids, dl));

            let mounts = read_self_mountinfo().unwrap();
            assert!(allow_system_path_with(
                &ruleset,
                &runtime_dir,
                1,
                1,
                std::slice::from_ref(&linked),
                Some(&mounts),
            )
            .is_none());

            std::fs::remove_file(runtime_dir.join("leak.so")).unwrap();
            std::fs::hard_link(&secret, t.outside.join("other.txt")).unwrap();
            assert!(allow_system_path_with(
                &ruleset,
                &runtime_dir,
                1,
                1,
                std::slice::from_ref(&linked),
                Some(&mounts),
            )
            .is_some());
        }
    }

    #[test]
    fn allow_system_path_with_checks_submount_device() {
        let abi = landlock_abi();
        if abi >= 1 {
            let t = tree();
            let ruleset = setup_ruleset(&t, abi).unwrap();
            let secret = t.outside.join("secret.txt");
            std::fs::hard_link(&secret, t.outside.join("other.txt")).unwrap();
            let linked = RefusedEntry::from_existing(secret.clone());
            let mounts = read_self_mountinfo().unwrap();

            let ld_conf_d = std::path::Path::new("/etc/ld.so.conf.d");
            if let Some(Ok(first)) = std::fs::read_dir(ld_conf_d).ok().and_then(|mut d| d.next()) {
                let mut sub_match = mounts.clone();
                sub_match.push(mi(
                    999,
                    1,
                    covering_mount_dev(&secret, &mounts),
                    PathBuf::from("/unrelated_subroot"),
                    first.path(),
                ));
                assert!(allow_system_path_with(
                    &ruleset,
                    ld_conf_d,
                    1,
                    1,
                    std::slice::from_ref(&linked),
                    Some(&sub_match),
                )
                .is_some());
            }
        }
    }

    #[test]
    fn allow_system_path_with_rejects_opaque_dir_and_tracks_missing_file() {
        let abi = landlock_abi();
        if abi >= 1 {
            let t = tree();
            let ruleset = setup_ruleset(&t, abi).unwrap();
            let secret = t.outside.join("secret.txt");
            std::fs::hard_link(&secret, t.outside.join("other.txt")).unwrap();
            let linked = RefusedEntry::from_existing(secret);
            let mounts = read_self_mountinfo().unwrap();

            let opaque = t.outside.join("opaque_rt");
            std::fs::create_dir_all(&opaque).unwrap();
            std::fs::set_permissions(&opaque, std::fs::Permissions::from_mode(0o000)).unwrap();
            let res_opaque = allow_system_path_with(
                &ruleset,
                &opaque,
                1,
                1,
                std::slice::from_ref(&linked),
                Some(&mounts),
            );
            std::fs::set_permissions(&opaque, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(res_opaque.is_none());

            let missing_file = RefusedEntry {
                path: t.outside.join("gone.txt"),
                dev_ino: linked.dev_ino,
                case_insensitive: false,
                is_file: true,
            };
            assert_eq!(hardlinked_refused_file_ids(&[missing_file]).len(), 1);
        }
    }

    #[test]
    fn pre_read_mount_checks_reject_mounted_top_gitdir_and_commondir() {
        let t = tree();
        let repo = t.root.join("proj");
        init_r5_repo(&repo);
        let r = roots(&t);
        let dir = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();
        let dl = Instant::now() + Duration::from_secs(5);
        assert!(discover_repo_with_mounts(&dir, &r.refused, false, dl, &None).is_none());

        let pinned = open_repo(&dir, &r.refused).unwrap();
        assert!(pinned.verified_dirs_with(&r.refused, &None).is_none());

        // Separate `git_dir` / `common_dir` mount aliases fail BEFORE reading `commondir` / `HEAD`.
        let ext_git = t.root.join("ext_git");
        let ext_common = t.root.join("ext_common");
        std::fs::create_dir_all(ext_common.join("objects")).unwrap();
        std::fs::create_dir_all(ext_common.join("refs")).unwrap();
        std::fs::create_dir_all(&ext_git).unwrap();
        std::fs::write(ext_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let wt = t.root.join("wt_mnt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: ../ext_git\n").unwrap();
        std::fs::write(ext_git.join("commondir"), "../ext_common\n").unwrap();
        let wt_dir = repo_dir(&at(&t, "wt_mnt"), &r, Some(&t.root)).unwrap();

        let dev_a = std::fs::metadata(&t.hermes).unwrap().dev();
        let dev_b = dev_a ^ 1;
        let clean = Some(vec![
            mi(1, 0, dev_a, PathBuf::from("/"), PathBuf::from("/")),
            mi(2, 1, dev_b, PathBuf::from("/ok_git"), ext_git.clone()),
            mi(3, 1, dev_b, PathBuf::from("/ok_com"), ext_common.clone()),
        ]);
        assert!(discover_repo_with_mounts(&wt_dir, &r.refused, false, dl, &clean).is_some());

        let git_mounted = Some(vec![
            mi(1, 0, dev_a, PathBuf::from("/"), PathBuf::from("/")),
            mi(2, 1, dev_a, t.hermes.clone(), ext_git.clone()),
        ]);
        assert!(discover_repo_with_mounts(&wt_dir, &r.refused, false, dl, &git_mounted).is_none());

        let common_mounted = Some(vec![
            mi(1, 0, dev_a, PathBuf::from("/"), PathBuf::from("/")),
            mi(2, 1, dev_b, PathBuf::from("/ok_git"), ext_git),
            mi(3, 1, dev_a, t.hermes.clone(), ext_common),
        ]);
        assert!(
            discover_repo_with_mounts(&wt_dir, &r.refused, false, dl, &common_mounted).is_none()
        );
    }
}
