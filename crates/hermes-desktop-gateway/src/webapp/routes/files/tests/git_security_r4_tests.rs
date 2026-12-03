use std::ffi::CString;
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

use rustix::fs::FileType;

use super::super::fs::{open_dir_walk, stat_id};
use super::super::git::{
    open_repo, repo_dir, repo_status, rev_parse_ref, untracked_lines_pinned_until,
};
use super::super::git_validate::{discover_repo_until, open_dot_git_dir, snapshot_metadata_until};
use super::super::git_walk::{
    descend_worktree_dir_for_test, validate_git_metadata_with_refused, validate_head_with_refused,
    worktree_clean_of_refused_files, worktree_entry_kind, worktree_walk_for_test,
    MAX_GIT_META_DEPTH,
};
use super::super::roots::{RefusedEntry, Roots};
use super::{at, commit_all, roots, run, tree};

fn init_repo(dir: &std::path::Path) {
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
    run(dir, &["init", "-q", "-b", "main"]);
    commit_all(dir);
}

#[test]
fn pre_read_refused_inode_blocks_gitfile_and_dot_git() {
    let t = tree();
    let repo = t.root.join("proj");
    init_repo(&repo);
    let secret = t.root.join("secret_meta.txt");
    std::fs::write(&secret, "gitdir: ../proj/.git\n").unwrap();

    let wt = t.root.join("wt_gitfile");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::hard_link(&secret, wt.join(".git")).unwrap();
    let r = roots(&t);
    let wt_dir_clean = repo_dir(&at(&t, "wt_gitfile"), &r, Some(&t.root)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    assert!(discover_repo_until(&wt_dir_clean, &r.refused, false, deadline).is_some());

    let r_secret = Roots::new(std::slice::from_ref(&t.root), std::slice::from_ref(&secret));
    let wt_dir = repo_dir(&at(&t, "wt_gitfile"), &r_secret, Some(&t.root)).unwrap();
    assert!(discover_repo_until(&wt_dir, &r_secret.refused, false, deadline).is_none());

    let r_dotgit = Roots::new(
        std::slice::from_ref(&t.root),
        std::slice::from_ref(&repo.join(".git")),
    );
    let dir = repo_dir(&at(&t, "proj"), &r_dotgit, Some(&t.root)).unwrap();
    assert!(discover_repo_until(&dir, &r_dotgit.refused, false, deadline).is_none());
    let dir_clean = repo_dir(&at(&t, "proj"), &roots(&t), Some(&t.root)).unwrap();
    let blocked_by_path = [RefusedEntry {
        path: repo.join(".git"),
        dev_ino: None,
        case_insensitive: false,
        is_file: false,
    }];
    assert!(discover_repo_until(&dir_clean, &blocked_by_path, false, deadline).is_none());
    let top_fd = open_dir_walk(&repo).unwrap();
    let wrong_st = rustix::fs::fstat(&top_fd).unwrap();
    assert!(
        open_dot_git_dir(&top_fd, &repo, &wrong_st, &dir_clean, &blocked_by_path, &[]).is_none()
    );
    assert!(open_dot_git_dir(&top_fd, &repo, &wrong_st, &dir, &[], &[]).is_none());
}

#[test]
fn pre_read_refused_inode_blocks_head_commondir_and_snapshot() {
    let t = tree();
    let repo = t.root.join("proj");
    init_repo(&repo);
    let r = roots(&t);
    let dir_ok = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();
    let pinned = open_repo(&dir_ok, &r.refused).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let head_id = RefusedEntry::from_existing(repo.join(".git/HEAD"))
        .dev_ino
        .unwrap();
    let git_fd = open_dir_walk(&repo.join(".git")).unwrap();
    assert!(!validate_head_with_refused(&git_fd, &[head_id]));
    assert!(snapshot_metadata_until(&git_fd, &git_fd, &[head_id], deadline).is_none());

    let common_link = t.root.join("refused_common.txt");
    std::fs::write(&common_link, ".\n").unwrap();
    std::fs::hard_link(&common_link, repo.join(".git/commondir")).unwrap();
    let common_entry = RefusedEntry::from_existing(common_link);
    let common_id = common_entry.dev_ino.unwrap();
    assert!(snapshot_metadata_until(&git_fd, &git_fd, &[common_id], deadline).is_none());
    assert!(pinned.verified_dirs(&[common_entry]).is_none());
}

#[test]
fn refused_entry_is_file_flag_and_worktree_hardlink_walk() {
    let t = tree();
    let repo = t.root.join("proj");
    init_repo(&repo);
    let secret = t.root.join("secret_leaf.txt");
    std::fs::write(&secret, "SECRET=1\n").unwrap();

    let dir_entry = RefusedEntry::from_existing(t.hermes.clone());
    let file_entry = RefusedEntry::from_existing(secret.clone());
    let miss_entry = RefusedEntry::from_existing(t.root.join("missing.txt"));
    let sym = t.root.join("sym_leaf");
    std::os::unix::fs::symlink(&secret, &sym).unwrap();
    let sym_entry = RefusedEntry::from_existing(sym);
    assert!(!dir_entry.is_file);
    assert!(file_entry.is_file);
    assert!(!miss_entry.is_file);
    assert!(!sym_entry.is_file);

    std::fs::create_dir_all(repo.join("nested")).unwrap();
    std::fs::hard_link(&secret, repo.join("nested/leak.txt")).unwrap();
    std::os::unix::fs::symlink(repo.join("src/lib.rs"), repo.join("link.rs")).unwrap();
    let r_file = Roots::new(std::slice::from_ref(&t.root), std::slice::from_ref(&secret));
    let dir = repo_dir(&at(&t, "proj"), &r_file, Some(&t.root)).unwrap();
    assert!(repo_status(&dir, &r_file.refused).is_none());

    let top_fd = open_dir_walk(&repo).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    assert!(worktree_clean_of_refused_files(&top_fd, &[], deadline));
    std::fs::remove_file(repo.join("nested/leak.txt")).unwrap();
    let secret_id = file_entry.dev_ino.unwrap();
    assert!(worktree_clean_of_refused_files(
        &top_fd,
        &[secret_id],
        deadline
    ));
}

#[test]
fn worktree_walk_enforces_unknown_kinds_and_dir_errors() {
    let t = tree();
    let repo = t.root.join("proj");
    init_repo(&repo);
    let top_fd = open_dir_walk(&repo).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let dummy_id = [(0, 1)];

    let c_lib = CString::new("src").unwrap();
    assert_eq!(
        worktree_entry_kind(top_fd.as_fd(), &c_lib, FileType::Unknown),
        Some(FileType::Directory)
    );
    let c_miss = CString::new("no_such_entry").unwrap();
    assert_eq!(
        worktree_entry_kind(top_fd.as_fd(), &c_miss, FileType::Unknown),
        None
    );

    let sub_fd = open_dir_walk(&repo.join("src")).unwrap();
    let sub_id = stat_id(&rustix::fs::fstat(&sub_fd).unwrap());
    assert!(!descend_worktree_dir_for_test(
        top_fd.as_fd(),
        &c_lib,
        &[sub_id],
        deadline,
    ));
    let reg_name = CString::new("lib.rs").unwrap();
    assert!(!descend_worktree_dir_for_test(
        sub_fd.as_fd(),
        &reg_name,
        &dummy_id,
        deadline,
    ));
}

#[test]
fn worktree_walk_enforces_depth_entry_and_deadline_bounds() {
    let t = tree();
    let repo = t.root.join("proj");
    init_repo(&repo);
    let top_fd = open_dir_walk(&repo).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let dummy_id = [(0, 1)];

    let reg_fd = std::fs::File::open(repo.join("src/lib.rs")).unwrap();
    assert!(!worktree_walk_for_test(
        &reg_fd.into(),
        0,
        &dummy_id,
        10,
        deadline,
    ));
    assert!(!worktree_walk_for_test(
        &top_fd,
        MAX_GIT_META_DEPTH + 1,
        &dummy_id,
        10,
        deadline,
    ));
    assert!(!worktree_walk_for_test(&top_fd, 0, &dummy_id, 1, deadline));
    assert!(!worktree_clean_of_refused_files(
        &top_fd,
        &dummy_id,
        Instant::now() - Duration::from_secs(1),
    ));
}

#[test]
fn validate_git_metadata_rejects_sensitive_rel_paths_inside_git() {
    let t = tree();
    let repo = t.root.join("proj");
    init_repo(&repo);
    let r = roots(&t);
    let dir = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();
    let gfd = open_dir_walk(&repo.join(".git")).unwrap();

    // Non-sensitive `.env.example` branch file remains valid.
    std::fs::write(
        repo.join(".git/refs/heads/.env.example"),
        "0".repeat(40) + "\n",
    )
    .unwrap();
    assert!(validate_git_metadata_with_refused(&gfd, &gfd, true, &[]).is_some());
    std::fs::remove_file(repo.join(".git/refs/heads/.env.example")).unwrap();

    for rel in [
        "refs/heads/credentials",
        ".env",
        "auth.json",
        "refs/.ssh/id_ed25519",
    ] {
        let p = repo.join(".git").join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "x\n").unwrap();
        assert!(
            validate_git_metadata_with_refused(&gfd, &gfd, true, &[]).is_none(),
            "accepted sensitive git path {rel}"
        );
        assert!(repo_status(&dir, &r.refused).is_none());
        std::fs::remove_file(&p).unwrap();
    }
}

