// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Every setting a guide names must exist in the code.
//!
//! A setting is upper-case words joined by underscores. In the guides it counts
//! in inline code, and in a code block where it is assigned (`NAME=value`) or
//! referenced (`$NAME`, `${NAME}`, `$env:NAME`). `NAME_*` needs at least 1 name
//! in the code that starts with `NAME_`. Other parts of a name, such as
//! `*_TOKEN` or `{PLATFORM}_TOKEN`, are ignored.
//!
//! What this can't catch: a name that is in the code but never read, such as
//! one that is only in a list of names to strip or accept, or in a file that
//! only tests load but whose name doesn't say so. Nor can it tell that the code
//! uses a name for something else. It also misses a name in plain text, or one
//! a code block only lists (`NAME: value`, `- NAME`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;

use regex::{Captures, Regex};

const EXCEPTIONS_PATH: &str = "docs/architecture/documented-settings-exceptions.txt";

/// The first line that names each (page, name).
type Mentions = BTreeMap<(String, String), usize>;

#[derive(Debug, Default)]
struct Exceptions {
    any_page: BTreeSet<String>,
    wrong: BTreeSet<(String, String)>,
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Files under `paths` that git tracks or would add, as `/`-separated paths.
fn repo_files(root: &Path, paths: &[&str]) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
        ])
        .args(paths)
        .output()
        .expect("run git ls-files");
    assert!(output.status.success(), "git ls-files failed: {output:?}");
    String::from_utf8(output.stdout)
        .expect("git paths are UTF-8")
        .split_terminator('\0')
        .map(str::to_owned)
        .collect()
}

/// The file with `\n` line endings, or `None` if it was deleted but not staged.
fn read(root: &Path, path: &str) -> Option<String> {
    match fs::read(root.join(path)) {
        Ok(bytes) => Some(String::from_utf8_lossy(&bytes).replace("\r\n", "\n")),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => panic!("could not read {path}: {error}"),
    }
}

fn is_guide(path: &str) -> bool {
    // The skill pages are generated from skills, which describe other programs.
    (path.ends_with(".md") || path.ends_with(".mdx"))
        && !path.starts_with("website/docs/user-guide/skills/")
}

fn is_product_code(path: &str) -> bool {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    // The locale files are translated text: they mention settings, like a guide.
    let skipped_folder = folder.split('/').any(|part| {
        matches!(
            part,
            "tests" | "__tests__" | "benches" | "examples" | "fixtures" | "coverage" | "locales"
        )
    });
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    let test_file = stem
        .split(['.', '_', '-'])
        .any(|word| matches!(word, "test" | "tests" | "coverage"))
        || stem.ends_with("_contract")
        || stem.ends_with("_contracts");
    let source = name.starts_with("Dockerfile")
        || matches!(
            extension,
            "rs" | "ts"
                | "tsx"
                | "js"
                | "mjs"
                | "cjs"
                | "py"
                | "sh"
                | "ps1"
                | "yaml"
                | "yml"
                | "toml"
        );
    source && !skipped_folder && !test_file
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
}

fn is_setting(word: &str) -> bool {
    word.contains('_')
        && word.starts_with(|c: char| c.is_ascii_uppercase())
        && word.split('_').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        })
}

/// Rust source without its comments and its `#[cfg(test)]` blocks. A block
/// starts at the first column and ends at the next `}` there, as rustfmt
/// leaves it.
fn without_comments_and_tests(source: &str) -> String {
    // Strings are matched as well, so `//` inside one is not a comment.
    static LITERAL_OR_COMMENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r####"(?s)r###".*?"###|r##".*?"##|r#".*?"#|r"[^"]*"|"(?:[^"\\]|\\.)*"|'(?:[^'\\\n]|\\[^\n]{1,10}?)'|//[^\n]*|/\*.*?\*/"####,
        )
        .expect("valid pattern")
    });
    static TEST_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?ms)^#\[cfg\((?:test|all\((?:[a-z_ ="]+, )*test)\b[^\n]*\n[^;{}]*\{[ \t]*\n.*?^\}"#,
        )
        .expect("valid pattern")
    });
    let code = LITERAL_OR_COMMENT.replace_all(source, |found: &Captures| {
        if found[0].starts_with('/') {
            String::new()
        } else {
            found[0].to_owned()
        }
    });
    TEST_BLOCK.replace_all(&code, "").into_owned()
}

