use super::*;
use std::fs;

fn no_shebang(_: &str) -> String {
    String::new()
}

fn rule_of(path: &str) -> Option<String> {
    rule(path, &no_shebang)
}

#[test]
fn extensions_name_their_language_in_any_case_and_depth() {
    assert_eq!(rule_of("a/b/tool.py").as_deref(), Some("Python source"));
    assert_eq!(rule_of("x/APP.TSX").as_deref(), Some("TypeScript source"));
    assert_eq!(rule_of("run.ps1").as_deref(), Some("PowerShell source"));
    assert_eq!(rule_of("main.rs"), None);
    assert_eq!(rule_of("notes.md"), None);
    assert_eq!(rule_of("Dockerfile"), None);
    assert_eq!(rule_of(".bashrc"), None);
}

#[test]
fn manifests_and_lockfiles_name_their_ecosystem() {
    assert_eq!(
        rule_of("web/package.json").as_deref(),
        Some("a npm manifest or lockfile")
    );
    assert_eq!(
        rule_of("Gemfile").as_deref(),
        Some("a Ruby manifest or lockfile")
    );
    assert_eq!(
        rule_of("svc/go.mod").as_deref(),
        Some("a Go manifest or lockfile")
    );
    assert_eq!(
        rule_of("requirements-dev.txt").as_deref(),
        Some("a Python manifest or lockfile")
    );
    assert_eq!(rule_of("requirements.md"), None);
    assert_eq!(rule_of("Cargo.toml"), None);
}

#[test]
fn shebangs_classify_extensionless_files_only() {
    let first = |line: &'static str| move |_: &str| line.to_owned();
    let of = |line: &'static str| rule("bin/tool", &first(line));
    assert_eq!(
        of("#!/usr/bin/env python3").as_deref(),
        Some("Python source")
    );
    assert_eq!(
        of("#!/usr/bin/python3.11").as_deref(),
        Some("Python source")
    );
    assert_eq!(
        of("#!/usr/bin/env -S node --flag").as_deref(),
        Some("JavaScript source")
    );
    assert_eq!(
        of("#!/usr/bin/env FOO=1 bash").as_deref(),
        Some("shell source")
    );
    assert_eq!(of("#!/bin/sh").as_deref(), Some("shell source"));
    assert_eq!(of("#!/usr/bin/env"), None);
    assert_eq!(of("#!"), None);
    assert_eq!(of("#!/usr/bin/cargo-script"), None);
    assert_eq!(of("plain text"), None);
    assert_eq!(of(""), None);
    let py = first("#!/usr/bin/python3");
    assert_eq!(rule("bin/data.txt", &py), None);
}

fn change(status: char, path: &str) -> Change {
    Change {
        status,
        path: path.to_owned(),
    }
}

#[test]
fn only_added_copied_and_renamed_paths_can_fail() {
    let changes = [
        change('A', "new.py"),
        change('C', "copy.js"),
        change('R', "moved.sh"),
        change('M', "edited.py"),
        change('D', "gone.py"),
        change('T', "typed.py"),
        change('A', "fine.rs"),
    ];
    let found = offences(&changes, &[], &no_shebang);
    let paths: Vec<&str> = found.iter().map(|m| m.split(':').next().unwrap()).collect();
    assert_eq!(paths, ["new.py", "copy.js", "moved.sh"]);
    assert!(found[0].contains("adds Python source. Port it to Rust, or add a glob"));
}

#[test]
fn a_rename_into_an_allowed_area_passes_and_out_of_it_fails() {
    let globs = vec!["scripts/**".to_owned()];
    let inside = [change('R', "scripts/new name.py")];
    assert!(offences(&inside, &globs, &no_shebang).is_empty());
    let outside = [change('R', "tools/old.py")];
    assert_eq!(offences(&outside, &globs, &no_shebang).len(), 1);
}

#[test]
fn paths_with_spaces_and_non_ascii_names_are_matched_and_reported() {
    let changes = [
        change('A', "docs/café script.py"),
        change('A', "ünï/日本.rs"),
    ];
    let found = offences(&changes, &[], &no_shebang);
    assert_eq!(found.len(), 1);
    assert!(found[0].starts_with("docs/café script.py: adds Python source."));
    assert!(matches("docs/caf?/**", "docs/café/x y.py"));
    assert!(matches("ünï/*.rs", "ünï/日本.rs"));
}

#[test]
fn globs_follow_their_documented_rules() {
    assert!(matches("scripts/**", "scripts/a/b.py"));
    assert!(matches("scripts/*.py", "scripts/b.py"));
    assert!(!matches("scripts/*.py", "scripts/a/b.py"));
    assert!(matches("**/fixtures/**", "crates/x/tests/fixtures/a.ts"));
    assert!(matches("a?c", "abc"));
    assert!(!matches("a?c", "a/c"));
    assert!(!matches("a?c", "ac"));
    assert!(matches("exact.sh", "exact.sh"));
    assert!(!matches("exact.sh", "exact.shx"));
    assert!(!matches("exact.sh", "other.sh"));
    assert!(matches("*", "file"));
    assert!(!matches("*", "dir/file"));
}

#[test]
fn allow_file_needs_a_reason_and_expands_directories() {
    let text = "# header\n\nui/ # TUI\n  tools/x.py   # one script \nbare\nempty #   \n";
    let (globs, problems) = parse_allow(text);
    assert_eq!(globs, ["ui/**", "tools/x.py"]);
    assert_eq!(problems.len(), 2);
    assert!(problems[0].starts_with(".github/rust-only-allow:5: give the entry a reason"));
    assert!(problems[1].contains(":6:"));
}

