//! Quoting for commands that the Docker, SSH and Singularity backends hand to a shell.
//!
//! The quoted form is read the same way by a POSIX shell, which is what these
//! backends assume, and by zsh and fish.

/// Quotes `word` as one shell argument, as Python's `shlex.quote` does, with
/// two changes: `=` is quoted, as zsh expands a leading one, and each
/// backslash goes outside the quotes, as fish reads `\'` and `\\` inside them.
pub(crate) fn quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+:,./-".contains(c))
    {
        return word.to_owned();
    }
    let mut quoted = String::from("'");
    for c in word.chars() {
        match c {
            '\'' => quoted.push_str(r"'\''"),
            '\\' => quoted.push_str(r"'\\'"),
            _ => quoted.push(c),
        }
    }
    quoted.push('\'');
    quoted
}

/// Quotes a path. A leading `~` or `~/` stays outside the quotes, so the shell
/// still expands it to the home folder; `~user` stays literal. A path that
/// begins with `-` gains `./`, so no command reads it as an option.
pub(crate) fn quote_path(path: &str) -> String {
    if path == "~" {
        path.to_owned()
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("~/{}", quote(rest))
    } else if path.starts_with('-') {
        quote(&format!("./{path}"))
    } else {
        quote(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn quote_path_round_trips_through_each_shell() {
        let root = tempfile::tempdir().unwrap();
        // `*`, `?` and `[g]` would expand to these files.
        std::fs::write(root.path().join("glob-match"), "").unwrap();
        std::fs::write(root.path().join("g"), "").unwrap();
        let home = root.path().to_str().unwrap();
        let mut rows: Vec<(&str, String)> = [
            ";",
            "&",
            "|",
            "(",
            ")",
            "<",
            ">",
            "*",
            "?",
            "[g]",
            "{a,b}",
            "#",
            "$",
            "`",
            "\"",
            "!",
            "=ls",
            " ",
            "\t",
            "\n",
            "'",
            "",
            "\\",
            r"a\\b",
            r"\' ; touch pwned ; echo \",
            "café",
            "a~b",
            "~user/x",
            "~-",
            "notes(1).txt",
            "a;b",
            "a@%+:,./-_b",
        ]
        .into_iter()
        .map(|word| (word, word.to_owned()))
        .collect();
        rows.extend([
            ("~", home.to_owned()),
            ("~/notes.txt", format!("{home}/notes.txt")),
            ("-", "./-".to_owned()),
            ("-e1e touch pwned", "./-e1e touch pwned".to_owned()),
        ]);
        // The remote login shell is assumed POSIX; zsh and fish run too where installed.
        let shells: [&[&str]; 3] = [&["sh"], &["zsh", "-f"], &["fish", "--no-config"]];
        for shell in shells {
            let run = |script: &str| {
                std::process::Command::new(shell[0])
                    .args(&shell[1..])
                    .arg("-c")
                    .arg(script)
                    .current_dir(root.path())
                    .env("HOME", root.path())
                    .output()
            };
            if !run("true").is_ok_and(|output| output.status.success()) {
                continue; // Not installed here.
            }
            for (word, expected) in &rows {
                let quoted = quote_path(word);
                let output = run(format!("printf '[%s]' {quoted}").as_str()).unwrap();
                assert_eq!(
                    (
                        output.status.success(),
                        String::from_utf8_lossy(&output.stdout).into_owned()
                    ),
                    (true, format!("[{expected}]")),
                    "{shell:?}: {word:?} quoted as {quoted}"
                );
            }
            assert!(!root.path().join("pwned").exists(), "{shell:?}");
        }
    }

    #[test]
    fn quote_path_forms() {
        assert_eq!(quote_path("simple"), "simple");
        assert_eq!(quote_path(""), "''");
        assert_eq!(quote_path("/path/with spaces"), "'/path/with spaces'");
        assert_eq!(quote_path("it's"), r"'it'\''s'");
        assert_eq!(quote_path(r"a\b"), r"'a'\\'b'");
        assert_eq!(quote_path("a=b"), "'a=b'");
        assert_eq!(quote_path("-e"), "./-e");
        assert_eq!(quote_path("~/a b"), "~/'a b'");
        assert_eq!(quote_path("~user"), "'~user'");
    }
}