fn code_names(path: &str, source: &str) -> BTreeSet<String> {
    let source = if path.ends_with(".rs") {
        without_comments_and_tests(source)
    } else {
        source.to_owned()
    };
    words(&source)
        .filter(|word| is_setting(word))
        .map(str::to_owned)
        .collect()
}

/// The settings on 1 line of a code block: assigned or referenced names.
fn names_in_block_line(line: &str) -> Vec<String> {
    static USED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\$\{?(?:(?i:env):)?([A-Za-z0-9_]+)|([A-Za-z0-9_]+)=").expect("valid pattern")
    });
    USED.captures_iter(line)
        .filter_map(|found| found.get(1).or(found.get(2)))
        .map(|name| name.as_str())
        .filter(|name| is_setting(name))
        .map(str::to_owned)
        .collect()
}

/// The settings in the inline code of 1 line, with `NAME_*` kept as written.
fn names_in_inline_code(line: &str) -> Vec<String> {
    static SPAN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"``(.+?)``|`([^`]+)`").expect("valid pattern"));
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[A-Za-z0-9_]+\*?").expect("valid pattern"));
    SPAN.captures_iter(line)
        .filter_map(|found| found.get(1).or(found.get(2)))
        .flat_map(|span| WORD.find_iter(span.as_str()))
        .map(|word| word.as_str())
        .filter(|word| match word.strip_suffix("_*") {
            Some(prefix) => is_setting(&format!("{prefix}_X")),
            None => is_setting(word.trim_end_matches('*')),
        })
        .map(str::to_owned)
        .collect()
}

/// Each setting a guide names, with the first line that names it.
fn guide_names(text: &str) -> BTreeMap<String, usize> {
    static FENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[\s>]*(`{3,}|~{3,})([^`]*)$").expect("valid pattern"));
    let mut names = BTreeMap::new();
    let mut open: Option<String> = None;
    for (index, line) in text.lines().enumerate() {
        let fence = FENCE.captures(line);
        let found = match (&open, fence) {
            (Some(marker), Some(fence))
                if fence[1].starts_with(marker) && fence[2].trim().is_empty() =>
            {
                open = None;
                continue;
            }
            (Some(_), _) => names_in_block_line(line),
            (None, Some(fence)) => {
                open = Some(fence[1].to_owned());
                continue;
            }
            (None, None) => names_in_inline_code(line),
        };
        for name in found {
            names.entry(name).or_insert(index + 1);
        }
    }
    names
}

fn parse_exceptions(text: &str) -> Exceptions {
    let mut exceptions = Exceptions::default();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let at = format!("{EXCEPTIONS_PATH}:{}", index + 1);
        let fields: Vec<&str> = line.split('|').map(str::trim).collect();
        let added = match fields[..] {
            ["any", name, reason] => {
                assert!(reason.len() >= 12, "{at} needs a reason");
                exceptions.any_page.insert(name.to_owned())
            }
            ["wrong", page, name] => exceptions.wrong.insert((page.to_owned(), name.to_owned())),
            _ => panic!("{at} must be `any|NAME|reason` or `wrong|page|NAME`"),
        };
        assert!(added, "{at} repeats an exception");
    }
    exceptions
}

fn in_code(code: &BTreeSet<String>, name: &str) -> bool {
    match name.strip_suffix('*') {
        Some(prefix) => code.iter().any(|known| known.starts_with(prefix)),
        None => code.contains(name),
    }
}

