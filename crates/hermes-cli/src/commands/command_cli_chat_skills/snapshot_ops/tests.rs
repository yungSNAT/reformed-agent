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
fn export_allows_the_deepest_permitted_nesting_only() {
    let dir = tempfile::tempdir().expect("temp dir");
    let skills = dir.path().join("skills");
    let deepest = (1..MAX_EXPORT_DEPTH).fold(skills.clone(), |p, i| p.join(format!("d{i}")));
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
