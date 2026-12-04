// Plugin provenance through `hermes plugins`, run in the isolated worker of
// `command_cli_plugins_memory_mcp_coverage_gen.rs` with its mock git.

#[cfg(unix)]
#[test]
fn plugin_provenance_is_recorded_listed_and_enforced() {
    let stdout = run_isolated("plugins-provenance");
    assert_output(
        &stdout,
        &[
            "Plugin 'coverage-missing' not found.",
            // Install records what it installed and says what it pinned.
            "Provenance recorded for 'Mock fixture': verified",
            "    source:      https://github.com/example/coverage-prov.git",
            "    commit:      none",
            "    fingerprint: ",
            "provenance: verified; from https://github.com/example/coverage-prov.git",
            "provenance: changed; from https://github.com/example/coverage-prov.git; files differ from the record, not loaded; review them, then run `hermes plugins record \"Mock fixture\"`",
            // Re-pinning shows the state it replaces.
            "  Previously: changed; from https://github.com/example/coverage-prov.git",
            "No recorded plugin has changed or gone missing.",
            // A folder removed by hand is missing until its record is dropped.
            "  • Mock fixture [missing; path=",
            "    provenance: missing; from https://github.com/example/coverage-prov.git; the recorded folder is gone; reinstall it, or run `hermes plugins remove \"Mock fixture\"` to drop its record",
            "Plugin 'Mock fixture' not found.",
            "  Dropped the provenance record of 1 missing plugin(s) named 'Mock fixture'.",
            "Provenance recorded for 'coverage-dev': local",
            "provenance: local-edited; from ",
            "provenance: unrecorded; not verified; run `hermes plugins record coverage-plain` to record it",
            // Update refuses what is not recorded and unchanged, and pulls only
            // from the recorded source.
            "    source:      https://github.com/example/coverage-pinned.git",
            "Skipped: changed; from https://github.com/example/coverage-pinned.git; files differ from the record",
            "provenance: verified; from https://github.com/example/coverage-pinned.git @ aaaaaaaa",
            "Skipped: unrecorded; not verified; run `hermes plugins record coverage-fresh` to record it.",
            "Skipped: the checkout's remote (https://github.com/example/coverage-remote.git) is not the recorded source (https://github.com/example/elsewhere.git).",
            // Re-pinning says when the source changes.
            "  Source changed from https://github.com/example/elsewhere.git to https://github.com/example/coverage-remote.git",
            // An edited local checkout is not re-pinned by update.
            "Skipped: local-edited; from https://github.com/example/coverage-devgit.git; files changed since they were recorded; review them, then run `hermes plugins record coverage-devgit --local`, or reinstall the plugin.",
            // Settings in the checkout's own config that update does not trust.
            "Skipped: the checkout's own git settings include url.insteadof, which update does not trust; reinstall the plugin to update it.",
            "is not a form the record accepts; recording the folder as the source.",
            "  The checkout's remote is not recorded (the source is refused: it holds a space, control character, backslash, '?' or '#'); recording the folder as the source.",
            "Plugin 'coverage-removed' removed.",
            "  Dropped the provenance record of 1 missing plugin(s) named 'coverage-removed'.",
            // An unreadable record is reported, kept, and never replaced.
            "provenance: record-unreadable (cannot parse ",
            "⚠ Provenance not recorded: cannot parse ",
            "move the file aside to start a new record",
            "⚠ Provenance record not changed: cannot parse ",
        ],
    );
    assert!(stdout.contains("/home/.hermes/plugins/coverage-dev"));
    // A token in a remote is never stored or shown.
    assert!(!stdout.contains("token@"), "{stdout}");
}

