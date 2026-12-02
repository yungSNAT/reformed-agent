//! Credential-path matching and shared symlink-budget tests for unreadable `profiles/`.

use super::profile_tests::MockInstallFs;
use super::*;

#[test]
fn matches_any_credential_store_path_respects_segments_and_case_folding() {
    for hit in [
        "/ext/linked/auth.json",
        "/ext/linked/cache/bws_cache.json",
        "/ext/linked/vault",
        "/ext/linked/vault/secret.txt",
        "/ext/linked/platforms/pairing/token.json",
        r"c:\ext\linked\weixin\accounts\bot.json",
    ] {
        let windows = hit.contains('\\');
        assert!(
            profiles::matches_any_credential_store_path(hit, windows),
            "{hit}"
        );
    }
    for miss in [
        "",
        "/",
        "/ext/linked/notes.txt",
        "/ext/linked/my-auth.json",
        "/ext/linked/vault-notes.md",
        "/ext/linked/platforms/notes.txt",
        "/ext/linked/Auth.json",
    ] {
        assert!(
            !profiles::matches_any_credential_store_path(miss, false),
            "{miss}"
        );
    }

    let fx = fixture();
    let profiles_dir = fx.home.join("profiles");
    let denied = || std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
    for (fold, expect_upper) in [(true, true), (false, false)] {
        let mut fs = MockInstallFs::new();
        fs.chains
            .insert(profiles_dir.clone(), (vec![profiles_dir.clone()], false));
        fs.dirs.insert(profiles_dir.clone(), Err(denied()));
        let guard = ReadSafetyGuard::for_home_with(&fx.home, cfg!(windows), fold, &mut fs);
        assert_eq!(
            guard.is_resolved_entry_blocked(Path::new("/ext/Auth.json"), false),
            expect_upper
        );
        assert!(guard.is_resolved_entry_blocked(Path::new("/ext/auth.json"), false));
    }
}

fn add_mock_chain(
    links: &mut std::collections::HashMap<PathBuf, PathBuf>,
    first: PathBuf,
    prefix: &Path,
    hops: usize,
    final_target: &Path,
) -> Vec<PathBuf> {
    let mut created = Vec::new();
    for idx in 0..hops {
        let cur = if idx == 0 {
            first.clone()
        } else {
            prefix.with_file_name(format!(
                "{}{idx}",
                prefix.file_name().unwrap().to_string_lossy()
            ))
        };
        let next = if idx + 1 < hops {
            prefix.with_file_name(format!(
                "{}{}",
                prefix.file_name().unwrap().to_string_lossy(),
                idx + 1
            ))
        } else {
            final_target.to_path_buf()
        };
        links.insert(cur.clone(), next);
        created.push(cur);
    }
    created
}

fn build_budgeted_links(
    root: &Path,
    outside: &Path,
    profile_hops: usize,
    vault_hops: usize,
    repeat_traversed: bool,
) -> (std::collections::HashMap<PathBuf, PathBuf>, Vec<PathBuf>) {
    let mut links = std::collections::HashMap::new();
    let profiles = root.join("profiles");
    let linked = outside.join("linked");
    let mut traversed = add_mock_chain(
        &mut links,
        profiles.join("sym-0"),
        &profiles.join("sym-"),
        profile_hops,
        &linked,
    );
    if repeat_traversed {
        traversed.extend(traversed.clone());
    }
    add_mock_chain(
        &mut links,
        linked.join("platforms"),
        &outside.join("plat-"),
        10,
        &outside.join("real-plat"),
    );
    add_mock_chain(
        &mut links,
        linked.join("vault"),
        &outside.join("vault-"),
        vault_hops,
        &outside.join("shared-secret-dir"),
    );
    (links, traversed)
}

fn mock_roots() -> (PathBuf, PathBuf) {
    let win = cfg!(windows);
    (
        PathBuf::from(if win { r"C:\root" } else { "/root" }),
        PathBuf::from(if win { r"C:\outside" } else { "/outside" }),
    )
}

struct CountingChainFs {
    links: std::collections::HashMap<PathBuf, PathBuf>,
    steps: usize,
}

impl ChainFs for CountingChainFs {
    fn read_link(&mut self, path: &Path) -> std::io::Result<PathBuf> {
        match self.links.get(path) {
            Some(target) => {
                self.steps += 1;
                Ok(target.clone())
            }
            None => Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no link")),
        }
    }

