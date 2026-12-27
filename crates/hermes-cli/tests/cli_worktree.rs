// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[path = "support/isolated_hermes.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

const MADE: &str = "This session works in the worktree";
const NOT_MADE: &str = "This session is not in a worktree made by";

/// A repository and a home whose `.env` names another working folder.
struct Fixture {
    sandbox: tempfile::TempDir,
    repo: PathBuf,
}

impl Fixture {
    async fn new() -> Self {
        let sandbox = tempfile::tempdir().unwrap();
        let repo = sandbox.path().join("repo");
        let elsewhere = sandbox.path().join("elsewhere");
        let home = sandbox.path().join("hermes");
        for dir in [&repo, &elsewhere, &home] {
            std::fs::create_dir(dir).unwrap();
        }
        let env = format!("TERMINAL_CWD='{}'\n", elsewhere.display());
        std::fs::write(home.join(".env"), env).unwrap();
        let commit = "-c user.name=t -c user.email=t@t commit -q --allow-empty -m init";
        for args in ["init -q --template= -b main", commit] {
            let mut git = tokio::process::Command::new("git");
            git.env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("HOME", sandbox.path())
                .env("USERPROFILE", sandbox.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args.split(' '))
                .current_dir(&repo)
                .kill_on_drop(true);
            if let Some(system_root) = std::env::var_os("SystemRoot") {
                git.env("SystemRoot", system_root);
            }
            let output = tokio::time::timeout(Duration::from_secs(30), git.output())
                .await
                .expect("fixture git timed out")
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        Fixture { sandbox, repo }
    }

    fn hermes(&self, args: &[&str]) -> tokio::process::Command {
        let mut command = support::isolated_hermes(self.sandbox.path());
        command
            .env("PATH", std::env::var_os("PATH").unwrap())
            .current_dir(&self.repo)
            .args(args);
        command
    }

    /// The names of the worktrees in `.worktrees/`.
    fn trees(&self) -> Vec<String> {
        std::fs::read_dir(self.repo.join(".worktrees"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    fn marker(&self, tree: &str) -> std::fs::File {
        let admin = self.repo.join(".git/worktrees").join(tree);
        std::fs::File::open(admin.join("hermes-worktree")).unwrap()
    }
}

/// Standard output, then standard error, of a run that must end as `success` says.
async fn run(command: &mut tokio::process::Command, success: bool) -> (String, String) {
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .expect("the program timed out")
        .unwrap();
    assert_eq!(output.status.success(), success, "{output:?}");
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (text(&output.stdout), text(&output.stderr))
}

#[tokio::test]
async fn the_option_starts_the_whole_session_in_a_tree_and_reuses_a_named_one() {
    let f = Fixture::new().await;
    let new = ["--worktree=fix-login", "--oneshot", "/worktree"];
    // The home is relative to the folder the program was started in.
    let (out, err) = run(f.hermes(&new).env("HERMES_HOME", "../hermes"), true).await;
    assert!(out.contains(MADE), "{out}\n{err}");
    assert!(out.contains("Made on branch: hermes/fix-login"), "{out}");
    let tree = f.repo.join(".worktrees/fix-login");
    let left = err
        .lines()
        .find_map(|line| line.strip_prefix("Your worktree is still at "))
        .and_then(|line| line.split_once(". In the main checkout, "))
        .unwrap_or_else(|| panic!("{err}"));
    assert_eq!(
        Path::new(left.0).canonicalize().unwrap(),
        tree.canonicalize().unwrap()
    );
    assert!(left.1.contains("reformed -z \"/worktree prune\""), "{err}");
    assert_eq!(f.trees(), ["fix-login"], "no home in `.worktrees/`");

    // `/diff` reads the folder that `TERMINAL_CWD` names.
    std::fs::write(tree.join("only-here.txt"), "Fern count\n").unwrap();
    let (out, err) = run(&mut f.hermes(&["-w=fix-login", "-z", "/diff"]), true).await;
    assert!(out.contains("+Fern count"), "{out}\n{err}");

    std::fs::write(f.repo.join("ask.txt"), "/worktree").unwrap();
    let query = ["-w=fix-login", "chat", "--query-file", "ask.txt"];
    let (out, err) = run(&mut f.hermes(&query), true).await;
    assert!(out.contains(MADE), "{out}\n{err}");
    assert_eq!(f.trees(), ["fix-login"]);

    let (out, err) = run(&mut f.hermes(&["-z", "/worktree"]), true).await;
    assert!(out.contains(NOT_MADE), "{out}");
    assert!(!err.contains("Your worktree"), "{err}");
}

#[tokio::test]
async fn a_start_that_cannot_have_a_tree_stops_before_the_session() {
    let f = Fixture::new().await;
    let start = ["-w", "-z", "/worktree"];
    let (out, err) = run(
        f.hermes(&start)
            .current_dir(f.sandbox.path().join("elsewhere")),
        false,
    )
    .await;
    assert!(err.contains("Not inside a git repository."), "{err}");
    assert!(!out.contains(NOT_MADE), "{out}");

    let (_, err) = run(f.hermes(&start).env("TERMINAL_ENV", "ssh"), false).await;
    assert!(err.contains("requires a local terminal"), "{err}");

    for args in [&["-w", "storage"][..], &["-w", "-z", "hi", "storage"]] {
        let (_, err) = run(&mut f.hermes(args), false).await;
        assert!(err.contains("--worktree applies only to"), "{err}");
    }
    assert!(f.trees().is_empty());

    let named = ["-w=busy", "-z", "/worktree"];
    run(&mut f.hermes(&named), true).await;
    let mark = f.marker("busy");
    mark.lock_shared().unwrap();
    let (_, err) = run(&mut f.hermes(&named), false).await;
    assert!(err.contains("in use"), "{err}");
    // A process whose folder is a tree that is being removed does not start either.
    mark.unlock().unwrap();
    mark.lock().unwrap();
    let mut inside = f.hermes(&["-z", "/worktree"]);
    let inside = inside.current_dir(f.repo.join(".worktrees/busy"));
    let (_, err) = run(inside, false).await;
    assert!(err.contains("this worktree is being removed"), "{err}");
}

#[tokio::test]
async fn the_configuration_gives_each_conversation_a_tree_but_not_its_children() {
    let f = Fixture::new().await;
    let config = f.sandbox.path().join("hermes/config.yaml");
    std::fs::write(config, "worktree: true\n").unwrap();
    let other = ["sessions", "prune", "--yes"];
    run(&mut f.hermes(&other), true).await;
    let status = ["chat", "-q", "/worktree"];
    run(f.hermes(&status).env("HERMES_WORKTREE", "parent"), true).await;
    assert!(f.trees().is_empty());

    let (out, err) = run(&mut f.hermes(&status), true).await;
    assert!(out.contains(MADE), "{out}\n{err}");
    let trees = f.trees();
    assert_eq!(trees.len(), 1, "{trees:?}");
    assert!(trees[0].starts_with("hermes-"), "{trees:?}");

    // The command that the exit line suggests makes no tree of its own.
    let (out, _) = run(&mut f.hermes(&["-z", "/worktree prune"]), true).await;
    assert!(out.contains(&format!("removed {}", trees[0])), "{out}");
    assert!(f.trees().is_empty(), "{out}");
}
