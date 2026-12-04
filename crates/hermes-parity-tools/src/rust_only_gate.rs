//! Fail a change that adds source in another language or another ecosystem's manifest.
//!
//! The gate looks only at paths a change adds (added, copied or renamed to). Edits and
//! deletions never fail it. A path passes when a glob in `.github/rust-only-allow` matches it.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Command;

use clap::Args;

use crate::git::git_checked;

const ALLOW_FILE: &str = ".github/rust-only-allow";

/// Source extensions (lower case) and the language each one names.
const EXTENSIONS: &[(&str, &str)] = &[
    ("py", "Python"),
    ("pyi", "Python"),
    ("pyw", "Python"),
    ("js", "JavaScript"),
    ("mjs", "JavaScript"),
    ("cjs", "JavaScript"),
    ("jsx", "JavaScript"),
    ("ts", "TypeScript"),
    ("tsx", "TypeScript"),
    ("mts", "TypeScript"),
    ("cts", "TypeScript"),
    ("sh", "shell"),
    ("bash", "shell"),
    ("zsh", "shell"),
    ("fish", "shell"),
    ("ps1", "PowerShell"),
    ("psm1", "PowerShell"),
    ("bat", "batch"),
    ("cmd", "batch"),
    ("swift", "Swift"),
    ("go", "Go"),
    ("rb", "Ruby"),
    ("java", "Java"),
    ("kt", "Kotlin"),
    ("kts", "Kotlin"),
    ("scala", "Scala"),
    ("c", "C"),
    ("h", "C"),
    ("cc", "C++"),
    ("cpp", "C++"),
    ("hpp", "C++"),
    ("cs", "C#"),
    ("php", "PHP"),
    ("pl", "Perl"),
    ("lua", "Lua"),
    ("dart", "Dart"),
    ("vue", "Vue"),
    ("svelte", "Svelte"),
];

/// Interpreter names (version suffix removed) that a shebang can name.
const INTERPRETERS: &[(&str, &str)] = &[
    ("python", "Python"),
    ("node", "JavaScript"),
    ("nodejs", "JavaScript"),
    ("deno", "TypeScript"),
    ("bun", "JavaScript"),
    ("sh", "shell"),
    ("bash", "shell"),
    ("zsh", "shell"),
    ("dash", "shell"),
    ("ksh", "shell"),
    ("fish", "shell"),
    ("pwsh", "PowerShell"),
    ("powershell", "PowerShell"),
    ("ruby", "Ruby"),
    ("perl", "Perl"),
    ("php", "PHP"),
    ("lua", "Lua"),
    ("swift", "Swift"),
];

/// Manifest and lockfile names (lower case) and the ecosystem each one belongs to.
const MANIFESTS: &[(&str, &str)] = &[
    ("package.json", "npm"),
    ("package-lock.json", "npm"),
    ("npm-shrinkwrap.json", "npm"),
    ("yarn.lock", "npm"),
    ("pnpm-lock.yaml", "npm"),
    ("pnpm-workspace.yaml", "npm"),
    ("bun.lock", "npm"),
    ("bun.lockb", "npm"),
    ("deno.json", "Deno"),
    ("deno.lock", "Deno"),
    ("pyproject.toml", "Python"),
    ("setup.py", "Python"),
    ("setup.cfg", "Python"),
    ("pipfile", "Python"),
    ("pipfile.lock", "Python"),
    ("poetry.lock", "Python"),
    ("uv.lock", "Python"),
    ("go.mod", "Go"),
    ("go.sum", "Go"),
    ("gemfile", "Ruby"),
    ("gemfile.lock", "Ruby"),
    ("pom.xml", "Maven"),
    ("build.gradle", "Gradle"),
    ("build.gradle.kts", "Gradle"),
    ("settings.gradle", "Gradle"),
    ("composer.json", "PHP"),
    ("composer.lock", "PHP"),
    ("package.swift", "Swift"),
];

#[derive(Args, Debug)]
pub struct RustOnlyArgs {
    #[arg(long, default_value = ".")]
    repo_root: PathBuf,
    /// Compare this ref with `--head`. Without it, read the changes from standard input,
    /// one per line: a status letter (A, M, D, R, C), a tab, then the path (for R and C the
    /// old path, a tab, then the new path).
    #[arg(long)]
    base: Option<String>,
    /// The ref holding the change, its tree and `.github/rust-only-allow`.
    #[arg(long, default_value = "HEAD")]
    head: String,
}

#[derive(Debug, PartialEq)]
struct Change {
    status: char,
    path: String,
}

pub fn run(args: RustOnlyArgs) -> Result<i32, String> {
    let mut input = String::new();
    if args.base.is_none() {
        std::io::stdin()
            .read_to_string(&mut input)
            .map_err(|error| format!("could not read standard input: {error}"))?;
    }
    execute(&args, &input, &mut std::io::stdout())
}

fn execute(args: &RustOnlyArgs, input: &str, out: &mut impl Write) -> Result<i32, String> {
    let root = &args.repo_root;
    let changes = match &args.base {
        Some(base) => parse_z(&git_checked(
            root,
            &["diff", "--name-status", "-z", "-M", base, &args.head],
        )?),
        None => parse_lines(input)?,
    };
    let allow_text = git_checked(root, &["show", &format!("{}:{ALLOW_FILE}", args.head)])?;
    let tree = git_checked(root, &["ls-tree", "-r", "-z", "--name-only", &args.head])?;
    let tree: Vec<&str> = tree.split('\0').filter(|path| !path.is_empty()).collect();
    let first_line = |path: &str| {
        let blob = format!("{}:{path}", args.head);
        let bytes = Command::new("git")
            .args(["cat-file", "blob", &blob])
            .current_dir(root)
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| output.stdout)
            .unwrap_or_default();
        let end = bytes
            .iter()
            .position(|b| *b == b'\n')
            .unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    };
    let (globs, mut problems) = parse_allow(&allow_text);
    for glob in &globs {
        if !tree.iter().any(|path| matches(glob, path)) {
            problems.push(format!(
                "{ALLOW_FILE}: '{glob}' matches no file in the tree. Remove the entry in this PR."
            ));
        }
    }
    problems.extend(offences(&changes, &globs, &first_line));
    for problem in &problems {
        writeln!(out, "{problem}").map_err(|error| error.to_string())?;
    }
    if problems.is_empty() {
        writeln!(out, "rust-only: ok ({} changed paths)", changes.len())
            .map_err(|error| error.to_string())?;
    }
    Ok(i32::from(!problems.is_empty()))
}

