// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::{fs, path::Path};

#[test]
fn recurring_ci_uses_prebuilt_tools() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let install = regex::Regex::new(r#"\bcargo\s+(?:["']?[+-][^;&|\n]*?\s+)?install\b"#).unwrap();
    assert!(install.is_match(r#"cargo "+$NIGHTLY" install cargo-fuzz"#));
    let verified_archive = regex::Regex::new(concat!(
        r"(?m)^curl --proto '=https' --proto-redir '=https' [^\n]* -o cargo-fuzz\.tar\.gz\s+",
        r"https://github\.com/rust-fuzz/cargo-fuzz/releases/download/\S+\n",
        r"echo '[0-9a-f]{64}  cargo-fuzz\.tar\.gz' \| sha256sum --check --strict\n",
        r"tar -xzf cargo-fuzz\.tar\.gz ",
    ))
    .unwrap();
    // Only build the pinned cross revision on a cache miss.
    let cached_cross = regex::Regex::new(concat!(
        r"^if ! command -v cross >/dev/null 2>&1; then\s+",
        r"cargo install cross --locked --git https://github\.com/cross-rs/cross ",
        r"--rev [0-9a-f]{40}\s+fi$",
    ))
    .unwrap();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_str().unwrap();
        // Release packaging builds its own tools without trusting CI caches.
        if file == "release.yml" || !(file.ends_with(".yml") || file.ends_with(".yaml")) {
            continue;
        }
        let workflow: serde_yaml::Value = serde_yaml::from_str(&fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|err| panic!("{file}: {err}"));
        for (job, spec) in workflow["jobs"].as_mapping().unwrap() {
            let Some(steps) = spec["steps"].as_sequence() else {
                continue;
            };
            let mut verified = false;
            for step in steps {
                let uses = step["uses"].as_str().unwrap_or_default();
                if uses.starts_with("taiki-e/install-action@") {
                    assert_eq!(
                        step["with"]["fallback"], "none",
                        "{file}: {job:?} must disable installer fallback"
                    );
                }
                let run = step["run"].as_str().unwrap_or_default().replace("\\\n", "");
                for command in run.lines().filter(|line| line.contains(" fuzz run ")) {
                    assert!(
                        verified,
                        "{file}: verify the HTTPS archive before extraction"
                    );
                    assert!(
                        command.contains("--target x86_64-unknown-linux-gnu "),
                        "{file}: do not inherit the prebuilt tool's musl target"
                    );
                }
                verified |= verified_archive.is_match(&run);
                assert!(
                    !install.is_match(&run)
                        || (file == "ci-ready.yml"
                            && job == "cross-build"
                            && cached_cross.is_match(run.trim())),
                    "{file}: {job:?} should use a prebuilt tool"
                );
            }
        }
    }
}

/// The coverage and Windows suites run in halves. Each half must run, keep its
/// report and count towards the job that stands for both.
#[test]
fn split_jobs_run_report_and_gate_both_halves() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/ci-ready.yml");
    let workflow: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let jobs = &workflow["jobs"];
    let text = |value: &serde_yaml::Value| value.as_str().unwrap_or_default().to_owned();
    let list = |value: &serde_yaml::Value| -> Vec<String> {
        let items = value.as_sequence().unwrap();
        items
            .iter()
            .map(|item| item.as_u64().map_or_else(|| text(item), |n| n.to_string()))
            .collect()
    };
    let steps = |job: &str| jobs[job]["steps"].as_sequence().unwrap().clone();
    let run = |job: &str| -> String { steps(job).iter().map(|step| text(&step["run"])).collect() };
    let artifacts = |job: &str, action: &str| -> Vec<serde_yaml::Value> {
        let uses = format!("actions/{action}-artifact@");
        steps(job)
            .into_iter()
            .filter(|step| text(&step["uses"]).starts_with(&uses))
            .map(|step| step["with"].clone())
            .collect()
    };
    let names = |job: &str, action: &str| -> Vec<String> {
        let found = artifacts(job, action);
        found.iter().map(|with| text(&with["name"])).collect()
    };

    for (job, axis, halves, report) in [
        ("coverage-half", "half", ["1", "2"], "coverage-rust-"),
        (
            "windows-half",
            "suites",
            ["cli", "libraries"],
            "coverage-rust-windows-",
        ),
    ] {
        assert_eq!(list(&jobs[job]["strategy"]["matrix"][axis]), halves);
        let kept = artifacts(job, "upload");
        assert_eq!(kept.len(), 1, "{job}");
        assert_eq!(kept[0]["name"], format!("{report}${{{{ matrix.{axis} }}}}"));
        assert_eq!(kept[0]["if-no-files-found"], "error", "{job}");
    }

    // The Linux halves are nextest slices, and their joined report keeps its old name.
    let measure = steps("coverage-half")
        .into_iter()
        .find(|step| text(&step["run"]) == "bash scripts/ci-linux-coverage.sh \"$SLICE\"")
        .expect("coverage-half measures its slice");
    assert_eq!(
        measure["env"]["SLICE"],
        "${{ matrix.half }}/${{ strategy.job-total }}"
    );
    assert_eq!(
        names("coverage", "download"),
        ["coverage-rust-1", "coverage-rust-2"]
    );
    assert!(run("coverage").contains(
        "ci-merge-coverage.sh half-1/coverage-rust.lcov half-2/coverage-rust.lcov > coverage-rust.lcov"
    ));
    assert_eq!(names("coverage", "upload"), ["coverage-rust"]);

    // The libraries half takes the shared suites and the other half the rest.
    let windows = run("windows-half");
    for part in [
        "if ($env:SUITES -eq 'cli') {\n  cargo llvm-cov nextest --locked --no-fail-fast --no-report -p hermes-cli --test '*'\n",
        "if ($env:SUITES -eq 'libraries') {\n  cargo llvm-cov nextest ",
        "if ($env:SUITES -eq 'libraries') {\n  $suites = $shared\n} else {\n  $suites = $suites | Where-Object { $_ -notin $shared }\n}\n",
        "if ($env:SUITES -eq 'libraries') {\n  cargo llvm-cov test --locked --no-report --lib @packages ",
        "if ($env:SUITES -eq 'cli') {\n  $credOut = cargo llvm-cov ",
    ] {
        assert!(windows.contains(part), "windows-half lacks {part}");
    }

    // GitHub counts a skipped required check as passed, so the gate always runs.
    let gate = &jobs["windows-test"];
    assert_eq!(list(&gate["needs"]), ["changes", "windows-half"]);
    assert!(text(&gate["if"]).starts_with("always() && "));
    let env = &gate["steps"][0]["env"];
    assert_eq!(env["HALVES"], "${{ needs.windows-half.result }}");
    assert!(text(&env["EXPECTED"]).ends_with(" && 'success' || 'skipped' }}"));
    assert!(run("windows-test").contains("[[ \"$HALVES\" == \"$EXPECTED\" ]]"));

    // Codecov gets every half in 1 upload, or none.
    let condition = text(&jobs["codecov"]["if"]);
    for job in ["coverage", "windows-test"] {
        assert!(condition.contains(&format!("needs.{job}.result == 'success'")));
    }
    assert_eq!(
        names("codecov", "download"),
        [
            "coverage-rust",
            "coverage-rust-windows-cli",
            "coverage-rust-windows-libraries"
        ]
    );
    let upload = steps("codecov").pop().unwrap();
    assert_eq!(upload["with"]["flags"], "core");
    assert_eq!(
        upload["with"]["files"],
        "coverage-rust.lcov,windows-cli/coverage-rust-windows.lcov,windows-libraries/coverage-rust-windows.lcov"
    );
}
