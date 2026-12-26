// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn config_error<T>(result: Result<T, AgentError>) -> String {
    let err = result.err().expect("expected a configuration error");
    assert!(matches!(err, AgentError::Config(_)), "{err:?}");
    err.to_string()
        .strip_prefix("Configuration error: ")
        .expect("config error prefix")
        .to_string()
}

struct OfflineDns;

impl reqwest::dns::Resolve for OfflineDns {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Err(std::io::Error::other("DNS disabled in this test").into()) })
    }
}

fn offline_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(std::sync::Arc::new(OfflineDns))
        .build()
        .expect("build offline client")
}

fn tree_entries<const N: usize>(entries: [(&str, &str); N]) -> [GitHubTreeEntry; N] {
    entries.map(|(kind, path)| GitHubTreeEntry {
        kind: kind.to_string(),
        path: path.to_string(),
    })
}

#[derive(Default)]
struct FixtureTapSource {
    requests: std::sync::Mutex<Vec<String>>,
}

impl SkillTapSource for FixtureTapSource {
    async fn branch_and_tree(
        &self,
        repo: &str,
    ) -> Result<(String, Vec<GitHubTreeEntry>), AgentError> {
        self.requests.lock().unwrap().push(repo.to_owned());
        match repo {
            "fixture/primary" => Ok((
                "catalogue".into(),
                tree_entries([
                    ("blob", "skills/report-brief/SKILL.md"),
                    ("blob", "skills/report-a/SKILL.md"),
                    ("blob", "skills/REPORT/SKILL.md"),
                    ("blob", "skills/notes/SKILL.md"),
                    ("blob", "skillset/report-hidden/SKILL.md"),
                ])
                .into(),
            )),
            "fixture/secondary" => Ok((
                "secondary".into(),
                tree_entries([("blob", "reports/Report/SKILL.md")]).into(),
            )),
            "fixture/archive" => Ok((
                "reports".into(),
                (1..=9)
                    .rev()
                    .map(|index| GitHubTreeEntry {
                        kind: "blob".into(),
                        path: format!("skills/report-{index}/SKILL.md"),
                    })
                    .collect(),
            )),
            _ => Err(AgentError::Config("fixture repository unavailable".into())),
        }
    }
}

#[tokio::test]
async fn tap_lookup_respects_order_and_lists_only_in_scope_suggestions() {
    let source = FixtureTapSource::default();
    let taps = [
        String::new(),
        "fixture/unavailable".into(),
        "fixture/primary".into(),
        "fixture/secondary::".into(),
    ];
    let found = resolve_skill_via_taps(&source, &taps, "report")
        .await
        .expect("resolve preferred tap");
    assert_eq!(
        found,
        ResolvedSkillSource {
            repo: "fixture/primary".into(),
            branch: "catalogue".into(),
            skill_dir: "skills/REPORT".into(),
        }
    );
    assert_eq!(
        source.requests.lock().unwrap().as_slice(),
        ["fixture/unavailable", "fixture/primary"]
    );
    let root = resolve_skill_via_taps(&source, &taps[3..], "report")
        .await
        .expect("resolve root-scoped tap");
    assert_eq!(root.skill_dir, "reports/Report");
    assert_eq!(
        config_error(resolve_skill_via_taps(&source, &taps, "report-").await),
        "Skill 'report-' not found in configured taps. Suggestions: report-a, report-brief"
    );
    let archive = ["fixture/archive".into()];
    assert_eq!(
        config_error(resolve_skill_via_taps(&source, &archive, "report").await),
        "Skill 'report' not found in configured taps. Suggestions: report-1, report-2, report-3, report-4, report-5, report-6, report-7, report-8"
    );
}

#[tokio::test]
async fn tap_search_keeps_unique_paths_and_honours_the_result_limit() {
    let taps = [
        "fixture/primary".into(),
        "fixture/primary".into(),
        "fixture/secondary::".into(),
    ];
    let expected: [(String, String); 4] = [
        (
            "report-brief".into(),
            "fixture/primary/skills/report-brief".into(),
        ),
        ("report-a".into(), "fixture/primary/skills/report-a".into()),
        ("REPORT".into(), "fixture/primary/skills/REPORT".into()),
        ("Report".into(), "fixture/secondary/reports/Report".into()),
    ];
    let full = search_skills_via_taps(&FixtureTapSource::default(), &taps, "REPORT", 10)
        .await
        .expect("search fixture taps");
    assert_eq!(full, expected);
    let source = FixtureTapSource::default();
    let limited = search_skills_via_taps(&source, &taps, "REPORT", 2)
        .await
        .expect("limited search");
    assert_eq!(limited, expected[..2]);
    assert_eq!(
        source.requests.lock().unwrap().as_slice(),
        ["fixture/primary"]
    );
}

