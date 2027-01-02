// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::{
    create_migrated_config, ensure_migration_target_absent, resolve_editor_command,
    run_config_edit, run_config_migrate,
};
use crate::{run_config, Cli};
use std::path::{Path, PathBuf};

#[cfg(unix)]
fn create_live_link(link: &Path, target: &Path) {
    std::fs::write(target, "model: linked\n").expect("write link target");
    std::os::unix::fs::symlink(target, link).expect("create unix symlink");
}

#[cfg(windows)]
fn create_live_link(link: &Path, target_dir: &Path) {
    std::fs::create_dir_all(target_dir).expect("create junction target dir");
    let comspec = std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());
    let output = std::process::Command::new(comspec)
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target_dir)
        .output()
        .expect("create junction");
    assert!(output.status.success(), "mklink /J failed: {output:?}");
}

#[cfg(unix)]
fn create_dangling_link(link: &Path, missing_target: &Path) {
    std::os::unix::fs::symlink(missing_target, link).expect("create dangling unix symlink");
}

#[cfg(windows)]
fn create_dangling_link(link: &Path, target_dir: &Path) {
    create_live_link(link, target_dir);
    std::fs::remove_dir(target_dir).expect("remove target to make junction dangling");
}

#[cfg(unix)]
fn write_editor_script(dir: &Path, name: &str, exit_code: i32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join(name);
    std::fs::write(
        &script,
        format!("#!/bin/sh\nprintf '%s' \"$1\" > \"$0.arg\"\nexit {exit_code}\n"),
    )
    .expect("write shell editor script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
        .expect("chmod editor script 0o700");
    script
}

#[cfg(windows)]
fn write_editor_script(dir: &Path, name: &str, exit_code: i32) -> PathBuf {
    let script = dir.join(format!("{name}.cmd"));
    std::fs::write(
        &script,
        format!("@echo \"%~1\">\"%~dpn0.arg\"\r\n@exit /b {exit_code}\r\n"),
    )
    .expect("write batch editor script");
    script
}

fn parse_cli_with_dir(dir: &Path) -> Cli {
    <Cli as clap::Parser>::try_parse_from(["reformed", "-C", &dir.display().to_string()])
        .expect("parse cli with config dir")
}

#[test]
fn resolve_editor_command_splits_the_first_set_variable_or_falls_back() {
    const TEST: &str =
        "config_cmd::tests::resolve_editor_command_splits_the_first_set_variable_or_falls_back";
    if !crate::isolated_test_profile::enter(TEST) {
        return;
    }

    let fallback = if cfg!(windows) { "notepad" } else { "vi" };
    std::env::remove_var("VISUAL");
    std::env::remove_var("EDITOR");
    assert_eq!(resolve_editor_command(), [fallback]);
    for blank in ["", "   \t  ", "''"] {
        std::env::set_var("VISUAL", blank);
        std::env::set_var("EDITOR", blank);
        assert_eq!(resolve_editor_command(), [fallback], "{blank:?}");
    }

    for (value, expected) in [
        ("  nano  ", &["nano"][..]),
        ("code --wait", &["code", "--wait"]),
        ("'my editor' \"a b\"", &["my editor", "a b"]),
        ("it's", &["it's"]),
    ] {
        std::env::set_var("EDITOR", value);
        assert_eq!(resolve_editor_command(), expected);
    }
    #[cfg(windows)]
    {
        std::env::set_var("EDITOR", r#""C:\Program Files\ed.exe" -w"#);
        assert_eq!(resolve_editor_command(), [r"C:\Program Files\ed.exe", "-w"]);
    }

    // A path with a space in it needs no quotes while the file is there.
    let dir = tempfile::tempdir().expect("create tempdir");
    let spaced = dir.path().join("my editor");
    std::fs::write(&spaced, "").expect("write editor file");
    std::env::set_var("EDITOR", &spaced);
    assert_eq!(resolve_editor_command(), [spaced.to_string_lossy()]);

    std::env::set_var("VISUAL", "hx");
    assert_eq!(resolve_editor_command(), ["hx"]);
}

#[test]
fn config_edit_follows_symlinked_config_and_handles_editor_exit_paths() {
    const TEST: &str =
        "config_cmd::tests::config_edit_follows_symlinked_config_and_handles_editor_exit_paths";
    if !crate::isolated_test_profile::enter(TEST) {
        return;
    }

    let dir = tempfile::tempdir().expect("create tempdir");
    let ok_editor = write_editor_script(dir.path(), "ok-editor", 0);
    // Never launch an installed editor if command resolution falls back.
    std::env::remove_var("VISUAL");
    std::env::set_var("PATH", dir.path());
    std::env::set_var("EDITOR", &ok_editor);
    assert_eq!(resolve_editor_command(), [ok_editor.to_string_lossy()]);
    run_config(
        parse_cli_with_dir(dir.path()),
        Some("edit".into()),
        None,
        None,
    )
    .expect("ok editor should succeed");

    let fail_editor = write_editor_script(dir.path(), "fail-editor", 1);
    std::env::set_var("EDITOR", &fail_editor);
    let error = run_config_edit(dir.path()).expect_err("a failing editor is an error");
    assert!(error.to_string().contains("Editor exited with:"), "{error}");

    std::env::set_var("EDITOR", dir.path().join("missing-editor-bin"));
    let error = run_config_edit(dir.path()).expect_err("a missing editor is an error");
    assert!(
        error.to_string().contains("Could not launch editor '"),
        "{error}"
    );

    // Found by its bare name on PATH (a `.cmd` on Windows, as `code` is), with its argument.
    std::env::set_var("EDITOR", "ok-editor --wait");
    run_config_edit(dir.path()).expect("an editor with an argument opens");
    let arg = std::fs::read_to_string(ok_editor.with_extension("arg")).expect("first argument");
    assert_eq!(arg.trim_end().trim_matches('"'), "--wait");

    // A config.yaml kept elsewhere (a dotfiles checkout) and linked in is supported.
    std::env::set_var("EDITOR", &ok_editor);
    let link_dir = tempfile::tempdir().expect("create link tempdir");
    create_live_link(
        &link_dir.path().join("config.yaml"),
        &link_dir.path().join("dotfiles-config"),
    );
    run_config_edit(link_dir.path()).expect("symlinked config.yaml opens in the editor");
    let arg = std::fs::read_to_string(ok_editor.with_extension("arg")).expect("editor argument");
    assert_eq!(
        Path::new(arg.trim_end().trim_matches('"')),
        link_dir.path().join("config.yaml")
    );
}

#[test]
fn config_migrate_keeps_live_symlink_refuses_dangling_and_bounds_legacy_json() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let root = dir.path();
    let victim = root.join("victim-target");
    std::fs::write(root.join("config.json"), r#"{"model":"openai:gpt-4o"}"#)
        .expect("write legacy config.json");
    create_dangling_link(&root.join("config.yaml"), &victim);

    let symlink_err =
        run_config_migrate(root).expect_err("dangling symlink config.yaml must be refused");
    assert!(
        symlink_err
            .to_string()
            .contains("Refusing to migrate into symlinked path"),
        "{symlink_err}"
    );
    assert!(
        !victim.exists(),
        "dangling symlink target must not be created"
    );

    let live_dir = tempfile::tempdir().expect("create live-link tempdir");
    let live_target = live_dir.path().join("dotfiles-config");
    std::fs::write(
        live_dir.path().join("config.json"),
        r#"{"model":"openai:gpt-4o"}"#,
    )
    .expect("write legacy config.json beside live link");
    create_live_link(&live_dir.path().join("config.yaml"), &live_target);
    run_config_migrate(live_dir.path()).expect("linked config.yaml counts as already present");
    assert!(hermes_cli::fs_bounded::is_leaf_symlink(
        &live_dir.path().join("config.yaml")
    ));
    #[cfg(unix)]
    assert_eq!(
        std::fs::read_to_string(&live_target).expect("read link target"),
        "model: linked\n"
    );

    let oversized_dir = tempfile::tempdir().expect("create oversized tempdir");
    let mut oversized = b"{}".to_vec();
    oversized.resize(1_048_577, b' ');
    std::fs::write(oversized_dir.path().join("config.json"), oversized)
        .expect("write oversized config.json");
    run_config_migrate(oversized_dir.path()).expect("oversized config.json reports error cleanly");
    assert!(!oversized_dir.path().join("config.yaml").exists());

    let inspect_err =
        run_config_migrate(Path::new("bad\0dir")).expect_err("nul path must fail inspect");
    assert!(
        inspect_err.to_string().contains("Could not inspect"),
        "{inspect_err}"
    );

    let write_err = create_migrated_config(Path::new(""), "x".into())
        .expect_err("a path without a file name must fail");
    assert!(!write_err.to_string().is_empty());
}

#[test]
fn config_migrate_preserves_a_file_created_after_inspection() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("config.yaml");
    assert!(ensure_migration_target_absent(&path).expect("inspect target"));
    std::fs::write(&path, "model: current\n").expect("write concurrent config");
    create_migrated_config(&path, "model: legacy\n".into()).expect_err("refuse to replace config");
    assert_eq!(
        std::fs::read_to_string(path).expect("read concurrent config"),
        "model: current\n"
    );
}

#[test]
fn config_migrate_round_trips_regular_json_and_handles_missing_and_invalid() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let root = dir.path();

    run_config(parse_cli_with_dir(root), Some("migrate".into()), None, None)
        .expect("missing legacy config succeeds cleanly");
    assert!(!root.join("config.yaml").exists());

    std::fs::write(root.join("config.json"), "{ invalid").expect("write bad json");
    run_config_migrate(root).expect("invalid json prints message and returns ok");
    assert!(!root.join("config.yaml").exists());

    let mut legacy = br#"{"model":"openai:gpt-4o"}"#.to_vec();
    legacy.resize(1_048_576, b' ');
    std::fs::write(root.join("config.json"), legacy).expect("write valid legacy json at limit");
    run_config_migrate(root).expect("valid migration succeeds");
    let yaml_path = root.join("config.yaml");
    let yaml = std::fs::read_to_string(&yaml_path).expect("read migrated config.yaml");
    assert!(yaml.contains("openai:gpt-4o"), "{yaml}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&yaml_path)
            .expect("stat config.yaml")
            .permissions()
            .mode();
        assert_eq!(mode & 0o177, 0, "group/other/exec bits must be 0: {mode:o}");
        assert_eq!(mode & 0o600, 0o600, "owner rw bits must be set: {mode:o}");
    }

    run_config_migrate(root).expect("second migration preserves existing config.yaml");
}
