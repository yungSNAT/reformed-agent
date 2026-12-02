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
    let mut fs_folded = MockInstallFs::new();
    fs_folded
        .chains
        .insert(profiles_dir.clone(), (vec![profiles_dir.clone()], false));
    fs_folded.dirs.insert(profiles_dir.clone(), Err(denied()));
    let folded_guard =
        ReadSafetyGuard::for_home_with(&fx.home, cfg!(windows), true, &mut fs_folded);
    assert!(folded_guard.is_resolved_entry_blocked(Path::new("/ext/Auth.json"), false));

    let mut fs_exact = MockInstallFs::new();
    fs_exact
        .chains
        .insert(profiles_dir.clone(), (vec![profiles_dir.clone()], false));
    fs_exact.dirs.insert(profiles_dir, Err(denied()));
    let exact_guard = ReadSafetyGuard::for_home_with(&fx.home, cfg!(windows), false, &mut fs_exact);
    assert!(!exact_guard.is_resolved_entry_blocked(Path::new("/ext/Auth.json"), false));
    assert!(exact_guard.is_resolved_entry_blocked(Path::new("/ext/auth.json"), false));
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
    let steps = std::sync::atomic::AtomicUsize::new(0);
    let mut hops_left = MAX_SYMLINK_HOPS - profile_hops;
    let mut cache = std::collections::HashMap::new();
    let mut io = ChainIo::Custom {
        read_link: &mut |p| match links.get(p) {
            Some(target) => {
                steps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(target.clone())
            }
            None => Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no link")),
        },
        canonicalize: &mut |p| Ok(p.to_path_buf()),
    };
    let mut budget = ResolveBudget {
        hops_left: &mut hops_left,
        link_cache: &mut cache,
        io: &mut io,
    };
    let (matched, _, hit_limit) =
        guard.matches_unreadable_profile_with(&[probe], &traversed, &mut budget);
    (
        matched,
        hit_limit,
        steps.load(std::sync::atomic::Ordering::SeqCst),
    )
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
