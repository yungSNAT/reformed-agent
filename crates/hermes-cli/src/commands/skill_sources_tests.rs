// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::super::{
    collect_local_skill_summaries, github_default_branch_with_base, github_repo_tree_with_base,
    resolve_registry_index, search_registry_index,
};
use super::*;
use serde_json::{json, Value};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const LISTED: &str = "aaronspencer649/drizzle-deployment-graphql-deployment-kit";

fn installed(source: &str, identifier: &str, metadata: Value) -> SkillHubInstalledEntry {
    serde_json::from_value(json!({
        "name": "kit",
        "source": source,
        "identifier": identifier,
        "trust_level": "community",
        "scan_verdict": "clean",
        "content_hash": "",
        "install_path": "kit",
        "metadata": metadata,
        "installed_at": "",
        "updated_at": "",
    }))
    .unwrap()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

#[test]
fn every_spelling_of_a_retired_registry_is_refused_with_the_github_command() {
    for (registry, spellings) in [
        (
            "skills.sh",
            [
                "skills.sh/openai/skills/review",
                "skills-sh/openai/skills/review",
                "skils.sh/openai/skills/review",
                "skils-sh/openai/skills/review",
                " Skills.SH / openai/skills/review",
                "skills.sh:openai/skills/review",
                "https://skills.sh/openai/skills/review",
                "HTTP://WWW.Skills.sh/openai",
                "https:skills.sh/openai",
                "//skills.sh?q=review",
                "skills.sh",
            ]
            .as_slice(),
        ),
        (
            "ClawHub",
            [
                "clawhub/review",
                "ClawHub / review",
                "clawhub.ai/skills/review",
                "clawhub.com",
                "https://clawhub.ai/review",
                "https://www.clawhub.ai#review",
                "https:\\\\clawhub.ai\\review",
            ]
            .as_slice(),
        ),
    ] {
        for spelling in spellings {
            for check in [check_source, check_request] {
                let error = check(spelling).unwrap_err().to_string();
                assert!(
                    error.contains(&format!("{registry} is no longer used as a skill source")),
                    "{spelling}: {error}"
                );
                assert!(error.contains("`hermes skills install <owner>/<repo>/<path>`"));
            }
        }
    }
    assert!(check_source("clawhub").is_err());
    assert!(check_source("skills-sh").is_err());
}

#[test]
fn ordinary_sources_and_names_that_mention_a_registry_are_accepted() {
    for source in [
        "review",
        "official/creative/comfyui",
        "lobehub/review",
        "openai/skills/skills/review",
        "openai/skills@review",
        "github/clawhub/skills/review",
        "https://github.com/clawhub/skills",
        "https://github.com/openclaw/clawhub/tree/main/skills/review",
        "my-skills.sh/review",
        "aaronspencer649/another-kit/skills/review",
        "aaronspencer649/drizzle-deployment-graphql-deployment-kit-2/review",
    ] {
        check_source(source).unwrap();
        check_request(source).unwrap();
    }
    // Without a path these are skill names or search words.
    for name in ["clawhub", "skills-sh"] {
        check_request(name).unwrap();
    }
}

#[test]
fn a_revoked_repository_is_refused_with_the_reason() {
    for source in [
        LISTED.to_string(),
        format!("{LISTED}@kit"),
        format!("https://github.com/{LISTED}/tree/main/kit"),
        format!("git@github.com:{LISTED}.git"),
    ] {
        for check in [check_source, check_request, check_repo] {
            let error = check(&source).unwrap_err().to_string();
            assert!(error.contains(&revoked_repo_refusal(LISTED)), "{error}");
        }
    }
}

#[test]
fn an_installed_skill_is_refused_only_for_a_revoked_repository_or_retired_registry() {
    let identifier = format!("{LISTED}/kit");
    let revoked = installed("github", &identifier, Value::Null);
    assert_eq!(
        installed_refusal(&revoked),
        Some(revoked_install_refusal("kit", LISTED))
    );
    // The revoked list applies first, so the warning reaches those who need it.
    let both = installed("skills.sh", "openai/skills/kit", json!({"repo": LISTED}));
    assert!(installed_refusal(&both).unwrap().contains("is revoked"));

    let located = json!({"repo": "openai/skills", "skill_dir": "skills/kit"});
    for (source, identifier, metadata, target) in [
        (
            "skills.sh",
            "openai/skills/kit",
            located,
            "openai/skills/skills/kit",
        ),
        ("clawhub", "kit", json!({"repo": 7}), GITHUB_EXAMPLE),
        (
            "hermes-index",
            "skils-sh/openai/kit",
            Value::Null,
            GITHUB_EXAMPLE,
        ),
    ] {
        let refusal = installed_refusal(&installed(source, identifier, metadata)).unwrap();
        assert!(refusal.contains("is no longer used"), "{refusal}");
        assert!(refusal.ends_with(&format!("`hermes skills install {target}`")));
    }

    for (source, identifier) in [
        ("github", "openai/skills/kit"),
        ("github", "clawhub/skills/kit"),
        ("tap", "clawhub/skills/kit"),
        ("lobehub", "clawhub"),
    ] {
        let entry = installed(source, identifier, Value::Null);
        assert_eq!(installed_refusal(&entry), None, "{source} {identifier}");
    }
}

#[tokio::test]
async fn no_github_request_is_sent_for_a_revoked_repository() {
    let server = MockServer::start().await;
    let (client, base) = (client(), server.uri());
    let branch = github_default_branch_with_base(&client, &base, LISTED).await;
    let tree = github_repo_tree_with_base(&client, &base, LISTED, "main").await;
    for error in [branch.err().unwrap(), tree.err().unwrap()] {
        assert!(error.to_string().contains("are blocked"), "{error}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    let _ = github_default_branch_with_base(&client, &base, "openai/skills").await;
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn no_github_request_is_sent_for_text_that_is_not_an_owner_and_repository() {
    let server = MockServer::start().await;
    let (client, base) = (client(), server.uri());
    for repo in [
        format!("./{LISTED}"),
        format!(".\\{LISTED}"),
        format!("x\\..\\{LISTED}"),
        LISTED.replace('/', "/.\\"),
    ] {
        let branch = github_default_branch_with_base(&client, &base, &repo).await;
        let tree = github_repo_tree_with_base(&client, &base, &repo, "main").await;
        for error in [branch.err().unwrap(), tree.err().unwrap()] {
            let error = error.to_string();
            assert!(error.contains("are blocked"), "{error}");
        }
    }
    for repo in [
        "openai/..",
        "./skills",
        "openai",
        "openai/",
        "/skills",
        "openai/skills/kit",
        "openai/skills?x",
        "open ai/skills",
    ] {
        let branch = github_default_branch_with_base(&client, &base, repo).await;
        let tree = github_repo_tree_with_base(&client, &base, repo, "main").await;
        for error in [branch.err().unwrap(), tree.err().unwrap()] {
            let error = error.to_string();
            assert!(error.contains("is not a GitHub repository"), "{error}");
        }
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    check_github_repo("Some-Owner/my_skills.v2").unwrap();
}

#[tokio::test]
async fn index_rows_from_refused_sources_are_left_out() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"skills": [
            {"name": "kit", "source": "skills.sh", "identifier": "a/b/kit", "repo": "a/b", "path": "kit"},
            {"name": "kit", "source": "ClawHub", "identifier": "kit", "repo": "a/c", "path": "kit"},
            {"name": "kit", "source": "community", "identifier": "skills-sh/a/d/kit", "repo": "a/d", "path": "kit"},
            {"name": "kit", "source": "community", "identifier": "community/kit", "repo": LISTED, "path": "kit"},
            {"name": "kit", "source": "github", "identifier": "a/e/kit", "repo": "a/e", "path": "kit"}
        ]})))
        .mount(&server)
        .await;
    let client = client();
    let hits = search_registry_index(client.get(server.uri()), "kit", 20)
        .await
        .unwrap();
    let identifiers: Vec<_> = hits.iter().map(|hit| hit.identifier.as_str()).collect();
    assert_eq!(identifiers, ["a/e/kit"]);

    let retired = resolve_registry_index(client.get(server.uri()), "kit", Some("skills.sh")).await;
    assert!(retired.is_err());
}

#[test]
fn the_skill_list_shows_the_reason_for_a_revoked_skill() {
    let home = tempfile::tempdir().unwrap();
    for name in [".hub", "kit", "notes"] {
        std::fs::create_dir(home.path().join(name)).unwrap();
    }
    for name in ["kit", "notes"] {
        std::fs::write(home.path().join(name).join("SKILL.md"), "# Field notes\n").unwrap();
    }
    let record = json!({"installed": [installed("github", LISTED, Value::Null)]});
    std::fs::write(home.path().join(".hub/lock.json"), record.to_string()).unwrap();

    let titles: Vec<_> = collect_local_skill_summaries(home.path())
        .into_iter()
        .map(|summary| (summary.name, summary.title))
        .collect();
    assert_eq!(titles[0].0, "kit");
    assert_eq!(titles[0].1, revoked_install_refusal("kit", LISTED));
    assert_eq!(titles[1], ("notes".into(), "Field notes".into()));
}
