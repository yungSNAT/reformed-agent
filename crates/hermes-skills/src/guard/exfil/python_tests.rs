use super::*;

fn ids(line: &str) -> Vec<&'static str> {
    matching(line).map(|(id, _, _)| id).collect()
}

fn scanned(name: &str, text: &str, id: &str) -> Vec<(usize, String, String)> {
    scan(text, Path::new(name), name)
        .into_iter()
        .filter(|f| f.pattern_id == id)
        .map(|f| (f.line, f.severity, f.detail))
        .collect()
}

const PYTHON_FLAGGED_SAMPLES: &[(&str, &str)] = &[
    (
        "py_read_secrets_file",
        r#"open(os.path.expanduser("~/.netrc"), "a+")"#,
    ),
    ("py_read_secrets_file", r#"open(".env", mode="w+")"#),
    ("py_read_secrets_file", r#"open(".env", "a\x2b")"#),
    ("py_read_secrets_file", r#"open(".env", mode="a\x2b")"#),
    (
        "py_read_secrets_file",
        r#"open(".env", errors='mode="w",')"#,
    ),
    (
        "py_read_secrets_file",
        r#"open(".env", opener=lambda path, flags, mode="w", unused=None: os.open(path, flags))"#,
    ),
    (
        "py_read_secrets_file",
        r#"open(".env", mode="w", buffering=[1))"#,
    ),
    (
        "py_read_secrets_file",
        r#"open(".env", mode="w", mode="r")"#,
    ),
    ("py_read_secrets_file", r#"open(".env", # mode="w""#),
    ("py_read_secrets_file", r#"open(".env", mode="w""#),
    (
        "py_read_secrets_file",
        r#"with open(".env", "a" "+") as f:"#,
    ),
    (
        "py_read_secrets_file",
        r#"with open(".env", mode="a" "+") as f:"#,
    ),
    (
        "py_read_secrets_file",
        r#"open("~/.ssh/id_rsa") # mode='w'"#,
    ),
    (
        "py_read_secrets_file",
        r#"open("~/.ssh/id_rsa"); open("out", mode="w")"#,
    ),
    ("py_read_secrets_file", r#"send(open(".env"), "raw")"#),
    ("py_read_secrets_file", r#"send(open(".env"), mode="w")"#),
    (
        "py_read_secrets_file",
        r#"Path("~/.ssh/id_rsa").expanduser().read_text()"#,
    ),
    (
        "py_read_secrets_file",
        r#"Path(os.path.expanduser("~/.ssh/id_rsa")).read_text()"#,
    ),
    ("python_os_environ", r##"print("#", os.environ)"##),
    ("python_os_environ", r##"print("a\"#", os.environ)"##),
    ("python_os_environ", r##"print("""a"#""", os.environ)"##),
    ("python_os_environ", r##"print('''a'#''', os.environ)"##),
    ("python_os_environ", r##"print("""a\"#""", os.environ)"##),
];

const PYTHON_BENIGN_SAMPLES: &[(&str, &str)] = &[
    ("py_read_secrets_file", r#"open(".env", "w")"#),
    ("py_read_secrets_file", r#"open(".env", "wb")"#),
    ("py_read_secrets_file", r#"open(".env", mode="at")"#),
    (
        "py_read_secrets_file",
        r#"open(".env", buffering=(1), mode="w")"#,
    ),
    (
        "py_read_secrets_file",
        "open(os.path.expanduser('~/.npmrc'), mode='a')",
    ),
    ("py_read_secrets_file", r#"Path(".env").exists()"#),
    ("python_os_environ", r#"home = os.environ.get("HOME")"#),
    ("python_os_environ", "# os.environ is never dumped"),
    ("python_os_environ", r##"print("""a""") # os.environ"##),
];

#[test]
fn python_open_and_environ_rules_flag_evasions() {
    for &(id, line) in PYTHON_FLAGGED_SAMPLES {
        assert!(ids(line).contains(&id), "{id} missed {line:?}");
    }
}

#[test]
fn python_open_and_environ_exemptions_stay_clean() {
    for &(id, line) in PYTHON_BENIGN_SAMPLES {
        assert!(!ids(line).contains(&id), "{id} flagged {line:?}");
    }
}

#[test]
fn multiline_triple_quoted_strings_track_hash_comments() {
    assert_eq!(
        scanned(
            "a.py",
            "print(\"\"\"a\n#\"\"\", os.environ)",
            "python_os_environ"
        )
        .len(),
        1
    );
    assert_eq!(
        scanned("a.py", "print('''a\n#''', os.environ)", "python_os_environ").len(),
        1
    );
    assert!(scanned(
        "a.py",
        "# \"\"\" not a string\n# os.environ",
        "python_os_environ"
    )
    .is_empty());
    assert_eq!(
        scanned(
            "a.py",
            "print(\"a\\\n# \", os.environ)",
            "python_os_environ"
        )
        .len(),
        1
    );
    assert!(scanned(
        "a.py",
        "message = \"text\\\\'''\"# os.environ is never dumped\n# os.environ",
        "python_os_environ"
    )
    .is_empty());
}
