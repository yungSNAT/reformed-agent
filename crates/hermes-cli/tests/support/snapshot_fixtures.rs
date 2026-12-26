// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Shared fixtures for the skills snapshot tests, which include this file with `#[path]`.
#![allow(dead_code)]

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use hermes_cli::commands::handle_cli_skills;
use hermes_core::AgentError;
use tempfile::TempDir;

pub(crate) static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) struct EnvGuard {
    prev_home: Option<OsString>,
    prev_bypass: Option<OsString>,
    prev_cwd: Option<PathBuf>,
}

impl EnvGuard {
    pub(crate) fn enter(home: &Path, set_cwd: bool) -> Self {
        let prev_home = std::env::var_os("HERMES_HOME");
        let prev_bypass = std::env::var_os("HERMES_SKILLS_TIER_BYPASS");
        let prev_cwd = set_cwd.then(|| {
            let old = std::env::current_dir().expect("read current_dir");
            std::env::set_current_dir(home).expect("switch current_dir");
            old
        });
        std::env::set_var("HERMES_HOME", home);
        std::env::set_var("HERMES_SKILLS_TIER_BYPASS", "1");
        Self {
            prev_home,
            prev_bypass,
            prev_cwd,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        if let Some(cwd) = self.prev_cwd.take() {
            let _ = std::env::set_current_dir(cwd);
        }
        restore_env("HERMES_HOME", self.prev_home.take());
        restore_env("HERMES_SKILLS_TIER_BYPASS", self.prev_bypass.take());
    }
}

fn restore_env(key: &str, value: Option<OsString>) {
    match value {
        Some(val) => std::env::set_var(key, val),
        None => std::env::remove_var(key),
    }
}

pub(crate) fn new_tempdir() -> TempDir {
    tempfile::tempdir().expect("create tempdir")
}

pub(crate) fn build_tar_gz(
    path: &Path,
    write_entries: impl FnOnce(&mut tar::Builder<GzEncoder<File>>),
) {
    let file = File::create(path).expect("create test archive");
    let mut tar = tar::Builder::new(GzEncoder::new(file, Compression::fast()));
    write_entries(&mut tar);
    tar.into_inner()
        .expect("finish tar")
        .finish()
        .expect("finish gzip");
}

pub(crate) fn append_raw_entry(
    tar: &mut tar::Builder<GzEncoder<File>>,
    raw_name: &[u8],
    entry_type: tar::EntryType,
    data: &[u8],
    link_target: Option<&str>,
) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(entry_type);
    header.set_mode(if entry_type.is_dir() { 0o700 } else { 0o600 });
    header.set_size(data.len() as u64);
    let raw = header.as_mut_bytes();
    raw[..raw_name.len()].copy_from_slice(raw_name);
    if let Some(target) = link_target {
        let bytes = target.as_bytes();
        raw[157..157 + bytes.len()].copy_from_slice(bytes);
    }
    header.set_cksum();
    tar.append(&header, data).expect("append raw tar entry");
}

pub(crate) fn add_file(tar: &mut tar::Builder<GzEncoder<File>>, name: &[u8], data: &[u8]) {
    if name.contains(&0) {
        append_raw_entry(
            tar,
            b"././@LongLink",
            tar::EntryType::GNULongName,
            name,
            None,
        );
        append_raw_entry(tar, b"skills/x", tar::EntryType::Regular, data, None);
    } else {
        append_raw_entry(tar, name, tar::EntryType::Regular, data, None);
    }
}

pub(crate) fn append_zero_file_entry(
    tar: &mut tar::Builder<GzEncoder<File>>,
    raw_name: &[u8],
    size: u64,
) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o600);
    header.set_size(size);
    header.as_mut_bytes()[..raw_name.len()].copy_from_slice(raw_name);
    header.set_cksum();
    tar.append(&header, io::repeat(0u8).take(size))
        .expect("append zero entry");
}

pub(crate) fn write_longname_gzip_bomb(path: &Path, uncompressed_bytes: u64) {
    build_tar_gz(path, |tar| {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::GNULongName);
        header.set_mode(0o600);
        header.set_size(uncompressed_bytes);
        header.as_mut_bytes()[..13].copy_from_slice(b"././@LongLink");
        header.set_cksum();
        tar.append(&header, io::repeat(b'a').take(uncompressed_bytes))
            .expect("append longname gzip bomb");
    });
}

