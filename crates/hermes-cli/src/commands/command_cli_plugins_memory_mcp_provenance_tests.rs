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
            "    commit:      aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "    fingerprint: ",
            "provenance: verified; from https://github.com/example/coverage-prov.git",
            "provenance: changed; from https://github.com/example/coverage-prov.git @ aaaaaaaa; files differ from the record, not loaded; review them, then run `hermes plugins record \"Mock fixture\"`",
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
            // The source given to git is the one recorded: rebuilt from its
            // parts, and refused when it holds a password or token.
            "    source:      https://github.com/example/coverage-case.git",
            "  \u{2717} Not installed: the source is refused: it holds a user name, password or token; leave it out and use a git credential helper or an SSH key.",
            // Update refuses what is not recorded and unchanged, and fetches
            // only the recorded source.
            "    source:      https://github.com/example/coverage-pinned.git",
            "Skipped: changed; from https://github.com/example/coverage-pinned.git; files differ from the record",
            "provenance: verified; from https://github.com/example/coverage-pinned.git",
            "Skipped: recorded from the files on disk, with no commit, so an update would replace what you reviewed; reinstall it from its source to take upstream's version.",
            "Skipped: unrecorded; not verified; run `hermes plugins record coverage-fresh` to record it.",
            // Re-pinning says when the source changes.
            "  Source changed from https://github.com/example/elsewhere.git to https://github.com/example/coverage-remote.git",
            // An edited local checkout is not re-pinned by update.
            "Skipped: local-edited; from https://github.com/example/coverage-devgit.git; files changed since they were recorded; review them, then run `hermes plugins record coverage-devgit --local`, or reinstall the plugin.",
            // A remote outside the plain grammar, or holding a token, is not
            // recorded.
            "  The checkout's remote is not recorded (the source is refused: give https://host/path, ssh://[user@]host[:port]/path, [user@]host:path or an absolute folder path, using letters, digits and . _ - ~ / only); recording the folder as the source.",
            "  The checkout's remote is not recorded (the source is refused: it holds a user name, password or token; leave it out and use a git credential helper or an SSH key); recording the folder as the source.",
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
            fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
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

    // Git is given the rebuilt source, and the record holds the same string.
    plugins("install", Some("https://GitHub.com/example/coverage-case.git"))
        .await
        .unwrap();
    let calls = fs::read_to_string(root.join("git.log")).unwrap();
    assert!(calls.contains(" clone --depth 1 --no-recurse-submodules -- https://github.com/example/coverage-case.git "));
    assert!(!calls.contains("GitHub.com"));
    let case = plugin_provenance::load(home).unwrap();
    assert!(case
        .plugins
        .values()
        .any(|entry| entry.source == "https://github.com/example/coverage-case.git"));
    fs::remove_dir_all(plugin_root.join("coverage-case")).unwrap();
    plugins("remove", Some("Mock fixture")).await.unwrap();
    // A token in a source is refused before anything is cloned.
    let token = format!("https://{}@github.com/example/coverage-token.git", "typed");
    plugins("install", Some(token.as_str())).await.unwrap();
    assert!(!plugin_root.join("coverage-token").exists());
    assert!(!fs::read_to_string(root.join("git.log")).unwrap().contains("coverage-token"));

    // A plugin developed in place keeps loading after an edit.
    let dev = make("coverage-dev", "coverage-dev", false);
    record_local("coverage-dev").await.unwrap();
    fs::write(dev.join("hook.py"), "edited()\n").unwrap();
    make("coverage-plain", "coverage-plain", false);

    // Update skips a changed checkout, and a plugin recorded from its files
    // (it has no commit), whose reviewed files a fresh clone would replace.
    let pinned = make("coverage-pinned", "coverage-pinned", true);
    plugins("record", Some("coverage-pinned")).await.unwrap();
    fs::write(pinned.join("hook.py"), "added()\n").unwrap();
    plugins("update", Some("coverage-pinned")).await.unwrap();
    assert!(pinned.join("hook.py").exists());
    plugins("record", Some("coverage-pinned")).await.unwrap();
    plugins("update", Some("coverage-pinned")).await.unwrap();
    assert!(pinned.join("hook.py").exists());

    // Update never records a plugin nobody recorded.
    let fresh = make("coverage-fresh", "coverage-fresh", true);
    plugins("update", Some("coverage-fresh")).await.unwrap();
    assert!(fs::read_to_string(fresh.join("plugin.yaml"))
        .unwrap()
        .contains("coverage-fresh"));
    let record = plugin_provenance::load(home).unwrap();
    assert!(!record
        .plugins
        .values()
        .any(|entry| entry.name == "coverage-fresh"));

    // Re-recording a checkout whose remote differs names both sources.
    let remote = make("coverage-remote", "coverage-remote", true);
    plugin_provenance::record(
        home,
        &remote,
        "coverage-remote",
        Some("https://github.com/example/elsewhere.git"),
        None,
        None,
        false,
    )
    .unwrap();
    plugins("record", Some("coverage-remote")).await.unwrap();

    // Update never re-pins a local checkout edited since it was recorded.
    let devgit = make("coverage-devgit", "coverage-devgit", true);
    record_local("coverage-devgit").await.unwrap();
    fs::write(devgit.join("hook.py"), "edited()\n").unwrap();
    plugins("update", Some("coverage-devgit")).await.unwrap();
    assert!(devgit.join("hook.py").exists());

    // A remote the record cannot hold is replaced by the folder's path: one
    // outside the plain grammar, one git could read as another host, and one
    // holding a token.
    for folder in ["coverage-file-remote", "coverage-odd-remote", "coverage-token-remote"] {
        make(folder, folder, true);
        plugins("record", Some(folder)).await.unwrap();
        let record = plugin_provenance::load(home).unwrap();
        let entry = record.plugins.values().find(|entry| entry.name == folder).unwrap();
        assert!(entry.source.ends_with(folder), "{}", entry.source);
    }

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
    // Reading a checkout's remote never starts git where Hermes runs.
    assert_git_never_ran_in(root);
}
