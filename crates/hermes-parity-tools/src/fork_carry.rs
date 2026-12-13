//! Require actual execution of the fork behaviour contracts after an upstream sync.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use clap::Args;

use crate::git::git_checked;
use crate::py::{self, Py};

const REGISTRY: &str = "docs/parity/fork-carry-contracts.v1.json";

#[derive(Args, Debug)]
pub struct ForkCarryArgs {
    #[arg(long, default_value = ".")]
    repo_root: PathBuf,
}

struct Required<'a> {
    id: &'a str,
    package: &'a str,
    test: &'a str,
}

struct Uncovered<'a> {
    id: &'a str,
    reason: &'a str,
}

struct CiCheck<'a> {
    id: &'a str,
    workflow: &'a str,
    test: &'a str,
}

struct Registry<'a> {
    required: Vec<Required<'a>>,
    ci_required: Vec<CiCheck<'a>>,
    uncovered: Vec<Uncovered<'a>>,
}

fn entries<'a>(document: &'a Py, field: &str) -> Result<&'a [Py], String> {
    match document.get(field) {
        Some(Py::List(values)) => Ok(values),
        _ => Err(format!("carry registry requires a {field} array")),
    }
}

fn field<'a>(entry: &'a Py, field: &str, context: &str) -> Result<&'a str, String> {
    match entry.get(field) {
        Some(Py::Str(value)) if !value.trim().is_empty() => Ok(value),
        _ => Err(format!("{context} requires a nonempty {field}")),
    }
}

fn id_and_reason<'a>(
    entry: &'a Py,
    seen: &mut BTreeSet<&'a str>,
) -> Result<(&'a str, &'a str), String> {
    let id = field(entry, "id", "carry entry")?;
    if !id.starts_with("carry-")
        || !id
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
        || !seen.insert(id)
    {
        return Err(format!("invalid or duplicate carry ID {id:?}"));
    }
    let reason = field(entry, "behaviour", id)?;
    Ok((id, reason))
}

fn registry(document: &Py) -> Result<Registry<'_>, String> {
    if !matches!(document.get("version"), Some(Py::Int(1))) {
        return Err("unsupported carry registry version".to_owned());
    }
    let required = entries(document, "required")?;
    if required.is_empty() {
        return Err("carry registry must contain required contracts".to_owned());
    }
    let mut ids = BTreeSet::new();
    let mut tests = BTreeSet::new();
    let mut result = Registry {
        required: Vec::new(),
        ci_required: Vec::new(),
        uncovered: Vec::new(),
    };
    for entry in required {
        let (id, _) = id_and_reason(entry, &mut ids)?;
        let package = field(entry, "package", id)?;
        let test = field(entry, "test", id)?;
        let simple_package = package.as_bytes()[0].is_ascii_lowercase()
            && package
                .bytes()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-');
        let qualified_test = test.contains("::")
            && test.split("::").all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_')
            });
        if !simple_package || !qualified_test || !tests.insert((package, test)) {
            return Err(format!(
                "{id} has an invalid or duplicate library test: {package:?} {test:?}"
            ));
        }
        result.required.push(Required { id, package, test });
    }
    if document.get("ci_required").is_some() {
        for entry in entries(document, "ci_required")? {
            let (id, _) = id_and_reason(entry, &mut ids)?;
            result.ci_required.push(CiCheck {
                id,
                workflow: field(entry, "workflow", id)?,
                test: field(entry, "test", id)?,
            });
        }
    }
    for entry in entries(document, "uncovered")? {
        let (id, reason) = id_and_reason(entry, &mut ids)?;
        result.uncovered.push(Uncovered { id, reason });
    }
    Ok(result)
}

fn execution_result(test: &str, success: bool, stdout: &str) -> Result<(), &'static str> {
    let mut lines = stdout.lines();
    let result = lines.find(|line| line.starts_with("test result: "));
    if result.is_some() && lines.any(|line| line.starts_with("test result: ")) {
        return Err("ambiguous libtest result");
    }
    if result
        .is_some_and(|line| line.starts_with("test result: ok. 0 passed; 0 failed; 0 ignored;"))
    {
        return Err("exact test missing");
    }
    if result
        .is_some_and(|line| line.starts_with("test result: ok. 0 passed; 0 failed; 1 ignored;"))
    {
        return Err("exact test ignored");
    }
    if !success {
        return if result.is_some() {
            Err("test execution failed")
        } else {
            Err("Cargo test failed before a libtest result")
        };
    }
    let expected = format!("test {test} ... ok");
    if result.is_some_and(|line| {
        line.starts_with("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured;")
    }) && stdout
        .lines()
        .filter(|line| *line == "running 1 test")
        .count()
        == 1
        && stdout.lines().filter(|line| *line == expected).count() == 1
    {
        Ok(())
    } else {
        Err("unrecognised libtest result")
    }
}

