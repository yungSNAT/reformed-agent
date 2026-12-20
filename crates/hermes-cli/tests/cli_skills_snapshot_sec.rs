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

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvGuard {
    prev_home: Option<OsString>,
    prev_bypass: Option<OsString>,
    prev_cwd: Option<PathBuf>,
}

impl EnvGuard {
    fn enter(home: &Path, set_cwd: bool) -> Self {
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

fn new_tempdir() -> TempDir {
    tempfile::tempdir().expect("create tempdir")
}

fn build_tar_gz(path: &Path, write_entries: impl FnOnce(&mut tar::Builder<GzEncoder<File>>)) {
    let file = File::create(path).expect("create test archive");
    let mut tar = tar::Builder::new(GzEncoder::new(file, Compression::fast()));
    write_entries(&mut tar);
    tar.into_inner()
        .expect("finish tar")
        .finish()
        .expect("finish gzip");
}

fn append_raw_entry(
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

fn add_file(tar: &mut tar::Builder<GzEncoder<File>>, name: &[u8], data: &[u8]) {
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

fn append_zero_file_entry(tar: &mut tar::Builder<GzEncoder<File>>, raw_name: &[u8], size: u64) {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o600);
    header.set_size(size);
    header.as_mut_bytes()[..raw_name.len()].copy_from_slice(raw_name);
    header.set_cksum();
    tar.append(&header, io::repeat(0u8).take(size))
        .expect("append zero entry");
}

fn write_longname_gzip_bomb(path: &Path, uncompressed_bytes: u64) {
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

fn create_dir_link(target: &Path, link: &Path) {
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

fn setup_round_trip_tree(root: &Path) {
    let alpha = root.join("skills/alpha/sub");
    fs::create_dir_all(&alpha).expect("create alpha dir");
    fs::create_dir_all(root.join("skills/empty-dir")).expect("create empty dir");
    fs::write(root.join("skills/root-note.txt"), "top-level").expect("write root note");
    fs::write(root.join("skills/alpha/SKILL.md"), "# Alpha\n").expect("write skill md");
    fs::write(alpha.join("notes.txt"), "nested ok").expect("write note");
}

fn verify_round_trip_tree(root: &Path) {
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

fn list_tar_paths(archive_path: &Path) -> Vec<String> {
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

fn setup_nested_link_fixture(home: &Path, outside: &Path) {
    let skills = home.join("skills");
    fs::create_dir_all(skills.join("safe")).expect("create safe dir");
    fs::write(skills.join("safe/SKILL.md"), "# Safe\n").expect("write safe md");
    fs::write(outside.join("secret.txt"), "top-secret").expect("write secret");
    create_dir_link(outside, &skills.join("linked"));
}

fn create_deep_nested_skills(skills_dir: &Path, levels: usize) {
    let cur = (0..levels).fold(skills_dir.to_path_buf(), |p, i| p.join(format!("d{i}")));
    fs::create_dir_all(cur).expect("create deep dir");
}

fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn path_exists_raw(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn remove_path(path: &Path) {
    if fs::symlink_metadata(path).is_ok() {
        let _ = fs::remove_dir_all(path);
        let _ = fs::remove_file(path);
    }
}

fn reset_skills_as_file(skills: &Path, content: &str) {
    remove_path(skills);
    fs::write(skills, content).expect("write file");
}

fn replace_skills_with_link(skills: &Path, target: &Path) {
    let _ = fs::remove_file(skills);
    create_dir_link(target, skills);
}

fn count_default_snapshots(dir: &Path) -> usize {
    fs::read_dir(dir)
        .expect("read dir")
        .filter_map(Result::ok)
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("skills-snapshot-") && n.ends_with(".tar.gz")
        })
        .count()
}

async fn run_snapshot(action: Option<&str>, extra: Option<String>) -> Result<(), AgentError> {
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

async fn assert_snapshot_err(action: &str, path: Option<&Path>, expected: &str) {
    let err = run_snapshot(Some(action), path.map(path_str))
        .await
        .expect_err("snapshot operation should fail");
    assert!(
        err.to_string().contains(expected),
        "expected '{expected}', got: {err}"
    );
}

#[tokio::test]
async fn snapshot_usage_and_missing_input_branches() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);

    run_snapshot(None, None)
        .await
        .expect("export without skills dir succeeds");
    run_snapshot(Some("unknown-sub"), None)
        .await
        .expect("unknown subcommand prints usage");
    assert_snapshot_err("import", None, "Missing snapshot path").await;
    assert_snapshot_err(
        "import",
        Some(&home.path().join("absent.tar.gz")),
        "Failed to open archive",
    )
    .await;
    setup_round_trip_tree(home.path());
    assert_snapshot_err(
        "export",
        Some(&home.path().join("missing-parent/out.tar.gz")),
        "Failed to create archive",
    )
    .await;
}

#[tokio::test]
#[cfg(unix)]
async fn snapshot_keeps_owner_execute_only() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);
    let archive = home.path().join("scripts.tar.gz");
    let scripts = home.path().join("skills/scripts");
    fs::create_dir_all(&scripts).unwrap();
    let script = scripts.join("run.sh");
    fs::write(&script, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    run_snapshot(Some("export"), Some(path_str(&archive)))
        .await
        .unwrap();
    fs::remove_file(&script).unwrap();
    run_snapshot(Some("import"), Some(path_str(&archive)))
        .await
        .unwrap();
    assert_eq!(
        fs::metadata(script).unwrap().permissions().mode() & 0o7777,
        0o700
    );
}

#[tokio::test]
async fn snapshot_rejects_duplicate_files_before_publishing() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);
    let archive = home.path().join("duplicate.tar.gz");
    let skills = home.path().join("skills");
    fs::create_dir_all(&skills).unwrap();
    let existing = skills.join("entry");
    fs::write(&existing, b"original").unwrap();
    build_tar_gz(&archive, |tar| {
        add_file(tar, b"skills/entry", b"first");
        add_file(tar, b"skills/entry", b"second");
    });
    assert_snapshot_err("import", Some(&archive), "Failed to extract archive").await;
    assert_eq!(fs::read(existing).unwrap(), b"original");
}

#[tokio::test]
async fn snapshot_export_bounds_entries_and_reports_publication_failure() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);
    let archive = home.path().join("archive.tar.gz");
    let skills = home.path().join("skills");
    fs::create_dir_all(&skills).unwrap();
    fs::create_dir(&archive).unwrap();
    assert_snapshot_err("export", Some(&archive), "Failed to publish archive").await;
    fs::remove_dir(&archive).unwrap();
    for i in 0..2000 {
        File::create(skills.join(i.to_string())).unwrap();
    }
    assert_snapshot_err("export", Some(&archive), "entry limit").await;
    assert!(!archive.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn snapshot_export_rejects_invalid_segments() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);
    let archive = home.path().join("archive.tar.gz");
    let skills = home.path().join("skills");
    fs::create_dir_all(&skills).unwrap();
    fs::write(skills.join("not:portable"), b"data").unwrap();
    assert_snapshot_err("export", Some(&archive), "unsupported snapshot path").await;
    assert!(!archive.exists());
}

