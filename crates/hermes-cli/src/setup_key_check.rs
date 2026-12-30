// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Offers to test a typed provider key before `reformed setup` saves it.

use std::io::{self, BufRead, Write};
use std::path::Path;

use hermes_agent::provider_profiles::provider_base_url_from_env;
use hermes_config::loader::expand_env_refs_in_str;
use hermes_config::{load_user_config_file, try_load_effective_config_yaml_value};
use hermes_provider_runtime::{
    active_llm_provider_entry, supports_api_key_verification, verify_api_key,
    ApiKeyVerificationRequest, ApiKeyVerificationStatus, CloudEscalationPolicy,
};

use crate::secret_input::read_secret;

/// The provider picked in setup.
pub struct SetupProvider<'a> {
    pub id: &'a str,
    pub label: &'a str,
    /// Setup's default model, with or without the `<id>:` prefix.
    pub model: &'a str,
    /// The address setup saves for this provider, if it saves one.
    pub base_url: Option<&'a str>,
}

/// Offers to test `api_key` and returns the key to save, with the address it was tested at.
///
/// A key that fails the test can be retyped or kept, so setup still works offline.
///
/// # Errors
///
/// Returns an error when a prompt cannot be written.
pub async fn offer_key_check(
    input: &mut impl BufRead,
    output: &mut impl Write,
    config_path: &Path,
    provider: &SetupProvider<'_>,
    mut api_key: String,
) -> io::Result<(String, Option<String>)> {
    // The Gemini sign-in address takes no key, and without a model there is nothing to ask for.
    if !supports_api_key_verification(provider.id)
        || provider.id == "google-gemini-cli"
        || provider.model.is_empty()
    {
        return Ok((api_key, None));
    }
    let mut request = verification_request(config_path, provider);
    // Setup saves the address as written, which can be `${NAME}`.
    let address = request.base_url.clone();
    request.base_url = address.as_deref().map(expand_env_refs_in_str);
    let label = destination(provider, request.base_url.as_deref());
    let question = format!("Test this key with {label} now? It sends one short request. [Y/n]: ");
    if ask(input, output, &question)?.is_none_or(|answer| is_no(&answer)) {
        return Ok((api_key, None));
    }
    loop {
        request.api_key.clone_from(&api_key);
        let result = verify_api_key(&request).await;
        match result.status {
            ApiKeyVerificationStatus::Valid => {
                writeln!(output, "  ✓ {label} accepted the key.")?;
                return Ok((api_key, address));
            }
            ApiKeyVerificationStatus::Unauthorized => {
                writeln!(output, "  ! {label} rejected the key.")?;
            }
            _ => writeln!(output, "  ! Could not confirm the key. {}", result.message)?,
        }
        match ask_again(input, output, "key")? {
            Some(retyped) => api_key = retyped,
            None => return Ok((api_key, address)),
        }
    }
}

/// Asks for a replacement, or returns `None` to keep the `secret` that was typed.
pub(crate) fn ask_again(
    input: &mut impl BufRead,
    output: &mut impl Write,
    secret: &str,
) -> io::Result<Option<String>> {
    let question = format!("Type a different {secret}, or press Enter to keep this one: ");
    write!(output, "{question}")?;
    output.flush()?;
    let retyped = read_secret(input).unwrap_or_default();
    Ok((!retyped.is_empty() && !is_no(&retyped)).then_some(retyped))
}

/// Asks and returns the trimmed answer, or `None` when the input has ended or cannot be read.
pub(crate) fn ask(
    input: &mut impl BufRead,
    output: &mut impl Write,
    question: &str,
) -> io::Result<Option<String>> {
    write!(output, "{question}")?;
    output.flush()?;
    let mut answer = String::new();
    let read = input.read_line(&mut answer).unwrap_or(0);
    Ok((read > 0).then(|| answer.trim().to_string()))
}

pub(crate) fn is_no(answer: &str) -> bool {
    matches!(answer.to_ascii_lowercase().as_str(), "n" | "no")
}

/// The provider's label, with the host when the key goes to an address setup did not choose.
fn destination(provider: &SetupProvider<'_>, base_url: Option<&str>) -> String {
    let host = base_url
        .filter(|url| Some(*url) != provider.base_url)
        .and_then(|url| reqwest::Url::parse(url).ok())
        .and_then(|url| url.host_str().map(str::to_string));
    match host {
        Some(host) => format!("{} at {host}", provider.label),
        None => provider.label.to_string(),
    }
}

