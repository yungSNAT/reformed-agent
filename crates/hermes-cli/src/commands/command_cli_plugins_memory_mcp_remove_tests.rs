// `hermes plugins remove` after `verify` reports a plugin missing, run in the
// isolated worker of `command_cli_plugins_memory_mcp_coverage_gen.rs`.

#[test]
fn removing_a_missing_plugin_keeps_an_installed_one_of_that_name() {
    let stdout = run_isolated("plugins-remove-gone");
    assert_output(
        &stdout,
        &[
            "run `hermes plugins remove notes` to drop its record; that run removes no installed plugin",
            "  Dropped the provenance record of 1 missing plugin(s) named 'notes'.",
            "  Plugin 'notes' was not removed, as a recorded plugin of that name was missing",
            "Plugin 'notes' removed.",
            "  Dropped the provenance record of 2 missing plugin(s) named 'notes'.",
        ],
    );
    #[cfg(unix)]
    {
        let kept = "  Kept the provenance record of 1 plugin(s) named 'notes' whose recorded folder cannot be checked";
        assert!(stdout.contains("skipped the unprobed entry") || stdout.contains(kept), "{stdout}");
    }
}

async fn exercise_remove_gone(root: &Path, home: &Path) {
    use hermes_agent::plugin_provenance::{load, record};
    let make = |dir: &Path| {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("plugin.yaml"), "name: notes\nversion: '1'\ndescription: d\n").unwrap();
        record(home, dir, "notes", None, None, None, false).unwrap();
    };
    let installed = home.join("plugins").join("notes");
    make(&installed);
    let project = |name: &str| root.join(name).join(".hermes").join("plugins").join("notes");
    make(&project("gone"));
    fs::remove_dir_all(root.join("gone")).unwrap();
    assert_config_error(plugins("verify", None).await, "1 missing");

    // With a gone entry of that name, `remove` drops it and keeps the plugin
    // still installed under that name, with its record.
    plugins("remove", Some("notes")).await.unwrap();
    assert!(installed.join("plugin.yaml").exists());
    assert_eq!(load(home).unwrap().plugins.len(), 1);
    plugins("verify", None).await.unwrap();

    // With none, it removes the installed plugin and its record as before.
    plugins("remove", Some("notes")).await.unwrap();
    assert!(!installed.exists());
    assert!(load(home).unwrap().plugins.is_empty());

    // Every gone entry of that name goes in one run.
    make(&project("first"));
    make(&project("second"));
    fs::remove_dir_all(root.join("first")).unwrap();
    fs::remove_dir_all(root.join("second")).unwrap();
    plugins("remove", Some("notes")).await.unwrap();
    assert!(load(home).unwrap().plugins.is_empty());
    plugins("verify", None).await.unwrap();

    // An entry whose folder cannot be probed is kept, and nothing is removed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        make(&installed);
        make(&project("locked"));
        let locked = root.join("locked").join(".hermes").join("plugins");
        let mode = |bits| fs::set_permissions(&locked, fs::Permissions::from_mode(bits)).unwrap();
        mode(0o000);
        let unprobed = fs::symlink_metadata(locked.join("notes")).is_err();
        plugins("remove", Some("notes")).await.unwrap();
        mode(0o755);
        assert_eq!(installed.exists(), unprobed);
        assert_eq!(load(home).unwrap().plugins.len(), if unprobed { 2 } else { 1 });
        if !unprobed {
            println!("skipped the unprobed entry: this user can probe any folder");
            return;
        }

        // A removal that fails stops before the record changes, so the entry
        // stays and `verify` reports what is left of the folder.
        let stuck = installed.join("stuck");
        fs::create_dir(&stuck).unwrap();
        fs::write(stuck.join("file"), "fixture").unwrap();
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o555)).unwrap();
        let failed = plugins("remove", Some("notes")).await;
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o755)).unwrap();
        assert_io_error(failed, "Failed to remove plugin");
        assert_eq!(load(home).unwrap().plugins.len(), 2);
        assert!(plugins("verify", None).await.is_err());
    }
}