#[test]
fn rev_parse_ref_and_untracked_deadline_behave_cleanly() {
    let t = tree();
    let repo = t.root.join("proj");
    init_repo(&repo);
    std::fs::write(repo.join("extra.txt"), "one\ntwo\n").unwrap();
    let r = roots(&t);
    let dir = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();

    let sha = rev_parse_ref(&dir, &r.refused, "HEAD").unwrap();
    assert!(sha.len() >= 40);
    assert!(rev_parse_ref(&dir, &r.refused, "refs/heads/no-such-branch").is_none());

    let pinned = open_repo(&dir, &r.refused).unwrap();
    let expired = Instant::now();
    assert!(untracked_lines_pinned_until(&pinned, "extra.txt", &r.refused, expired).is_none());
    assert_eq!(
        untracked_lines_pinned_until(
            &pinned,
            "extra.txt",
            &r.refused,
            Instant::now() + Duration::from_secs(2),
        ),
        Some(2)
    );
}

#[cfg(target_os = "linux")]
mod linux_mount_tests {
    use super::super::super::git::open_repo;
    use super::super::super::git_mount::{
        mount_overlaps_refused, parse_mountinfo, read_self_mountinfo, MountInfo,
    };
    use super::super::super::git_sandbox_linux::{
        allow_system_path_with, check_repo_sandbox_isolation_with, create_ruleset_for_abi,
        landlock_abi,
    };
    use super::super::super::roots::RefusedEntry;
    use super::super::{at, repo_dir, roots, tree};
    use super::init_repo;
    use std::path::PathBuf;

