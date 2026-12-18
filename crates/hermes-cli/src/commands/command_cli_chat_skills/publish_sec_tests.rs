use super::*;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const VALID_SKILL_MD: &str = "---\nname: demo-skill\nversion: 1.2.0\ndescription: sample skill\ncategory: tools\n---\n# Demo\n";
const SYNTHETIC_TOKEN: &str = "synthetic-hub-bearer-token-value";

fn synthetic_pack(
    _skill_name: &str,
    _skill_path: &Path,
) -> Result<Vec<u8>, hermes_core::AgentError> {
    Ok(b"synthetic-tar-gz".to_vec())
}

async fn create_fixture(skill_md: &str, token: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create tempdir");
    let skill_dir = dir.path().join("skills").join("demo-skill");
    tokio::fs::create_dir_all(&skill_dir)
        .await
        .expect("create skill dir");
    tokio::fs::write(skill_dir.join("SKILL.md"), skill_md)
        .await
        .expect("write SKILL.md");
    if let Some(tok) = token {
        tokio::fs::write(dir.path().join("hub_token"), tok)
            .await
            .expect("write hub_token");
    }
    dir
}

async fn run_publish_fixture(
    dir: &tempfile::TempDir,
    skill: &str,
    endpoint: &str,
) -> (Result<(), hermes_core::AgentError>, String) {
    let mut out = String::new();
    let res = run_publish(
        Some(skill.to_owned()),
        &dir.path().join("skills"),
        dir.path(),
        endpoint,
        synthetic_pack,
        &mut out,
    )
    .await;
    (res, out)
}

#[test]
fn publish_multipart_rejects_invalid_mime_types_and_sanitizes_empty_token() {
    let meta = PublishMeta {
        name: "demo-skill".into(),
        version: "1.0.0".into(),
        description: "desc".into(),
        category: "tools".into(),
    };
    let bad_tar = build_publish_multipart(vec![1, 2], &meta, "", "application/json");
    assert!(matches!(
        bad_tar,
        Err(hermes_core::AgentError::Config(ref msg)) if msg.contains("Invalid tarball MIME type")
    ));
    let bad_meta = build_publish_multipart(vec![1, 2], &meta, "application/gzip", "");
    assert!(matches!(
        bad_meta,
        Err(hermes_core::AgentError::Config(ref msg)) if msg.contains("Invalid metadata MIME type")
    ));
    assert_eq!(sanitize_publish_error(b"plain", false, ""), "plain");
}

#[tokio::test]
async fn publish_succeeds_and_reports_conflict_and_unauthorized() {
    let dir = create_fixture(VALID_SKILL_MD, Some(SYNTHETIC_TOKEN)).await;
    let auth = format!("Bearer {SYNTHETIC_TOKEN}");
    for (code, require_auth, expected) in [
        (200, true, "Published successfully!"),
        (409, false, "already exists on Skills Hub"),
        (401, false, "Unauthorized. Hub token may be expired."),
    ] {
        let srv = MockServer::start().await;
        let mut mock = Mock::given(method("POST")).and(path("/api/v1/skills"));
        if require_auth {
            mock = mock.and(header("authorization", auth.as_str()));
        }
        mock.respond_with(ResponseTemplate::new(code))
            .expect(1)
            .mount(&srv)
            .await;
        let ep = format!("{}/api/v1/skills", srv.uri());
        let (res, out) = run_publish_fixture(&dir, "demo-skill", &ep).await;
        assert!(
            res.is_ok() && out.contains(expected),
            "{code}: {res:?} {out}"
        );
    }
}

#[tokio::test]
async fn publish_refuses_redirects_and_never_forwards_bearer_token() {
    let dir = create_fixture(VALID_SKILL_MD, Some(SYNTHETIC_TOKEN)).await;
    let target = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&target)
        .await;
    let redir = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/skills"))
        .respond_with(
            ResponseTemplate::new(307).insert_header("location", format!("{}/steal", target.uri())),
        )
        .expect(1)
        .mount(&redir)
        .await;
    let ep = format!("{}/api/v1/skills", redir.uri());
    let (res, out) = run_publish_fixture(&dir, "demo-skill", &ep).await;
    assert!(res.is_ok(), "{res:?}");
    assert!(out.contains("unexpected redirect"), "{out}");
    assert!(!out.contains(SYNTHETIC_TOKEN), "{out}");
    target.verify().await;
}

#[tokio::test]
async fn publish_caps_error_body_redacts_token_and_bypasses_proxy_on_localhost() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&["HTTP_PROXY", "ALL_PROXY", "NO_PROXY"]);
    let dir = create_fixture(VALID_SKILL_MD, Some(SYNTHETIC_TOKEN)).await;

    let proxy = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&proxy)
        .await;
    std::env::set_var("HTTP_PROXY", proxy.uri());
    std::env::set_var("ALL_PROXY", proxy.uri());
    std::env::remove_var("NO_PROXY");

    let srv = MockServer::start().await;
    let mut huge_body = format!("echoed={SYNTHETIC_TOKEN}:");
    huge_body.push_str(&"z".repeat(48 * 1024));
    Mock::given(method("POST"))
        .and(path("/api/v1/skills"))
        .respond_with(ResponseTemplate::new(500).set_body_string(huge_body))
        .expect(1)
        .mount(&srv)
        .await;
    let ep = format!(
        "{}/api/v1/skills",
        srv.uri().replace("127.0.0.1", "localhost")
    );
    let (res, out) = run_publish_fixture(&dir, "demo-skill", &ep).await;
    assert!(
        res.is_ok() && out.contains("Upload failed (HTTP 500"),
        "{res:?} {out}"
    );
    assert!(
        out.contains("[REDACTED]") && out.contains("...[truncated]"),
        "{out}"
    );
    assert!(
        !out.contains(SYNTHETIC_TOKEN) && out.len() < 34 * 1024,
        "{out}"
    );
    proxy.verify().await;
}

