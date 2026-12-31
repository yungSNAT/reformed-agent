// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// A profile whose messaging chats are answered by the gateway that `reformed gateway` builds.
struct MessagingProfile {
    home: tempfile::TempDir,
    policy: tempfile::TempDir,
}

impl MessagingProfile {
    fn new(files: &[(&str, &str)]) -> Self {
        let (home, policy) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for (file, text) in files {
            let path = match file.strip_prefix("managed/") {
                Some(file) => policy.path().join(file),
                None => home.path().join(file),
            };
            std::fs::write(path, text).unwrap();
        }
        Self { home, policy }
    }

    /// Starts a gateway, sends `messages` in one chat and returns the replies. A message that
    /// is not a command is answered with the `provider:model` that its request goes to, and one
    /// after `other chat: ` is sent in a second chat.
    async fn replies(&self, messages: &[&str]) -> Vec<String> {
        std::env::set_var("HERMES_HOME", self.home.path());
        std::env::set_var("HERMES_MANAGED_DIR", self.policy.path());
        std::env::remove_var("HERMES_MODEL");
        let config = load_config(self.home.path().to_str()).unwrap();
        std::env::remove_var("HERMES_MODEL");
        let mut dm = DmManager::with_ignore_behavior();
        dm.authorize_user_for_platform("test", "user");
        let path = self.home.path().join("config.yaml");
        let gateway = messaging_gateway(&config, &path, dm);
        let (send, mut sent) = tokio::sync::mpsc::unbounded_channel();
        gateway.register_adapter("test", Arc::new(DeliveryRecorder(send))).await;
        gateway
            .set_message_handler_with_context(Arc::new(move |_, ctx| {
                let default = config.model.as_deref().unwrap_or("gpt-5.5");
                let model = resolve_model_for_gateway(&config, default, &ctx);
                let (provider, name) =
                    hermes_provider_runtime::resolve_provider_and_model(&config, &model);
                Box::pin(async move { Ok(format!("{provider}:{name}")) })
            }))
            .await;
        let mut replies = Vec::new();
        for message in messages {
            let (chat, text) = match message.strip_prefix("other chat: ") {
                Some(text) => ("other", text),
                None => ("chat", *message),
            };
            let incoming = GatewayIncomingMessage {
                platform: "test".into(),
                chat_id: chat.into(),
                user_id: "user".into(),
                text: text.into(),
                message_id: None,
                thread_id: None,
                is_dm: true,
            };
            gateway.route_message(&incoming).await.unwrap();
            replies.push(sent.recv().await.unwrap().1);
        }
        replies
    }
}

const OLLAMA_BLOCK: &str =
    "model: {default: 'qwen3:8b', provider: ollama, base_url: 'http://192.0.2.1:11434/v1'}\n";
const OLLAMA_IN_NAME: &str =
    "model: {default: 'ollama:qwen3:8b', base_url: 'http://192.0.2.1:11434/v1'}\n";
const OLLAMA: &str = "model: ollama:qwen3:8b\n";
const OPENAI: &str = "model: openai:gpt-5.5\n";
const MANAGED_PROVIDER: (&str, &str) = ("managed/config.yaml", "model: {provider: ollama}\n");

/// The settings files, the commands and the `provider:model` that is used and saved.
type Case<'a> = (&'a [(&'a str, &'a str)], &'a [&'a str], &'a str);

