use super::byterover::ByteRoverPlugin;
use super::config_io::{tests::EnvGuard, TEST_ENV_LOCK};
use super::hindsight::HindsightPlugin;
use super::honcho::HonchoMemoryPlugin;
use crate::memory_manager::MemoryProviderPlugin;

#[test]
fn account_files_resolve_under_the_selected_home() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    for (file, contents) in [
        (".honcho/config.json", r#"{"enabled": true}"#),
        (".hindsight/config.json", r#"{"bank_id": "manor"}"#),
        (".brv-cli/bin/brv", ""),
    ] {
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("account folder");
        std::fs::write(path, contents).expect("account file");
    }
    let state = home.join("state");
    let _state = EnvGuard::set("HERMES_HOME", &state);
    for (selected, unset) in [("HOME", "USERPROFILE"), ("USERPROFILE", "HOME")] {
        let _selected = EnvGuard::set(selected, home);
        let _unset = EnvGuard::remove(unset);

        let honcho = HonchoMemoryPlugin::new();
        assert_eq!(honcho.backup_paths(), [home.join(".honcho")], "{selected}");
        assert!(honcho.is_available(), "{selected}");

        let hindsight = HindsightPlugin::new();
        let backup = hindsight.backup_paths();
        assert_eq!(backup, [home.join(".hindsight")], "{selected}");
        hindsight.initialize("survey", &state.to_string_lossy());
        let prompt = hindsight.system_prompt_block();
        assert!(prompt.contains("Bank: manor"), "{selected}: {prompt}");

        assert!(ByteRoverPlugin::new().is_available(), "{selected}");
    }
}