pub(crate) fn create_dir_link(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("create unix dir symlink");
    #[cfg(windows)]
    {
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("create windows junction");
        assert!(out.status.success(), "mklink /J failed: {out:?}");
    }
}

pub(crate) fn setup_round_trip_tree(root: &Path) {
    let alpha = root.join("skills/alpha/sub");
    fs::create_dir_all(&alpha).expect("create alpha dir");
    fs::create_dir_all(root.join("skills/empty-dir")).expect("create empty dir");
    fs::write(root.join("skills/root-note.txt"), "top-level").expect("write root note");
    fs::write(root.join("skills/alpha/SKILL.md"), "# Alpha\n").expect("write skill md");
    fs::write(alpha.join("notes.txt"), "nested ok").expect("write note");
}

pub(crate) fn verify_round_trip_tree(root: &Path) {
    let md = root.join("skills/alpha/SKILL.md");
    assert_eq!(fs::read_to_string(&md).expect("read md"), "# Alpha\n");
    let top = fs::read_to_string(root.join("skills/root-note.txt")).expect("read root note");
    assert_eq!(top, "top-level");
    let note = fs::read_to_string(root.join("skills/alpha/sub/notes.txt")).expect("read note");
    assert_eq!(note, "nested ok");
    assert!(root.join("skills/empty-dir").is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&md), 0o600);
        assert_eq!(mode(&root.join("skills/alpha")), 0o700);
    }
}

pub(crate) fn list_tar_paths(archive_path: &Path) -> Vec<String> {
    let mut archive = tar::Archive::new(GzDecoder::new(File::open(archive_path).expect("open")));
    archive
        .entries()
        .expect("entries")
        .map(|e| {
            e.expect("entry")
                .path()
                .expect("path")
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

pub(crate) fn setup_nested_link_fixture(home: &Path, outside: &Path) {
    let skills = home.join("skills");
    fs::create_dir_all(skills.join("safe")).expect("create safe dir");
    fs::write(skills.join("safe/SKILL.md"), "# Safe\n").expect("write safe md");
    fs::write(outside.join("secret.txt"), "top-secret").expect("write secret");
    create_dir_link(outside, &skills.join("linked"));
}

pub(crate) fn create_deep_nested_skills(skills_dir: &Path, levels: usize) {
    let cur = (0..levels).fold(skills_dir.to_path_buf(), |p, i| p.join(format!("d{i}")));
    fs::create_dir_all(cur).expect("create deep dir");
}

pub(crate) fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub(crate) fn path_exists_raw(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub(crate) fn remove_path(path: &Path) {
    if fs::symlink_metadata(path).is_ok() {
        let _ = fs::remove_dir_all(path);
        let _ = fs::remove_file(path);
    }
}

pub(crate) fn reset_skills_as_file(skills: &Path, content: &str) {
    remove_path(skills);
    fs::write(skills, content).expect("write file");
}

pub(crate) fn replace_skills_with_link(skills: &Path, target: &Path) {
    let _ = fs::remove_file(skills);
    create_dir_link(target, skills);
}

pub(crate) fn count_default_snapshots(dir: &Path) -> usize {
    fs::read_dir(dir)
        .expect("read dir")
        .filter_map(Result::ok)
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("skills-snapshot-") && n.ends_with(".tar.gz")
        })
        .count()
}

pub(crate) async fn run_snapshot(
    action: Option<&str>,
    extra: Option<String>,
) -> Result<(), AgentError> {
    handle_cli_skills(
        Some("snapshot".into()),
        action.map(str::to_string),
        extra,
        false,
        false,
        false,
    )
    .await
}

pub(crate) async fn assert_snapshot_err(action: &str, path: Option<&Path>, expected: &str) {
    let err = run_snapshot(Some(action), path.map(path_str))
        .await
        .expect_err("snapshot operation should fail");
    assert!(
        err.to_string().contains(expected),
        "expected '{expected}', got: {err}"
    );
}
