//! Filesystem permission and spy-FS probing boundary tests for `file_safety`.

#[cfg(unix)]
use super::*;

#[cfg(unix)]
struct SpyInstallFs {
    real: RealInstallFs,
    probed_read_dir: Vec<PathBuf>,
    probed_is_dir: Vec<PathBuf>,
}

#[cfg(unix)]
impl InstallFs for SpyInstallFs {
    fn resolve_chain(&mut self, path: &Path, windows: bool) -> (Vec<PathBuf>, bool) {
        self.real.resolve_chain(path, windows)
    }

    fn read_dir(&mut self, dir: &Path) -> std::io::Result<Vec<ProfileDirEntry>> {
        self.probed_read_dir.push(dir.to_path_buf());
        self.real.read_dir(dir)
    }

    fn is_dir(&mut self, path: &Path) -> std::io::Result<bool> {
        self.probed_is_dir.push(path.to_path_buf());
        self.real.is_dir(path)
    }
}

#[cfg(unix)]
#[test]
fn install_homes_never_probes_unc_or_nt_profiles_on_real_filesystem() {
    let fx = fixture();
    let link_root = fx.outside.join("unc-profiles-root");
    std::fs::create_dir_all(&link_root).expect("link_root");
    std::os::unix::fs::symlink(r"\\attacker\share\profiles", link_root.join("profiles"))
        .expect("profiles symlink");
    let mut spy_root = SpyInstallFs {
        real: RealInstallFs,
        probed_read_dir: Vec::new(),
        probed_is_dir: Vec::new(),
    };
    let _ = ReadSafetyGuard::for_home_with(&link_root, true, true, &mut spy_root);
    assert!(spy_root.probed_read_dir.is_empty());
    assert!(spy_root.probed_is_dir.is_empty());

    let profiles = fx.home.join("profiles");
    let good = profiles.join("good");
    touch(&good.join("auth.json"));
    touch(&profiles.join("README.md"));
    let notes = touch(&fx.outside.join("notes.txt")).to_path_buf();
    std::os::unix::fs::symlink(&notes, profiles.join("file-link")).expect("file symlink");
    std::os::unix::fs::symlink(fx.outside.join("missing-dir"), profiles.join("dangling"))
        .expect("dangling symlink");
    std::os::unix::fs::symlink(r"\\attacker\share\evil", profiles.join("evil-unc"))
        .expect("unc symlink");
    std::os::unix::fs::symlink(r"\??\C:\evil", profiles.join("evil-nt")).expect("nt symlink");
    std::os::unix::fs::symlink(
        r"\Device\Mup\attacker\share\evil",
        profiles.join("evil-mup"),
    )
    .expect("mup symlink");

    let mut spy = SpyInstallFs {
        real: RealInstallFs,
        probed_read_dir: Vec::new(),
        probed_is_dir: Vec::new(),
    };
    let guard = ReadSafetyGuard::for_home_with(&fx.home, true, true, &mut spy);
    let canonical_profiles = std::fs::canonicalize(&profiles).expect("canonical profiles");
    assert_eq!(spy.probed_read_dir, vec![canonical_profiles]);
    for probed in &spy.probed_is_dir {
        let text = probed.to_string_lossy();
        assert!(!text.contains("attacker"), "probed remote UNC: {text}");
        assert!(!text.contains(r"\??\"), "probed NT prefix: {text}");
        assert!(!text.contains("Mup"), "probed MUP prefix: {text}");
        assert!(!text.ends_with("README.md"), "probed regular file: {text}");
    }
    assert!(guard
        .read_block_error(&good.join("auth.json"))
        .is_some_and(|e| e.contains("credential store")));
    for evil in ["evil-unc", "evil-nt", "evil-mup"] {
        assert!(guard
            .read_block_error(&profiles.join(evil).join("auth.json"))
            .is_some_and(|e| e.contains("NT or device namespace")));
    }
}

#[cfg(unix)]
#[test]
fn chmod_execute_only_and_unlistable_profiles_still_protect_sibling_credentials() {
    use std::os::unix::fs::PermissionsExt;

    let fx = fixture();
    let profiles = fx.home.join("profiles");
    let active = profiles.join("active");
    let sibling = profiles.join("sibling");
    let nested_sibling = profiles.join("nested-sibling");
    let linked_target = fx.outside.join("linked-profile");
    let unrelated = fx.outside.join("unrelated");
    let sibling_vault_target = fx.outside.join("sibling-vault-target");
    let sibling_platforms_target = fx.outside.join("sibling-platforms-target");
    let sibling_notes_target = fx.outside.join("sibling-notes-target");
    std::fs::create_dir_all(&active).expect("active");
    std::fs::create_dir_all(&nested_sibling).expect("nested-sibling");
    for rel in [
        "auth.json",
        "mcp_auth.json",
        "hub_token",
        "vault/secret.txt",
        "auth/tokens.json",
        "notes.txt",
    ] {
        touch(&sibling.join(rel));
        touch(&linked_target.join(rel));
    }
    touch(&unrelated.join("public.txt"));
    touch(&unrelated.join("auth.json"));
    touch(&sibling_vault_target.join("secret.txt"));
    touch(&sibling_platforms_target.join("pairing/secret.txt"));
    touch(&sibling_platforms_target.join("notes.txt"));
    touch(&sibling_notes_target.join("ok.txt"));
    std::os::unix::fs::symlink(&linked_target, profiles.join("sym-sibling")).expect("sym-sibling");
    std::os::unix::fs::symlink(&sibling_vault_target, nested_sibling.join("vault"))
        .expect("vault link");
    std::os::unix::fs::symlink(&sibling_platforms_target, nested_sibling.join("platforms"))
        .expect("platforms link");
    std::os::unix::fs::symlink(&sibling_notes_target, nested_sibling.join("notes-link"))
        .expect("notes link");
    std::os::unix::fs::symlink(r"\??\C:\bad", profiles.join("nt-sibling")).expect("nt-sibling");
    let mut hop = linked_target.clone();
    for idx in 0..65 {
        let next = fx.outside.join(format!("prof-hop-{idx}"));
        std::os::unix::fs::symlink(&hop, &next).expect("hop");
        hop = next;
    }
    std::os::unix::fs::symlink(&hop, profiles.join("hop-sibling")).expect("hop-sibling");

    std::fs::set_permissions(&profiles, std::fs::Permissions::from_mode(0o111))
        .expect("chmod 0111");
    let execute_only_enforced = std::fs::read_dir(&profiles).is_err();
    let guard_0111 = ReadSafetyGuard::for_home(&active, false, false);

    std::fs::set_permissions(&profiles, std::fs::Permissions::from_mode(0o444))
        .expect("chmod 0444");
    let guard_0444 = ReadSafetyGuard::for_home(&active, false, false);

    std::fs::set_permissions(&profiles, std::fs::Permissions::from_mode(0o755)).expect("restore");
    if !execute_only_enforced {
        return;
    }

    let canonical_profiles = std::fs::canonicalize(&profiles).expect("canonical profiles");
    let canonical_linked = std::fs::canonicalize(&linked_target).expect("canonical linked");
    for guard in [&guard_0111, &guard_0444] {
        assert_unreadable_profile_traversal_and_direct_access(
            guard,
            &profiles,
            &nested_sibling,
            &linked_target,
            &unrelated,
            &canonical_profiles,
            &canonical_linked,
        );
    }
}

#[cfg(unix)]
fn assert_perm_denied(guard: &ReadSafetyGuard, path: &Path, expected: &str) {
    let err = guard
        .read_block_error(path)
        .unwrap_or_else(|| panic!("{} must be denied", path.display()));
    assert!(err.contains(expected), "{}: {err}", path.display());
}

#[cfg(unix)]
fn assert_unreadable_profile_reads(
    guard: &ReadSafetyGuard,
    profiles: &Path,
    nested_sibling: &Path,
    linked_target: &Path,
    unrelated: &Path,
) {
    for base in ["sibling", "sym-sibling"] {
        for rel in ["auth.json", "mcp_auth.json", "auth/tokens.json"] {
            assert_perm_denied(guard, &profiles.join(base).join(rel), "credential store");
        }
        assert_eq!(
            guard.read_block_error(&profiles.join(base).join("notes.txt")),
            None
        );
    }
    for rel in [
        "auth.json",
        "mcp_auth.json",
        "hub_token",
        "vault/secret.txt",
        "vault",
        "auth/tokens.json",
    ] {
        assert_perm_denied(guard, &linked_target.join(rel), "credential store");
        if rel != "vault" {
            for escaped in [
                "sym-sibling/../linked-profile",
                "sym-sibling/./../linked-profile",
            ] {
                assert_perm_denied(guard, &profiles.join(escaped).join(rel), "credential store");
            }
        }
    }
    // Fail-closed: unreadable profiles/ hides any external symlink target, so
    // credential names anywhere on disk stay denied whilst notes stay readable.
    assert_perm_denied(
        guard,
        &profiles.join("sym-sibling/../unrelated/auth.json"),
        "credential store",
    );
    assert_perm_denied(guard, &unrelated.join("auth.json"), "credential store");
    for allowed in [
        linked_target.join("notes.txt"),
        unrelated.join("public.txt"),
        profiles.join("sym-sibling/../linked-profile/notes.txt"),
        profiles.join("sym-sibling/../unrelated/public.txt"),
        nested_sibling.join("platforms/../sibling-platforms-target/notes.txt"),
        nested_sibling.join("notes-link/../sibling-notes-target/ok.txt"),
        nested_sibling.join("vault/../unrelated/public.txt"),
    ] {
        assert_eq!(
            guard.read_block_error(&allowed),
            None,
            "{} must stay readable",
            allowed.display()
        );
    }
}

#[cfg(unix)]
fn assert_unreadable_profile_traversal_and_direct_access(
    guard: &ReadSafetyGuard,
    profiles: &Path,
    nested_sibling: &Path,
    linked_target: &Path,
    unrelated: &Path,
    canonical_profiles: &Path,
    canonical_linked: &Path,
) {
    assert_unreadable_profile_reads(guard, profiles, nested_sibling, linked_target, unrelated);
    for (path, expected) in [
        (
            nested_sibling.join("vault/../sibling-vault-target/secret.txt"),
            "credential store",
        ),
        (
            nested_sibling.join("platforms/../sibling-platforms-target/pairing/secret.txt"),
            "credential store",
        ),
        (
            profiles.join("nt-sibling/../public.txt"),
            "NT or device namespace",
        ),
        (
            profiles.join("nt-sibling/auth.json"),
            "NT or device namespace",
        ),
        (
            profiles.join("hop-sibling/../linked-profile/auth.json"),
            "symlink resolution limit",
        ),
        (
            profiles.join("hop-sibling/auth.json"),
            "symlink resolution limit",
        ),
    ] {
        assert_perm_denied(guard, &path, expected);
    }
    let (dir_err, _, empty_bases) = guard.check_read_dir(&profiles.join("sym-sibling/vault"));
    assert!(dir_err.is_some_and(|e| e.contains("credential store")));
    assert!(empty_bases.is_empty());
    let (sym_dir_err, _, sym_bases) = guard.check_read_dir(&profiles.join("sym-sibling/."));
    assert_eq!(sym_dir_err, None);
    for (entry, is_dir) in [
        (canonical_linked.join("auth.json"), false),
        (canonical_linked.join("mcp_auth.json"), false),
        (canonical_linked.join("hub_token"), false),
        (canonical_linked.join("vault/secret.txt"), false),
        (canonical_linked.join("vault"), true),
        (canonical_profiles.join("sibling/auth.json"), false),
    ] {
        assert!(guard.is_resolved_entry_blocked_with(&entry, is_dir, &sym_bases));
        assert!(guard.is_resolved_entry_blocked(&entry, is_dir));
    }
    assert!(!guard.is_resolved_entry_blocked_with(
        &canonical_linked.join("notes.txt"),
        false,
        &sym_bases
    ));
    assert!(!guard.is_resolved_entry_blocked(&canonical_linked.join("notes.txt"), false));
    assert!(!guard.is_resolved_entry_blocked(&canonical_profiles.join("sibling/notes.txt"), false));
    assert!(!guard.is_resolved_entry_blocked(&canonical_profiles.join("sibling"), true));
}

#[cfg(unix)]
#[test]
fn unreadable_profile_shared_hop_budget_allows_40_and_blocks_over_64() {
    use std::os::unix::fs::PermissionsExt;

    let fx = fixture();
    let profiles = fx.home.join("profiles");
    let active = profiles.join("active");
    let linked = fx.outside.join("linked");
    let real_vault = fx.outside.join("real-vault");
    std::fs::create_dir_all(&active).expect("active");
    std::fs::create_dir_all(&linked).expect("linked");
    std::fs::create_dir_all(&real_vault).expect("real_vault");
    touch(&linked.join("notes.txt"));

    let mut hop = linked.clone();
    for idx in 0..40 {
        let next = profiles.join(format!("chain-{idx}"));
        std::os::unix::fs::symlink(&hop, &next).expect("profile chain");
        hop = next;
    }

    std::fs::set_permissions(&profiles, std::fs::Permissions::from_mode(0o111))
        .expect("chmod 0111");
    let unlistable = std::fs::read_dir(&profiles).is_err();
    let guard = ReadSafetyGuard::for_home(&active, false, false);
    std::fs::set_permissions(&profiles, std::fs::Permissions::from_mode(0o755)).expect("restore");
    if !unlistable {
        return;
    }
    assert_eq!(guard.read_block_error(&hop.join("notes.txt")), None);

    let mut vault_hop = real_vault;
    for idx in 0..30 {
        let next = fx.outside.join(format!("vault-hop-{idx}"));
        std::os::unix::fs::symlink(&vault_hop, &next).expect("vault chain");
        vault_hop = next;
    }
    std::os::unix::fs::symlink(&vault_hop, linked.join("vault")).expect("linked vault");
    let err = guard
        .read_block_error(&hop.join("notes.txt"))
        .expect("40 + 30 symlinks across request must hit 64-hop limit");
    assert!(err.contains("symlink resolution limit"), "{err}");
}