/// `git diff --name-status -z`: status, path, and for R and C a second path.
fn parse_z(text: &str) -> Vec<Change> {
    let mut tokens = text.split('\0').filter(|token| !token.is_empty());
    let mut changes = Vec::new();
    while let Some(status) = tokens.next() {
        let status = status.chars().next().unwrap_or('?');
        let skip = usize::from(matches!(status, 'R' | 'C'));
        let Some(path) = tokens.nth(skip) else { break };
        changes.push(Change {
            status,
            path: path.to_owned(),
        });
    }
    changes
}

fn parse_lines(text: &str) -> Result<Vec<Change>, String> {
    let mut changes = Vec::new();
    for (index, line) in text.lines().enumerate().filter(|(_, l)| !l.is_empty()) {
        let mut fields = line.split('\t');
        let status = fields.next().and_then(|field| field.chars().next());
        let path = fields.next_back().filter(|_| line.contains('\t'));
        let (Some(status), Some(path)) = (status, path) else {
            return Err(format!(
                "standard input line {}: expected 'STATUS<TAB>path'",
                index + 1
            ));
        };
        changes.push(Change {
            status,
            path: path.to_owned(),
        });
    }
    Ok(changes)
}

/// Globs, and a message for each malformed line.
fn parse_allow(text: &str) -> (Vec<String>, Vec<String>) {
    let mut globs = Vec::new();
    let mut problems = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (glob, reason) = line.split_once('#').unwrap_or((line, ""));
        if reason.trim().is_empty() {
            problems.push(format!(
                "{ALLOW_FILE}:{}: give the entry a reason after a '#'.",
                index + 1
            ));
            continue;
        }
        let mut glob = glob.trim().to_owned();
        if glob.ends_with('/') {
            glob.push_str("**");
        }
        globs.push(glob);
    }
    (globs, problems)
}

/// `*` stays inside a path segment, `**` crosses `/`, `?` is one character other than `/`.
fn matches(glob: &str, path: &str) -> bool {
    let glob: Vec<char> = glob.chars().collect();
    let path: Vec<char> = path.chars().collect();
    glob_match(&glob, &path)
}

fn glob_match(glob: &[char], path: &[char]) -> bool {
    match glob.split_first() {
        None => path.is_empty(),
        Some(('*', rest)) if rest.first() == Some(&'*') => {
            (0..=path.len()).any(|skip| glob_match(&rest[1..], &path[skip..]))
        }
        Some(('*', rest)) => {
            let segment = path.iter().position(|c| *c == '/').unwrap_or(path.len());
            (0..=segment).any(|skip| glob_match(rest, &path[skip..]))
        }
        Some(('?', rest)) => {
            path.first().is_some_and(|c| *c != '/') && glob_match(rest, &path[1..])
        }
        Some((c, rest)) => path.first() == Some(c) && glob_match(rest, &path[1..]),
    }
}

/// One message per added path that breaks a rule and no glob allows.
fn offences(
    changes: &[Change],
    globs: &[String],
    first_line: &dyn Fn(&str) -> String,
) -> Vec<String> {
    changes
        .iter()
        .filter(|change| matches!(change.status, 'A' | 'C' | 'R'))
        .filter(|change| !globs.iter().any(|glob| matches(glob, &change.path)))
        .filter_map(|change| {
            rule(&change.path, first_line).map(|rule| {
                format!(
                    "{}: adds {rule}. Port it to Rust, or add a glob with a '# reason' to {ALLOW_FILE} in this PR.",
                    change.path
                )
            })
        })
        .collect()
}

fn rule(path: &str, first_line: &dyn Fn(&str) -> String) -> Option<String> {
    let name = path.rsplit('/').next().unwrap_or_default().to_lowercase();
    if let Some((_, ecosystem)) = MANIFESTS.iter().find(|(manifest, _)| *manifest == name) {
        return Some(format!("a {ecosystem} manifest or lockfile"));
    }
    if name.starts_with("requirements") && name.ends_with(".txt") {
        return Some("a Python manifest or lockfile".to_owned());
    }
    let language = match name.rsplit_once('.') {
        Some((_, extension)) => EXTENSIONS
            .iter()
            .find(|(known, _)| *known == extension)
            .map(|(_, language)| *language),
        None => shebang_language(&first_line(path)),
    };
    language.map(|language| format!("{language} source"))
}

fn shebang_language(line: &str) -> Option<&'static str> {
    let mut words = line.strip_prefix("#!")?.split_whitespace();
    let mut program = words.next()?;
    if program.rsplit('/').next() == Some("env") {
        program = words.find(|word| !word.starts_with('-') && !word.contains('='))?;
    }
    let program = program.rsplit('/').next()?;
    let program = program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    INTERPRETERS
        .iter()
        .find(|(name, _)| *name == program)
        .map(|(_, language)| *language)
}

#[cfg(test)]
mod tests {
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
}