/// What to fix, as a message, or `None` if guides, code and exceptions agree.
fn problems(
    mentions: &Mentions,
    code: &BTreeSet<String>,
    exceptions: &Exceptions,
) -> Option<String> {
    let unknown: Vec<String> = mentions
        .iter()
        .filter(|(mention, _)| {
            !in_code(code, &mention.1)
                && !exceptions.any_page.contains(&mention.1)
                && !exceptions.wrong.contains(*mention)
        })
        .map(|((page, name), line)| format!("  {page}:{line} {name}"))
        .collect();

    let documented: BTreeSet<&str> = mentions.keys().map(|(_, name)| name.as_str()).collect();
    let unneeded_any = exceptions
        .any_page
        .iter()
        .filter(|name| in_code(code, name) || !documented.contains(name.as_str()))
        .map(|name| format!("  any|{name}"));
    let unneeded_wrong = exceptions
        .wrong
        .iter()
        .filter(|entry| {
            in_code(code, &entry.1)
                || exceptions.any_page.contains(&entry.1)
                || !mentions.contains_key(*entry)
        })
        .map(|(page, name)| format!("  wrong|{page}|{name}"));
    let unneeded: Vec<String> = unneeded_any.chain(unneeded_wrong).collect();

    let mut message = String::new();
    if !unknown.is_empty() {
        message += &format!(
            "\nThese guides name a setting that the code doesn't have. Correct the guide. If the \
             name belongs to another program, is an example or is built at run time, add \
             `any|NAME|reason` to {EXCEPTIONS_PATH}:\n{}\n",
            unknown.join("\n")
        );
    }
    if !unneeded.is_empty() {
        message += &format!(
            "\nThese exceptions are not needed: the code has the name, no guide uses it there, or \
             an `any` line covers it. Delete them from {EXCEPTIONS_PATH}:\n{}\n",
            unneeded.join("\n")
        );
    }
    (!message.is_empty()).then_some(message)
}

