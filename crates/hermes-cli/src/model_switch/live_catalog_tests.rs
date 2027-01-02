// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::time::Duration;

use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::test_env_lock;

#[test]
fn bf16_catalog_credentials_validate_env_overrides() {
    let _lock = test_env_lock::lock();
    let _env = test_env_lock::EnvGuard::capture(&["BF16_API_KEY", "BF16_BASE_URL"]);
    std::env::remove_var("BF16_API_KEY");
    std::env::remove_var("BF16_BASE_URL");

    assert_eq!(openai_compatible_catalog_credentials("bf16"), None);

    std::env::set_var("BF16_API_KEY", " bf16-token ");
    assert_eq!(
        openai_compatible_catalog_credentials("bf16"),
        Some((
            "https://api.bf16.ai/v1".to_string(),
            "bf16-token".to_string()
        ))
    );

    std::env::set_var("BF16_BASE_URL", "https://1.0.0.1/v1");
    assert_eq!(
        openai_compatible_catalog_credentials("bf16"),
        Some(("https://1.0.0.1/v1".to_string(), "bf16-token".to_string()))
    );

    for bad_url in [
        " https://1.0.0.1/v1 ",
        "http://1.1.1.1/v1",
        "https://127.0.0.1/v1",
        "https://169.254.169.254/v1",
        "https://metadata.google.internal/v1",
        "not-a-url",
    ] {
        std::env::set_var("BF16_BASE_URL", bad_url);
        assert_eq!(
            openai_compatible_catalog_credentials("bf16"),
            None,
            "bf16 must reject {bad_url}"
        );
    }
}

#[test]
fn bf16_catalog_request_omits_query_and_preserves_colon_bearing_ids() {
    assert_eq!(
        openai_compatible_models_url("bf16", "https://api.bf16.ai/v1/"),
        "https://api.bf16.ai/v1/models"
    );
    assert_eq!(
        openai_compatible_models_url("deepinfra", "https://1.1.1.1/v1"),
        "https://1.1.1.1/v1/models?output_modalities=all"
    );

    let payload = json!({
        "data": [
            {"id": "bf16/auto"},
            {"id": "bf16/auto:fast"},
            {"id": "bf16/auto:coding"},
            {"id": "bf16/auto:reasoning"},
            {"id": "bf16/auto:fast"}
        ]
    });
    assert_eq!(
        catalog_model_ids("bf16", &payload),
        vec![
            "bf16/auto",
            "bf16/auto:fast",
            "bf16/auto:coding",
            "bf16/auto:reasoning"
        ]
    );
}

#[test]
fn trustedrouter_catalog_credentials_use_its_key_and_address() {
    let _lock = test_env_lock::lock();
    let _env =
        test_env_lock::EnvGuard::capture(&["TRUSTEDROUTER_API_KEY", "TRUSTEDROUTER_BASE_URL"]);
    std::env::remove_var("TRUSTEDROUTER_API_KEY");
    std::env::remove_var("TRUSTEDROUTER_BASE_URL");
    assert_eq!(openai_compatible_catalog_credentials("trustedrouter"), None);

    std::env::set_var("TRUSTEDROUTER_API_KEY", " tr-token ");
    let pair = |url: &str| Some((url.to_string(), "tr-token".to_string()));
    assert_eq!(
        openai_compatible_catalog_credentials("trustedrouter"),
        pair("https://api.trustedrouter.com/v1")
    );
    std::env::set_var("TRUSTEDROUTER_BASE_URL", "https://1.0.0.1/v1");
    assert_eq!(
        openai_compatible_catalog_credentials("trustedrouter"),
        pair("https://1.0.0.1/v1")
    );
}

#[test]
fn trustedrouter_catalog_lists_tool_models_with_the_bundled_ones_first() {
    assert_eq!(
        openai_compatible_models_url("trustedrouter", "https://api.trustedrouter.com/v1"),
        "https://api.trustedrouter.com/v1/models?output_modalities=text"
    );
    let payload = json!({
        "data": [
            {"id": "vendor/listed-first", "supported_parameters": ["max_tokens", "tools"]},
            {"id": "vendor/no-tools", "supported_parameters": ["max_tokens"]},
            {"id": "vendor/undeclared"},
            {"id": "trustedrouter/cheap", "supported_parameters": ["tools"]},
            {"id": "trustedrouter/auto", "supported_parameters": ["tools"]}
        ]
    });
    assert_eq!(
        catalog_model_ids("trustedrouter", &payload),
        [
            "trustedrouter/auto",
            "trustedrouter/cheap",
            "vendor/listed-first",
            "vendor/undeclared"
        ]
    );
}

