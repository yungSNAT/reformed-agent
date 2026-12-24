use super::*;

#[cfg(test)]
#[path = "search/bounds_tests.rs"]
mod bounds_tests;

const MAX_LEGACY_HUB_JSON_BYTES: usize = 2 * 1024 * 1024;
const LEGACY_HUB_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

enum HubJsonError {
    Oversized,
    Read(String),
    InvalidJson,
}

struct SearchState<F> {
    searched: Vec<&'static str>,
    displayed: bool,
    display: F,
}

impl<F: FnMut(std::fmt::Arguments<'_>)> SearchState<F> {
    fn show(&mut self, args: std::fmt::Arguments<'_>) {
        (self.display)(args);
    }

    fn note(&mut self, args: std::fmt::Arguments<'_>) {
        if !self.displayed {
            (self.display)(args);
        }
    }
}

fn is_loopback_url(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| matches!(host.as_str(), "127.0.0.1" | "[::1]" | "::1" | "localhost"))
}

fn build_legacy_hub_client(hub_url: &str) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .timeout(LEGACY_HUB_TIMEOUT);
    if is_loopback_url(hub_url) {
        builder = builder.no_proxy();
    }
    builder.build()
}

async fn read_bounded_json(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<serde_json::Value, HubJsonError> {
    if resp.content_length().is_some_and(|n| n > max_bytes as u64) {
        return Err(HubJsonError::Oversized);
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| HubJsonError::Read(e.without_url().to_string()))?
    {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(HubJsonError::Oversized);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| HubJsonError::InvalidJson)
}

fn display_legacy_hub_results<F: FnMut(std::fmt::Arguments<'_>)>(
    data: &serde_json::Value,
    state: &mut SearchState<F>,
) {
    let Some(results) = data.get("results").and_then(|r| r.as_array()) else {
        state.note(format_args!("Unexpected response format from Skills Hub."));
        return;
    };
    state.searched.push("Skills Hub");
    if results.is_empty() {
        return;
    }
    state.displayed = true;
    state.show(format_args!("\nLegacy Skills Hub matches:"));
    for skill in results {
        let name = skill.get("name").and_then(|n| n.as_str()).unwrap_or("?");
        let desc = skill
            .get("description")
            .and_then(|d| d.as_str())
            .unwrap_or("");
        let ver = skill.get("version").and_then(|v| v.as_str()).unwrap_or("?");
        state.show(format_args!("  \u{2022} {name} (v{ver}) \u{2014} {desc}"));
    }
    state.show(format_args!("\nInstall with: reformed skills install <name>"));
}

async fn search_index_stage<F: FnMut(std::fmt::Arguments<'_>)>(
    client: &reqwest::Client,
    index_url: &str,
    query: &str,
    state: &mut SearchState<F>,
) {
    let Ok(results) = search_multi_registry(client, index_url, query, 40).await else {
        return;
    };
    state.searched.push("the multi-registry index");
    if results.is_empty() {
        return;
    }
    state.displayed = true;
    state.show(format_args!("Multi-registry matches:"));
    for rec in results {
        let desc = match rec.description.trim() {
            "" => "(no description)",
            text => text,
        };
        state.show(format_args!(
            "  \u{2022} [{}] {} \u{2014} {}",
            rec.source, rec.identifier, desc
        ));
    }
    state.show(format_args!(
        "\nInstall with: reformed skills install <identifier> (example: skills.sh/anthropics/skills/skill-creator)"
    ));
}

async fn handle_legacy_hub_response<F: FnMut(std::fmt::Arguments<'_>)>(
    resp: reqwest::Response,
    state: &mut SearchState<F>,
) {
    if resp.status().is_redirection() {
        state.note(format_args!(
            "Skills Hub returned redirect status {} (redirects disabled).",
            resp.status()
        ));
        return;
    }
    if !resp.status().is_success() {
        state.note(format_args!("Skills Hub returned status {}", resp.status()));
        return;
    }
    match read_bounded_json(resp, MAX_LEGACY_HUB_JSON_BYTES).await {
        Ok(data) => display_legacy_hub_results(&data, state),
        Err(HubJsonError::Oversized) => state.note(format_args!(
            "Skills Hub response exceeded {MAX_LEGACY_HUB_JSON_BYTES}-byte limit."
        )),
        Err(HubJsonError::Read(err)) => {
            state.note(format_args!("Could not read Skills Hub response: {err}"));
        }
        Err(HubJsonError::InvalidJson) => {}
    }
}

async fn search_legacy_hub_stage<F: FnMut(std::fmt::Arguments<'_>)>(
    client: Result<reqwest::Client, reqwest::Error>,
    hub_url: &str,
    query: &str,
    state: &mut SearchState<F>,
) {
    let Ok(client) = client else {
        state.note(format_args!("Could not initialise the Skills Hub client."));
        return;
    };
    match client
        .get(hub_url)
        .query(&[("q", query)])
        .timeout(LEGACY_HUB_TIMEOUT)
        .send()
        .await
    {
        Ok(resp) => handle_legacy_hub_response(resp, state).await,
        Err(e) => state.note(format_args!(
            "Could not reach Skills Hub: {}",
            e.without_url()
        )),
    }
}

async fn search_skills_sh_stage<F: FnMut(std::fmt::Arguments<'_>)>(
    client: &reqwest::Client,
    skills_sh_url: &str,
    query: &str,
    state: &mut SearchState<F>,
) {
    let Ok(hits) = search_skills_sh_registry(client, skills_sh_url, query, 20).await else {
        return;
    };
    state.searched.push("Skills.sh");
    if hits.is_empty() {
        return;
    }
    state.displayed = true;
    state.show(format_args!("\nSkills.sh fallback matches:"));
    for (name, identifier) in hits {
        state.show(format_args!("  \u{2022} {name} \u{2014} {identifier}"));
    }
    state.show(format_args!(
        "\nInstall with: reformed skills install skills.sh/<owner/repo/skill>"
    ));
}

async fn search_taps_stage<T: SkillTapSource, F: FnMut(std::fmt::Arguments<'_>)>(
    tap_source: &T,
    home: &Path,
    query: &str,
    state: &mut SearchState<F>,
) -> Result<(), AgentError> {
    let taps_file = home.join("skill_taps.json");
    let subs_file = home.join("skills").join("subscriptions.json");
    let taps = effective_skill_taps(&taps_file, &subs_file);
    let fallback = search_skills_via_taps(tap_source, &taps, query, 20).await?;
    if fallback.is_empty() {
        let mut sources = state.searched.join(", ");
        if !sources.is_empty() {
            sources.push_str(" or ");
        }
        state.show(format_args!(
            "No matches found for \"{query}\" in {sources}skill taps."
        ));
    } else {
        state.show(format_args!("\nTap-backed matches:"));
        for (name, source) in fallback {
            state.show(format_args!("  \u{2022} {name} \u{2014} {source}"));
        }
        state.show(format_args!(
            "\nInstall with: reformed skills install <name> or reformed skills install <owner/repo/path>"
        ));
    }
    Ok(())
}

pub(super) async fn search<T: SkillTapSource>(
    query: &str,
    home: &Path,
    [index_url, hub_url, skills_sh_url]: [&str; 3],
    create_client: impl FnOnce() -> reqwest::Client,
    tap_source: impl FnOnce(&reqwest::Client) -> T,
    display: impl FnMut(std::fmt::Arguments<'_>),
) -> Result<(), AgentError> {
    let mut state = SearchState {
        searched: Vec::new(),
        displayed: false,
        display,
    };
    if query.is_empty() {
        state.show(format_args!("Usage: reformed skills search <query>"));
        return Ok(());
    }
    state.show(format_args!("Searching registries for: \"{query}\"..."));
    let client = create_client();
    search_index_stage(&client, index_url, query, &mut state).await;
    let hub_client = build_legacy_hub_client(hub_url);
    search_legacy_hub_stage(hub_client, hub_url, query, &mut state).await;
    if !state.displayed {
        search_skills_sh_stage(&client, skills_sh_url, query, &mut state).await;
    }
    if !state.displayed {
        search_taps_stage(&tap_source(&client), home, query, &mut state).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fmt::Write;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    struct FixtureTap;

    impl SkillTapSource for FixtureTap {
        async fn branch_and_tree(
            &self,
            repo: &str,
        ) -> Result<(String, Vec<GitHubTreeEntry>), AgentError> {
            let entries = if repo == "fixture/reporting" {
                vec![GitHubTreeEntry {
                    kind: "blob".into(),
                    path: "skills/report-review/SKILL.md".into(),
                }]
            } else {
                Vec::new()
            };
            Ok(("main".into(), entries))
        }
    }

    fn index_with_matches() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "skills": [
                {
                    "name": "report-audit",
                    "identifier": "report-audit",
                    "source": "clawhub",
                    "description": " "
                },
                {
                    "name": "report",
                    "identifier": "official/report",
                    "source": "official",
                    "path": "skills/report",
                    "description": " Renders report summaries. "
                }
            ]
        }))
    }

    async fn mount_search_mocks(
        server: &MockServer,
        index: ResponseTemplate,
        hub: Option<ResponseTemplate>,
        fallback: Option<ResponseTemplate>,
    ) -> (String, Vec<&'static str>, u64) {
        let mut expected_paths = vec!["/index"];
        Mock::given(method("GET"))
            .and(path("/index"))
            .respond_with(index)
            .expect(1)
            .mount(server)
            .await;
        let hub_url = if let Some(response) = hub {
            expected_paths.push("/hub");
            Mock::given(method("GET"))
                .and(path("/hub"))
                .and(query_param("q", "report"))
                .respond_with(response)
                .expect(1)
                .mount(server)
                .await;
            format!("{}/hub", server.uri())
        } else {
            "invalid URL".into()
        };
        let requests = u64::from(fallback.is_some());
        if requests == 1 {
            expected_paths.push("/fallback");
        }
        Mock::given(method("GET"))
            .and(path("/fallback"))
            .and(query_param("q", "report"))
            .and(query_param("limit", "20"))
            .respond_with(fallback.unwrap_or_else(|| ResponseTemplate::new(500)))
            .expect(requests)
            .mount(server)
            .await;
        (hub_url, expected_paths, requests)
    }

    pub(super) async fn search_fixture(
        index: ResponseTemplate,
        hub: Option<ResponseTemplate>,
        fallback: Option<ResponseTemplate>,
        configure_tap: bool,
    ) -> String {
        let home = tempfile::tempdir().expect("tempdir");
        if configure_tap {
            write_skill_taps(
                &home.path().join("skill_taps.json"),
                &["fixture/reporting".into()],
            )
            .expect("write taps");
        }
        let server = MockServer::start().await;
        let (hub_url, expected_paths, requests) =
            mount_search_mocks(&server, index, hub, fallback).await;
        let mut output = String::new();
        search(
            "report",
            home.path(),
            [
                &format!("{}/index", server.uri()),
                &hub_url,
                &format!("{}/fallback", server.uri()),
            ],
            bounds_tests::no_proxy_client,
            |_| {
                assert_eq!(requests, 1, "tap lookup followed a registry match");
                FixtureTap
            },
            |line| writeln!(&mut output, "{line}").expect("write output"),
        )
        .await
        .expect("search");
        server.verify().await;
        let received = server.received_requests().await.expect("received requests");
        let actual_paths: Vec<_> = received.iter().map(|request| request.url.path()).collect();
        assert_eq!(actual_paths, expected_paths);
        output
    }

    #[tokio::test]
    async fn search_displays_ranked_index_matches_before_legacy_matches() {
        let hub = ResponseTemplate::new(200).set_body_json(json!({
            "results": [
                {"name": "report-archive", "description": "Older releases", "version": "1.2"},
                {}
            ]
        }));
        let output = search_fixture(index_with_matches(), Some(hub), None, false).await;
        assert_eq!(
            output,
            concat!(
                "Searching registries for: \"report\"...\n",
                "Multi-registry matches:\n",
                "  • [official] official/report — Renders report summaries.\n",
                "  • [clawhub] report-audit — (no description)\n",
                "\nInstall with: reformed skills install <identifier> (example: skills.sh/anthropics/skills/skill-creator)\n",
                "\nLegacy Skills Hub matches:\n",
                "  • report-archive (v1.2) — Older releases\n",
                "  • ? (v?) — \n",
                "\nInstall with: reformed skills install <name>\n",
            )
        );
    }

    #[tokio::test]
    async fn search_keeps_index_matches_when_the_legacy_hub_has_no_results() {
        for hub in [
            Some(ResponseTemplate::new(200).set_body_json(json!({"results": []}))),
            Some(ResponseTemplate::new(200).set_body_json(json!({"entries": []}))),
            Some(ResponseTemplate::new(503)),
            None,
        ] {
            let output = search_fixture(index_with_matches(), hub, None, false).await;
            assert!(output.contains("[official] official/report — Renders report summaries."));
            assert!(!output.contains("No skills found"));
            assert!(!output.contains("Skills Hub"));
            assert!(!output.contains("tap-backed"));
        }
    }

    #[tokio::test]
    async fn search_stops_after_a_match_from_the_legacy_hub_alone() {
        let output = search_fixture(
            ResponseTemplate::new(200).set_body_json(json!({"skills": []})),
            Some(ResponseTemplate::new(200).set_body_json(json!({
                "results": [{"name": "report-archive", "version": "1.2"}]
            }))),
            None,
            false,
        )
        .await;
        assert!(output.contains("Legacy Skills Hub matches:\n  • report-archive (v1.2)"));
    }

    #[tokio::test]
    async fn search_uses_skills_sh_after_an_empty_legacy_hub() {
        let hub = ResponseTemplate::new(200).set_body_json(json!({"results": []}));
        let fallback = ResponseTemplate::new(200).set_body_json(json!({
            "skills": [{"id": "fixture/catalogue/report-snapshot", "name": "Report snapshots"}]
        }));
        let output = search_fixture(
            ResponseTemplate::new(200).set_body_json(json!({"skills": []})),
            Some(hub),
            Some(fallback),
            false,
        )
        .await;
        assert_eq!(
            output,
            concat!(
                "Searching registries for: \"report\"...\n",
                "\nSkills.sh fallback matches:\n",
                "  • Report snapshots — skills.sh/fixture/catalogue/report-snapshot\n",
                "\nInstall with: reformed skills install skills.sh/<owner/repo/skill>\n",
            )
        );
    }
}