fn parse_lib_test_executables(stdout: &str) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut executables = BTreeMap::new();
    for line in stdout.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("reason").and_then(|v| v.as_str()) != Some("compiler-artifact") {
            continue;
        }
        if value.pointer("/profile/test").and_then(|v| v.as_bool()) != Some(true) {
            continue;
        }
        let is_lib = value
            .pointer("/target/kind")
            .and_then(|v| v.as_array())
            .is_some_and(|kinds| kinds.iter().any(|k| k.as_str() == Some("lib")));
        if !is_lib {
            continue;
        }
        let Some(exe) = value
            .get("executable")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(raw_name) = value.pointer("/target/name").and_then(|v| v.as_str()) else {
            continue;
        };
        let pkg = raw_name.replace('_', "-");
        let exe_path = PathBuf::from(exe);
        if let Some(prev) = executables.insert(pkg.clone(), exe_path.clone()) {
            if prev != exe_path {
                return Err(format!("duplicate lib test executable for package {pkg}"));
            }
        }
    }
    Ok(executables)
}

fn build_workspace_lib_test_binaries_with(
    cargo: &Path,
    root: &Path,
) -> Result<BTreeMap<String, PathBuf>, String> {
    let output = Command::new(cargo)
        .current_dir(root)
        .args([
            "test",
            "--locked",
            "--workspace",
            "--lib",
            "--no-run",
            "--message-format=json",
        ])
        .output()
        .map_err(|error| format!("could not launch Cargo to build lib test binaries: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Cargo failed to build workspace lib test binaries:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    parse_lib_test_executables(&String::from_utf8_lossy(&output.stdout))
}

fn run_test_binary(exe: &Path, test: &str) -> std::io::Result<Output> {
    Command::new(exe)
        .args([test, "--exact", "--format", "pretty"])
        .output()
}

fn execute_contracts(registry: &Registry<'_>, binaries: &BTreeMap<String, PathBuf>) -> usize {
    let mut passed = 0;
    for contract in &registry.required {
        let id = contract.id;
        let Some(exe) = binaries.get(contract.package) else {
            println!(
                "- FAIL {id}: missing lib test binary for {} ({})",
                contract.package, contract.test
            );
            continue;
        };
        let output = match run_test_binary(exe, contract.test) {
            Ok(output) => output,
            Err(error) => {
                println!("- FAIL {id}: could not launch test binary: {error}");
                continue;
            }
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        match execution_result(contract.test, output.status.success(), &stdout) {
            Ok(()) => {
                passed += 1;
                println!("- PASS {id} ({} {})", contract.package, contract.test);
            }
            Err(error) => {
                println!(
                    "- FAIL {id}: {error} ({} {})",
                    contract.package, contract.test
                );
                eprintln!("{stdout}{}", String::from_utf8_lossy(&output.stderr));
            }
        }
    }
    passed
}

pub fn run(args: ForkCarryArgs) -> Result<i32, String> {
    let path = args.repo_root.join(REGISTRY);
    let input =
        fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let document = py::loads(&input).map_err(|error| format!("{}: {error}", path.display()))?;
    let registry = registry(&document)?;
    let revision = git_checked(&args.repo_root, &["rev-parse", "HEAD"])?;
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let binaries = build_workspace_lib_test_binaries_with(Path::new(&cargo), &args.repo_root)?;
    println!("Fork carry contracts at {}", revision.trim());
    let passed = execute_contracts(&registry, &binaries);
    for gap in &registry.uncovered {
        println!("- UNCOVERED {}: {}", gap.id, gap.reason);
    }
    for check in &registry.ci_required {
        println!(
            "- CI REQUIRED {} ({} {}, not run locally)",
            check.id, check.workflow, check.test
        );
    }
    println!(
        "\n{passed}/{} required contracts passed. {} known gaps.",
        registry.required.len(),
        registry.uncovered.len()
    );
    Ok(i32::from(passed != registry.required.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST: &str = "carry::tests::contract";
    const PASSED: &str = "running 1 test\ntest carry::tests::contract ... ok\n\n\
                         test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out; finished in 0.00s\n";

    #[test]
    fn only_the_exact_executed_test_counts() {
        assert_eq!(execution_result(TEST, true, PASSED), Ok(()));
        assert!(execution_result("carry::tests::missing", true, PASSED).is_err());
        assert!(execution_result(TEST, false, PASSED).is_err());
        assert_eq!(
            execution_result(TEST, false, "compile error"),
            Err("Cargo test failed before a libtest result")
        );
        for bad in [
            r#"{"version": 2}"#,
            r#"{"version": 1, "required": "nope"}"#,
            r#"{"version": 1, "required": []}"#,
            r#"{"version": 1, "required": [{"id": " "}]}"#,
        ] {
            assert!(registry(&py::loads(bad).unwrap()).is_err());
        }
        assert!(execution_result(TEST, true, &PASSED.repeat(2)).is_err());
        assert!(execution_result(TEST, true, "an incidental 1 passed message").is_err());
    }

    #[test]
    fn zero_or_ignored_selection_fails_even_when_cargo_succeeds() {
        let result = "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 6 filtered out; finished in 0.00s\n";
        assert_eq!(
            execution_result(TEST, true, result),
            Err("exact test missing")
        );
        let ignored = result.replace("0 ignored", "1 ignored");
        assert_eq!(
            execution_result(TEST, true, &ignored),
            Err("exact test ignored")
        );
    }

    #[test]
    fn registry_maps_library_and_ci_contracts() {
        let json = include_str!("../../../docs/parity/fork-carry-contracts.v1.json");
        let parsed = py::loads(json).unwrap();
        let registry = registry(&parsed).unwrap();
        assert!(registry
            .required
            .iter()
            .any(|entry| entry.id == "carry-replay-hash-chain"));
        let workflows = [
            ("ci.yml", include_str!("../../../.github/workflows/ci.yml")),
            (
                "ci-ready.yml",
                include_str!("../../../.github/workflows/ci-ready.yml"),
            ),
        ];
        for check in &registry.ci_required {
            assert!(
                workflows
                    .iter()
                    .any(|(name, yaml)| *name == check.workflow && yaml.contains(check.test)),
                "{}",
                check.id
            );
        }
        for id in [
            "carry-webhook-queue-backends",
            "carry-launchd-webhook-lifecycle",
        ] {
            assert!(registry.ci_required.iter().any(|check| check.id == id));
        }
    }

    #[test]
    fn registry_rejects_duplicate_contract_ids_and_tests() {
        let json = r#"{
            "version": 1,
            "required": [
                {"id": "carry-first", "behaviour": "first", "package": "hermes-agent", "test": "module::test"},
                {"id": "carry-second", "behaviour": "second", "package": "hermes-agent", "test": "module::test"}
            ],
            "uncovered": []
        }"#;
        let legacy = json.replacen("module::test", "module::first", 1);
        let old = py::loads(&legacy).unwrap();
        assert!(registry(&old).unwrap().ci_required.is_empty());
        let document = py::loads(json).unwrap();
        assert!(registry(&document)
            .err()
            .unwrap()
            .contains("duplicate library test"));
        let duplicate = json.replacen("carry-second", "carry-first", 1);
        let document = py::loads(&duplicate).unwrap();
        assert!(registry(&document)
            .err()
            .unwrap()
            .contains("duplicate carry ID"));
    }

    #[test]
    fn parse_lib_test_executables_extracts_unique_lib_binaries_and_rejects_duplicates() {
        let stream = [
            "not json",
            r#"{"reason":"build-finished","success":true}"#,
            r#"{"reason":"compiler-artifact","profile":{"test":false},"target":{"name":"hermes_agent","kind":["lib"]},"executable":"/tmp/non-test"}"#,
            r#"{"reason":"compiler-artifact","profile":{"test":true},"target":{"name":"hermes_agent","kind":["bin"]},"executable":"/tmp/bin-test"}"#,
            r#"{"reason":"compiler-artifact","profile":{"test":true},"target":{"name":"hermes_agent","kind":["lib"]},"executable":""}"#,
            r#"{"reason":"compiler-artifact","profile":{"test":true},"target":{"kind":["lib"]},"executable":"/tmp/no-name"}"#,
            r#"{"reason":"compiler-artifact","profile":{"test":true},"target":{"name":"hermes_agent","kind":["lib"]},"executable":"/tmp/hermes_agent-abc"}"#,
            r#"{"reason":"compiler-artifact","profile":{"test":true},"target":{"name":"hermes_agent","kind":["lib"]},"executable":"/tmp/hermes_agent-abc"}"#,
            r#"{"reason":"compiler-artifact","profile":{"test":true},"target":{"name":"hermes_tools","kind":["lib"]},"executable":"/tmp/hermes_tools-def"}"#,
        ]
        .join("\n");
        let parsed = parse_lib_test_executables(&stream).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed.get("hermes-agent").map(|p| p.as_path()),
            Some(Path::new("/tmp/hermes_agent-abc"))
        );
        assert_eq!(
            parsed.get("hermes-tools").map(|p| p.as_path()),
            Some(Path::new("/tmp/hermes_tools-def"))
        );

        let dup = [
            r#"{"reason":"compiler-artifact","profile":{"test":true},"target":{"name":"hermes_agent","kind":["lib"]},"executable":"/tmp/one"}"#,
            r#"{"reason":"compiler-artifact","profile":{"test":true},"target":{"name":"hermes_agent","kind":["lib"]},"executable":"/tmp/two"}"#,
        ]
        .join("\n");
        assert!(parse_lib_test_executables(&dup)
            .unwrap_err()
            .contains("duplicate lib test executable for package hermes-agent"));
    }

    #[cfg(unix)]
    #[test]
    fn build_and_run_helpers_handle_launch_failure_nonzero_exit_and_success() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-bin");
        assert!(build_workspace_lib_test_binaries_with(&missing, dir.path())
            .unwrap_err()
            .contains("could not launch Cargo"));
        assert!(run_test_binary(&missing, TEST).is_err());

        let fail_cargo = dir.path().join("fail-cargo");
        fs::write(&fail_cargo, "#!/bin/sh\necho boom >&2\nexit 1\n").unwrap();
        fs::set_permissions(&fail_cargo, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            build_workspace_lib_test_binaries_with(&fail_cargo, dir.path())
                .unwrap_err()
                .contains("boom")
        );

        let ok_cargo = dir.path().join("ok-cargo");
        let fake_test = dir.path().join("fake-test");
        fs::write(&fake_test, format!("#!/bin/sh\nprintf '%s' '{PASSED}'\n")).unwrap();
        fs::set_permissions(&fake_test, fs::Permissions::from_mode(0o755)).unwrap();
        let json_line = serde_json::json!({
            "reason": "compiler-artifact",
            "profile": { "test": true },
            "target": { "name": "hermes_agent", "kind": ["lib"] },
            "executable": fake_test.display().to_string(),
        });
        fs::write(
            &ok_cargo,
            format!("#!/bin/sh\nprintf '%s\\n' '{json_line}'\n"),
        )
        .unwrap();
        fs::set_permissions(&ok_cargo, fs::Permissions::from_mode(0o755)).unwrap();

        let bins = build_workspace_lib_test_binaries_with(&ok_cargo, dir.path()).unwrap();
        let out = run_test_binary(bins.get("hermes-agent").unwrap(), TEST).unwrap();
        assert_eq!(
            execution_result(
                TEST,
                out.status.success(),
                &String::from_utf8_lossy(&out.stdout)
            ),
            Ok(())
        );

        let reg = Registry {
            required: vec![
                Required {
                    id: "carry-ok",
                    package: "hermes-agent",
                    test: TEST,
                },
                Required {
                    id: "carry-missing-bin",
                    package: "hermes-missing",
                    test: TEST,
                },
                Required {
                    id: "carry-launch-err",
                    package: "hermes-broken",
                    test: TEST,
                },
                Required {
                    id: "carry-fail",
                    package: "hermes-fail",
                    test: TEST,
                },
            ],
            uncovered: Vec::new(),
        };
        let mut mixed_bins = bins;
        mixed_bins.insert("hermes-broken".to_string(), missing);
        mixed_bins.insert("hermes-fail".to_string(), fail_cargo);
        assert_eq!(execute_contracts(&reg, &mixed_bins), 1);
    }
}
