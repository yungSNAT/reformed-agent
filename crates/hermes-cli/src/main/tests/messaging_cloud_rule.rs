/// A turn from a messaging platform. `mock` stands in for the cloud, on a port where nothing listens.
#[tokio::test]
async fn a_message_reaches_no_cloud_provider_when_the_rule_says_so() {
    if !crate::isolated_test_profile::enter(
        "tests::a_message_reaches_no_cloud_provider_when_the_rule_says_so",
    ) {
        return;
    }
    let ctx = GatewayRuntimeContext {
        platform: "telegram".into(),
        ..GatewayRuntimeContext::default()
    };
    for (rule, refused) in [("allow", false), ("never", true), ("sometimes", true)] {
        let config: hermes_config::GatewayConfig = serde_json::from_value(serde_json::json!({
            "model": "mock:main",
            "llm_providers": {"mock": {"base_url": "http://127.0.0.1:9", "api_key": "made-up"}},
            "safety": {"cloud_escalation": rule}
        }))
        .expect("settings");
        let agent = build_agent_for_gateway_context(&config, &ctx, Arc::default());
        assert_eq!(agent.config.cloud_escalation.is_never(), refused, "{rule}: the loop's routes");
        let reply = agent.run(vec![hermes_core::Message::user("hi")], None).await;
        let text = format!("{reply:?}");
        assert_eq!(text.contains("Cloud escalation blocked"), refused, "{rule}: {text}");
    }
}