fn verification_request(
    config_path: &Path,
    provider: &SetupProvider<'_>,
) -> ApiKeyVerificationRequest {
    let id = provider.id;
    let (saved_url, cloud_escalation) = saved_settings(config_path, id);
    // The key may belong to the person's own gateway, so its saved address comes first.
    // OpenRouter always uses its own.
    let base_url = (id != "openrouter")
        .then(|| {
            saved_url
                .or_else(|| provider.base_url.map(str::to_string))
                .or_else(|| provider_base_url_from_env(id))
        })
        .flatten();
    // The check has its own low-cost model for these 5.
    let has_check_model = matches!(
        id,
        "openai" | "anthropic" | "gemini" | "openrouter" | "trustedrouter"
    );
    let model = provider
        .model
        .strip_prefix(id)
        .and_then(|rest| rest.strip_prefix(':'))
        .unwrap_or(provider.model);
    ApiKeyVerificationRequest {
        provider: id.to_string(),
        api_key: String::new(),
        model: (!has_check_model).then(|| model.to_string()),
        base_url,
        // The address comes from the person's settings or setup's own table.
        allow_custom_base_url: true,
        timeout_seconds: None,
        cloud_escalation,
    }
}

/// The provider's saved address, and whether `safety.cloud_escalation` lets a request leave.
///
/// Settings that cannot be read or understood send nothing.
fn saved_settings(config_path: &Path, id: &str) -> (Option<String>, CloudEscalationPolicy) {
    let (Ok(config), Ok(managed), Ok(user)) = (
        try_load_effective_config_yaml_value(config_path),
        // Without a user file, only the managed settings are left.
        try_load_effective_config_yaml_value(Path::new("")),
        load_user_config_file(config_path),
    ) else {
        return (None, CloudEscalationPolicy::Never);
    };
    let config = config.unwrap_or_default();
    // Managed settings win, as they do in a chat.
    let base_url = managed
        .as_ref()
        .and_then(|managed| {
            managed
                .pointer(&format!("/llm_providers/{id}/base_url"))?
                .as_str()
        })
        .map(str::to_string)
        .or_else(|| active_llm_provider_entry(&user, id, id)?.1.base_url.clone());
    let allowed = config.get("safety").is_none_or(|safety| {
        safety.is_object()
            && safety
                .get("cloud_escalation")
                .is_none_or(|value| value.as_str().is_some_and(is_allow))
    });
    let policy = if allowed {
        CloudEscalationPolicy::Allow
    } else {
        CloudEscalationPolicy::Never
    };
    (base_url, policy)
}