/// Each case sends its commands, then a message, then the same message after a restart.
async fn assert_saved_as_used(cases: &[Case<'_>]) {
    for (files, commands, expected) in cases {
        let profile = MessagingProfile::new(files);
        let messages = [*commands, &["hello"]].concat();
        let running = profile.replies(&messages).await;
        assert_eq!(running.last().unwrap(), expected, "{files:?} {commands:?}");
        let saved = std::fs::read_to_string(profile.home.path().join("config.yaml")).unwrap();
        let restarted = profile.replies(&["hello"]).await;
        assert_eq!(restarted, [*expected], "{files:?} {commands:?} saved {saved}");
        if [OLLAMA_BLOCK, OLLAMA_IN_NAME].contains(&files[0].1) {
            let is_kept = saved.contains("192.0.2.1");
            assert_eq!(is_kept, expected.starts_with("ollama:"), "{commands:?} saved {saved}");
        }
    }
}

#[tokio::test]
async fn a_saved_messaging_model_uses_providers_from_every_settings_file() {
    if !crate::isolated_test_profile::enter(
        "tests::a_saved_messaging_model_uses_providers_from_every_settings_file",
    ) {
        return;
    }
    let works = "llm_providers: {works: {base_url: 'https://works.invalid/v1'}}\n";
    assert_saved_as_used(&[
        (
            &[("config.yaml", OLLAMA_BLOCK), ("managed/config.yaml", works)],
            &["/model works:nova --global"],
            "works:nova",
        ),
        (
            &[("config.yaml", OLLAMA_BLOCK), ("cli-config.yaml", works)],
            &["/model works:nova --global"],
            "works:nova",
        ),
        (
            &[("config.yaml", OPENAI)],
            &["/model minimax-oauth:MiniMax-M3 --global"],
            "minimax-oauth:MiniMax-M3",
        ),
        (
            &[("config.yaml", OLLAMA_IN_NAME)],
            &["/model llama3.2 --global"],
            "ollama:llama3.2",
        ),
        (
            &[("config.yaml", OLLAMA_IN_NAME)],
            &["/model openai:gpt-5.5 --global"],
            "openai:gpt-5.5",
        ),
    ])
    .await;
}

#[tokio::test]
async fn a_saved_messaging_model_keeps_a_managed_provider() {
    if !crate::isolated_test_profile::enter(
        "tests::a_saved_messaging_model_keeps_a_managed_provider",
    ) {
        return;
    }
    assert_saved_as_used(&[
        (
            &[("config.yaml", OLLAMA), MANAGED_PROVIDER],
            &["/model llama3.2 --global"],
            "ollama:llama3.2",
        ),
        (
            &[("config.yaml", OPENAI), MANAGED_PROVIDER],
            &["/model llama3:8b --global"],
            "ollama:llama3:8b",
        ),
    ])
    .await;

    let profile = MessagingProfile::new(&[("config.yaml", OLLAMA), MANAGED_PROVIDER]);
    let replies = profile.replies(&["/model openai:gpt-4o --global"]).await;
    assert!(replies[0].contains("Session only"), "{replies:?}");
    let saved = std::fs::read_to_string(profile.home.path().join("config.yaml")).unwrap();
    assert_eq!(saved, OLLAMA);
}

#[tokio::test]
async fn a_saved_messaging_model_keeps_the_provider_of_the_running_chat() {
    if !crate::isolated_test_profile::enter(
        "tests::a_saved_messaging_model_keeps_the_provider_of_the_running_chat",
    ) {
        return;
    }
    let gateway_json = ("gateway.json", r#"{"model":"ollama:qwen3:8b"}"#);
    let provider = "/provider ollama";
    assert_saved_as_used(&[
        (
            &[("config.yaml", "max_turns: 7\n"), gateway_json],
            &["/model llama3.2 --global"],
            "ollama:llama3.2",
        ),
        (&[("config.yaml", OPENAI)], &[provider, "/model llama3.2 --global"], "ollama:llama3.2"),
        (&[("config.yaml", OPENAI)], &[provider, "/model llama3:8b --global"], "ollama:llama3:8b"),
        // The saved default is the settings' model for the next name.
        (
            &[("config.yaml", OPENAI)],
            &["/model ollama:qwen3:8b --global", "/model llama3.2 --global"],
            "ollama:llama3.2",
        ),
    ])
    .await;
}

#[tokio::test]
async fn a_saved_messaging_model_can_share_its_name_with_a_provider() {
    if !crate::isolated_test_profile::enter(
        "tests::a_saved_messaging_model_can_share_its_name_with_a_provider",
    ) {
        return;
    }
    for name in ["mistral", "qwen", "solar", "auto", "llama3.2", "mistral:7b"] {
        let command = format!("/model {name} --global");
        let expected = format!("ollama:{name}");
        for settings in [OLLAMA, OLLAMA_BLOCK] {
            assert_saved_as_used(&[(&[("config.yaml", settings)], &[&command], &expected)]).await;
        }
    }
}

#[tokio::test]
async fn a_messaging_provider_command_applies_to_the_name_typed_before_it() {
    if !crate::isolated_test_profile::enter(
        "tests::a_messaging_provider_command_applies_to_the_name_typed_before_it",
    ) {
        return;
    }
    let profile = MessagingProfile::new(&[("config.yaml", OPENAI)]);
    for (model, expected) in [
        ("/model gpt-4o-mini --session", "openrouter:gpt-4o-mini"),
        ("/model openai:gpt-4o --session", "openrouter:gpt-4o"),
    ] {
        let replies = profile.replies(&[model, "/provider openrouter", "hello"]).await;
        assert_eq!(replies[2], expected);
    }
}

#[tokio::test]
async fn a_later_messaging_default_leaves_a_chosen_model_with_its_provider() {
    if !crate::isolated_test_profile::enter(
        "tests::a_later_messaging_default_leaves_a_chosen_model_with_its_provider",
    ) {
        return;
    }
    let profile = MessagingProfile::new(&[("config.yaml", OLLAMA)]);
    let other = "other chat: /model anthropic:claude-opus-4-6 --global";
    let replies = profile.replies(&["/model llama3.2 --session", other, "hello"]).await;
    assert_eq!(replies[2], "ollama:llama3.2");
}

#[tokio::test]
async fn a_chosen_provider_replaces_the_one_in_the_model() {
    if !crate::isolated_test_profile::enter(
        "tests::a_chosen_provider_replaces_the_one_in_the_model",
    ) {
        return;
    }
    let anthropic = "model: anthropic:claude-opus-4-6\n";
    for (settings, commands, expected) in [
        (anthropic, &["/provider ollama"][..], "ollama:claude-opus-4-6"),
        (OLLAMA, &["/provider lmstudio"], "lmstudio:qwen3:8b"),
        (OLLAMA, &["/provider ollama"], "ollama:qwen3:8b"),
        (OPENAI, &["/model anthropic:claude-opus-4-6", "/provider ollama"], "ollama:claude-opus-4-6"),
        (OPENAI, &["/model mistral:7b", "/provider ollama"], "ollama:mistral:7b"),
        (OLLAMA, &["/model mistral:7b", "/provider lmstudio"], "lmstudio:mistral:7b"),
        (OLLAMA, &["/provider openai", "/model gpt-5.5"], "openai:gpt-5.5"),
    ] {
        let profile = MessagingProfile::new(&[("config.yaml", settings)]);
        let messages = [commands, &["hello"]].concat();
        let replies = profile.replies(&messages).await;
        assert_eq!(replies.last().unwrap(), expected, "{settings} {commands:?}");
    }
}
