// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

/// Passes each message it is given to the test.
struct ReportingAdapter(tokio::sync::mpsc::UnboundedSender<String>);

#[async_trait::async_trait]
impl hermes_gateway::PlatformAdapter for ReportingAdapter {
    async fn start(&self) -> Result<(), hermes_gateway::GatewayError> {
        Ok(())
    }

    async fn stop(&self) -> Result<(), hermes_gateway::GatewayError> {
        Ok(())
    }

    async fn send_message(
        &self,
        _: &str,
        text: &str,
        _: Option<ParseMode>,
    ) -> Result<(), hermes_gateway::GatewayError> {
        self.0.send(text.to_string()).unwrap();
        Ok(())
    }

    async fn edit_message(
        &self,
        _: &str,
        _: &str,
        _: &str,
    ) -> Result<(), hermes_gateway::GatewayError> {
        panic!("this adapter only sends new messages");
    }

    async fn send_file(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<(), hermes_gateway::GatewayError> {
        panic!("a status notice has no file");
    }

    fn is_running(&self) -> bool {
        true
    }

    fn platform_name(&self) -> &str {
        "telegram"
    }
}

#[derive(Default)]
struct CountingHook(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait]
impl hermes_gateway::hooks::HookHandler for CountingHook {
    async fn handle(&self, _: &hermes_gateway::hooks::HookEvent) -> Result<(), String> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }

    fn name(&self) -> &str {
        "counting"
    }
}

#[tokio::test]
async fn a_chat_can_hide_routine_status_notices() {
    let all = ["Preflight check", "Reply cut off", "1 request"];
    for (status_notices, on_telegram, expected) in [
        (None, None, &all[..]),
        (Some(false), None, &all[1..]),
        (Some(false), Some(true), &all[..]),
    ] {
        let gateway = Arc::new(Gateway::with_defaults(
            Arc::new(hermes_gateway::SessionManager::new(Default::default())),
            Default::default(),
        ));
        let hooked = Arc::new(CountingHook::default());
        let mut hooks = hermes_gateway::hooks::HookRegistry::new();
        hooks.register_in_process("agent:status", hooked.clone());
        gateway.set_hook_registry(Arc::new(hooks)).await;
        let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
        gateway
            .register_adapter("telegram", Arc::new(ReportingAdapter(sent)))
            .await;
        let mut config = hermes_config::GatewayConfig::default();
        config.display.status_notices = status_notices;
        config
            .display
            .platforms
            .entry("telegram".into())
            .or_default()
            .status_notices = on_telegram;
        let ctx = GatewayRuntimeContext {
            platform: "telegram".into(),
            chat_id: "c1".into(),
            ..Default::default()
        };
        let status = build_gateway_agent_callbacks(&config, &gateway, &ctx)
            .status_callback
            .unwrap();
        for (event_type, message) in ["lifecycle", "error", "meter"].into_iter().zip(all) {
            status(event_type, message);
        }
        drop((status, gateway));
        let mut shown = Vec::new();
        while let Some(text) = received.recv().await {
            shown.push(text);
        }
        assert_eq!(shown, expected, "{status_notices:?} {on_telegram:?}");
        assert_eq!(hooked.0.load(std::sync::atomic::Ordering::SeqCst), 3);
    }
}
