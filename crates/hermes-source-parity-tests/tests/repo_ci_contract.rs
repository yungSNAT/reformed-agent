// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The local CI runner (`run-repo-ci` in hermes-parity-tools) mirrors the hosted
//! workflow's gates, and both compare against the pinned upstream revision.
//! That the runner runs every hosted `test`-job gate, whole and in the old
//! script's order, is tested beside it in hermes-parity-tools (`repo_ci_tests.rs`).

use std::fs;
use std::path::PathBuf;

const RUNNER: &str = "crates/hermes-parity-tools/src/repo_ci.rs";

fn read(path: &str) -> String {
    let full = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path);
    fs::read_to_string(&full)
        .unwrap_or_else(|err| panic!("read {}: {err}", full.display()))
        .replace("\r\n", "\n")
}

#[test]
fn repo_ci_runner_exists_and_declares_authority() {
    let text = read(RUNNER);
    assert!(text.contains("repository-local CI contract"));
    assert!(text.contains("hosted GitHub Actions are a convenience mirror"));
    assert!(text.contains(r#""+{}:refs/remotes/{upstream_ref}""#));
    assert!(text.contains("[repo-ci] PASS"));
}

#[test]
fn parity_gates_use_the_pinned_upstream_revision() {
    let revision = read("docs/parity/upstream-reference.txt");
    let revision = revision.trim();
    assert_eq!(revision.len(), 40, "{revision}");
    assert!(revision
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

    let script = read(RUNNER);
    let workflow = read(".github/workflows/ci.yml");
    assert!(script.contains("docs/parity/upstream-reference.txt"));
    assert!(workflow.contains("docs/parity/upstream-reference.txt"));
    // A gate that fetched or named upstream's live main would move with it.
    assert!(!script.contains("refs/heads/main"));
    assert!(!workflow.contains("upstream/main"));
    assert!(!workflow.contains("upstream main"));
}

#[test]
fn scheduled_audit_builds_proof_from_single_revision_pair_before_readiness() {
    let audit = read(".github/workflows/parity-audit.yml");
    assert_eq!(audit.matches("git fetch ").count(), 1);
    assert!(!audit.contains("origin/main"));
    assert!(audit.contains("git worktree add --detach ../hermes-agent \"$upstream_sha\""));
    let commands = [
        "generate-upstream-patch-queue",
        "generate-test-coverage-audit",
        "generate-global-parity-proof",
        "generate-release-readiness-summary",
        "Report fork carry contracts",
        "Bind report artifacts to the audit revisions",
        "Upload parity artifacts",
    ];
    let mut remaining = audit.as_str();
    for command in commands {
        let (_, after) = remaining
            .split_once(command)
            .unwrap_or_else(|| panic!("scheduled audit omitted or reordered {command}"));
        remaining = after;
    }
    assert!(remaining.contains(".sync-reports/parity-audit-snapshot.json"));
    assert!(remaining.contains(".sync-reports/fork-carry-contracts.md"));
}

#[test]
fn readme_names_repo_ci_as_gold_standard() {
    let text = read("README.md");
    assert!(text.contains("Repo-local CI is the authoritative gate"));
    assert!(text.contains("GitHub Actions are a hosted mirror"));
    assert!(text.contains("-p hermes-parity-tools -- run-repo-ci"));
}

#[cfg(unix)]
#[test]
fn rust_ci_classifies_test_inputs_before_documentation() {
    for file in ["ci.yml", "ci-ready.yml", "ci-arm64.yml"] {
        let workflow = read(&format!(".github/workflows/{file}"));
        // A missing classifier output must run the tests, too.
        let output = if file == "ci-arm64.yml" {
            "steps.classify.outputs.rust_changed"
        } else {
            "needs.changes.outputs.rust_changed"
        };
        assert!(workflow.contains(output), "{file}");
        assert!(
            workflow
                .split(output)
                .skip(1)
                .all(|s| s.starts_with(" != 'false'")),
            "{file}"
        );
        let start = workflow.find("while IFS=").expect("changed paths loop");
        let end = workflow
            .find("done < \"$tmp\"")
            .expect("changed paths input");
        let script = format!(
            "set -e\nrust_changed=false\ncross_build=false\n{}done < <(printf '%s\\0' \"$@\")\n\
             echo \"$rust_changed $cross_build\"",
            &workflow[start..end]
        );
        // Only the main job regenerates and checks the terminal coverage manifest.
        let tui_parity = if file == "ci.yml" { "true" } else { "false" };
        // Only the ready job cross-builds the program, which may embed a vendored crate's README.
        let ready = file == "ci-ready.yml";
        // A missing output must build, too.
        assert_eq!(
            workflow.contains("needs.changes.outputs.cross_build != 'false'"),
            ready,
            "{file}"
        );
        for (path, expected) in [
            ("docs/parity/fork-carry-contracts.v1.json", "true"),
            ("docs/parity/test-intent-domains.json", "true"),
            ("docs/parity/upstream-reference.txt", "true"),
            ("docs/architecture/rust-module-size-allowlist.txt", "true"),
            (
                "crates/hermes-parity-tools/src/skill_docs/bundled-head.md",
                "true",
            ),
            ("README.md", "true"),
            // The main job builds for its own host alone.
            (
                "Cross.toml",
                if file == "ci.yml" { "false" } else { "true" },
            ),
            ("crates/hermes-cli/src/main.rs", "true"),
            (
                "third_party/vendored/README.md",
                if ready { "true" } else { "false" },
            ),
            ("docs/desktop-chats.md", "false"),
            ("website/sidebars.ts", "false"),
            ("ui-tui/src/index.ts", tui_parity),
            ("ui-tui/README.md", tui_parity),
        ] {
            let result = std::process::Command::new("bash")
                .args(["-c", &script, file, path, "docs/guide.md"])
                .output()
                .expect("run workflow path classifier");
            assert!(result.status.success(), "{file} {path}: {result:?}");
            let value = String::from_utf8(result.stdout).unwrap();
            // Tests read the main README, but no build does.
            let cross_build = if ready && path != "README.md" {
                expected
            } else {
                "false"
            };
            assert_eq!(
                value.trim(),
                format!("{expected} {cross_build}"),
                "{file} {path}"
            );
        }
    }
}

#[cfg(unix)]
fn assert_bash_classifier(script: &str, name: &str, cases: &[(&[&str], &str)]) {
    for &(paths, expected) in cases {
        let mut args = vec!["-c", script, name];
        args.extend_from_slice(paths);
        let out = std::process::Command::new("bash")
            .args(&args)
            .output()
            .expect("run workflow classifier");
        assert!(out.status.success(), "{name} {paths:?}: {out:?}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().trim(),
            expected,
            "{name} {paths:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn ci_ready_routes_desktop_ui_separately_from_docs() {
    let workflow = read(".github/workflows/ci-ready.yml");
    for needle in [
        "needs.changes.outputs.desktop_ui != 'true'",
        "needs.changes.outputs.webview == 'true'",
        "env.RUN_RUST == 'true'",
    ] {
        assert!(workflow.contains(needle), "missing {needle}");
    }
    let start = workflow.find("while IFS=").expect("changes loop");
    let end = workflow.find("done < \"$tmp\"").expect("changes loop end");
    let classify = format!(
        "set -e\nrust_changed=false\ncross_build=false\ndesktop_ui=false\nwebview=false\n\
         {}done < <(printf '%s\\0' \"$@\")\necho \"$rust_changed $cross_build $desktop_ui $webview\"",
        &workflow[start..end]
    );
    assert_bash_classifier(
        &classify,
        "ci-ready.yml",
        &[
            (&["desktop/ui/app.js"], "false false true true"),
            (&["desktop/ui/styles.css"], "false false true false"),
            (
                &["tests/desktop-ui/shell.test.mjs"],
                "false false true false",
            ),
            (
                &["desktop/ui/app.js", "docs/guide.md"],
                "false false true true",
            ),
            (
                &["desktop/ui/app.js", "crates/hermes-cli/src/main.rs"],
                "true true true true",
            ),
            (
                &["skills/productivity/google-workspace/SKILL.md"],
                "true false false false",
            ),
            (
                &["docs/guide.md", "website/sidebars.ts"],
                "false false false false",
            ),
            (
                &[
                    "optional-skills/productivity/here-now/scripts/drive.sh",
                    "optional-skills/mcp/foo/diagnose.py",
                ],
                "false false false false",
            ),
            (&["optional-skills/foo/helper.rs"], "true true false false"),
            (&["optional-skills/foo/Cargo.toml"], "true true false false"),
            (&["optional-skills/foo/Cargo.lock"], "true true false false"),
            (
                &["optional-skills/foo/rust-toolchain.toml"],
                "true true false false",
            ),
            (
                &["optional-skills/foo/.cargo/config.toml"],
                "true true false false",
            ),
        ],
    );
}

#[test]
fn ci_arm64_routes_on_the_test_runner_before_setup() {
    let workflow = read(".github/workflows/ci-arm64.yml");
    let (job, steps) = workflow
        .split_once("      - name: Classify changed paths")
        .unwrap();
    assert!(!workflow.contains("\n  changes:"));
    assert!(job.contains("  test-linux-arm64:"));
    for guard in [
        "github.event_name != 'pull_request' || !github.event.pull_request.draft ||",
        "github.event.pull_request.head.repo.id == github.event.repository.id &&",
        "contains(github.event.pull_request.body, '<!-- ci:parallel -->')",
    ] {
        assert!(job.contains(guard), "missing draft guard: {guard}");
    }
    assert_eq!(workflow.matches("uses: actions/checkout@").count(), 1);
    assert!(job.contains("fetch-depth: ${{ github.event_name == 'pull_request' && 2 || 1 }}"));
    assert!(steps.contains("if: github.event_name == 'pull_request'"));
    assert!(steps.contains("      - name: Tests${{ steps.platform.outputs.early }}\n"));

    let mut gated = steps.split("      - name: ").skip(1);
    let lookup = gated.next().expect("draft result lookup");
    assert!(lookup.contains("bash scripts/ci-ready-platforms.sh ci-arm64"));
    let setup = gated.next().expect("first setup step after lookup");
    assert!(setup.contains("if: &full_tests steps.classify.outputs.rust_changed != 'false'"));
    assert!(setup.contains("(steps.platform.outcome != 'success' || !steps.platform.outputs.run)"));
    for step in gated {
        assert!(step.contains("if: *full_tests\n"), "unguarded step: {step}");
    }
}

#[cfg(unix)]
#[test]
fn ci_arm64_skips_desktop_ui_and_keeps_google_workspace_skill() {
    let workflow = read(".github/workflows/ci-arm64.yml");
    let start = workflow.find("while IFS=").expect("changes loop");
    let end = workflow.find("done < \"$tmp\"").expect("changes loop end");
    let classify = format!(
        "set -e\nrust_changed=false\n{}done < <(printf '%s\\0' \"$@\")\necho \"$rust_changed\"",
        &workflow[start..end]
    );
    assert_bash_classifier(
        &classify,
        "ci-arm64.yml",
        &[
            (
                &["desktop/ui/app.js", "tests/desktop-ui/shell.test.mjs"],
                "false",
            ),
            (
                &["optional-skills/productivity/here-now/scripts/drive.sh"],
                "false",
            ),
            (&["optional-skills/foo/helper.rs"], "true"),
            (&["optional-skills/foo/Cargo.toml"], "true"),
            (&["optional-skills/foo/Cargo.lock"], "true"),
            (&["optional-skills/foo/rust-toolchain.toml"], "true"),
            (&["optional-skills/foo/.cargo/config.toml"], "true"),
            (&["skills/productivity/google-workspace/SKILL.md"], "true"),
            (&["crates/hermes-cli/src/main.rs"], "true"),
            (&["docs/guide.md", "crates/app/src/lib.rs"], "true"),
            (&["unknown", "docs/guide.md"], "true"),
        ],
    );
}

#[cfg(unix)]
#[test]
fn ci_ready_reuses_coverage_only_on_non_rust_base_drift() {
    let workflow = read(".github/workflows/ci-ready.yml");
    let start = workflow.find("rust_base_drift=false").expect("base_drift");
    let end = workflow
        .find("done < \"$base_drift\"")
        .expect("base_drift end");
    let drift = format!(
        "set -e\n{}done < <(printf '%s\\0' \"$@\")\necho \"$rust_base_drift\"",
        &workflow[start..end]
    );
    assert_bash_classifier(
        &drift,
        "base-drift",
        &[
            (
                &["desktop/ui/app.js", "tests/desktop-ui/shell.test.mjs"],
                "false",
            ),
            (
                &[
                    "website/sidebars.ts",
                    "docs/guide.md",
                    "optional-skills/productivity/here-now/scripts/drive.sh",
                    ".coderabbit.yaml",
                    "CHANGELOG.md",
                ],
                "false",
            ),
            (&["optional-skills/foo/helper.rs"], "true"),
            (&["optional-skills/foo/Cargo.toml"], "true"),
            (&["optional-skills/foo/Cargo.lock"], "true"),
            (&["optional-skills/foo/rust-toolchain.toml"], "true"),
            (&["optional-skills/foo/.cargo/config.toml"], "true"),
            (&["docs/guide.md", "crates/hermes-cli/src/main.rs"], "true"),
            (&["docs/foo.rs"], "true"),
            (&["website/Cargo.toml"], "true"),
            (&["skills/productivity/google-workspace/SKILL.md"], "true"),
            (&["README.md"], "true"),
            (&["docs/parity/upstream-reference.txt"], "true"),
            (
                &["docs/architecture/documented-settings-exceptions.txt"],
                "true",
            ),
            (&["website/docs/user-guide/cli.md"], "true"),
            (&[".github/workflows/ci-ready.yml"], "true"),
            (&["scripts/ci-linux-coverage.sh"], "true"),
        ],
    );
}

#[test]
fn rust_builds_use_the_workspace_toolchain() {
    let toolchain = read("rust-toolchain.toml");
    let version = toolchain
        .lines()
        .find_map(|line| line.strip_prefix("channel = \"")?.strip_suffix('"'))
        .expect("workspace Rust channel");
    assert_eq!(version.split('.').count(), 3);
    assert!(version.split('.').all(|part| part.parse::<u32>().is_ok()));
    assert_eq!(read("desktop/rust-toolchain.toml"), toolchain);
    assert!(read("desktop/Cargo.toml").contains(&format!("rust-version = \"{version}\"")));
    assert!(
        read(".github/assets/badges/rust.svg").contains(&format!("<title>rust: {version}</title>"))
    );

    let dockerfile = read("Dockerfile");
    let image = format!("FROM rust:{version}-bookworm@sha256:");
    let digest = dockerfile
        .lines()
        .find_map(|line| line.strip_prefix(&image)?.strip_suffix(" AS builder"))
        .expect("pinned Rust builder");
    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));

    let flake = read("flake.nix");
    assert!(flake.contains("fromRustupToolchainFile ./rust-toolchain.toml"));
    assert!(flake.contains("rustc = rustToolchain;"));
    assert!(flake.contains("cargo = rustToolchain;"));
    assert!(!flake.contains("darwin.apple_sdk"));

    for job in ["audit", "mutation-score", "sonar"] {
        let workflow = read(&format!(".github/workflows/{job}.yml"));
        let pins: Vec<_> = workflow
            .lines()
            .filter_map(|line| line.trim().strip_prefix("RUSTUP_TOOLCHAIN: "))
            .collect();
        assert_eq!(pins, [format!("'{version}'")], "{job}");
        assert!(workflow.contains("rustup toolchain install \"$RUSTUP_TOOLCHAIN\""));
    }
}

#[test]
fn cross_images_are_pinned_by_digest_for_every_built_target() {
    let workflow = read(".github/workflows/ci-ready.yml");
    let cross = read("Cross.toml");
    let job = &workflow[workflow.find("  cross-build:").expect("cross-build job")..];
    let job = &job[..job.find("\n  macos-build:").unwrap_or(job.len())];
    let targets: Vec<&str> = job
        .lines()
        .filter_map(|line| line.trim().strip_prefix("- "))
        .filter(|item| !item.contains(':') && !item.contains(' '))
        .collect();
    assert!(targets.len() >= 4, "{targets:?}");
    let pinned =
        regex::Regex::new(r#"(?m)^image = "ghcr\.io/cross-rs/([a-z0-9_-]+)@sha256:[0-9a-f]{64}"$"#)
            .unwrap();
    for target in targets {
        let section = format!("[target.{target}]");
        let start = cross
            .find(&section)
            .unwrap_or_else(|| panic!("Cross.toml lacks {section}"));
        let body = &cross[start + section.len()..];
        let body = &body[..body.find("\n[").unwrap_or(body.len())];
        let image = pinned
            .captures(body)
            .unwrap_or_else(|| panic!("{section} has no image pinned by digest"));
        assert_eq!(&image[1], target, "{section} pulls another target's image");
    }
}

#[cfg(unix)]
#[test]
fn joined_coverage_halves_keep_every_line_and_refuse_a_cut_off_report() {
    let join = |second: &str| {
        let dir = tempfile::tempdir().unwrap();
        // cargo-llvm-cov leaves out the last newline.
        let first =
            "SF:a.rs\nFN:1,f\nFNDA:3,f\nDA:1,3\nDA:2,0\nDA:10,0\nDA:313,2\nDA:314,2\nLF:5\nLH:3\nend_of_record\n\
                     SF:b.rs\nDA:4,0\nend_of_record";
        fs::write(dir.path().join("1.lcov"), first).unwrap();
        fs::write(dir.path().join("2.lcov"), second).unwrap();
        std::process::Command::new("bash")
            .args(["-c", &read("scripts/ci-merge-coverage.sh")])
            .args(["merge", "1.lcov", "2.lcov"])
            .current_dir(dir.path())
            .output()
            .expect("join coverage reports")
    };
    // LLVM can emit counts near u64::MAX. The join must preserve every digit for the reader.
    let joined = join(
        "SF:b.rs\nDA:4,3000000000\nend_of_record\n\
         SF:a.rs\nDA:1,2\nDA:2,0\nDA:10,1\nDA:313,18446744073709551612\n\
         DA:314,9007199999999999\nDA:315,18446744073709551615\nend_of_record",
    );
    assert!(joined.status.success(), "{joined:?}");
    assert_eq!(
        String::from_utf8(joined.stdout).unwrap(),
        "SF:a.rs\nDA:1,5\nDA:2,0\nDA:10,1\nDA:313,18446744073709551614\n\
         DA:314,9007200000000001\nDA:315,18446744073709551615\nend_of_record\n\
         SF:b.rs\nDA:4,3000000000\nend_of_record\n"
    );
    assert!(joined.stderr.is_empty());
    // Each half can be valid even when their sum needs 65 bits.
    let capped =
        join("SF:a.rs\nDA:313,18446744073709551614\nDA:314,18446744073709551615\nend_of_record");
    assert!(capped.status.success(), "{capped:?}");
    assert_eq!(
        String::from_utf8(capped.stdout).unwrap(),
        "SF:a.rs\nDA:1,3\nDA:2,0\nDA:10,0\nDA:313,18446744073709551615\n\
         DA:314,18446744073709551615\nend_of_record\nSF:b.rs\nDA:4,0\nend_of_record\n"
    );
    assert!(String::from_utf8_lossy(&capped.stderr).contains("::warning::Capped 2 LCOV"));
    for bad in [
        "",
        "SF:a.rs\nDA:1,2\n",
        "SF:a.rs\nDA:1,-1\nend_of_record",
        "SF:a.rs\nDA:2,1e9\nend_of_record",
        "SF:a.rs\nDA:2,18446744073709551616\nend_of_record",
        "SF:a.rs\nDA:313,18446744073709551616\nend_of_record",
    ] {
        let refused = join(bad);
        assert!(!refused.status.success(), "{bad:?}");
        assert!(refused.stdout.is_empty(), "{bad:?}");
    }
}

/// Both CI and SonarCloud can measure slices. A serial run must still cover the whole suite.
#[cfg(target_os = "linux")]
#[test]
fn linux_coverage_runs_the_given_slice_or_every_test() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    for (name, body) in [
        ("rustc", "echo host: test"),
        // Stands in for the test run: records the command, then stops the script.
        ("xvfb-run", "echo \"$*\" > \"$RUNNER_TEMP/command\"; exit 1"),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    for (slice, end) in [
        (None, "--output-path coverage-rust.lcov\n"),
        (
            Some("2/2"),
            "--output-path coverage-rust.lcov --partition slice:2/2\n",
        ),
    ] {
        let output = std::process::Command::new("bash")
            .args(["-c", &read("scripts/ci-linux-coverage.sh"), "coverage"])
            .args(slice)
            .current_dir(dir.path())
            .env("PATH", &path)
            .env("RUNNER_TEMP", dir.path())
            .output()
            .expect("run the coverage script");
        assert!(!output.status.success(), "a failed test run must fail");
        let command = fs::read_to_string(dir.path().join("command")).unwrap();
        assert!(
            command.contains(" nextest --locked --workspace "),
            "{command}"
        );
        assert!(command.ends_with(end), "{command}");
    }
}
