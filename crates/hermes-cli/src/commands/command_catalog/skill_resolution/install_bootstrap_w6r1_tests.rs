use super::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct OfflineDns;

impl reqwest::dns::Resolve for OfflineDns {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Err(std::io::Error::other("DNS disabled in this test").into()) })
    }
}

fn locked_entry(source: &str, identifier: &str) -> SkillHubInstalledEntry {
    serde_json::from_value(serde_json::json!({
        "name": identifier.rsplit('/').next(),
        "source": source,
        "identifier": identifier,
        "trust_level": "builtin",
        "scan_verdict": "clean",
        "content_hash": "sha256:fixture",
        "install_path": "calendar",
        "installed_at": "2025-01-01T00:00:00Z",
        "updated_at": "2025-01-01T00:00:00Z"
    }))
    .expect("locked skill entry")
}

#[tokio::test]
async fn registry_and_github_prefixed_lock_entries_reach_their_skill_hosts() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/skills-index.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "skills": [
                {
                    "name": "calendar", "source": "fixture-registry", "identifier": "calendar",
                    "repo": "croft-manor/cabinet", "path": "skills/calendar"
                },
                {"name": "atlas", "source": "lobehub", "identifier": "lobehub/atlas"},
                {"name": "estuary", "source": "clawhub", "identifier": "estuary"}
            ]
        })))
        .expect(3)
        .mount(&server)
        .await;
    // Only the index server is reachable: every skill host fails at DNS, so
    // each error names the host and path the lock entry resolved to.
    let client = reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(std::sync::Arc::new(OfflineDns))
        .build()
        .expect("build offline client");
    let index_url = format!("{}/skills-index.json", server.uri());

    for (source, identifier, diagnostic, target) in [
        (
            "github",
            "github/croft-manor/cabinet/skills/calendar",
            "GitHub request failed for croft-manor/cabinet:",
            "api.github.com/repos/croft-manor/cabinet",
        ),
        (
            "fixture-registry",
            "calendar",
            "GitHub request failed for croft-manor/cabinet:",
            "api.github.com/repos/croft-manor/cabinet",
        ),
        (
            "LobeHub",
            "atlas",
            "LobeHub request failed:",
            "chat-agents.lobehub.com/atlas.json",
        ),
        (
            "ClawHub",
            "estuary",
            "ClawHub detail request failed:",
            "clawhub.ai/api/v1/skills/estuary",
        ),
    ] {
        let entry = locked_entry(source, identifier);
        let error = fetch_bundle_for_lock_entry_from_index(&client, &entry, &[], &index_url)
            .await
            .expect_err("skill hosts are offline");
        assert!(
            matches!(
                &error,
                AgentError::Config(message)
                    if message.starts_with(diagnostic) && message.contains(target)
            ),
            "{source} returned {error}"
        );
    }
}