    fn canonicalize(&mut self, path: &Path) -> std::io::Result<PathBuf> {
        Ok(path.to_path_buf())
    }
}

fn run_budgeted_profile_check(
    profile_hops: usize,
    vault_hops: usize,
    repeat_traversed: bool,
    probe: PathBuf,
) -> (bool, bool, usize) {
    let (root, outside) = mock_roots();
    let win = cfg!(windows);
    let guard = ReadSafetyGuard {
        windows: win,
        fold_case: win,
        hub_bases: vec![],
        credential_bases: vec![],
        unreadable_profile_roots: vec![deny_key(&root.join("profiles"), win, win)],
    };
    let (links, traversed) =
        build_budgeted_links(&root, &outside, profile_hops, vault_hops, repeat_traversed);
    let mut hops_left = MAX_SYMLINK_HOPS - profile_hops;
    let mut cache = std::collections::HashMap::new();
    let mut fs = CountingChainFs { links, steps: 0 };
    let mut budget = ResolveBudget {
        hops_left: &mut hops_left,
        link_cache: &mut cache,
        fs: &mut fs,
    };
    let (matched, _, hit_limit) =
        guard.matches_unreadable_profile_with(&[probe], &traversed, &mut budget);
    (matched, hit_limit, fs.steps)
}

#[test]
fn unreadable_profile_resolution_shares_budget_and_caches_repeated_symlinks() {
    let (_, outside) = mock_roots();
    let (matched, hit_limit, steps) = run_budgeted_profile_check(
        20,
        10,
        true,
        outside.join("shared-secret-dir").join("secret.txt"),
    );
    assert!(!hit_limit);
    assert!(matched);
    assert_eq!(steps, 40, "20 profile + 10 shared platforms + 10 vault");
    assert!(20 + steps <= MAX_SYMLINK_HOPS);

    let (_, over_hit, over_steps) =
        run_budgeted_profile_check(20, 35, false, outside.join("notes.txt"));
    assert!(
        over_hit,
        "20 + 10 + 35 = 65 must exceed MAX_SYMLINK_HOPS=64"
    );
    assert!(over_steps <= MAX_SYMLINK_HOPS);
}

#[test]
fn collect_unreadable_profile_bases_fails_closed_when_traversed_links_exceed_budget() {
    let (root, outside) = mock_roots();
    let win = cfg!(windows);
    let profiles = root.join("profiles");
    let guard = ReadSafetyGuard {
        windows: win,
        fold_case: win,
        hub_bases: vec![],
        credential_bases: vec![],
        unreadable_profile_roots: vec![deny_key(&profiles, win, win)],
    };
    let mut links = std::collections::HashMap::new();
    let mut traversed = add_mock_chain(
        &mut links,
        profiles.join("a0"),
        &profiles.join("a"),
        40,
        &outside.join("dir-a"),
    );
    let second = add_mock_chain(
        &mut links,
        profiles.join("b0"),
        &profiles.join("b"),
        30,
        &outside.join("dir-b"),
    );
    traversed.push(second[0].clone());
    let mut hops_left = MAX_SYMLINK_HOPS;
    let mut cache = std::collections::HashMap::new();
    let mut fs = CountingChainFs { links, steps: 0 };
    let mut budget = ResolveBudget {
        hops_left: &mut hops_left,
        link_cache: &mut cache,
        fs: &mut fs,
    };
    let (_, _, hit_limit) = guard.matches_unreadable_profile_with(
        &[outside.join("notes.txt")],
        &traversed,
        &mut budget,
    );
    assert!(
        hit_limit,
        "40 + 30 > 64 inside collect_unreadable_profile_bases_with"
    );
    assert_eq!(fs.steps, MAX_SYMLINK_HOPS + 1);
}

#[test]
fn repeated_self_dot_symlink_with_shrinking_tails_still_hits_64_hop_limit() {
    let (root, _) = mock_roots();
    let dir = root.join("dir");
    let self_link = dir.join("L");
    let mut path = dir.clone();
    for _ in 0..66 {
        path.push("L");
    }
    let (chain, hit_limit) = resolve_chain_with(
        path,
        cfg!(windows),
        &mut |p| {
            if p == self_link {
                Ok(PathBuf::from("."))
            } else {
                Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no link"))
            }
        },
        &mut |p| Ok(p.to_path_buf()),
    );
    assert!(hit_limit, "66 L components (L -> .) must exceed 64 hops");
    assert_eq!(chain.last(), Some(&self_link));
}
