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
#[path = "rust_only_gate_tests.rs"]
mod tests;