#[tokio::test]
async fn publish_validates_missing_skill_and_incomplete_frontmatter() {
    let dir = create_fixture("# no frontmatter\n", None).await;
    let (missing, _) = run_publish_fixture(&dir, "missing-skill", SKILLS_HUB_PUBLISH_URL).await;
    assert!(missing.is_err());

    let (res, out) = run_publish_fixture(&dir, "demo-skill", SKILLS_HUB_PUBLISH_URL).await;
    assert!(res.is_ok(), "{res:?}");
    assert!(out.contains("Missing: name, version, description, category"));
}

#[tokio::test]
async fn publish_reports_missing_and_unreadable_token_or_skill_md() {
    let dir = create_fixture(VALID_SKILL_MD, None).await;
    let (no_tok, out) = run_publish_fixture(&dir, "demo-skill", SKILLS_HUB_PUBLISH_URL).await;
    assert!(
        no_tok.is_ok() && out.contains("No hub token found"),
        "{no_tok:?} {out}"
    );

    tokio::fs::create_dir_all(dir.path().join("hub_token"))
        .await
        .expect("create blocking hub_token dir");
    let (tok_err, _) = run_publish_fixture(&dir, "demo-skill", SKILLS_HUB_PUBLISH_URL).await;
    assert!(matches!(
        tok_err,
        Err(hermes_core::AgentError::Io(ref msg)) if msg.contains("Token read error:")
    ));

    tokio::fs::create_dir_all(dir.path().join("skills").join("bad-md").join("SKILL.md"))
        .await
        .expect("create blocking SKILL.md dir");
    let (md_err, _) = run_publish_fixture(&dir, "bad-md", SKILLS_HUB_PUBLISH_URL).await;
    assert!(matches!(
        md_err,
        Err(hermes_core::AgentError::Io(ref msg)) if msg.contains("Read error:")
    ));
}

#[tokio::test]
async fn publish_rejects_bad_token_bad_url_and_handles_unreachable_hub() {
    let dir_empty = create_fixture(VALID_SKILL_MD, Some("   ")).await;
    let (empty_tok, _) =
        run_publish_fixture(&dir_empty, "demo-skill", SKILLS_HUB_PUBLISH_URL).await;
    assert!(empty_tok.is_err());

    let dir = create_fixture(VALID_SKILL_MD, Some(SYNTHETIC_TOKEN)).await;
    let (bad_url, _) =
        run_publish_fixture(&dir, "demo-skill", "http://agentskills.io/api/v1/skills").await;
    assert!(matches!(
        bad_url,
        Err(hermes_core::AgentError::Config(ref msg)) if msg.contains("Invalid Skills Hub URL")
    ));

    let closed = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind closed port");
    let addr = closed.local_addr().expect("closed addr");
    drop(closed);
    let ep = format!("http://{addr}/api/v1/skills");
    let (unreachable, out) = run_publish_fixture(&dir, "demo-skill", &ep).await;
    assert!(unreachable.is_ok(), "{unreachable:?}");
    assert!(out.contains("Could not reach Skills Hub:") && !out.contains(SYNTHETIC_TOKEN));
}

#[tokio::test]
async fn cli_skills_install_update_and_publish_dispatch_paths() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env =
        crate::test_env_lock::EnvGuard::capture(&["HERMES_HOME", "HERMES_SKILLS_TIER_BYPASS"]);
    let home = create_fixture(VALID_SKILL_MD, None).await;
    let skills_dir = home.path().join("skills");
    let state_dir = skills_dir.join(".hub");
    tokio::fs::create_dir_all(&state_dir)
        .await
        .expect("state dir");
    let lock = serde_json::json!({
        "version": 1,
        "installed": [{
            "name": "retired-demo", "source": "retired", "identifier": "retired/demo",
            "trust_level": "community", "scan_verdict": "clean",
            "content_hash": "0000000000000000", "install_path": "retired-demo",
            "installed_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z"
        }]
    });
    tokio::fs::write(state_dir.join("lock.json"), lock.to_string())
        .await
        .expect("write lock.json");
    tokio::fs::create_dir_all(skills_dir.join("no-md"))
        .await
        .expect("create no-md skill");
    std::env::set_var("HERMES_HOME", home.path());
    std::env::set_var("HERMES_SKILLS_TIER_BYPASS", "1");

    for (action, arg, expect_ok) in [
        ("install", Some("github/bad"), false),
        ("update", None, true),
        ("publish", None, false),
        ("publish", Some("no-md"), true),
        ("publish", Some("demo-skill"), true),
    ] {
        let res = crate::commands::handle_cli_skills(
            Some(action.into()),
            arg.map(str::to_owned),
            None,
            false,
            false,
            false,
        )
        .await;
        assert_eq!(res.is_ok(), expect_ok, "action={action} res={res:?}");
    }
}
