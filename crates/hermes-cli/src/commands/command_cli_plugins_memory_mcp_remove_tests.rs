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
            "  Plugin 'notes' was not removed: this run only dropped records; run the command again to remove it.",
            "Plugin 'notes' removed.",
            "  Dropped the provenance record of 2 missing plugin(s) named 'notes'.",
        ],
    );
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
}