#[test]
fn guides_name_only_settings_the_code_has() {
    let root = repo_root();
    let mut mentions = Mentions::new();
    for page in repo_files(&root, &["website/docs"]) {
        if !is_guide(&page) {
            continue;
        }
        let Some(text) = read(&root, &page) else {
            continue;
        };
        for (name, line) in guide_names(&text) {
            mentions.insert((page.clone(), name), line);
        }
    }

    let product = [
        "crates",
        "desktop",
        "ui-tui",
        "scripts",
        "plugins",
        "docker",
        "Dockerfile",
        "docker-compose.yml",
    ];
    let code: BTreeSet<String> = repo_files(&root, &product)
        .iter()
        .filter(|path| is_product_code(path))
        .filter_map(|path| read(&root, path).map(|source| code_names(path, &source)))
        .flatten()
        .collect();

    let exceptions = parse_exceptions(&read(&root, EXCEPTIONS_PATH).expect("exceptions file"));
    if let Some(message) = problems(&mentions, &code, &exceptions) {
        panic!("{message}");
    }
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn mentions(text: &str) -> Mentions {
    guide_names(text)
        .into_iter()
        .map(|(name, line)| (("guide.md".to_owned(), name), line))
        .collect()
}

#[test]
fn guide_names_come_from_inline_code_and_code_blocks() {
    let text = "PLAIN_TEXT `IN_LINE` and ``IN `TWO_TICKS` ``\r\n\
                `lower_case` `ONEWORD` `*_TOKEN` `{X}_SUFFIX` `GIT_*` `PRE_FIX_*`\r\n\
                - step:\r\n  ```bash\r\n  export SET_IT=1 # `NOT_USED`\r\n\
                  echo $REF_A ${REF_B:-x} $env:REF_C\r\n  LISTED_ONLY: x\r\n  ```\r\n`AFTER_BLOCK`\r\n\
                ````md\r\n```\r\nSTILL_IN=1\r\n````\r\n`IN_LINE`\r\n";
    let names: Vec<(String, usize)> = guide_names(text).into_iter().collect();
    let expected = [
        ("AFTER_BLOCK", 9),
        ("GIT_*", 2),
        ("IN_LINE", 1),
        ("PRE_FIX_*", 2),
        ("REF_A", 6),
        ("REF_B", 6),
        ("REF_C", 6),
        ("SET_IT", 5),
        ("STILL_IN", 12),
        ("TWO_TICKS", 1),
    ];
    assert_eq!(names, expected.map(|(name, line)| (name.to_owned(), line)));
}

#[test]
fn code_names_skip_rust_comments_and_tests() {
    let source = r##"
//! DOC_COMMENT
const URL: &str = "https://x/IN_STRING"; // TRAILING_COMMENT
/* BLOCK_COMMENT */ fn f<'a>(q: char) { g('"', r#"RAW_STRING "//" "#, "AFTER_RAW") }
#[cfg(all(test, unix))]
#[path = "x.rs"]
mod tests {
    fn t() { h("TEST_ONLY") }
}
#[cfg(not(test))]
fn real() {
    h("REAL_CODE")
}
"##;
    let expected = set(&["AFTER_RAW", "IN_STRING", "RAW_STRING", "REAL_CODE"]);
    assert_eq!(code_names("a.rs", source), expected);
    assert!(code_names("a.sh", "# SHELL_NAME").contains("SHELL_NAME"));
}

#[test]
fn product_code_leaves_out_tests_text_and_data() {
    for path in [
        "crates/a/src/lib.rs",
        "Dockerfile",
        "scripts/install.ps1",
        "plugins/x/plugin.yaml",
    ] {
        assert!(is_product_code(path), "{path}");
    }
    for path in [
        "crates/a/tests/b.rs",
        "crates/a/src/b_tests.rs",
        "crates/a/src/b_coverage_gen.rs",
        "crates/a/src/b_contract.rs",
        "crates/hermes-config/locales/en.yaml",
        "ui-tui/src/a.test.ts",
        "scripts/test-routing.sh",
        "plugins/x/README.md",
        "ui-tui/package-lock.json",
        "Cargo.lock",
    ] {
        assert!(!is_product_code(path), "{path}");
    }
}

#[test]
fn a_made_up_or_renamed_setting_fails() {
    let code = set(&["REAL_NAME"]);
    let none = Exceptions::default();
    let real = mentions("`REAL_NAME` `REAL_*`");
    assert_eq!(problems(&real, &code, &none), None);
    let renamed = problems(&real, &set(&["NEW_NAME"]), &none).expect("renamed in the code");
    assert!(renamed.contains("guide.md:1 REAL_NAME"), "{renamed}");
    assert!(renamed.contains("guide.md:1 REAL_*"), "{renamed}");

    for text in [
        "`MADE_UP`",
        "```\nMADE_UP=1\n```",
        "```\necho ${MADE_UP}\n```",
    ] {
        let message = problems(&mentions(text), &code, &none).expect(text);
        assert!(message.contains(" MADE_UP\n"), "{message}");
    }
}

#[test]
fn an_exception_covers_its_name_until_it_is_not_needed() {
    let listed = parse_exceptions(
        "# note\r\nany|OTHER_APP|Another program's setting.\r\nwrong|guide.md|OLD_NAME\r\n",
    );
    let guide = mentions("`OTHER_APP` `OLD_NAME`");
    assert_eq!(problems(&guide, &set(&[]), &listed), None);

    let both = ["  any|OTHER_APP\n", "  wrong|guide.md|OLD_NAME\n"];
    let corrected = problems(&mentions(""), &set(&[]), &listed).expect("guide corrected");
    let added = problems(&guide, &set(&["OTHER_APP", "OLD_NAME"]), &listed).expect("code has it");
    for line in both {
        assert!(corrected.contains(line), "{corrected}");
        assert!(added.contains(line), "{added}");
    }
}

#[test]
#[should_panic(expected = "documented-settings-exceptions.txt:2 repeats an exception")]
fn a_repeated_exception_is_refused() {
    parse_exceptions("wrong|guide.md|OLD_NAME\nwrong|guide.md|OLD_NAME\n");
}