fn is_allow(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("allow")
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{bearer_token, body_partial_json, method};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const FIRST: &str = "fixture-first-key";
    const SECOND: &str = "fixture-second-key";

    async fn check(id: &str, config: &str, answers: &[u8]) -> (String, String) {
        check_model(id, "deepseek:fixture-model", config, answers).await
    }

    async fn check_model(id: &str, model: &str, config: &str, answers: &[u8]) -> (String, String) {
        let home = tempfile::tempdir().unwrap();
        let config_path = home.path().join("config.yaml");
        std::fs::write(&config_path, config).unwrap();
        let provider = SetupProvider {
            id,
            label: "Fixture",
            model,
            // Nothing listens here, so a test that ignores the saved address fails.
            base_url: Some("http://127.0.0.1:1/v1"),
        };
        let mut input = answers;
        // The questions must end with the input: a loop fills this and fails, and never hangs.
        let mut output = io::Cursor::new([0; 2048]);
        let first = FIRST.to_string();
        let (kept, tested_at) =
            offer_key_check(&mut input, &mut output, &config_path, &provider, first)
                .await
                .unwrap();
        let written = usize::try_from(output.position()).unwrap();
        let output = String::from_utf8(output.get_ref()[..written].to_vec()).unwrap();
        assert_eq!(tested_at.is_some(), output.contains(" the key."));
        assert!(!output.contains(FIRST), "{output}");
        assert!(!output.contains(SECOND), "{output}");
        (kept, output)
    }

    fn saved_address(id: &str, server: &MockServer) -> String {
        format!(
            "llm_providers:\n  {id}:\n    base_url: {}/v1\n",
            server.uri()
        )
    }

    async fn respond(server: &MockServer, key: &str, status: u16) {
        let reply = serde_json::json!({
            "id": "1",
            "object": "chat.completion",
            "model": "fixture-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": format!("echo {key}")},
                "finish_reason": "stop"
            }]
        });
        Mock::given(method("POST"))
            .and(bearer_token(key))
            .respond_with(ResponseTemplate::new(status).set_body_json(reply))
            .expect(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn a_saved_address_from_the_environment_is_tested_and_kept_as_written() {
        let server = MockServer::start().await;
        respond(&server, FIRST, 200).await;
        std::env::set_var("SETUP_KEY_CHECK_FIXTURE_URL", server.uri());
        let written = "${SETUP_KEY_CHECK_FIXTURE_URL}/v1";
        let home = tempfile::tempdir().unwrap();
        let config_path = home.path().join("config.yaml");
        let config = format!("llm_providers:\n  openai:\n    base_url: {written}\n");
        std::fs::write(&config_path, config).unwrap();
        let provider = SetupProvider {
            id: "openai",
            label: "Fixture",
            model: "fixture-model",
            base_url: None,
        };
        let (mut input, mut output) = (&b"y\n"[..], Vec::new());

        let checked = offer_key_check(
            &mut input,
            &mut output,
            &config_path,
            &provider,
            FIRST.into(),
        )
        .await
        .unwrap();

        assert_eq!(checked, (FIRST.into(), Some(written.into())));
        let output = String::from_utf8(output).unwrap();
        assert!(
            output.contains("Fixture at 127.0.0.1 accepted the key."),
            "{output}"
        );
    }

    #[tokio::test]
    async fn a_rejected_key_can_be_retyped() {
        let server = MockServer::start().await;
        respond(&server, FIRST, 401).await;
        respond(&server, SECOND, 200).await;
        let config = saved_address("openai", &server);

        let answers = format!("\n{SECOND}\n");
        let (kept, output) = check("openai", &config, answers.as_bytes()).await;

        assert_eq!(kept, SECOND);
        assert!(
            output.contains("Fixture at 127.0.0.1 rejected the key."),
            "{output}"
        );
        assert!(
            output.contains("Fixture at 127.0.0.1 accepted the key."),
            "{output}"
        );
    }

    #[tokio::test]
    async fn an_unconfirmed_key_can_be_kept() {
        for answers in ["y\n", "y\n\n", "y\nNo\n"] {
            let server = MockServer::start().await;
            respond(&server, FIRST, 500).await;
            let config = saved_address("openai", &server);

            let (kept, output) = check("openai", &config, answers.as_bytes()).await;

            assert_eq!(kept, FIRST);
            assert!(output.contains("Could not confirm the key."), "{output}");
            assert!(!output.contains("rejected"), "{output}");
        }
    }

    #[tokio::test]
    async fn nothing_is_sent_without_a_yes() {
        let server = MockServer::start().await;
        let config = saved_address("openai", &server);
        for answers in [b"n\n".as_slice(), b" NO \n", b"", b"\xff\n"] {
            let (kept, output) = check("openai", &config, answers).await;
            assert_eq!(kept, FIRST);
            assert!(output.contains("Test this key with Fixture at 127.0.0.1 now?"));
            assert!(!output.contains("the key."), "{output}");
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn every_way_to_save_an_address_is_found() {
        for (id, saved) in [
            (
                "openai",
                "model:\n  provider: openai\n  default: x\n  base_url: URL\n",
            ),
            // The model's own address wins over the provider's, as it does in a chat.
            (
                "deepseek",
                "model:\n  provider: deepseek\n  default: x\n  base_url: URL\n\
                 llm_providers:\n  deepseek:\n    base_url: http://127.0.0.1:1/v1\n",
            ),
            ("openai", "providers:\n  openai:\n    base_url: URL\n"),
            (
                "deepseek",
                "llm_providers:\n  DeepSeek:\n    base_url: URL\n",
            ),
        ] {
            let server = MockServer::start().await;
            respond(&server, FIRST, 200).await;
            let config = saved.replace("URL", &format!("{}/v1", server.uri()));
            let (_, output) = check(id, &config, b"\n").await;
            assert!(output.contains("accepted the key."), "{saved}: {output}");
        }
    }

    #[test]
    fn a_managed_address_wins_over_the_saved_one() {
        // The child has its own managed folder, so no other test sees this file.
        if !crate::isolated_test_profile::enter(
            "setup_key_check::tests::a_managed_address_wins_over_the_saved_one",
        ) {
            return;
        }
        let address =
            |host: &str| format!("llm_providers:\n  openai:\n    base_url: https://{host}/v1\n");
        let managed = std::env::var("HERMES_MANAGED_DIR").unwrap();
        std::fs::write(
            Path::new(&managed).join("config.yaml"),
            address("managed.example"),
        )
        .unwrap();
        let home = tempfile::tempdir().unwrap();
        let config_path = home.path().join("config.yaml");
        std::fs::write(&config_path, address("saved.example")).unwrap();

        let (base_url, _) = saved_settings(&config_path, "openai");

        assert_eq!(base_url.as_deref(), Some("https://managed.example/v1"));
    }

    #[test]
    fn a_related_providers_address_is_not_used() {
        let home = tempfile::tempdir().unwrap();
        let config_path = home.path().join("config.yaml");
        let saved = "llm_providers:\n  qwen:\n    base_url: https://related.example/v1\n";
        std::fs::write(&config_path, saved).unwrap();
        let provider = SetupProvider {
            id: "alibaba-coding-plan",
            label: "Fixture",
            model: "alibaba-coding-plan:fixture-model",
            base_url: Some("https://setup.example/v1"),
        };
        let url = verification_request(&config_path, &provider).base_url;
        assert_eq!(url.as_deref(), provider.base_url);
        assert_eq!(destination(&provider, url.as_deref()), "Fixture");
    }

    #[tokio::test]
    async fn providers_without_a_key_test_are_not_offered_one() {
        for id in ["bedrock", "google-gemini-cli"] {
            assert_eq!(check(id, "", b"y\n").await, (FIRST.into(), String::new()));
        }
        let no_model = check_model("openai", "", "", b"y\n").await;
        assert_eq!(no_model, (FIRST.into(), String::new()));
    }

    #[tokio::test]
    async fn settings_that_keep_requests_local_are_respected() {
        for config in [
            "safety:\n  cloud_escalation: never\n",
            "safety:\n  cloud_escalation: 1\n",
            "safety: never\n",
            "safety: [",
        ] {
            // A public address, which the policy has to refuse before any request.
            let config = format!(
                "llm_providers:\n  openai:\n    base_url: https://provider.invalid/v1\n{config}"
            );
            let (_, output) = check("openai", &config, b"y\n").await;
            let refused = output.contains("cloud_escalation=never");
            assert!(refused || config.ends_with('['), "{config}: {output}");
            assert!(output.contains("Could not confirm the key."), "{output}");
        }
        for config in ["", "safety: {}\n", "safety:\n  cloud_escalation: Allow\n"] {
            let home = tempfile::tempdir().unwrap();
            let path = home.path().join("config.yaml");
            std::fs::write(&path, config).unwrap();
            let allowed = (None, CloudEscalationPolicy::Allow);
            assert_eq!(saved_settings(&path, "openai"), allowed, "{config}");
        }
    }

    #[test]
    fn providers_with_a_low_cost_check_model_do_not_test_the_picked_one() {
        let home = tempfile::tempdir().unwrap();
        let config_path = home.path().join("config.yaml");
        for (id, tested) in [
            ("openrouter", None),
            ("trustedrouter", None),
            ("deepseek", Some("fixture-model")),
        ] {
            let provider = SetupProvider {
                id,
                label: "Fixture",
                model: "fixture-model",
                base_url: Some("https://setup.example/v1"),
            };
            let request = verification_request(&config_path, &provider);
            assert_eq!(request.model.as_deref(), tested, "{id}");
        }
    }

    #[tokio::test]
    async fn the_picked_providers_own_model_is_tested() {
        let server = MockServer::start().await;
        let wanted = serde_json::json!({"model": "fixture-model"});
        Mock::given(body_partial_json(wanted))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;

        let config = saved_address("deepseek", &server);
        let (_, output) = check("deepseek", &config, b"\n\n").await;

        assert!(
            output.contains("Fixture at 127.0.0.1 rejected the key."),
            "{output}"
        );
    }
}