#[cfg(unix)]
async fn exercise_provenance(root: &Path, home: &Path) {
    use hermes_agent::plugin_provenance;
    mock_git(root);
    let plugin_root = home.join("plugins");
    let make = |folder: &str, name: &str, git: bool| {
        let dir = plugin_root.join(folder);
        fs::create_dir_all(&dir).unwrap();
        if git {
            fs::create_dir(dir.join(".git")).unwrap();
            fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main
").unwrap();
        }
        let manifest = format!("name: {name}\nversion: '1'\ndescription: Fixture\n");
        fs::write(dir.join("plugin.yaml"), manifest).unwrap();
        dir
    };
    let record_local =
        |name: &str| handle_cli_plugins(Some("record".into()), Some(name.into()), None, false, true);

    assert_config_error(plugins("record", None).await, "record <name> [--local]");
    plugins("record", Some("coverage-missing")).await.unwrap();

    // An install records the source and files; an edit is then refused.
    plugins("install", Some("gh:example/coverage-prov")).await.unwrap();
    plugins("list", None).await.unwrap();
    let clone = plugin_root.join("coverage-prov");
    fs::write(clone.join("hook.py"), "added()\n").unwrap();
    plugins("list", None).await.unwrap();
    assert_config_error(plugins("verify", None).await, "1 plugin(s) changed");
    plugins("record", Some("Mock fixture")).await.unwrap();
    plugins("verify", None).await.unwrap();

    // Removed by hand: missing until `remove` drops the record.
    fs::remove_dir_all(&clone).unwrap();
    plugins("list", None).await.unwrap();
    assert_config_error(plugins("verify", None).await, "1 missing");
    plugins("remove", Some("Mock fixture")).await.unwrap();
    plugins("verify", None).await.unwrap();

    // A plugin developed in place keeps loading after an edit.
    let dev = make("coverage-dev", "coverage-dev", false);
    record_local("coverage-dev").await.unwrap();
    fs::write(dev.join("hook.py"), "edited()\n").unwrap();
    make("coverage-plain", "coverage-plain", false);

    // Update skips a changed checkout and records the ones it pulls.
    let pinned = make("coverage-pinned", "coverage-pinned", true);
    plugins("record", Some("coverage-pinned")).await.unwrap();
    fs::write(pinned.join("hook.py"), "added()\n").unwrap();
    plugins("update", Some("coverage-pinned")).await.unwrap();
    assert!(!pinned.join(".mock-pulled").exists());
    plugins("record", Some("coverage-pinned")).await.unwrap();
    plugins("update", Some("coverage-pinned")).await.unwrap();
    assert!(pinned.join(".mock-pulled").exists());

    // Update never records a plugin nobody recorded.
    let fresh = make("coverage-fresh", "coverage-fresh", true);
    plugins("update", Some("coverage-fresh")).await.unwrap();
    assert!(!fresh.join(".mock-pulled").exists());
    let record = plugin_provenance::load(home).unwrap();
    assert!(!record
        .plugins
        .values()
        .any(|entry| entry.name == "coverage-fresh"));

    // A checkout whose remote is not the recorded source is not pulled.
    let remote = make("coverage-remote", "coverage-remote", true);
    plugin_provenance::record(
        home,
        &remote,
        "coverage-remote",
        Some("https://github.com/example/elsewhere.git"),
        None,
        false,
    )
    .unwrap();
    plugins("update", Some("coverage-remote")).await.unwrap();
    assert!(!remote.join(".mock-pulled").exists());
    plugins("record", Some("coverage-remote")).await.unwrap();

    // Update never re-pins a local checkout edited since it was recorded.
    let devgit = make("coverage-devgit", "coverage-devgit", true);
    record_local("coverage-devgit").await.unwrap();
    fs::write(devgit.join("hook.py"), "edited()
").unwrap();
    plugins("update", Some("coverage-devgit")).await.unwrap();
    assert!(!devgit.join(".mock-pulled").exists());

    // Nor does it pull through settings it does not trust.
    let rewritten = make("coverage-insteadof", "coverage-insteadof", true);
    plugins("record", Some("coverage-insteadof")).await.unwrap();
    plugins("update", Some("coverage-insteadof")).await.unwrap();
    assert!(!rewritten.join(".mock-pulled").exists());

    // A remote the record cannot hold is replaced by the folder's path.
    make("coverage-file-remote", "coverage-file-remote", true);
    plugins("record", Some("coverage-file-remote")).await.unwrap();
    // So is one whose host git and a URL parser could read differently.
    make("coverage-odd-remote", "coverage-odd-remote", true);
    plugins("record", Some("coverage-odd-remote")).await.unwrap();

    // 2 folders with one manifest name: record refuses to guess.
    make("coverage-dup-a", "coverage-dup", false);
    make("coverage-dup-b", "coverage-dup", false);
    assert_config_error(
        plugins("record", Some("coverage-dup")).await,
        "2 plugins are named 'coverage-dup'",
    );
    plugins("list", None).await.unwrap();

    // Removing a recorded plugin drops its record.
    make("coverage-removed", "coverage-removed", false);
    plugins("record", Some("coverage-removed")).await.unwrap();
    plugins("remove", Some("coverage-removed")).await.unwrap();

    // An unreadable record is reported, kept, and never replaced.
    let record = home.join("plugin-provenance.json");
    fs::write(&record, "{").unwrap();
    plugins("list", None).await.unwrap();
    assert_config_error(plugins("verify", None).await, "plugin(s) changed");
    plugins("install", Some("gh:example/coverage-late")).await.unwrap();
    assert!(plugin_root.join("coverage-late/plugin.yaml").exists());
    plugins("remove", Some("coverage-late")).await.unwrap();
    assert_eq!(fs::read_to_string(&record).unwrap(), "{");
}
