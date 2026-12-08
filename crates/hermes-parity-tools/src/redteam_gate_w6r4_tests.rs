use super::*;

#[test]
fn run_entry_rejects_a_missing_empty_or_non_string_command() {
    let cases = [
        (None, Py::Null),
        (Some("empty"), Py::List(vec![])),
        (Some("mixed"), Py::List(vec![Py::from("true"), Py::Int(1)])),
        (Some("bare-string"), Py::from("true")),
    ];
    for (id, cmd) in cases {
        let mut pairs = vec![("cmd", cmd)];
        if let Some(id) = id {
            pairs.push(("id", Py::from(id)));
        }
        let expected = Py::dict([
            ("id", Py::from(id.unwrap_or("unknown"))),
            ("ok", Py::from(false)),
            ("error", Py::from("invalid command definition")),
        ]);
        assert_eq!(run_entry(&Py::dict(pairs), Path::new(".")), Ok(expected));
    }
}

#[test]
fn run_names_the_suite_file_it_cannot_read_or_parse() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("broken.json"), "{not json").unwrap();
    for suite in ["missing.json", "broken.json"] {
        let args = RedteamGateArgs {
            repo_root: tmp.path().to_str().unwrap().to_string(),
            suite: suite.to_string(),
            report_path: String::new(),
            max_severity_allowed: "none".to_string(),
        };
        let err = run(args).unwrap_err();
        assert!(
            err.starts_with("failed to parse suite file ") && err.contains(suite),
            "{err}"
        );
    }
    assert!(!tmp.path().join(".sync-reports").exists());
}
