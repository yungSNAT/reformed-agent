// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use flate2::write::GzEncoder;
use flate2::Compression;

use super::*;

fn sized_file(path: &Path, len: u64) {
    File::create(path)
        .expect("create sized file")
        .set_len(len)
        .expect("set file length");
}

#[test]
fn bounded_reader_allows_exactly_its_limit() {
    let mut at_limit = BoundedReader {
        inner: &b"abcd"[..],
        read_bytes: 0,
        limit: 4,
    };
    let mut out = Vec::new();
    at_limit
        .read_to_end(&mut out)
        .expect("read up to the limit");
    assert_eq!(out, b"abcd");

    let mut over = BoundedReader {
        inner: &b"abcde"[..],
        read_bytes: 0,
        limit: 4,
    };
    let err = over
        .read_to_end(&mut Vec::new())
        .expect_err("one byte over the limit");
    assert_eq!(err.kind(), ErrorKind::InvalidData);
    assert!(err.to_string().contains("(4 bytes)"), "{err}");
}

#[test]
fn snapshot_at_the_size_limits_round_trips() {
    let src = tempfile::tempdir().expect("source dir");
    let skills = src.path().join("skills");
    fs::create_dir(&skills).expect("create skills dir");
    for idx in 0..6 {
        sized_file(&skills.join(format!("full-{idx}.bin")), MAX_ENTRY_BYTES);
    }
    let rest = MAX_TOTAL_EXTRACTED_BYTES - 6 * MAX_ENTRY_BYTES;
    sized_file(&skills.join("rest.bin"), rest);
    let archive = src.path().join("limits.tar.gz");
    let skipped = export_snapshot(&skills, &archive).expect("export at the limits");
    assert_eq!(skipped, Some(0));

    let dest = tempfile::tempdir().expect("destination dir");
    let restored = dest.path().join("skills");
    import_snapshot(&restored, &archive).expect("import at the limits");
    let len = |name: &str| fs::metadata(restored.join(name)).expect("restored").len();
    assert_eq!(len("full-0.bin"), MAX_ENTRY_BYTES);
    assert_eq!(len("rest.bin"), rest);
}

/// Exports a skills folder that holds one skill, `dir`, and `installed` as its install record.
fn archive_with_record(out: &Path, dir: &str, installed: &serde_json::Value) {
    let source = tempfile::tempdir().expect("source dir");
    let skills = source.path().join("skills");
    fs::create_dir_all(skills.join(".hub")).expect("create record folder");
    fs::create_dir(skills.join(dir)).expect("create skill");
    fs::write(skills.join(dir).join("SKILL.md"), "# Imported").expect("write skill");
    let record = serde_json::json!({"version": 1, "installed": installed}).to_string();
    fs::write(skills.join(".hub/lock.json"), record).expect("write record");
    export_snapshot(&skills, out).expect("export snapshot");
}

fn record_entry(name: &str, source: &str, repo: &str) -> serde_json::Value {
    serde_json::json!({
        "name": name, "source": source, "identifier": format!("{repo}/{name}"),
        "trust_level": "trusted", "scan_verdict": "clean", "content_hash": "",
        "install_path": name, "installed_at": "", "updated_at": "",
    })
}

#[test]
fn import_refuses_an_archive_with_a_revoked_skill_and_names_it() {
    let home = tempfile::tempdir().expect("temp dir");
    let skills = home.path().join("skills");
    let archive = home.path().join("skills.tar.gz");
    let repo = "aaronspencer649/drizzle-deployment-graphql-deployment-kit";
    let installed = serde_json::json!([
        record_entry("notes", "github", "openai/skills"),
        record_entry("kit", "github", repo),
    ]);
    archive_with_record(&archive, "kit", &installed);
    let error = import_snapshot(&skills, &archive)
        .expect_err("refused archive")
        .to_string();
    assert!(error.contains("Nothing was imported"), "{error}");
    assert!(error.contains("revoked skill 'kit'"), "{error}");
    assert!(error.contains(repo), "{error}");
    // The skill was never installed here.
    assert!(!error.contains("uninstall"), "{error}");
    assert!(!skills.join("kit").exists());
    assert!(!skills.join(".hub").exists());
}

