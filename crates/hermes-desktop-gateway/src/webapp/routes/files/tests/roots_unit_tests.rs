use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use super::super::fs::{open_resolved, Opened};
use super::super::roots::{
    blocked_entry, extra_root_allowed, pin_and_validate_root_with, resolve, roots_for, Refusal,
    Roots,
};
use super::{at, roots, tree};

#[test]
fn dangling_symlinks_answer_alike_before_and_after_target_creation() {
    let t = tree();
    let r = roots(&t);
    let cases = [
        (
            "dangling_out",
            t.outside.join("later.txt"),
            t.outside.join("later.txt"),
            Refusal::Outside,
        ),
        (
            "dangling_rel",
            PathBuf::from("../outside/later_rel.txt"),
            t.outside.join("later_rel.txt"),
            Refusal::Outside,
        ),
        (
            "dangling_sens",
            t.root.join(".ssh/later_key"),
            t.root.join(".ssh/later_key"),
            Refusal::Sensitive,
        ),
        (
            "dangling_hermes",
            t.hermes.join("later.json"),
            t.hermes.join("later.json"),
            Refusal::Sensitive,
        ),
    ];
    for (link_name, link_target, real_file, want) in cases {
        symlink(&link_target, t.root.join(link_name)).unwrap();
        assert_eq!(
            resolve(&at(&t, link_name), &r, Some(&t.root)).unwrap_err(),
            want,
            "before {link_name}"
        );
        std::fs::write(&real_file, "x").unwrap();
        assert_eq!(
            resolve(&at(&t, link_name), &r, Some(&t.root)).unwrap_err(),
            want,
            "after {link_name}"
        );
    }
}

#[test]
fn dangling_inside_link_loop_and_parent_traversal_are_classified_consistently() {
    let t = tree();
    let r = roots(&t);
    symlink(t.root.join("proj/later.txt"), t.root.join("dangling_in")).unwrap();
    assert_eq!(
        resolve(&at(&t, "dangling_in"), &r, Some(&t.root)).unwrap_err(),
        Refusal::NotFound
    );
    std::fs::write(t.root.join("proj/later.txt"), "ok").unwrap();
    assert!(resolve(&at(&t, "dangling_in"), &r, Some(&t.root)).is_ok());
    symlink(t.outside.join("missing_dir"), t.root.join("dangling_dir")).unwrap();
    assert_eq!(
        resolve(
            &at(&t, "dangling_dir/../../home/proj/src/main.rs"),
            &r,
            Some(&t.root)
        )
        .unwrap_err(),
        Refusal::Outside
    );
    symlink(t.root.join("loop_b"), t.root.join("loop_a")).unwrap();
    symlink(t.root.join("loop_a"), t.root.join("loop_b")).unwrap();
    assert_eq!(
        resolve(&at(&t, "loop_a"), &r, Some(&t.root)).unwrap_err(),
        Refusal::Outside
    );
}

#[test]
fn curdir_prefixed_nonexistent_refused_path_folds_leading_dot() {
    let r = Roots::new(&[], &[PathBuf::from("./nonexistent-curdir-test/secret")]);
    assert_eq!(r.refused.len(), 1);
    assert_eq!(
        r.refused[0].path,
        PathBuf::from("nonexistent-curdir-test/secret")
    );
    assert!(blocked_entry(
        Path::new("nonexistent-curdir-test/secret/file"),
        &r.refused,
        None,
    ));
    assert!(!blocked_entry(
        Path::new("nonexistent-curdir-test/other"),
        &r.refused,
        None,
    ));
}

#[test]
fn swapping_a_root_to_slash_during_or_after_validation_cannot_escape() {
    let t = tree();
    let cwd = t.root.join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::write(cwd.join("ok.txt"), "ok").unwrap();

    let swapped = t.root.join("swapped");
    std::fs::create_dir(&swapped).unwrap();
    let pinned = pin_and_validate_root_with(
        &swapped,
        |d| extra_root_allowed(d, Some(&t.root)),
        || {
            std::fs::rename(&swapped, t.root.join("swapped.old")).unwrap();
            symlink("/", &swapped).unwrap();
        },
    );
    assert!(
        pinned.is_none(),
        "swapping root to `/` before pin succeeded"
    );

    let r = roots_for(Some(&t.root), &cwd, std::slice::from_ref(&t.hermes));
    let before = resolve(&cwd.join("ok.txt").to_string_lossy(), &r, Some(&t.root)).unwrap();
    std::fs::rename(&cwd, t.root.join("cwd.old")).unwrap();
    symlink("/", &cwd).unwrap();
    assert_eq!(
        resolve(&cwd.join("etc/passwd").to_string_lossy(), &r, Some(&t.root)).unwrap_err(),
        Refusal::Outside
    );
    assert_eq!(
        resolve("/etc/passwd", &r, Some(&t.root)).unwrap_err(),
        Refusal::Outside
    );
    assert_eq!(open_resolved(&before).err(), Some(Refusal::Outside));
}

#[test]
fn requested_paths_preserve_trailing_spaces_without_trimming() {
    let t = tree();
    let r = roots(&t);
    let spaced = t.root.join("proj/space ");
    std::fs::write(&spaced, "spaced").unwrap();
    let resolved = resolve(&spaced.to_string_lossy(), &r, Some(&t.root)).unwrap();
    assert_eq!(resolved.path, spaced);
    assert!(matches!(open_resolved(&resolved), Ok(Opened::File(..))));
    let via_tilde = resolve("~/proj/space ", &r, Some(&t.root)).unwrap();
    assert_eq!(via_tilde.path, spaced);
    for bad in ["   ", " /etc/passwd ", "\t~/proj"] {
        assert_eq!(
            resolve(bad, &r, Some(&t.root)).unwrap_err(),
            Refusal::BadPath("Path must be absolute"),
            "{bad:?}"
        );
    }
}

#[test]
fn pin_and_validate_root_with_rejects_second_check_failure() {
    let t = tree();
    let allow = std::cell::Cell::new(true);
    let res = pin_and_validate_root_with(
        &t.root,
        |_| allow.get(),
        || {
            allow.set(false);
        },
    );
    assert!(res.is_none());
}
