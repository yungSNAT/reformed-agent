// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::byterover::ByteRoverPlugin;
use super::config_io::{tests::EnvGuard, TEST_ENV_LOCK};
use super::hindsight::HindsightPlugin;
use super::honcho::HonchoMemoryPlugin;
use super::openviking::OpenVikingMemoryPlugin;
use crate::account_files::TEST_PROFILE_HOME;
use crate::memory_manager::MemoryProviderPlugin;
use std::path::Path;

fn write_account_files(home: &Path) {
    for (file, contents) in [
        (".honcho/config.json", r#"{"enabled": true}"#),
        (".hindsight/config.json", r#"{"bank_id": "manor"}"#),
        (".brv-cli/bin/brv", ""),
    ] {
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("account folder");
        std::fs::write(path, contents).expect("account file");
    }
}

fn hindsight_prompt(state: &Path) -> String {
    let hindsight = HindsightPlugin::new();
    hindsight.initialize("survey", &state.to_string_lossy());
    hindsight.system_prompt_block()
}

#[test]
fn account_files_resolve_under_the_selected_home() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    write_account_files(home);
    let state = home.join("state");
    let _state = EnvGuard::set("HERMES_HOME", &state);
    for (selected, unset) in [("HOME", "USERPROFILE"), ("USERPROFILE", "HOME")] {
        let _selected = EnvGuard::set(selected, home);
        let _unset = EnvGuard::remove(unset);

        let honcho = HonchoMemoryPlugin::new();
        assert_eq!(honcho.backup_paths(), [home.join(".honcho")], "{selected}");
        assert!(honcho.is_available(), "{selected}");

        let backup = HindsightPlugin::new().backup_paths();
        assert_eq!(backup, [home.join(".hindsight")], "{selected}");
        let prompt = hindsight_prompt(&state);
        assert!(prompt.contains("Bank: manor"), "{selected}: {prompt}");

        assert!(ByteRoverPlugin::new().is_available(), "{selected}");
    }
}

#[test]
fn account_files_left_in_the_profile_folder_are_read_and_backed_up() {
    let _lock = TEST_ENV_LOCK.lock().expect("env lock");
    let tmp = tempfile::tempdir().expect("tempdir");
    let [selected, profile, state] =
        ["selected", "profile", "state"].map(|name| tmp.path().join(name));
    write_account_files(&profile);
    let _state = EnvGuard::set("HERMES_HOME", &state);
    let _selected = EnvGuard::set("HOME", &selected);
    let _profile = EnvGuard::set(TEST_PROFILE_HOME, &profile);

    assert!(HonchoMemoryPlugin::new().is_available());
    assert!(ByteRoverPlugin::new().is_available());
    let prompt = hindsight_prompt(&state);
    assert!(prompt.contains("Bank: manor"), "{prompt}");

    let providers: [(&str, &dyn MemoryProviderPlugin); 3] = [
        (".honcho", &HonchoMemoryPlugin::new()),
        (".hindsight", &HindsightPlugin::new()),
        (".openviking", &OpenVikingMemoryPlugin::new()),
    ];
    for (folder, provider) in providers {
        let both = [selected.join(folder), profile.join(folder)];
        assert_eq!(provider.backup_paths(), both);
    }

    // The selected home's own file wins once it exists.
    std::fs::create_dir_all(selected.join(".hindsight")).expect("account folder");
    let own = selected.join(".hindsight/config.json");
    std::fs::write(own, r#"{"bank_id": "croft"}"#).expect("account file");
    let prompt = hindsight_prompt(&state);
    assert!(prompt.contains("Bank: croft"), "{prompt}");
}