#[test]
fn name_status_output_parses_including_renames_and_odd_names() {
    let text = "A\0a b.py\0M\0m.rs\0R100\0old é.py\0new é.py\0C75\0s.sh\0t.sh\0D\0d.js\0";
    let found = parse_z(text);
    let got: Vec<(char, &str)> = found.iter().map(|c| (c.status, c.path.as_str())).collect();
    assert_eq!(
        got,
        [
            ('A', "a b.py"),
            ('M', "m.rs"),
            ('R', "new é.py"),
            ('C', "t.sh"),
            ('D', "d.js")
        ]
    );
    assert_eq!(parse_z("R100\0only-one\0").len(), 0);
    assert_eq!(parse_z("").len(), 0);
}

#[test]
fn standard_input_lines_parse_and_bad_lines_are_named() {
    let found = parse_lines("A\tx y.py\n\nR90\told.py\tnew.py\nD\tz.js\n").unwrap();
    assert_eq!(
        found,
        [
            change('A', "x y.py"),
            change('R', "new.py"),
            change('D', "z.js")
        ]
    );
    let error = parse_lines("A\tok.py\nnotab\n").unwrap_err();
    assert!(error.contains("line 2"));
    assert!(parse_lines("\tno-status\n").is_err());
}

fn repo(allow: &str, files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut all = files.to_vec();
    all.push((ALLOW_FILE, allow));
    for (path, body) in all {
        let full = dir.path().join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, body).unwrap();
    }
    for args in [
        &["init", "-q"][..],
        &["add", "-A"],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "base",
        ],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success());
    }
    dir
}

fn args(dir: &tempfile::TempDir, base: Option<&str>) -> RustOnlyArgs {
    RustOnlyArgs {
        repo_root: dir.path().to_path_buf(),
        base: base.map(str::to_owned),
        head: "HEAD".to_owned(),
    }
}

fn execute_text(args: &RustOnlyArgs, input: &str) -> (Result<i32, String>, String) {
    let mut out = Vec::new();
    let result = execute(args, input, &mut out);
    (result, String::from_utf8(out).unwrap())
}

#[test]
fn standard_input_mode_reports_offences_dead_entries_and_shebangs() {
    let dir = repo(
        "old/ # legacy\nnothing/** # dead\nbad-line\n",
        &[
            ("old/a.py", "x"),
            ("bin/tool", "#!/usr/bin/env python3\nprint()\n"),
            ("bin/lib.rs", "fn main() {}"),
            ("dir with space/s.sh", "x"),
        ],
    );
    let input = "A\told/b.py\nA\tbin/tool\nA\tbin/lib.rs\nA\tdir with space/s.sh\nM\told/a.py\nA\tmissing/blob\n";
    let (result, out) = execute_text(&args(&dir, None), input);
    assert_eq!(result, Ok(1));
    assert!(out.contains("'nothing/**' matches no file in the tree"));
    assert!(out.contains(":3: give the entry a reason"));
    assert!(out.contains("bin/tool: adds Python source."));
    assert!(out.contains("dir with space/s.sh: adds shell source."));
    assert!(!out.contains("old/b.py"));
    assert!(!out.contains("bin/lib.rs"));
    assert!(!out.contains("missing/blob"));
}

#[test]
fn a_clean_change_passes_and_a_git_diff_drives_base_mode() {
    let dir = repo("old/ # legacy\n", &[("old/a.py", "x")]);
    let (result, out) = execute_text(&args(&dir, None), "M\told/a.py\n");
    assert_eq!(result, Ok(0));
    assert_eq!(out, "rust-only: ok (1 changed paths)\n");

    fs::write(dir.path().join("new.py"), "x").unwrap();
    fs::write(dir.path().join("old/b.py"), "x").unwrap();
    fs::write(dir.path().join("ok.rs"), "x").unwrap();
    for args in [
        &["add", "-A"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "head",
        ],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success());
    }
    let (result, out) = execute_text(&args(&dir, Some("HEAD~1")), "");
    assert_eq!(result, Ok(1));
    assert!(out.starts_with("new.py: adds Python source."));
    assert_eq!(out.lines().count(), 1);
}

#[test]
fn failures_to_read_git_state_are_errors() {
    let dir = repo("old/ # legacy\n", &[("old/a.py", "x")]);
    assert!(execute_text(&args(&dir, Some("no-such-ref")), "")
        .0
        .is_err());
    let mut missing = args(&dir, None);
    missing.head = "no-such-ref".to_owned();
    assert!(execute_text(&missing, "M\tx\n").0.is_err());
    let error = execute_text(&args(&dir, None), "bad").0.unwrap_err();
    assert!(error.contains("line 1"));
}

struct FullSink;
impl Write for FullSink {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("full"))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn an_unwritable_report_is_an_error() {
    FullSink.flush().unwrap();
    let dir = repo("old/ # legacy\n", &[("old/a.py", "x")]);
    assert_eq!(
        execute(&args(&dir, None), "M\told/a.py\n", &mut FullSink),
        Err("full".to_owned())
    );
    assert_eq!(
        execute(&args(&dir, None), "A\tnew.py\n", &mut FullSink),
        Err("full".to_owned())
    );
}