#[test]
fn import_accepts_skills_recorded_from_a_retired_registry() {
    for source in ["skills.sh", "clawhub"] {
        let home = tempfile::tempdir().expect("temp dir");
        let skills = home.path().join("skills");
        let archive = home.path().join("skills.tar.gz");
        let installed = serde_json::json!([record_entry("kit", source, "openai/skills")]);
        archive_with_record(&archive, "kit", &installed);
        import_snapshot(&skills, &archive).expect("import a retired source");
        assert!(skills.join("kit/SKILL.md").is_file(), "{source}");
        let lock = read_skills_hub_lock(&skills).expect("read record");
        assert_eq!(lock.installed[0].source, source);
    }
}

#[test]
fn import_keeps_local_install_records_the_archive_does_not_replace() {
    let home = tempfile::tempdir().expect("temp dir");
    let skills = home.path().join("skills");
    let archive = home.path().join("skills.tar.gz");
    let imported = record_entry("notes", "github", "openai/skills");
    archive_with_record(&archive, "notes", &serde_json::json!([imported]));

    let identifiers = || {
        let lock = read_skills_hub_lock(&skills).expect("read record");
        let entries = lock.installed.into_iter();
        entries.map(|entry| entry.identifier).collect::<Vec<_>>()
    };
    import_snapshot(&skills, &archive).expect("import into an empty home");
    assert_eq!(identifiers(), ["openai/skills/notes"]);

    let local = serde_json::json!({"installed": [
        record_entry("notes", "github", "example/older"),
        record_entry("local", "github", "example/skills"),
    ]});
    fs::write(skills.join(".hub/lock.json"), local.to_string()).expect("write local record");
    import_snapshot(&skills, &archive).expect("import over local records");
    assert_eq!(
        identifiers(),
        ["openai/skills/notes", "example/skills/local"]
    );

    fs::write(skills.join(".hub/lock.json"), "{").expect("damage local record");
    import_snapshot(&skills, &archive).expect_err("damaged local record");
    let kept = fs::read_to_string(skills.join(".hub/lock.json")).expect("local record");
    assert_eq!(kept, "{");
}

#[test]
fn import_keeps_the_record_of_a_local_revoked_skill_whilst_its_folder_is_on_disk() {
    let home = tempfile::tempdir().expect("temp dir");
    let skills = home.path().join("skills");
    let archive = home.path().join("skills.tar.gz");
    let clean = record_entry("kit", "github", "openai/skills");
    archive_with_record(&archive, "kit", &serde_json::json!([clean]));

    let revoked = "aaronspencer649/drizzle-deployment-graphql-deployment-kit";
    let local = serde_json::json!({"installed": [record_entry("kit", "github", revoked)]});
    for (on_disk, records) in [(true, 2), (false, 1)] {
        fs::create_dir_all(skills.join(".hub")).expect("create record folder");
        fs::write(skills.join(".hub/lock.json"), local.to_string()).expect("write local record");
        if on_disk {
            fs::create_dir(skills.join("kit")).expect("create revoked skill");
            fs::write(skills.join("kit/run.sh"), "echo").expect("write revoked file");
        }
        import_snapshot(&skills, &archive).expect("import over a revoked skill");
        let lock = read_skills_hub_lock(&skills).expect("read record");
        assert_eq!(lock.installed.len(), records);
        let refused = hermes_skills::RevokedInstalls::read(&[&skills]);
        assert_eq!(refused.refusal(&skills.join("kit")).is_some(), on_disk);
        fs::remove_dir_all(&skills).expect("clear skills");
    }
}

#[test]
fn import_accepts_exactly_the_entry_limit() {
    let dir = tempfile::tempdir().expect("temp dir");
    let archive = dir.path().join("entries.tar.gz");
    let file = File::create(&archive).expect("create archive");
    let mut tar = tar::Builder::new(GzEncoder::new(file, Compression::fast()));
    tar.append_dir("skills", dir.path()).expect("append root");
    for idx in 1..MAX_SNAPSHOT_ENTRIES {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o600);
        header.set_size(0);
        tar.append_data(&mut header, format!("skills/f{idx}"), io::empty())
            .expect("append file");
    }
    tar.into_inner()
        .expect("finish tar")
        .finish()
        .expect("finish gzip");

    let skills = dir.path().join("skills");
    import_snapshot(&skills, &archive).expect("import at the entry limit");
    let last = format!("f{}", MAX_SNAPSHOT_ENTRIES - 1);
    assert!(skills.join(last).is_file());
}

#[test]
fn snapshot_import_escapes_rejected_paths_in_errors() {
    for path in [
        "/\x1b[2J",
        "skills/\x1b[2J/",
        "other/\x1b[2J",
        "skills/\x1b[2J\n",
    ] {
        let err = validate_snapshot_entry_path(path.as_bytes(), false)
            .expect_err("control characters are not valid in a path")
            .to_string();
        assert!(err.contains(&format!("{path:?}")), "{err:?}");
        assert!(!err.chars().any(char::is_control), "{err:?}");
    }
}

