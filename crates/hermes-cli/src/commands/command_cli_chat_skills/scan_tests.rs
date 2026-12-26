// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::fs;
use std::path::Path;

use super::*;

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().expect("fixture parent")).expect("create fixture folders");
    fs::write(path, bytes).expect("write fixture");
}

/// A document of exactly `lines` lines ending with `last`, with every required
/// frontmatter key when `front` is set.
fn doc(front: bool, lines: usize, last: &str) -> String {
    let mut text = if front {
        "---\nname: x\nversion: '1'\ndescription: d\ncategory: c\n---\n".to_string()
    } else {
        String::new()
    };
    let body = lines - text.lines().count() - 1;
    text.push_str(&"Body line.\n".repeat(body));
    text.push_str(last);
    text.push('\n');
    text
}

fn findings(found: &[AuditFinding]) -> Vec<(String, String, &'static str)> {
    found
        .iter()
        .map(|f| (f.file.clone(), f.pattern.clone(), f.severity))
        .collect()
}

fn rows(found: &[QualityRow]) -> Vec<(String, i32, &'static str, Vec<String>)> {
    found
        .iter()
        .map(|r| (r.name.clone(), r.score, r.tier, r.notes.clone()))
        .collect()
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

const ALL_MISSING: [&str; 4] = [
    "missing_frontmatter:name",
    "missing_frontmatter:version",
    "missing_frontmatter:description",
    "missing_frontmatter:category",
];

#[cfg(unix)]
fn is_root() -> bool {
    // Root reads any folder, so permission fixtures prove nothing.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set fixture mode");
}

#[tokio::test]
async fn read_scan_file_reads_up_to_the_limit_and_no_further() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let exact = tmp.path().join("exact.txt");
    write(&exact, &vec![b'a'; MAX_SCAN_BYTES]);
    let over = tmp.path().join("over.txt");
    write(&over, &vec![b'a'; MAX_SCAN_BYTES + 1]);
    let binary = tmp.path().join("blob.bin");
    write(&binary, &[0xff, 0xfe]);

    let text = ScanRead::Text("a".repeat(MAX_SCAN_BYTES));
    assert_eq!(read_scan_file(&exact).await.expect("exact"), text);
    assert_eq!(
        read_scan_file(&over).await.expect("over"),
        ScanRead::Oversized
    );
    assert_eq!(
        read_scan_file(&binary).await.expect("binary"),
        ScanRead::Binary
    );
    assert!(
        read_scan_file(tmp.path()).await.is_err(),
        "a folder is not a regular file"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn links_are_reported_and_never_opened() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let target = tmp.path().join("target.txt");
    write(&target, b"sudo id\n");
    let link = tmp.path().join("link.txt");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");

    assert_eq!(read_scan_file(&link).await.expect("link"), ScanRead::Link);
    assert!(
        open_regular_file(&link).await.is_err(),
        "the open itself must refuse a link"
    );
    assert!(open_regular_file(&target).await.is_ok());
}

#[tokio::test]
async fn audit_skill_scans_nested_text_and_reports_oversized_files_as_critical() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    write(&root.join("SKILL.md"), b"# Clean\n");
    write(&root.join("nested/run.sh"), b"sudo id\n");
    let mut big = b"rm -rf /\n".to_vec();
    big.resize(MAX_SCAN_BYTES + 1, b' ');
    write(&root.join("big.txt"), &big);
    write(&root.join("blob.bin"), &[0xff, 0xfe]);

    let nested = Path::new("nested").join("run.sh");
    let audit = audit_skill(root).await;
    assert_eq!(audit.non_utf8_files, 1);
    assert_eq!(
        findings(&audit.findings),
        vec![
            (
                "big.txt".to_string(),
                "Not scanned: oversized file (> 1 MiB limit)".to_string(),
                "critical"
            ),
            (
                nested.to_string_lossy().into_owned(),
                "Privilege escalation attempt".to_string(),
                "critical"
            ),
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn audit_skill_reports_what_it_cannot_read_as_critical() {
    if is_root() {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("outside tempdir");
    let root = tmp.path();
    write(&root.join("locked.txt"), b"sudo id\n");
    write(&root.join("shut/inner.txt"), b"sudo id\n");
    write(&outside.path().join("leak.txt"), b"sudo id\n");
    std::os::unix::fs::symlink(outside.path().join("leak.txt"), root.join("link"))
        .expect("symlink");
    set_mode(&root.join("locked.txt"), 0o000);
    set_mode(&root.join("shut"), 0o000);

    let found = findings(&audit_skill(root).await.findings);
    set_mode(&root.join("shut"), 0o700);
    set_mode(&root.join("locked.txt"), 0o600);

    let summary: Vec<(&str, &str)> = found
        .iter()
        .map(|(file, pattern, _)| (file.as_str(), pattern.as_str()))
        .collect();
    assert_eq!(summary.len(), 3, "{found:?}");
    assert_eq!(summary[0].0, "shut");
    assert!(summary[0]
        .1
        .starts_with("Not scanned: folder could not be listed ("));
    assert_eq!(summary[1], ("link", "Not scanned: symlink (not followed)"));
    assert_eq!(summary[2].0, "locked.txt");
    assert!(summary[2].1.starts_with("Not scanned: unreadable file ("));
    assert!(found.iter().all(|(_, _, severity)| *severity == "critical"));
}

#[tokio::test]
async fn skill_root_is_the_folder_itself_and_nothing_else() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let file = tmp.path().join("loose.txt");
    write(&file, b"x");

    let root = skill_root(tmp.path()).await.expect("folder");
    assert_eq!(root, Some(tmp.path().to_path_buf()));
    assert_eq!(skill_root(&file).await.expect("file"), None);
    assert!(skill_root(&tmp.path().join("missing")).await.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn skill_root_resolves_a_linked_skill_folder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let target = tmp.path().join("target");
    write(&target.join("SKILL.md"), b"# Linked\n");
    let linked = tmp.path().join("linked");
    std::os::unix::fs::symlink(&target, &linked).expect("folder link");
    let file_link = tmp.path().join("file-link");
    std::os::unix::fs::symlink(target.join("SKILL.md"), &file_link).expect("file link");
    let dangling = tmp.path().join("dangling");
    std::os::unix::fs::symlink(tmp.path().join("gone"), &dangling).expect("dangling link");

    let canonical = fs::canonicalize(&target).expect("canonical target");
    let resolved = skill_root(&linked).await.expect("linked");
    assert_eq!(resolved, Some(canonical));
    assert_eq!(skill_root(&file_link).await.expect("file link"), None);
    assert!(skill_root(&dangling).await.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn audit_skills_reads_linked_skill_folders_and_flags_unresolved_ones() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("outside tempdir");
    let skills = tmp.path().join("skills");
    write(&skills.join("real/SKILL.md"), b"# Clean\n");
    write(&skills.join("loose.txt"), b"not a skill\n");
    write(&outside.path().join("SKILL.md"), b"sudo id\n");
    std::os::unix::fs::symlink(outside.path(), skills.join("linked")).expect("folder link");
    std::os::unix::fs::symlink(tmp.path().join("gone"), skills.join("dangling"))
        .expect("dangling link");

    let audits = audit_skills(&skills).await;
    let names: Vec<&str> = audits.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["dangling", "linked", "real"]);
    assert_eq!(
        findings(&audits[0].1.findings),
        vec![(
            String::new(),
            "Not scanned: unreadable skill folder".to_string(),
            "critical"
        )],
        "no error text may leak into the finding"
    );
    assert_eq!(
        findings(&audits[1].1.findings),
        vec![(
            "SKILL.md".to_string(),
            "Privilege escalation attempt".to_string(),
            "critical"
        )]
    );
    assert!(audits[2].1.findings.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_skills_folder_that_cannot_be_listed_is_reported() {
    if is_root() {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let skills = tmp.path().join("skills");
    write(&skills.join("real/SKILL.md"), b"# Clean\n");
    set_mode(&skills, 0o000);

    let audits = audit_skills(&skills).await;
    let (quality, unlisted) = quality_rows(&skills).await;
    set_mode(&skills, 0o700);

    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].0, "skills");
    let found = findings(&audits[0].1.findings);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0, "");
    assert!(found[0]
        .1
        .starts_with("Not scanned: skills folder could not be listed in full ("));
    assert_eq!(found[0].2, "critical");
    assert!(quality.is_empty());
    assert!(unlisted.is_some());
}

async fn score_in(subfolders: &[&str], content: &str) -> (i32, Vec<String>) {
    let tmp = tempfile::tempdir().expect("tempdir");
    for sub in subfolders {
        tokio::fs::create_dir_all(tmp.path().join(sub))
            .await
            .expect("create subfolder");
    }
    score_skill_doc(tmp.path(), content).await
}

#[tokio::test]
async fn score_skill_doc_applies_every_adjustment_in_the_scorecard_order() {
    let mut bare = strings(&ALL_MISSING);
    bare.extend(strings(&["short_skill_doc", "no_scripts", "no_examples"]));
    assert_eq!(score_in(&[], "").await, (54, bare));

    let all = ["scripts", "examples", "templates", "tests"];
    let long = doc(false, 81, "Body line.");
    assert_eq!(score_in(&all, &long).await, (89, strings(&ALL_MISSING)));

    let risky = doc(true, 25, "TODO: eval(x)");
    let notes = strings(&[
        "no_scripts",
        "no_examples",
        "contains_placeholder_markers",
        "contains_risky_exec_pattern",
    ]);
    assert_eq!(score_in(&[], &risky).await, (68, notes));
}

#[tokio::test]
async fn score_skill_doc_length_bounds_sit_at_20_and_80_lines() {
    let layout = strings(&["no_scripts", "no_examples"]);
    let mut short = strings(&["short_skill_doc"]);
    short.extend(layout.clone());
    for (lines, expected) in [
        (19, (86, short)),
        (20, (96, layout.clone())),
        (80, (96, layout.clone())),
        (81, (100, layout)),
    ] {
        let text = doc(true, lines, "Last line.");
        assert_eq!(score_in(&[], &text).await, expected, "{lines} lines");
    }
}

#[test]
fn quality_tier_boundaries() {
    let tiers: Vec<&str> = [85, 84, 70, 69, 55, 54]
        .into_iter()
        .map(quality_tier)
        .collect();
    assert_eq!(
        tiers,
        ["excellent", "good", "good", "watch", "watch", "fallback"]
    );
}

#[tokio::test]
async fn quality_rows_score_unread_documents_as_fallback() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let skills = tmp.path().join("skills");
    write(
        &skills.join("ok/SKILL.md"),
        doc(true, 25, "Done.").as_bytes(),
    );
    write(
        &skills.join("big/SKILL.md"),
        &vec![b'a'; MAX_SCAN_BYTES + 1],
    );
    fs::create_dir_all(skills.join("odd/SKILL.md")).expect("folder named SKILL.md");
    write(&skills.join("bin/SKILL.md"), &[0xff, 0xfe]);
    fs::create_dir_all(skills.join("nodoc")).expect("skill without SKILL.md");
    write(&skills.join("loose.txt"), b"not a skill\n");

    let (found, unlisted) = quality_rows(&skills).await;
    assert!(unlisted.is_none());
    let mut empty_doc = strings(&ALL_MISSING);
    empty_doc.extend(strings(&["short_skill_doc", "no_scripts", "no_examples"]));
    let unread = |name: &str, note: &str| (name.to_string(), 0, "fallback", strings(&[note]));
    assert_eq!(
        rows(&found),
        vec![
            unread("big", "skill_doc_oversized"),
            ("bin".to_string(), 54, "fallback", empty_doc),
            unread("odd", "skill_doc_unreadable"),
            (
                "ok".to_string(),
                96,
                "excellent",
                strings(&["no_scripts", "no_examples"])
            ),
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn quality_rows_score_linked_folders_and_keep_broken_or_linked_documents() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("outside tempdir");
    let skills = tmp.path().join("skills");
    let outside_doc = outside.path().join("SKILL.md");
    write(&outside_doc, doc(true, 25, "Done.").as_bytes());
    fs::create_dir_all(skills.join("linked-doc")).expect("skill folder");
    std::os::unix::fs::symlink(&outside_doc, skills.join("linked-doc/SKILL.md"))
        .expect("file link");
    std::os::unix::fs::symlink(outside.path(), skills.join("linked-dir")).expect("folder link");
    std::os::unix::fs::symlink(tmp.path().join("gone"), skills.join("dangling"))
        .expect("dangling link");

    let (found, _) = quality_rows(&skills).await;
    assert_eq!(
        rows(&found),
        vec![
            (
                "dangling".to_string(),
                0,
                "fallback",
                strings(&["skill_folder_unreadable"])
            ),
            (
                "linked-dir".to_string(),
                96,
                "excellent",
                strings(&["no_scripts", "no_examples"])
            ),
            (
                "linked-doc".to_string(),
                0,
                "fallback",
                strings(&["skill_doc_symlink"])
            ),
        ]
    );
}