#[test]
fn tap_skill_directories_only_include_manifest_blobs_beneath_the_prefix() {
    let tree = tree_entries([
        ("blob", "skills/North/README.md"),
        ("blob", "skillset/East/SKILL.md"),
        ("tree", "skills/South/SKILL.md"),
        ("blob", "skills/North/SKILL.md"),
        ("blob", "skills/surveys/West/SKILL.md"),
    ]);

    assert_eq!(
        skill_directories(&tree, "skills/").collect::<Vec<_>>(),
        [("skills/North", "North"), ("skills/surveys/West", "West")]
    );
}

#[test]
fn repository_skill_selection_prefers_the_requested_prefix_then_shortest_path() {
    let tree = tree_entries([
        ("blob", "skills/z/NORTH/SKILL.md"),
        ("blob", "skills/a/NORTH/SKILL.md"),
        ("blob", "skills/0-longer/NORTH/SKILL.md"),
        ("blob", "north/SKILL.md"),
    ]);

    assert_eq!(
        select_repository_skill(&tree, "fixture/catalog", "north", Some("/skills/")).unwrap(),
        "skills/a/NORTH"
    );
    assert_eq!(
        select_repository_skill(&tree, "fixture/catalog", "NORTH", None).unwrap(),
        "north"
    );
}

#[test]
fn repository_skill_selection_returns_sorted_unique_fuzzy_suggestions() {
    let tree = tree_entries([
        ("blob", "skills/north-z/SKILL.md"),
        ("blob", "skills/north-a/SKILL.md"),
        ("blob", "extras/north-a/SKILL.md"),
        ("blob", "extras/south/SKILL.md"),
    ]);

    assert_eq!(
        config_error(select_repository_skill(
            &tree,
            "fixture/catalog",
            "North",
            None
        )),
        "Skill 'North' not found in repo fixture/catalog. Suggestions: north-a, north-z"
    );
    assert_eq!(
        config_error(select_repository_skill(
            &tree,
            "fixture/catalog",
            "east",
            None
        )),
        "Skill 'east' not found in repo fixture/catalog. Suggestions: none"
    );
}

#[tokio::test]
async fn unavailable_taps_produce_no_matches_or_suggestions() {
    let client = offline_client();
    let taps = [String::new(), "fixture/skills".to_owned()];
    assert!(parse_skill_tap_spec(&taps[0]).is_none());
    assert!(parse_skill_tap_spec(&taps[1]).is_some());

    let message = config_error(resolve_skill_via_taps(&client, &taps, "Example").await);
    assert_eq!(
        message,
        "Skill 'Example' not found in configured taps. Suggestions: none"
    );

    let matches = search_skills_via_taps(&client, &taps, "Example", 5)
        .await
        .expect("search should skip malformed and unavailable taps");
    assert!(matches.is_empty(), "unexpected matches: {matches:?}");
}

#[tokio::test]
async fn github_resolution_and_fetch_propagate_lookup_failures() {
    let client = offline_client();
    let source = ResolvedSkillSource {
        repo: "fixture/skills".to_owned(),
        branch: "main".to_owned(),
        skill_dir: "skills/example".to_owned(),
    };

    let resolution_error =
        config_error(resolve_skill_in_repo(&client, &source.repo, "example", None).await);
    assert!(!resolution_error.is_empty());
    assert!(!resolution_error.contains("Suggestions:"));

    let fetch_error = config_error(fetch_skill_files_from_github(&client, &source).await);
    assert!(!fetch_error.is_empty());
    assert!(!fetch_error.contains("missing SKILL.md"));
}

#[tokio::test]
async fn github_skill_download_filters_the_tree_and_uses_the_contents_fallback() {
    let server = MockServer::start().await;
    assert!(server.address().ip().is_loopback());
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let endpoint = server.uri();
    let source = ResolvedSkillSource {
        repo: "fixture/skills".to_owned(),
        branch: "release/weekly".to_owned(),
        skill_dir: "/skills/field-notes/".to_owned(),
    };
    let download = |tree| {
        fetch_github_skill_entries(
            &client,
            &source,
            std::future::ready(Ok(tree)),
            &endpoint,
            &endpoint,
            |client, url, accept| client.get(url).header("Accept", accept),
        )
    };
    let manifest = "---\nname: field-notes\n---\nSummarise the workshop.\n";
    Mock::given(method("GET"))
        .and(path(
            "/fixture/skills/release/weekly/skills/field-notes/SKILL.md",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(manifest))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/fixture/skills/release/weekly/skills/field-notes/guide/Weekly%20notes.md",
        ))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/repos/fixture/skills/contents/skills/field-notes/guide/Weekly%20notes.md",
        ))
        .and(query_param("ref", "release/weekly"))
        .and(header("accept", "application/vnd.github.v3.raw"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Meeting notes"))
        .expect(1)
        .mount(&server)
        .await;
    let files = download(Vec::from(tree_entries([
        ("blob", "skills/unrelated/SKILL.md"),
        ("tree", "skills/field-notes/guide"),
        ("blob", "skills/field-notes/SKILL.md"),
        ("blob", "skills/field-notes/guide/Weekly notes.md"),
    ])))
    .await
    .unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(
        files[0],
        (
            "SKILL.md".to_owned(),
            Bytes::from_static(manifest.as_bytes())
        )
    );
    assert_eq!(
        files[1],
        (
            "guide/Weekly notes.md".to_owned(),
            Bytes::from_static(b"Meeting notes")
        )
    );

    Mock::given(method("GET"))
        .and(path(
            "/fixture/skills/release/weekly/skills/field-notes/README.md",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string("Workshop notes"))
        .expect(1)
        .mount(&server)
        .await;
    let missing_manifest = config_error(
        download(Vec::from(tree_entries([
            ("blob", "skills/field-notes/README.md"),
            ("blob", "skills/unrelated/SKILL.md"),
        ])))
        .await,
    );
    assert!(missing_manifest.contains("missing SKILL.md"));

    Mock::given(method("GET"))
        .and(path(
            "/fixture/skills/release/weekly/skills/field-notes/guide/unpublished.md",
        ))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/repos/fixture/skills/contents/skills/field-notes/guide/unpublished.md",
        ))
        .respond_with(ResponseTemplate::new(404).set_body_string("unpublished notes"))
        .expect(1)
        .mount(&server)
        .await;
    let missing_file = config_error(
        download(Vec::from(tree_entries([(
            "blob",
            "skills/field-notes/guide/unpublished.md",
        )])))
        .await,
    );
    assert!(missing_file.contains("Failed to download guide/unpublished.md from fixture/skills"));
    assert!(missing_file.contains("404 Not Found): unpublished notes"));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 6);
    assert!(requests
        .iter()
        .all(|request| request.headers.get("authorization").is_none()));
}

