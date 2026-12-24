//! When a patch release counts the runs of its merged pull request instead of asking for a second
//! run on the release branch: the `Qualify the tag` step of `release.yml`.

use std::fs;
use std::path::PathBuf;

fn read(path: &str) -> String {
    let full = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path);
    fs::read_to_string(&full)
        .unwrap_or_else(|err| panic!("read {}: {err}", full.display()))
        .replace("\r\n", "\n")
}

/// The gate finds these runs by the name of a job, and counts them only if they ran every job.
#[test]
fn a_pull_request_into_a_release_branch_runs_every_job_under_the_branch_name() {
    for file in ["ci.yml", "ci-ready.yml"] {
        let workflow = read(&format!(".github/workflows/{file}"));
        for needed in [
            "format('changes into {0}', github.base_ref)",
            r#"|| [[ "${GITHUB_BASE_REF}" == release/v* ]]; then
            emit_all_true"#,
        ] {
            assert!(workflow.contains(needed), "{file} lacks {needed}");
        }
    }
}

/// Runs the step on a made-up repository. Needs git, bash and jq.
#[cfg(target_os = "linux")]
mod gate {
    use super::{fs, read, PathBuf};
    use std::process::Command;

    /// `reformed-agent` in small: the head of pull request 7 follows the release branch, and the
    /// tagged commit is its squash merge. On the release branch, `$1` runs before the merge and
    /// `$2` as part of it.
    const HISTORY: &str = r#"
        export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
        export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t.invalid
        export GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t.invalid
        git init -q -b main origin && cd origin
        echo 1 > file && git add file && git commit -qm base
        git switch -qc release/v1.2
        git switch -qc work && echo 2 > file && git commit -qam work
        git update-ref refs/pull/7/head work
        git switch -q release/v1.2
        eval "$1"
        git merge -q --squash work >/dev/null && eval "$2"
        export GIT_COMMITTER_DATE=2026-01-02T03:04:05+11:00
        git commit -qam 'chore(release): v1.2.3 (#7)'
        git clone -q . ../clone
        git rev-parse work release/v1.2
    "#;