#[tokio::test]
async fn snapshot_export_refuses_unrestorable_files_and_keeps_previous_archive() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);
    let archive = home.path().join("existing.tar.gz");
    fs::write(&archive, b"original").unwrap();
    let skills = home.path().join("skills");
    fs::create_dir_all(&skills).unwrap();
    File::create(skills.join("large"))
        .unwrap()
        .set_len(10 * 1024 * 1024 + 1)
        .unwrap();
    assert_snapshot_err("export", Some(&archive), "Failed to archive").await;
    assert_eq!(fs::read(archive).unwrap(), b"original");
    assert_snapshot_err("export", Some(&skills.join("self.tar.gz")), "output inside").await;
}

#[tokio::test]
async fn snapshot_valid_round_trip_and_overwrite() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);
    setup_round_trip_tree(home.path());

    let archive = home.path().join("roundtrip.tar.gz");
    run_snapshot(Some("export"), Some(path_str(&archive)))
        .await
        .expect("export valid tree");
    run_snapshot(Some("export"), None)
        .await
        .expect("export default filename");
    assert_eq!(count_default_snapshots(home.path()), 1);

    let skills = home.path().join("skills");
    remove_path(&skills);
    run_snapshot(Some("import"), Some(path_str(&archive)))
        .await
        .expect("import into missing skills dir");
    verify_round_trip_tree(home.path());

    reset_skills_as_file(&skills.join("alpha/SKILL.md"), "stale");
    run_snapshot(Some("import"), Some(path_str(&archive)))
        .await
        .expect("re-import overwrites existing files");
    verify_round_trip_tree(home.path());
}