#[tokio::test]
async fn catalog_fetches_report_transport_failures() {
    let client = offline_client();

    let lobe_error =
        config_error(fetch_lobehub_skill_files(&client, LOBEHUB_AGENTS_BASE, "example").await);
    assert!(
        lobe_error.starts_with("LobeHub request failed: "),
        "{lobe_error}"
    );
}

#[tokio::test]
async fn skill_registry_converts_an_agent_manifest_and_reports_bad_responses() {
    let server = MockServer::start().await;
    assert!(server.address().ip().is_loopback());
    let client = offline_client();
    let registry = server.uri();
    let manifest = serde_json::json!({
        "meta": {"title": "Estuary notes", "description": "Summarise survey notes"},
        "config": {"systemRole": "List the birds sighted."}
    });
    Mock::given(method("GET"))
        .and(path("/estuary.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(manifest))
        .expect(1)
        .mount(&server)
        .await;
    let bundle = fetch_lobehub_skill_files(&client, &registry, "estuary")
        .await
        .unwrap();
    assert_eq!(bundle.len(), 1);
    assert_eq!(bundle[0].0, "SKILL.md");
    let markdown = std::str::from_utf8(&bundle[0].1).unwrap();
    assert!(markdown.contains("name: estuary\ndescription: Summarise survey notes"));
    assert!(markdown.contains("# Estuary notes\n"));
    assert!(markdown.ends_with("## Instructions\nList the birds sighted.\n"));

    for (slug, response, expected) in [
        (
            "missing",
            ResponseTemplate::new(404),
            "LobeHub lookup failed",
        ),
        (
            "malformed",
            ResponseTemplate::new(200).set_body_string("invalid JSON"),
            "Invalid LobeHub payload",
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/{slug}.json")))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        let error = config_error(fetch_lobehub_skill_files(&client, &registry, slug).await);
        assert!(error.contains(expected), "{error}");
    }
}

#[tokio::test]
async fn tap_resolution_reads_the_branch_tree_and_reports_a_failed_download() {
    let server = MockServer::start().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // branch_and_tree_with_base success
    Mock::given(method("GET"))
        .and(path("/repos/org/ok"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"default_branch": "main"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/org/ok/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tree": [{"path": "skills/demo/SKILL.md", "type": "blob"}]
        })))
        .mount(&server)
        .await;
    let (branch, tree) = branch_and_tree_with_base(&client, &server.uri(), "org/ok")
        .await
        .unwrap();
    assert_eq!(branch, "main");
    assert_eq!(tree.len(), 1);

    // fetch_github_skill_entries API fallback connection error
    let raw_server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&raw_server)
        .await;
    let closed = tokio::net::TcpSocket::new_v4().expect("socket");
    closed
        .bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
        .expect("bind");
    let closed_base = format!("http://{}", closed.local_addr().unwrap());
    // macOS drops, not refuses, a connection to a port that is not listening.
    #[cfg(target_os = "macos")]
    drop(closed);
    let source = ResolvedSkillSource {
        repo: "org/ok".into(),
        branch: "main".into(),
        skill_dir: "skills/demo".into(),
    };
    let dl_err = config_error(
        fetch_github_skill_entries(
            &client,
            &source,
            async { Ok(tree.clone()) },
            &raw_server.uri(),
            &closed_base,
            github_request,
        )
        .await,
    );
    assert!(
        dl_err.starts_with("GitHub file download failed: "),
        "{dl_err}"
    );
}
