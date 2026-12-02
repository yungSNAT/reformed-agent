use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use super::super::roots::{
    blocked, blocked_with, relative_under, resolve, resolve_with, same_root_prefix, trace_path,
    unresolved_refusal_with, Refusal, Roots,
};
use super::{at, roots, tree};

#[test]
fn case_insensitive_prefix_helpers_handle_mixed_case_and_mismatches() {
    let u = Path::new("/Users/u");
    let up = Path::new("/Users/U");
    let hermes = Path::new("/Users/u/.hermes");
    assert!(!same_root_prefix(Path::new("/Users/U/x"), u, false));
    assert!(same_root_prefix(Path::new("/Users/U/x"), u, true));
    assert!(!same_root_prefix(Path::new("/Users"), u, true));
    assert!(!same_root_prefix(Path::new("/Users/other/x"), u, true));
    assert_eq!(relative_under(hermes, up, false), None);
    assert_eq!(
        relative_under(hermes, up, true),
        Some(PathBuf::from(".hermes"))
    );
    assert_eq!(relative_under(Path::new("/srv/x"), up, true), None);
    let refused = [hermes.to_path_buf()];
    assert!(!blocked_with(
        Path::new("/Users/u/.HERMES/MEMORY.md"),
        &refused,
        false
    ));
    assert!(blocked_with(
        Path::new("/Users/u/.HERMES/MEMORY.md"),
        &refused,
        true
    ));
}

#[test]
fn case_insensitive_trace_path_and_refusals_avoid_existence_oracles() {
    let t = tree();
    let r = roots(&t);
    let err = std::io::Error::from_raw_os_error(rustix::io::Errno::NOENT.raw_os_error());
    let upper_root = PathBuf::from(t.root.to_string_lossy().to_uppercase());
    let upper_hermes = t.root.join(".HERMES/missing");
    let traced = trace_path(&t.root.join("proj/../.HERMES/missing")).unwrap();
    let expected_traced = if cfg!(target_os = "macos") {
        t.hermes.join("missing")
    } else {
        upper_hermes.clone()
    };
    assert_eq!(traced, expected_traced);
    assert_eq!(
        unresolved_refusal_with(&upper_hermes, &r, &err, true),
        Refusal::Sensitive
    );
    assert_eq!(
        unresolved_refusal_with(&upper_root.join("missing"), &r, &err, true),
        Refusal::NotFound
    );
    assert_eq!(
        resolve_with(&at(&t, "proj/src/main.rs"), &r, Some(&t.root), true)
            .unwrap()
            .root,
        t.root
    );
    assert_eq!(
        resolve_with(&at(&t, ".HERMES/missing"), &r, Some(&t.root), true).unwrap_err(),
        Refusal::Sensitive
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_apfs_refuses_wrong_case_hermes_and_admits_wrong_case_root() {
    let t = tree();
    let r = roots(&t);
    let upper_root = PathBuf::from(t.root.to_string_lossy().to_uppercase());
    std::fs::write(t.hermes.join("MEMORY.md"), "secret").unwrap();
    for rel in [".HERMES/missing", ".HERMES/MEMORY.md"] {
        assert_eq!(
            resolve(&at(&t, rel), &r, Some(&t.root)).unwrap_err(),
            Refusal::Sensitive
        );
    }
    assert_eq!(
        resolve(
            &upper_root.join("missing").to_string_lossy(),
            &r,
            Some(&t.root)
        )
        .unwrap_err(),
        Refusal::NotFound
    );
}

#[test]
fn tilde_with_extra_leading_slashes_stays_inside_home() {
    let t = tree();
    let r = Roots::new(
        &[t.root.clone(), t.outside.clone()],
        std::slice::from_ref(&t.hermes),
    );
    let via_tilde = resolve("~//proj/src/main.rs", &r, Some(&t.root)).unwrap();
    assert_eq!(via_tilde.path, t.root.join("proj/src/main.rs"));
    assert_eq!(resolve("~///", &r, Some(&t.root)).unwrap().path, t.root);
    let outside_like = format!("~//{}", t.outside.to_string_lossy().trim_start_matches('/'));
    assert_eq!(
        resolve(&outside_like, &r, Some(&t.root)).unwrap_err(),
        Refusal::NotFound
    );
    assert_eq!(
        resolve("~//outside/secret.txt", &r, Some(&t.root)).unwrap_err(),
        Refusal::NotFound
    );
}

#[test]
fn uncanonicalisable_refused_paths_are_normalized_and_enforced() {
    let t = tree();
    let future = t.root.join(".future-hermes");
    let dot_future = t.root.join("missing/./../.dot-hermes");
    let loop_a = t.root.join("loop_a");
    let loop_b = t.root.join("loop_b");
    symlink(&loop_b, &loop_a).unwrap();
    symlink(&loop_a, &loop_b).unwrap();
    let rel_refused = PathBuf::from("rel/../.rel_refused");
    let r = Roots::new(
        std::slice::from_ref(&t.root),
        &[future.clone(), dot_future, loop_a.clone(), rel_refused],
    );
    assert_eq!(
        resolve(&at(&t, ".future-hermes/missing"), &r, Some(&t.root)).unwrap_err(),
        Refusal::Sensitive
    );
    assert_eq!(
        resolve(&at(&t, ".dot-hermes/missing"), &r, Some(&t.root)).unwrap_err(),
        Refusal::Sensitive
    );
    std::fs::create_dir(&future).unwrap();
    std::fs::write(future.join("notes.txt"), "secret").unwrap();
    assert_eq!(
        resolve(&at(&t, ".future-hermes/notes.txt"), &r, Some(&t.root)).unwrap_err(),
        Refusal::Sensitive
    );
    assert!(blocked(&loop_a.join("x"), &r.refused));
    assert!(blocked(Path::new(".rel_refused/x"), &r.refused));
}
