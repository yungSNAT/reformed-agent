use super::{normalize_profile_id, PairingManager, PairingState, ProfilePairingRegistry};

#[test]
fn normalize_profile_id_accepts_valid_trimmed_names_and_rejects_unsafe_ones() {
    assert_eq!(normalize_profile_id("default").as_deref(), Some("default"));
    assert_eq!(
        normalize_profile_id("  Work_Team-01 \t").as_deref(),
        Some("work_team-01")
    );
    assert_eq!(normalize_profile_id("0prod").as_deref(), Some("0prod"));

    let max_len = "a".repeat(64);
    assert_eq!(normalize_profile_id(&max_len), Some(max_len));

    let too_long = "a".repeat(65);
    for invalid in [
        "",
        "   ",
        "\t\n",
        "../default",
        "work/sub",
        "work\\sub",
        ".hidden",
        "-leading-dash",
        "_leading_underscore",
        "work.prod",
        "work prod",
        "work\0null",
        too_long.as_str(),
    ] {
        assert_eq!(
            normalize_profile_id(invalid),
            None,
            "invalid profile id {invalid:?} must be rejected"
        );
    }
}

#[test]
fn registry_fails_closed_for_unregistered_blank_and_invalid_profiles() {
    let registry = ProfilePairingRegistry::new();
    assert!(registry.is_empty(), "new registry should start empty");
    assert_eq!(registry.len(), 0);

    let default_store = PairingManager::new();
    default_store.approve("alice");
    default_store.deny(" alice ");
    assert!(
        registry.register_profile("default", default_store),
        "default profile should register"
    );
    assert!(!registry.is_empty(), "registry should no longer be empty");
    assert_eq!(registry.len(), 1);
    assert_eq!(
        registry.state_for("default", " alice "),
        Some(PairingState::Denied)
    );
    assert!(!registry.is_approved_for("default", " alice "));
    assert!(
        registry.is_approved_for("default", "alice"),
        "approved user on default profile should be authorized"
    );

    // Unregistered secondary profiles, blank IDs, and malformed IDs must never
    // fall back to the default/launch profile's pairing store.
    for denied_profile in [
        "secondary",
        "work",
        "",
        "   ",
        "../default",
        "default/extra",
        ".default",
    ] {
        assert!(
            registry.store_for(denied_profile).is_none(),
            "profile {denied_profile:?} must not resolve to a store"
        );
        assert_eq!(
            registry.state_for(denied_profile, "alice"),
            None,
            "profile {denied_profile:?} must not leak default state"
        );
        assert!(
            !registry.is_approved_for(denied_profile, "alice"),
            "profile {denied_profile:?} must fail closed"
        );
    }

    // Blank user IDs must also fail closed even on a registered profile.
    assert_eq!(registry.state_for("default", ""), None);
    assert_eq!(registry.state_for("default", "   "), None);
    assert!(!registry.is_approved_for("default", ""));
    assert!(!registry.is_approved_for("default", "   "));
}

#[test]
fn registry_isolates_approvals_and_normalizes_profile_keys() {
    let registry = ProfilePairingRegistry::new();
    let default_store = PairingManager::new();
    default_store.approve("alice");

    let work_store = PairingManager::new();
    work_store.approve("bob");
    work_store.request("carol");
    work_store.deny("dave");

    assert!(registry.register_profile("Default", default_store));
    assert!(registry.register_profile("  Work_1  ", work_store));
    assert!(!registry.register_profile("   ", PairingManager::new()));
    assert!(!registry.register_profile("../escape", PairingManager::new()));
    assert_eq!(registry.registered_profiles(), vec!["default", "work_1"]);

    // Case and surrounding whitespace normalize to the same profile store.
    assert_eq!(
        registry.state_for("WORK_1", "bob"),
        Some(PairingState::Approved)
    );
    assert!(registry.is_approved_for(" work_1 ", "bob"));
    assert_eq!(
        registry.state_for("work_1", "carol"),
        Some(PairingState::Pending)
    );
    assert!(!registry.is_approved_for("work_1", "carol"));
    assert_eq!(
        registry.state_for("work_1", "dave"),
        Some(PairingState::Denied)
    );
    assert!(!registry.is_approved_for("work_1", "dave"));

    // Approvals never cross profile boundaries.
    assert!(registry.is_approved_for("default", "alice"));
    assert!(!registry.is_approved_for("work_1", "alice"));
    assert_eq!(registry.state_for("work_1", "alice"), None);
    assert!(!registry.is_approved_for("default", "bob"));
    assert_eq!(registry.state_for("default", "bob"), None);
}

#[test]
fn registry_shares_live_handles_and_revokes_on_replace_or_unregister() {
    let registry = ProfilePairingRegistry::new();
    let cloned_registry = registry.clone();

    let work_store = PairingManager::new();
    assert!(registry.register_profile("work", work_store));
    assert!(
        format!("{registry:?}").contains("work"),
        "registry Debug output should include registered profile keys"
    );

    let handle = cloned_registry
        .store_for("WORK")
        .expect("registered work store");
    handle.approve("eve");
    assert!(
        registry.is_approved_for("work", "eve"),
        "mutations on returned store handle must be visible in registry"
    );

    // Replacing the profile store drops prior approvals for that profile.
    assert!(registry.register_profile("work", PairingManager::new()));
    assert!(
        !registry.is_approved_for("work", "eve"),
        "replaced profile store must not retain old approvals"
    );

    // Unregistering immediately fails closed.
    let removed = registry.unregister_profile("  WORK ");
    assert!(
        removed.is_some(),
        "unregistering existing profile returns it"
    );
    assert!(
        registry.unregister_profile("work").is_none(),
        "second unregister returns None"
    );
    assert!(
        registry.unregister_profile("   ").is_none(),
        "unregistering blank profile returns None"
    );
    assert!(registry.store_for("work").is_none());
    assert!(registry.is_empty());
}