#[tokio::test]
async fn snapshot_import_rejects_traversal_sibling_and_malformed_paths() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), false);

    let bad_paths: &[&[u8]] = &[
        b"../.env",
        b"skills/../../.env",
        b"config.yaml",
        b".env",
        b"auth.json",
        b"/etc/passwd",
        b"/skills/abs.md",
        b"./skills/dot/SKILL.md",
        b"skills/./dot/SKILL.md",
        b"skills\\..\\escape.txt",
        b"skills/C:drive",
        b"skills/bad\x00nul",
        b"skills/bad\nctrl",
        b"skills/NUL",
        b"skills/COM1.txt",
        b"skills/trailing/",
        b"skills",
        b"skills/bad\xffutf8",
    ];
    for (idx, &raw_name) in bad_paths.iter().enumerate() {
        let archive = home.path().join(format!("bad-path-{idx}.tar.gz"));
        build_tar_gz(&archive, |tar| {
            add_file(tar, b"skills/innocent/SKILL.md", b"ok");
            add_file(tar, raw_name, b"pwn");
        });
        assert_snapshot_err("import", Some(&archive), "Failed to extract archive").await;
        assert!(!path_exists_raw(&home.path().join("skills")), "case {idx}");
        assert!(!path_exists_raw(&home.path().join("config.yaml")));
        assert!(!path_exists_raw(&home.path().join(".env")));
    }
}

#[tokio::test]
async fn snapshot_import_rejects_symlink_hardlink_special_and_archive_conflict() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), false);

    let cases: &[(&[u8], tar::EntryType, Option<&str>)] = &[
        (b"skills/sym", tar::EntryType::Symlink, Some("/etc/passwd")),
        (
            b"skills/hard",
            tar::EntryType::Link,
            Some("skills/innocent/SKILL.md"),
        ),
        (b"skills/pipe", tar::EntryType::Fifo, None),
        (b"skills/chr", tar::EntryType::Char, None),
    ];
    for (idx, &(name, kind, target)) in cases.iter().enumerate() {
        let archive = home.path().join(format!("special-{idx}.tar.gz"));
        build_tar_gz(&archive, |tar| {
            add_file(tar, b"skills/innocent/SKILL.md", b"ok");
            append_raw_entry(tar, name, kind, b"", target);
        });
        assert_snapshot_err("import", Some(&archive), "Failed to extract archive").await;
        assert!(!path_exists_raw(&home.path().join("skills")));
    }

    let conflict = home.path().join("conflict.tar.gz");
    build_tar_gz(&conflict, |tar| {
        add_file(tar, b"skills/clash", b"file");
        add_file(tar, b"skills/clash/sub.md", b"sub");
    });
    assert_snapshot_err("import", Some(&conflict), "Failed to extract archive").await;
}

