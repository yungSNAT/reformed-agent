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
    use super::super::super::git_sandbox_linux::{
        allow_system_path_with, create_ruleset_for_abi, elf_deps, hardlinked_refused_file_ids,
        landlock_abi, runtime_files,
    };
    use super::super::super::git_validate::discover_repo_with_mounts;
    use super::super::super::git_walk::dir_clean_of_refused_files;
    use super::super::super::roots::RefusedEntry;
    use super::super::{at, roots, tree};
    use super::init_r5_repo;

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
        let files = runtime_files(std::path::Path::new("/usr/bin/git"));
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
        let git = std::fs::read("/usr/bin/git").unwrap();
        assert!(elf_deps(&git[..64]).is_none());
        let mut img = vec![0u8; 64 + 56];
        img[..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1]);
        assert_eq!(elf_deps(&img[..64]), Some((None, Vec::new())));
        img[0x20] = 64;
        img[0x38] = 1;
        img[64] = 2;
        assert!(elf_deps(&img).is_none());
    }

    fn setup_ruleset(t: &super::super::Tree, abi: i64) -> Option<std::os::fd::OwnedFd> {
        let repo = t.root.join("proj");
        init_r5_repo(&repo);
        let r = roots(t);
        let dir = repo_dir(&at(t, "proj"), &r, Some(&t.root)).unwrap();
        let pinned = open_repo(&dir, &r.refused).unwrap();
        create_ruleset_for_abi(
            std::path::Path::new("/usr/bin/git"),
            &pinned,
            abi,
            &r.refused,
        )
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
                    std::fs::metadata(&secret).unwrap().dev(),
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