    #[test]
    fn parse_mountinfo_unescapes_fields_and_rejects_malformed_lines() {
        let raw = b"10 1 8:16 / / rw - ext4 /dev/sda rw\n\
            11 10 8:17 /sub\\040a\\011b\\012c\\134d /mnt/pt\\040x rw - ext4 /dev/sdb rw\n\
            12 10 0:30 /p /mnt/pt\\040x rw - tmpfs none rw\n";
        let mounts = parse_mountinfo(raw).unwrap();
        assert_eq!(mounts.len(), 3);
        assert_eq!(mounts[1].root, PathBuf::from("/sub a\tb\nc\\d"));
        assert_eq!(mounts[1].mount_point, PathBuf::from("/mnt/pt x"));
        assert!(read_self_mountinfo().is_some());

        for bad in [
            &b"10 1 8:16 /\n"[..],
            &b"10 1 8:16 / / rw ext4 /dev/sda rw\n"[..],
            &b"10 1 \xff:0 / / rw - ext4 none rw\n"[..],
            &b"10 1 bad / / rw - ext4 none rw\n"[..],
            &b"10 1 a:1 / / rw - ext4 none rw\n"[..],
        ] {
            assert!(parse_mountinfo(bad).is_none());
        }
    }

    fn mount_fixture(t: &super::super::Tree) -> (Vec<RefusedEntry>, Vec<MountInfo>, u64, u64) {
        let dev_main = rustix::fs::makedev(8, 16);
        let dev_other = rustix::fs::makedev(0, 99);
        let r = vec![RefusedEntry {
            path: t.hermes.clone(),
            dev_ino: Some((i128::from(dev_main), 42)),
            case_insensitive: false,
            is_file: false,
        }];
        let base_mounts = vec![MountInfo {
            mount_id: 1,
            parent_id: 0,
            dev: dev_main,
            root: PathBuf::from("/"),
            mount_point: PathBuf::from("/"),
        }];
        (r, base_mounts, dev_main, dev_other)
    }

    #[test]
    fn mount_overlaps_refused_handles_missing_and_device_mismatches() {
        let t = tree();
        let (r, base_mounts, dev_main, dev_other) = mount_fixture(&t);

        assert!(!mount_overlaps_refused(&t.root, true, &[], None));
        assert!(mount_overlaps_refused(&t.root, true, &r, None));
        assert!(mount_overlaps_refused(&t.root, true, &r, Some(&[])));

        let r_unmounted = vec![RefusedEntry {
            path: PathBuf::from("relative/secret"),
            dev_ino: None,
            case_insensitive: false,
            is_file: false,
        }];
        assert!(mount_overlaps_refused(
            &t.root,
            true,
            &r_unmounted,
            Some(&base_mounts)
        ));

        let other_root = vec![
            MountInfo {
                mount_id: 1,
                parent_id: 0,
                dev: dev_main,
                root: PathBuf::from("/"),
                mount_point: PathBuf::from("/proj_only"),
            },
            MountInfo {
                mount_id: 2,
                parent_id: 1,
                dev: dev_other,
                root: PathBuf::from("/"),
                mount_point: t.root.clone(),
            },
        ];
        assert!(mount_overlaps_refused(
            std::path::Path::new("/proj_only"),
            true,
            &r,
            Some(&other_root),
        ));
    }