#[tokio::test]
async fn snapshot_import_enforces_entry_and_decompression_bounds() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), false);

    let many = home.path().join("many.tar.gz");
    build_tar_gz(&many, |tar| {
        for idx in 0..2_001 {
            add_file(tar, format!("skills/f{idx}.txt").as_bytes(), b"");
        }
    });
    assert_snapshot_err("import", Some(&many), "Failed to extract archive").await;

    let big_entry = home.path().join("big-entry.tar.gz");
    build_tar_gz(&big_entry, |tar| {
        append_zero_file_entry(tar, b"skills/huge.bin", 10 * 1024 * 1024 + 1);
    });
    assert_snapshot_err("import", Some(&big_entry), "Failed to extract archive").await;

    let big_total = home.path().join("big-total.tar.gz");
    build_tar_gz(&big_total, |tar| {
        for idx in 0..7 {
            append_zero_file_entry(
                tar,
                format!("skills/p{idx}.bin").as_bytes(),
                10 * 1024 * 1024,
            );
        }
    });
    assert_snapshot_err("import", Some(&big_total), "Failed to extract archive").await;

    let bomb = home.path().join("gzip-bomb.tar.gz");
    write_longname_gzip_bomb(&bomb, 73 * 1024 * 1024);
    assert_snapshot_err("import", Some(&bomb), "Failed to extract archive").await;
    assert!(!path_exists_raw(&home.path().join("skills")));
}

#[tokio::test]
async fn snapshot_refuses_file_or_symlinked_skills_dir() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let outside = new_tempdir();
    let _env = EnvGuard::enter(home.path(), false);

    let archive = home.path().join("valid.tar.gz");
    build_tar_gz(&archive, |tar| {
        add_file(tar, b"skills/linked/SKILL.md", b"pwn")
    });
    let skills = home.path().join("skills");
    reset_skills_as_file(&skills, "not-a-dir");
    assert_snapshot_err(
        "export",
        Some(&home.path().join("o1.tar.gz")),
        "Failed to archive",
    )
    .await;
    assert_snapshot_err("import", Some(&archive), "Failed to create skills dir").await;

    replace_skills_with_link(&skills, outside.path());
    assert_snapshot_err(
        "export",
        Some(&home.path().join("o2.tar.gz")),
        "Failed to archive",
    )
    .await;
    assert_snapshot_err("import", Some(&archive), "Failed to create skills dir").await;
    assert!(!path_exists_raw(&outside.path().join("linked")));
}

#[tokio::test]
async fn snapshot_skips_nested_links_and_blocks_unsafe_destinations() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let outside = new_tempdir();
    let _env = EnvGuard::enter(home.path(), false);
    setup_nested_link_fixture(home.path(), outside.path());

    let exported = home.path().join("exported.tar.gz");
    run_snapshot(Some("export"), Some(path_str(&exported)))
        .await
        .expect("export skips nested links");
    let paths = list_tar_paths(&exported);
    assert!(
        paths.iter().any(|p| p == "skills/safe/SKILL.md"),
        "{paths:?}"
    );
    assert!(
        paths
            .iter()
            .all(|p| !p.contains("linked") && !p.contains("secret")),
        "{paths:?}"
    );

    let hit_link = home.path().join("hit-link.tar.gz");
    build_tar_gz(&hit_link, |tar| {
        append_raw_entry(tar, b"skills/linked/", tar::EntryType::Directory, b"", None);
        add_file(tar, b"skills/linked/pwn.md", b"pwn");
    });
    assert_snapshot_err("import", Some(&hit_link), "Failed to extract archive").await;
    assert!(!path_exists_raw(&outside.path().join("pwn.md")));

    let file_over_dir = home.path().join("file-over-dir.tar.gz");
    build_tar_gz(&file_over_dir, |tar| add_file(tar, b"skills/safe", b"x"));
    assert_snapshot_err("import", Some(&file_over_dir), "Failed to extract archive").await;

    let deep_out = home.path().join("deep.tar.gz");
    create_deep_nested_skills(&home.path().join("skills"), 34);
    assert_snapshot_err("export", Some(&deep_out), "Failed to archive").await;
    assert!(!path_exists_raw(&deep_out));
}