#[test]
fn aiapi_network_catalog_uses_its_key_and_lists_text_models_with_tools() {
    let _lock = test_env_lock::lock();
    let _env = test_env_lock::EnvGuard::capture(&["AIAPI_NETWORK_API_KEY", "AIAPI_NETWORK_BASE_URL"]);
    std::env::remove_var("AIAPI_NETWORK_API_KEY");
    std::env::remove_var("AIAPI_NETWORK_BASE_URL");
    assert_eq!(openai_compatible_catalog_credentials("aiapi-network"), None);

    std::env::set_var("AIAPI_NETWORK_API_KEY", " aiapi-token ");
    let pair = |url: &str| Some((url.to_string(), "aiapi-token".to_string()));
    assert_eq!(
        openai_compatible_catalog_credentials("aiapi-network"),
        pair("https://api.aiapi.network/v1")
    );
    std::env::set_var("AIAPI_NETWORK_BASE_URL", "https://1.0.0.1/v1");
    assert_eq!(
        openai_compatible_catalog_credentials("aiapi-network"),
        pair("https://1.0.0.1/v1")
    );

    assert_eq!(
        openai_compatible_models_url("aiapi-network", "https://api.aiapi.network/v1"),
        "https://api.aiapi.network/v1/models"
    );
    let payload = json!({
        "data": [
            {"id": "text-with-tools", "type": "text", "features": ["tools"]},
            {"id": "text-only", "type": "text", "features": ["structured_output"]},
            {"id": "text-undeclared", "type": "text"},
            {"id": "picture", "type": "image", "features": ["tools"]},
            {"id": "vectors", "type": "embeddings"}
        ]
    });
    assert_eq!(catalog_model_ids("aiapi-network", &payload), ["text-with-tools"]);
}

#[tokio::test]
async fn trustedrouter_catalog_may_be_larger_than_other_listings() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": "vendor/listed", "description": "x".repeat(3 * 1024 * 1024)}]
        })))
        .expect(2)
        .mount(&server)
        .await;

    let listed =
        fetch_openai_compatible_live_models("trustedrouter", &server.uri(), Some("fixture")).await;
    assert_eq!(listed, ["vendor/listed"]);
    let refused = fetch_openai_compatible_live_models("bf16", &server.uri(), Some("fixture")).await;
    assert!(refused.is_empty(), "other listings keep the usual limit");
    // 2 MiB by default; 8 MiB only for TrustedRouter.
    assert_eq!(live_catalog_http_policy().max_response_bytes, 2_097_152);
    assert_eq!(
        live_catalog_http_policy_for("trustedrouter").max_response_bytes,
        8_388_608
    );
    server.verify().await;
}

#[tokio::test]
async fn catalog_http_client_refuses_redirects() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/redirected", server.uri())),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/redirected"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "redirected-model"}]})),
        )
        .expect(0)
        .mount(&server)
        .await;

    let models =
        fetch_openai_compatible_live_models("bf16", &server.uri(), Some("bf16-secret")).await;
    assert!(models.is_empty(), "3xx redirects must not be followed");
    server.verify().await;
}

#[tokio::test]
async fn catalog_http_client_times_out_on_stalled_endpoint() {
    let mut policy = live_catalog_http_policy();
    assert!(policy.total_timeout <= Duration::from_secs(15));
    assert!(policy.connect_timeout <= policy.total_timeout);

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(5))
                .set_body_json(json!({"data": [{"id": "slow-model"}]})),
        )
        .mount(&server)
        .await;

    policy.total_timeout = Duration::from_millis(120);
    policy.connect_timeout = policy.total_timeout;
    let endpoint = openai_compatible_models_endpoint("bf16", &server.uri()).unwrap();
    let models = tokio::time::timeout(
        Duration::from_secs(2),
        fetch_model_catalog_ids_with_policy("bf16", &endpoint, Some("bf16-secret"), &policy),
    )
    .await
    .expect("catalog fetch should respect bounded timeout");
    assert!(models.is_empty(), "stalled catalog should return empty");
}

#[tokio::test]
async fn local_override_models_endpoint_pins_lan_addrs_and_skips_literal_dns() {
    use std::net::SocketAddr;

    let localhost = local_override_models_endpoint("http://localhost:11434/v1")
        .await
        .unwrap();
    assert!(localhost.pinned_addrs().is_empty());
    assert_eq!(localhost.pinned_localhost_port(), Some(11434));
    let literal = local_override_models_endpoint_with("http://127.0.0.1:11434/v1", |_, _| async {
        panic!("IP literal must not trigger DNS lookup")
    })
    .await
    .unwrap();
    assert!(literal.pinned_addrs().is_empty());

    let lan: SocketAddr = "10.0.0.5:11434".parse().unwrap();
    let pinned = local_override_models_endpoint_with(
        "http://lan.example:11434/v1",
        |_host, port| async move {
            assert_eq!(port, 11434);
            Ok(vec![lan])
        },
    )
    .await
    .unwrap();
    assert_eq!(pinned.pinned_addrs(), &[lan]);
}

#[tokio::test]
async fn local_override_models_endpoint_rejects_empty_metadata_and_failed_dns() {
    use crate::auth_http::AuthHttpError;
    use std::net::SocketAddr;

    assert!(matches!(
        local_override_models_endpoint("http://nonexistent.invalid:11434/v1").await,
        Err(AuthHttpError::InvalidUrl(_))
    ));
    assert!(matches!(
        local_override_models_endpoint_with("http://lan.example:11434/v1", |_, _| async {
            Ok(Vec::new())
        })
        .await,
        Err(AuthHttpError::InvalidUrl(_))
    ));
    let meta: SocketAddr = "169.254.169.254:80".parse().unwrap();
    assert!(matches!(
        local_override_models_endpoint_with(
            "http://lan.example:11434/v1",
            move |_, _| async move { Ok(vec![meta]) }
        )
        .await,
        Err(AuthHttpError::InvalidUrl(_))
    ));
    assert!(matches!(
        local_override_models_endpoint_with("http://lan.example:11434/v1", |_, _| async {
            Err(std::io::Error::other("dns fail"))
        })
        .await,
        Err(AuthHttpError::InvalidUrl(_))
    ));
}