    /// `gh api <address> --jq <filter>`. Each count and the jobs of the 1 pull request run come
    /// from the environment, and only for the whole address.
    const GH: &str = r#"#!/bin/bash
        runs=repos/made/up/actions/workflows
        on="head_sha=$GITHUB_SHA&branch=release/v1.2"
        case "$2" in
            "$runs"/ci*.yml/runs"?$on&event=workflow_dispatch&status=success") echo "$DISPATCHED" ;;
            "$runs/secrets.yml/runs?$on&event=push&status=success") echo "$SECRETS" ;;
            "$runs"/*.yml/runs"?head_sha=$HEAD&event=pull_request&status=success&created=%3C%3D2026-01-01T16:04:05Z") echo 5 ;;
            "repos/made/up/actions/runs/5/jobs?per_page=100") jq -r "$4" <<< "$JOBS" ;;
            *) exit 1 ;;
        esac
    "#;

    /// What `gh` finds: runs on the release branch, runs of the secret scan, and the jobs.
    struct Found<'a>(&'a str, &'a str, &'a str);

    fn step() -> String {
        let workflow = read(".github/workflows/release.yml");
        let (_, step) = workflow
            .split_once("- name: Qualify the tag\n")
            .expect("the step");
        let (_, script) = step.split_once("run: |\n").expect("its script");
        let lines = script.lines();
        lines
            .take_while(|line| line.is_empty() || line.starts_with("          "))
            .map(|line| line.trim_start_matches("          ").to_owned() + "\n")
            .collect()
    }

    /// Whether the step lets the tag pass, and what it says.
    fn qualifies(name: &str, before: &str, after: &str, found: &Found) -> (bool, String) {
        use std::os::unix::fs::PermissionsExt;

        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("release-gate-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        let gh = dir.join("bin/gh");
        fs::write(&gh, GH).unwrap();
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
        let history = Command::new("bash")
            .args(["-euc", HISTORY, "history", before, after])
            .current_dir(&dir)
            .output()
            .expect("run bash");
        assert!(history.status.success(), "{name}: {history:?}");
        let commits = String::from_utf8(history.stdout).unwrap();
        let (head, tagged) = commits.trim().split_once('\n').expect("2 commits");
        let path = std::env::var("PATH").unwrap();
        let output = Command::new("bash")
            .args(["-ec", &step()])
            .current_dir(dir.join("clone"))
            .env("PATH", format!("{}:{path}", dir.join("bin").display()))
            .envs([("GITHUB_REPOSITORY", "made/up"), ("GITHUB_SHA", tagged)])
            .envs([("TAG", "v1.2.3"), ("VERSION", "v1.2.3"), ("HEAD", head)])
            .envs([("DISPATCHED", found.0), ("SECRETS", found.1)])
            .env("JOBS", found.2)
            .output()
            .expect("run bash");
        let said = [output.stdout, output.stderr].concat();
        let said = String::from_utf8(said).unwrap();
        (output.status.success(), said)
    }

    /// The 2 jobs of a run for a pull request into `branch`, out of `total`.
    fn jobs(branch: &str, other: &str, total: u8) -> String {
        format!(
            r#"{{"total_count": {total}, "jobs": [
                {{"name": "changes into {branch}", "conclusion": "success"}},
                {{"name": "test", "conclusion": "{other}"}}]}}"#
        )
    }

    const OTHER_FILE: &str = "echo 3 > other && git add other";

    #[test]
    fn runs_of_the_merged_pull_request_count_for_the_same_files() {
        let passed = jobs("release/v1.2", "success", 2);
        let (ok, said) = qualifies("same", "", "", &Found("0", "1", &passed));
        assert!(ok, "{said}");
        assert!(said.contains("ci-ready.yml passed on"), "{said}");

        let (ok, said) = qualifies("second-run", "", OTHER_FILE, &Found("1", "1", ""));
        assert!(ok, "runs on the release branch still count: {said}");
    }

    #[test]
    fn any_doubt_about_the_pull_request_asks_for_runs_on_the_release_branch() {
        let moved = "git commit -q --allow-empty -m moved";
        let passed = jobs("release/v1.2", "success", 2);
        let skipped = jobs("release/v1.2", "skipped", 2);
        let failed = jobs("release/v1.2", "failure", 2);
        let unread = jobs("release/v1.2", "success", 3);
        let elsewhere = jobs("release/v1.1", "success", 2);
        let none = r#"{"total_count": 0, "jobs": []}"#;
        for (name, before, after, found, refused) in [
            (
                "other-files",
                "",
                OTHER_FILE,
                Found("0", "1", &passed),
                "ci.yml",
            ),
            (
                "branch-moved",
                moved,
                "",
                Found("0", "1", &passed),
                "ci.yml",
            ),
            ("skipped-job", "", "", Found("0", "1", &skipped), "ci.yml"),
            ("failed-job", "", "", Found("0", "1", &failed), "ci.yml"),
            ("unread-job", "", "", Found("0", "1", &unread), "ci.yml"),
            (
                "other-branch",
                "",
                "",
                Found("0", "1", &elsewhere),
                "ci.yml",
            ),
            ("no-jobs", "", "", Found("0", "1", none), "ci.yml"),
            ("no-answer", "", "", Found("0", "1", ""), "ci.yml"),
            ("no-count", "", OTHER_FILE, Found("null", "1", ""), "ci.yml"),
            (
                "no-secret-scan",
                "",
                "",
                Found("0", "0", &passed),
                "secrets.yml",
            ),
        ] {
            let (ok, said) = qualifies(name, before, after, &found);
            assert!(!ok, "{name}: {said}");
            let refused = format!("{refused} has not passed on");
            assert!(said.contains(&refused), "{name}: {said}");
        }
    }
}