    #[test]
    fn mount_overlaps_refused_catches_bind_mounts() {
        let t = tree();
        let (r, base_mounts, dev_main, _) = mount_fixture(&t);

        let alias_child = MountInfo {
            mount_id: 2,
            parent_id: 1,
            dev: dev_main,
            root: t.hermes.join("sub"),
            mount_point: PathBuf::from("/mnt/alias_child"),
        };
        assert!(mount_overlaps_refused(
            std::path::Path::new("/mnt/alias_child"),
            true,
            &r,
            Some(&[base_mounts[0].clone(), alias_child]),
        ));
        let alias_parent = MountInfo {
            mount_id: 3,
            parent_id: 1,
            dev: dev_main,
            root: t.root.clone(),
            mount_point: PathBuf::from("/mnt/alias_parent"),
        };
        assert!(mount_overlaps_refused(
            std::path::Path::new("/mnt/alias_parent"),
            true,
            &r,
            Some(&[base_mounts[0].clone(), alias_parent]),
        ));
    }

    #[test]
    fn mount_overlaps_refused_catches_overlapping_submount() {
        let t = tree();
        let (r, base_mounts, _, dev_other) = mount_fixture(&t);
        let sub_path_overlap = vec![
            base_mounts[0].clone(),
            MountInfo {
                mount_id: 2,
                parent_id: 1,
                dev: dev_other,
                root: PathBuf::from("/"),
                mount_point: t.root.join("proj/sub_vault"),
            },
        ];
        let r_sub_vault = vec![RefusedEntry {
            path: t.root.join("proj/sub_vault/inner"),
            dev_ino: None,
            case_insensitive: false,
            is_file: false,
        }];
        assert!(mount_overlaps_refused(
            &t.root.join("proj"),
            true,
            &r_sub_vault,
            Some(&sub_path_overlap),
        ));
        let sub_missing = vec![
            base_mounts[0].clone(),
            MountInfo {
                mount_id: 3,
                parent_id: 1,
                dev: dev_other,
                root: PathBuf::from("/"),
                mount_point: t.root.join("proj/vanished_sub"),
            },
        ];
        assert!(mount_overlaps_refused(
            &t.root.join("proj"),
            true,
            &r,
            Some(&sub_missing),
        ));
    }

    #[test]
    fn mount_overlaps_refused_allows_clean_submount() {
        let t = tree();
        let clean_sub = t.root.join("proj/clean_sub");
        std::fs::create_dir_all(&clean_sub).unwrap();
        let (r, base_mounts, _, dev_other) = mount_fixture(&t);
        let sub_clean = vec![
            base_mounts[0].clone(),
            MountInfo {
                mount_id: 4,
                parent_id: 1,
                dev: dev_other,
                root: PathBuf::from("/"),
                mount_point: clean_sub,
            },
        ];
        assert!(!mount_overlaps_refused(
            &t.root.join("proj"),
            true,
            &r,
            Some(&sub_clean),
        ));
    }

    #[test]
    fn sandbox_paths_and_repo_isolation_fail_closed_on_missing_or_aliasing_mountinfo() {
        let abi = landlock_abi();
        if abi >= 1 {
            let t = tree();
            let repo = t.root.join("proj");
            init_repo(&repo);
            let r = roots(&t);
            let dir = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();
            let pinned = open_repo(&dir, &r.refused).unwrap();
            let (ruleset, _) = create_ruleset_for_abi(
                std::path::Path::new("/usr/bin/git"),
                &pinned,
                abi,
                &r.refused,
            )
            .unwrap();

            assert!(allow_system_path_with(
                &ruleset,
                &repo,
                rustix::fs::FileType::Directory,
                1,
                &r.refused,
                None
            )
            .is_none());
            assert!(check_repo_sandbox_isolation_with(&pinned, &r.refused, None).is_none());

            let mounts = read_self_mountinfo().unwrap();
            assert!(
                check_repo_sandbox_isolation_with(&pinned, &r.refused, Some(&mounts)).is_some()
            );
        }
    }
}