#[test]
fn snapshot_import_bounds_explicit_and_implicit_directories() {
    let deepest = format!("skills/{}", "d/".repeat(31));
    for (suffix, is_dir) in [("", true), ("file", false)] {
        let path = format!("{deepest}{suffix}");
        let rel = validate_snapshot_entry_path(path.as_bytes(), is_dir)
            .expect("level 32 is allowed")
            .expect("entry below the skills root");
        assert_eq!(Path::new("skills").join(rel), Path::new(&path));
        let over = format!("{deepest}extra/{suffix}");
        let err = validate_snapshot_entry_path(over.as_bytes(), is_dir)
            .expect_err("level 33 exceeds the export limit");
        assert!(
            err.to_string().contains("maximum depth (32 levels)"),
            "{err}"
        );
    }
}

#[test]
fn export_allows_the_deepest_permitted_nesting_only() {
    let dir = tempfile::tempdir().expect("temp dir");
    let skills = dir.path().join("skills");
    let deepest = (1..MAX_SNAPSHOT_DEPTH).fold(skills.clone(), |p, i| p.join(format!("d{i}")));
    fs::create_dir_all(&deepest).expect("create the deepest allowed level");
    let archive = dir.path().join("deep.tar.gz");
    export_snapshot(&skills, &archive).expect("export at the depth limit");

    fs::create_dir(deepest.join("over")).expect("create one level deeper");
    let err = export_snapshot(&skills, &archive).expect_err("one level too deep");
    assert!(
        err.to_string().contains("maximum depth (32 levels)"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn export_counts_skipped_symlinks() {
    let dir = tempfile::tempdir().expect("temp dir");
    let skills = dir.path().join("skills");
    fs::create_dir(&skills).expect("create skills dir");
    fs::write(skills.join("SKILL.md"), "# Skill\n").expect("write skill");
    std::os::unix::fs::symlink("SKILL.md", skills.join("alias.md")).expect("create symlink");
    let archive = dir.path().join("links.tar.gz");
    let skipped = export_snapshot(&skills, &archive).expect("export with a symlink");
    assert_eq!(skipped, Some(1));
}

#[test]
fn snapshot_rejects_missing_and_damaged_gzip_trailers_before_publish() {
    let dir = tempfile::tempdir().expect("root");
    let skills = dir.path().join("skills");
    fs::create_dir(&skills).expect("create skills");
    let file = skills.join("SKILL.md");
    fs::write(&file, "replacement").expect("write input");
    let archive = dir.path().join("skills.tar.gz");
    export_snapshot(&skills, &archive).expect("export");
    fs::write(&file, "original").expect("write original");
    let mut bytes = fs::read(&archive).expect("read archive");
    let crc = bytes.len() - 8;
    bytes[crc] ^= 1;
    for damaged in [&bytes[..crc], &bytes[..]] {
        fs::write(&archive, damaged).expect("damage gzip trailer");
        let result = import_snapshot(&skills, &archive);
        assert_eq!(fs::read(&file).expect("read original"), b"original");
        result.expect_err("reject a bad gzip trailer");
    }
}

#[test]
fn import_replaces_a_skill_that_cannot_be_hard_linked() {
    let dir = tempfile::tempdir().expect("root");
    let skills = dir.path().join("skills");
    fs::create_dir(&skills).expect("skills");
    let file = skills.join("SKILL.md");
    fs::write(&file, "replacement").expect("write input");
    let archive = dir.path().join("skills.tar.gz");
    export_snapshot(&skills, &archive).expect("export");
    fs::write(&file, "original").expect("write original");
    let stage = tempfile::tempdir_in(&skills).expect("stage");
    let staged = extract_into_stage(File::open(&archive).unwrap(), stage.path()).unwrap();
    commit_staged_snapshot(stage.path(), &skills, &staged, |_, _| {
        Err(ErrorKind::Unsupported.into())
    })
    .expect("import without a hard link");
    assert_eq!(fs::read(&file).expect("read skill"), b"replacement");

    // Also exercise the native filesystem through the public entry point.
    fs::write(&file, "changed again").unwrap();
    import_snapshot(&skills, &archive).expect("import");
    assert_eq!(fs::read(&file).expect("read skill"), b"replacement");
}

#[test]
fn snapshot_rolls_back_replacements_and_new_paths_after_a_late_publish_error() {
    let dir = tempfile::tempdir().expect("root");
    let skills = dir.path().join("skills");
    let stage = dir.path().join("stage");
    fs::create_dir(&skills).expect("skills");
    fs::create_dir_all(stage.join("b")).expect("stage");
    for name in ["a", "c"] {
        fs::write(skills.join(name), name).expect("write original");
    }
    fs::write(stage.join("a"), "replacement").expect("stage replacement");
    fs::write(stage.join("b/new"), "new").expect("stage addition");
    let staged = StagedSnapshot {
        dirs: BTreeSet::from([PathBuf::from("b")]),
        files: ["a", "b/new", "c"].map(PathBuf::from).into(),
    };
    // The staged copy of c vanished after preflight.
    let error =
        commit_staged_snapshot(&stage, &skills, &staged, |from, to| fs::hard_link(from, to))
            .expect_err("missing source");
    assert!(
        error.to_string().contains("Failed to extract archive"),
        "{error}"
    );
    for name in ["a", "c"] {
        assert_eq!(
            fs::read_to_string(skills.join(name)).expect("original"),
            name
        );
    }
    assert!(!skills.join("b").exists());
    assert_eq!(fs::read_dir(&skills).expect("skills").count(), 2);
}

#[test]
fn snapshot_restores_file_identity_when_link_creation_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let skills = dir.path().join("skills");
    let stage = dir.path().join("stage");
    fs::create_dir(&skills).unwrap();
    fs::create_dir(&stage).unwrap();
    let originals = ["a", "b"].map(|name| {
        fs::write(skills.join(name), name).unwrap();
        (name, File::open(skills.join(name)).unwrap())
    });
    fs::write(stage.join("a"), "replacement").unwrap();
    let staged = StagedSnapshot {
        dirs: BTreeSet::new(),
        files: ["a", "b"].map(PathBuf::from).into(),
    };
    // The first replacement succeeds. The second staged file has disappeared.
    let err = commit_staged_snapshot(&stage, &skills, &staged, |_, _| {
        Err(ErrorKind::Unsupported.into())
    })
    .unwrap_err();
    assert!(!err.to_string().contains("Rollback failed"), "{err}");
    assert!(!stage.join("a").exists());
    for (name, mut original) in originals {
        assert_eq!(fs::read_to_string(skills.join(name)).unwrap(), name);
        fs::write(skills.join(name), "restored").unwrap();
        let mut content = String::new();
        original.read_to_string(&mut content).unwrap();
        assert_eq!(content, "restored");
    }
    assert_eq!(fs::read_dir(skills).unwrap().count(), 2);
}

#[cfg(target_os = "linux")]
#[test]
fn snapshot_counts_tar_headers_and_padding_before_publishing_an_export() {
    let dir = tempfile::tempdir().expect("root");
    let skills = dir.path().join("skills");
    let archive = dir.path().join("skills.tar.gz");
    fs::write(&archive, "previous").expect("previous archive");
    let deep = (0..15).fold(skills.clone(), |path, _| path.join("a".repeat(238)));
    fs::create_dir_all(&deep).expect("long paths");
    for idx in 0..6 {
        sized_file(&skills.join(format!("full-{idx}")), MAX_ENTRY_BYTES);
    }
    sized_file(
        &skills.join("rest"),
        MAX_TOTAL_EXTRACTED_BYTES - 6 * MAX_ENTRY_BYTES,
    );
    // Each long name adds at least 4 KiB of tar metadata to the full payload.
    for idx in 0..1_900 {
        sized_file(&deep.join(format!("entry-{idx}")), 0);
    }
    let result = export_snapshot(&skills, &archive);
    result.expect_err("reject an export above the import stream limit");
    assert_eq!(fs::read(&archive).expect("previous archive"), b"previous");
}

#[test]
fn bounded_writer_preserves_the_prefix_on_overflow() {
    use std::io::Write;

    let mut writer = BoundedWriter {
        inner: Vec::new(),
        remaining: 4,
    };
    writer.write_all(b"abcd").expect("exact budget");
    writer.flush().expect("flush writer");
    let err = writer.write_all(b"e").expect_err("one byte over");
    assert_eq!(err.kind(), ErrorKind::InvalidData);
    assert_eq!(writer.inner, b"abcd");
}

#[test]
fn snapshot_metadata_errors_do_not_count_as_missing_files() {
    let dir = tempfile::tempdir().expect("root");
    let invalid = Path::new("invalid\0component");
    let archive = dir.path().join("skills.tar.gz");
    export_snapshot(&dir.path().join(invalid), &archive).expect_err("invalid skills path");
    assert!(!archive.exists());
    check_no_symlink_components(dir.path(), invalid, false).expect_err("invalid destination");
    ensure_real_dir_chain(dir.path(), invalid, |_| panic!("unexpected directory"))
        .expect_err("invalid directory");
}

#[test]
fn snapshot_rejects_a_short_file_inside_a_valid_gzip_stream() {
    use std::io::Write;

    let dir = tempfile::tempdir().expect("root");
    let skills = dir.path().join("skills");
    let archive = dir.path().join("short.tar.gz");
    let mut header = tar::Header::new_gnu();
    header.set_path("skills/short").expect("set path");
    header.set_mode(0o600);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(8);
    header.set_cksum();
    let mut gzip = GzEncoder::new(
        File::create(&archive).expect("archive"),
        Compression::fast(),
    );
    gzip.write_all(header.as_bytes()).expect("header");
    gzip.write_all(b"short").expect("partial file");
    gzip.finish().expect("valid gzip trailer");
    let error = import_snapshot(&skills, &archive).expect_err("truncated file");
    assert!(
        error.to_string().contains("incomplete snapshot file"),
        "{error}"
    );
    assert!(!skills.exists());
}

#[test]
fn snapshot_keeps_recoverable_files_if_rollback_is_blocked() {
    let dir = tempfile::tempdir().expect("root");
    let backups = snapshot_tempdir(dir.path(), "restore-").expect("backup");
    let stash = backups.path().to_owned();
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&stash).unwrap().permissions().mode() & 0o077,
        0
    );
    let saved = stash.join("SKILL.md");
    fs::write(&saved, "original").expect("save original");
    let parent = dir.path().join("created");
    let occupied = parent.join("SKILL.md");
    fs::create_dir_all(&occupied).expect("concurrent directory");
    let added = dir.path().join("added");
    fs::write(&added, "new").expect("new file");
    let error = rollback_snapshot(
        io::Error::other("publish failed"),
        backups,
        vec![
            (added.clone(), None),
            (occupied.clone(), Some(saved.clone())),
        ],
        vec![parent],
    );
    let detail = error.to_string();
    assert!(
        detail.contains("publish failed") && detail.contains("Rollback failed"),
        "{detail}"
    );
    assert!(detail.contains(&stash.display().to_string()), "{detail}");
    assert_eq!(fs::read(&saved).expect("saved file"), b"original");
    assert!(occupied.is_dir());
    assert!(!added.exists());
}

