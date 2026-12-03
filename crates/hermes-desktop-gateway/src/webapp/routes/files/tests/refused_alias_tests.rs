use std::path::PathBuf;
use std::time::{Duration, Instant};

use axum::http::StatusCode;

use super::super::data_url;
use super::super::git::{open_repo, repo_dir};
use super::super::refused_alias::linked_refused_tree_ids;
use super::super::roots::{resolve, RefusedEntry};
use super::{at, commit_all, roots, run, tree};

#[test]
fn a_hard_link_into_a_refused_tree_is_not_read_and_other_links_are() {
    let t = tree();
    let proj = t.root.join("proj");
    std::fs::hard_link(t.hermes.join("auth.json"), proj.join("leak.json")).unwrap();
    std::fs::hard_link(proj.join("src/main.rs"), proj.join("twin.rs")).unwrap();
    let r = roots(&t);
    let read = |rel: &str| data_url(&resolve(&at(&t, rel), &r, None).unwrap(), &[]);
    assert_eq!(read("proj/leak.json").unwrap_err().0, StatusCode::FORBIDDEN);
    assert!(read("proj/twin.rs").unwrap().1.is_some());
}

#[test]
fn git_refuses_to_start_beside_a_hard_link_into_a_refused_tree() {
    let t = tree();
    let repo = t.root.join("proj");
    run(&repo, &["init", "-q", "-b", "main"]);
    commit_all(&repo);
    let r = roots(&t);
    let dir = repo_dir(&at(&t, "proj"), &r, Some(&t.root)).unwrap();
    let pinned = open_repo(&dir, &r.refused).unwrap();
    let deadline = || Instant::now() + Duration::from_secs(5);
    std::fs::write(repo.join(".git/plain"), "x").unwrap();
    assert!(pinned.snapshot_and_verify(&r.refused, deadline()).is_some());
    for leak in [repo.join("leak.json"), repo.join(".git/leak")] {
        std::fs::hard_link(t.hermes.join("auth.json"), &leak).unwrap();
        let snapshot = pinned.snapshot_and_verify(&r.refused, deadline());
        assert!(snapshot.is_none(), "{leak:?}");
        std::fs::remove_file(&leak).unwrap();
    }
}

#[test]
fn the_refused_tree_walk_finds_linked_files_and_fails_closed() {
    let t = tree();
    let r = roots(&t);
    let later = Instant::now() + Duration::from_secs(5);
    let sub = t.hermes.join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("k"), "k").unwrap();
    assert_eq!(linked_refused_tree_ids(&r.refused, later), Some(vec![]));
    std::fs::hard_link(sub.join("k"), sub.join("k2")).unwrap();
    let linked = linked_refused_tree_ids(&r.refused, later).unwrap();
    assert_eq!(linked.len(), 2, "{linked:?}");
    assert_eq!(linked_refused_tree_ids(&r.refused, Instant::now()), None);
    let entry = |path: PathBuf| RefusedEntry {
        path,
        dev_ino: Some((0, 0)),
        case_insensitive: false,
        is_file: false,
    };
    for moved in [t.hermes.clone(), t.root.join("gone")] {
        assert_eq!(linked_refused_tree_ids(&[entry(moved)], later), None);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    use super::super::super::fs::{open_resolved, stat_id, verify_opened_containment_with};
    use super::super::super::git_mount::{read_self_mountinfo, MountInfo};
    use super::super::super::git_sandbox::resolve_git_binary;
    use super::super::super::git_sandbox_elf::{read_pinned, runtime_files, runtime_files_with};
    use super::super::super::roots::{resolve, Refusal, RefusedEntry};
    use super::super::{at, roots, tree};

    #[test]
    fn a_mount_of_part_of_a_refused_tree_is_refused_on_direct_routes() {
        let t = tree();
        let bind = t.root.join("proj/bind");
        std::fs::create_dir_all(&bind).unwrap();
        std::fs::write(bind.join("f.txt"), "x").unwrap();
        let dev = std::fs::metadata(&t.root).unwrap().dev();
        let mount = |mount_id, parent_id, root: PathBuf, mount_point: &Path| MountInfo {
            mount_id,
            parent_id,
            dev,
            root,
            mount_point: mount_point.to_path_buf(),
        };
        let base = mount(1, 0, PathBuf::from("/"), Path::new("/"));
        let aliased = vec![base.clone(), mount(2, 1, t.hermes.join("sub"), &bind)];
        let r = roots(&t);
        for rel in ["proj/bind", "proj/bind/f.txt"] {
            let res = resolve(&at(&t, rel), &r, None).unwrap();
            let opened = open_resolved(&res).unwrap();
            let check = |mounts: Option<Vec<MountInfo>>| {
                verify_opened_containment_with(&opened, &res, &mounts)
            };
            assert_eq!(
                check(Some(aliased.clone())),
                Err(Refusal::Sensitive),
                "{rel}"
            );
            assert_eq!(check(None), Err(Refusal::Sensitive), "{rel}");
            assert_eq!(check(Some(vec![base.clone()])), Ok(()), "{rel}");
        }
    }

    #[test]
    fn runtime_files_never_read_a_refused_object() {
        let git_bin = resolve_git_binary().unwrap();
        let mounts = read_self_mountinfo();
        let files = runtime_files(&git_bin, &[], None).unwrap();
        let libc = files
            .into_iter()
            .find(|(f, _)| f.file_name().is_some_and(|n| n == "libc.so.6"))
            .unwrap();
        for target in [git_bin.clone(), std::fs::canonicalize(libc.0).unwrap()] {
            let refused = [RefusedEntry::from_existing(target.clone())];
            let mut read = Vec::new();
            let granted = runtime_files_with(&git_bin, &refused, mounts.as_deref(), |fd| {
                read.push(stat_id(&rustix::fs::fstat(fd).unwrap()));
                read_pinned(fd)
            });
            assert!(granted.is_none(), "{target:?}");
            let target_id = stat_id(&rustix::fs::stat(&target).unwrap());
            assert!(!read.contains(&target_id), "{target:?} was read");
        }
        let t = tree();
        let other = [RefusedEntry::from_existing(t.outside.join("secret.txt"))];
        assert!(runtime_files(&git_bin, &other, mounts.as_deref()).is_some());
    }
}

#[cfg(target_vendor = "apple")]
#[test]
fn a_refused_path_the_profile_cannot_quote_refuses_the_profile() {
    use std::path::Path;

    use super::super::git_sandbox_macos::build_seatbelt_profile;

    let entry = |path: &str| RefusedEntry {
        path: PathBuf::from(path),
        dev_ino: None,
        case_insensitive: false,
        is_file: false,
    };
    let (git, top) = (Path::new("/usr/bin/git"), Path::new("/r"));
    let git_dir = top.join(".git");
    let profile =
        |refused: &[RefusedEntry]| build_seatbelt_profile(git, top, &git_dir, &git_dir, refused);
    let quoted = entry("/opt/homebrew/secret");
    let denied = "(deny file-read* (subpath \"/opt/homebrew/secret\"))";
    assert!(profile(std::slice::from_ref(&quoted)).is_some_and(|p| p.contains(denied)));
    assert!(profile(&[quoted, entry("/opt/homebrew/a\nb")]).is_none());
}