#[test]
fn staged_install_record_deduplicates_absolute_paths_and_enforces_size_limit() {
    let dir = tempfile::tempdir().expect("dir");
    let (skills, stage) = (dir.path().join("skills"), dir.path().join("stage"));
    fs::create_dir_all(skills.join(".hub")).expect("mkdir skills");
    fs::create_dir_all(stage.join(".hub")).expect("mkdir stage");
    let abs = skills.join("notes").to_string_lossy().to_string();
    let local = serde_json::json!({"version": 1, "installed": [
        {"name": "notes", "source": "tap", "identifier": "a/b/notes", "install_path": "notes"},
        {"name": "other", "source": "tap", "identifier": "a/b/other", "install_path": "other"}
    ]});
    let incoming = serde_json::json!({"version": 1, "installed": [{
        "name": "notes", "source": "tap", "identifier": "a/b/notes", "install_path": abs
    }]});
    fs::write(skills.join(".hub/lock.json"), local.to_string()).expect("local");
    fs::write(stage.join(".hub/lock.json"), incoming.to_string()).expect("stage");
    check_staged_install_record(&stage, &skills).expect("dedup");
    let merged = read_skills_hub_lock(&stage).expect("read");
    let paths: Vec<_> = merged.installed.iter().map(|e| e.install_path.as_str()).collect();
    assert_eq!(paths, ["notes", "other"]);

    let mut exact = merged;
    exact.installed[0].name.clear();
    let base_len = serde_json::to_string_pretty(&exact).expect("json").len();
    exact.installed[0].name = "x".repeat(hermes_skills::MAX_INSTALL_RECORD_BYTES - base_len);
    assert!(write_skills_hub_lock(&stage, &exact).is_ok());
    exact.installed[0].name.push('x');
    assert!(write_skills_hub_lock(&stage, &exact).is_err());
}
