// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use hermes_core::{FunctionCall, Message, ToolCall};
use serde_json::{json, Value};

use super::{MemoryManager, MemoryProviderPlugin};
use crate::honcho_provider::{HonchoConfig, HonchoProvider};
use crate::memory_plugins::byterover::ByteRoverPlugin;
use crate::memory_plugins::contextlattice::ContextLatticeMemoryPlugin;
use crate::memory_plugins::hindsight::HindsightPlugin;
use crate::memory_plugins::holographic::HolographicMemoryPlugin;
use crate::memory_plugins::honcho::HonchoMemoryPlugin;
use crate::memory_plugins::mem0::Mem0MemoryPlugin;
use crate::memory_plugins::openviking::OpenVikingMemoryPlugin;
use crate::memory_plugins::retaindb::RetainDbMemoryPlugin;
use crate::memory_plugins::supermemory::SupermemoryMemoryPlugin;

pub(super) const FAKE_SECRET: &str = "sk-test-secret-token-123456";

pub(super) fn assert_redacted(text: &str) {
    assert!(!text.contains(FAKE_SECRET), "raw secret leaked: {text}");
    assert!(
        !text.contains("secret-token"),
        "secret substring leaked: {text}"
    );
}

pub(super) type RecordedTurn = (String, String, String, Vec<Value>);

#[derive(Default)]
pub(super) struct CaptureLog {
    pub(super) turns: Mutex<Vec<RecordedTurn>>,
    pub(super) session_ends: Mutex<Vec<Vec<Value>>>,
    pub(super) pre_compresses: Mutex<Vec<Vec<Value>>>,
}

#[derive(Clone, Copy)]
pub(super) enum ConsumptionMode {
    None,
    AllViaDefault,
    SessionEndOnly,
    PreCompressOnly,
}

pub(super) struct ConfigurableProvider {
    name: &'static str,
    mode: ConsumptionMode,
    use_prepare: bool,
    pre_compress_reply: &'static str,
    log: Arc<CaptureLog>,
}

impl ConfigurableProvider {
    pub(super) fn new(name: &'static str, mode: ConsumptionMode) -> (Arc<Self>, Arc<CaptureLog>) {
        let log = Arc::new(CaptureLog::default());
        let provider = Arc::new(Self {
            name,
            mode,
            use_prepare: false,
            pre_compress_reply: "",
            log: Arc::clone(&log),
        });
        (provider, log)
    }

    pub(super) fn with_prepare(
        name: &'static str,
        mode: ConsumptionMode,
    ) -> (Arc<Self>, Arc<CaptureLog>) {
        let log = Arc::new(CaptureLog::default());
        let provider = Arc::new(Self {
            name,
            mode,
            use_prepare: true,
            pre_compress_reply: "",
            log: Arc::clone(&log),
        });
        (provider, log)
    }

    pub(super) fn with_pre_compress_reply(
        name: &'static str,
        mode: ConsumptionMode,
        reply: &'static str,
    ) -> (Arc<Self>, Arc<CaptureLog>) {
        let log = Arc::new(CaptureLog::default());
        let provider = Arc::new(Self {
            name,
            mode,
            use_prepare: false,
            pre_compress_reply: reply,
            log: Arc::clone(&log),
        });
        (provider, log)
    }
}

impl MemoryProviderPlugin for ConfigurableProvider {
    fn name(&self) -> &str {
        self.name
    }

    fn consumes_messages(&self) -> bool {
        matches!(self.mode, ConsumptionMode::AllViaDefault)
    }

    fn consumes_session_end_messages(&self) -> bool {
        match self.mode {
            ConsumptionMode::SessionEndOnly | ConsumptionMode::AllViaDefault => true,
            ConsumptionMode::None | ConsumptionMode::PreCompressOnly => false,
        }
    }

    fn consumes_pre_compress_messages(&self) -> bool {
        match self.mode {
            ConsumptionMode::PreCompressOnly | ConsumptionMode::AllViaDefault => true,
            ConsumptionMode::None | ConsumptionMode::SessionEndOnly => false,
        }
    }

    fn sync_turn_with_messages(
        &self,
        user_content: &str,
        assistant_content: &str,
        session_id: &str,
        messages: &[Value],
    ) {
        self.log.turns.lock().expect("turns lock").push((
            user_content.to_string(),
            assistant_content.to_string(),
            session_id.to_string(),
            messages.to_vec(),
        ));
    }

    fn on_session_end(&self, messages: &[Value]) {
        self.log
            .session_ends
            .lock()
            .expect("session_ends lock")
            .push(messages.to_vec());
    }

    fn prepare_session_end(&self, messages: &[Value]) -> Option<BoxFuture<'static, ()>> {
        if !self.use_prepare {
            return None;
        }
        let log = Arc::clone(&self.log);
        let snapshot = messages.to_vec();
        Some(Box::pin(async move {
            log.session_ends
                .lock()
                .expect("session_ends lock")
                .push(snapshot);
        }))
    }

    fn on_pre_compress(&self, messages: &[Value]) -> String {
        self.log
            .pre_compresses
            .lock()
            .expect("pre_compresses lock")
            .push(messages.to_vec());
        self.pre_compress_reply.to_string()
    }
}

struct DefaultSyncTurnProvider;

impl MemoryProviderPlugin for DefaultSyncTurnProvider {
    fn name(&self) -> &str {
        "default-custom"
    }
}

struct OptOutSyncTurnProvider {
    turns: Arc<Mutex<Vec<(String, String, String)>>>,
}

impl MemoryProviderPlugin for OptOutSyncTurnProvider {
    fn name(&self) -> &str {
        "builtin"
    }

    fn consumes_messages(&self) -> bool {
        false
    }

    fn sync_turn(&self, user_content: &str, assistant_content: &str, session_id: &str) {
        self.turns.lock().expect("turns lock").push((
            user_content.to_string(),
            assistant_content.to_string(),
            session_id.to_string(),
        ));
    }
}

pub(super) fn build_session_messages(count: usize, inject_secret: bool) -> Vec<Message> {
    let mut messages = Vec::with_capacity(count);
    messages.push(Message::system("You are a helpful coding assistant."));
    for i in 1..count {
        match i % 4 {
            1 => {
                let text = if inject_secret && i == 1 {
                    format!("Turn {i}: rotate api_key={FAKE_SECRET}")
                } else {
                    format!("Turn {i}: inspect src/module_{i}.rs")
                };
                messages.push(Message::user(text));
            }
            2 => {
                let args = if inject_secret && i == 2 {
                    json!({"cmd": format!("echo {FAKE_SECRET}")}).to_string()
                } else {
                    format!("{{\"path\":\"src/module_{i}.rs\"}}")
                };
                messages.push(Message::assistant_with_tool_calls(
                    Some(format!("Checking module_{i}")),
                    vec![ToolCall {
                        id: format!("call_{i}"),
                        function: FunctionCall {
                            name: "read_file".to_string(),
                            arguments: args,
                        },
                        extra_content: None,
                    }],
                ));
            }
            3 => {
                let output = if inject_secret && i == 3 {
                    format!("found token={FAKE_SECRET}")
                } else {
                    format!("ok module_{i}")
                };
                messages.push(Message::tool_result_with_name(
                    format!("call_{}", i - 1),
                    "read_file",
                    output,
                ));
            }
            _ => messages.push(Message::assistant(format!("Module {i} looks clean."))),
        }
    }
    messages
}

#[test]
fn bundled_plugins_declare_exact_message_consumption() {
    let openviking = OpenVikingMemoryPlugin::new();
    assert!(openviking.consumes_messages());
    assert!(openviking.consumes_turn_messages());
    assert!(!openviking.consumes_session_end_messages());
    assert!(!openviking.consumes_pre_compress_messages());

    let supermemory = SupermemoryMemoryPlugin::new();
    assert!(!supermemory.consumes_messages());
    assert!(!supermemory.consumes_turn_messages());
    assert!(supermemory.consumes_session_end_messages());
    assert!(!supermemory.consumes_pre_compress_messages());

    let byterover = ByteRoverPlugin::new();
    assert!(!byterover.consumes_messages());
    assert!(!byterover.consumes_turn_messages());
    assert!(!byterover.consumes_session_end_messages());
    assert!(byterover.consumes_pre_compress_messages());

    let honcho_direct = HonchoProvider::new(HonchoConfig {
        api_key: String::new(),
        app_id: "test-app".to_string(),
        base_url: None,
        auto_sync: false,
        prefetch: false,
    });
    let non_consumers: Vec<Box<dyn MemoryProviderPlugin>> = vec![
        Box::new(HonchoMemoryPlugin::new()),
        Box::new(honcho_direct),
        Box::new(HindsightPlugin::new()),
        Box::new(HolographicMemoryPlugin::new()),
        Box::new(Mem0MemoryPlugin::new()),
        Box::new(RetainDbMemoryPlugin::new()),
        Box::new(ContextLatticeMemoryPlugin::new()),
        Box::new(OptOutSyncTurnProvider {
            turns: Arc::new(Mutex::new(Vec::new())),
        }),
    ];
    for provider in &non_consumers {
        let name = provider.name();
        assert!(!provider.consumes_messages(), "{name}");
        assert!(!provider.consumes_turn_messages(), "{name}");
        assert!(!provider.consumes_session_end_messages(), "{name}");
        assert!(!provider.consumes_pre_compress_messages(), "{name}");
    }

    let default_custom = DefaultSyncTurnProvider;
    assert!(default_custom.consumes_messages());
    assert!(default_custom.consumes_turn_messages());
    assert!(default_custom.consumes_session_end_messages());
    assert!(default_custom.consumes_pre_compress_messages());

    let (all_consumer, _) = ConfigurableProvider::new("all", ConsumptionMode::AllViaDefault);
    assert!(all_consumer.consumes_messages());
    assert!(all_consumer.consumes_turn_messages());
    assert!(all_consumer.consumes_session_end_messages());
    assert!(all_consumer.consumes_pre_compress_messages());
}

#[test]
fn empty_manager_skips_all_message_hooks_cleanly() {
    let mm = MemoryManager::new();
    let msgs = build_session_messages(10, true);
    mm.sync_all_with_messages("user", "assistant", "sess-empty", &msgs);
    mm.on_session_end(&[json!({"role": "user", "content": FAKE_SECRET})]);
    assert!(mm
        .on_pre_compress(&[json!({"role": "user", "content": FAKE_SECRET})])
        .is_empty());

    let shared = Arc::new(Mutex::new(mm));
    assert!(MemoryManager::session_end_tasks(&shared, &msgs).is_empty());
}

#[tokio::test]
async fn non_consuming_providers_receive_redacted_text_and_empty_messages() {
    let default_turns = Arc::new(Mutex::new(Vec::new()));
    let (hook_provider, log) = ConfigurableProvider::with_pre_compress_reply(
        "non-consumer",
        ConsumptionMode::None,
        "remember token=sk-test-secret-token-123456",
    );

    let mut mm = MemoryManager::new();
    mm.add_provider(Arc::new(OptOutSyncTurnProvider {
        turns: Arc::clone(&default_turns),
    }));
    mm.add_provider(hook_provider);

    let msgs = build_session_messages(12, true);
    mm.sync_all_with_messages(
        &format!("check api_key={FAKE_SECRET}"),
        &format!("reply bearer {FAKE_SECRET}"),
        "sess-1",
        &msgs,
    );

    {
        let default_seen = default_turns.lock().expect("default turns");
        assert_eq!(default_seen.len(), 1);
        assert_redacted(&default_seen[0].0);
        assert_redacted(&default_seen[0].1);
        assert_eq!(default_seen[0].2, "sess-1");
    }

    {
        let hook_turns = log.turns.lock().expect("hook turns");
        assert_eq!(hook_turns.len(), 1);
        assert_redacted(&hook_turns[0].0);
        assert_redacted(&hook_turns[0].1);
        assert!(hook_turns[0].3.is_empty());
    }

    mm.on_session_end(&[json!({"role": "user", "content": FAKE_SECRET})]);
    let note = mm.on_pre_compress(&[json!({"role": "user", "content": FAKE_SECRET})]);
    assert_redacted(&note);
    assert!(log.session_ends.lock().expect("ends")[0].is_empty());
    assert!(log.pre_compresses.lock().expect("compress")[0].is_empty());

    let shared = Arc::new(Mutex::new(mm));
    let tasks = MemoryManager::session_end_tasks(&shared, &msgs);
    assert_eq!(tasks.len(), 2);
    for task in tasks {
        task.await;
    }
    let ends = log.session_ends.lock().expect("ends");
    assert_eq!(ends.len(), 2);
    assert!(ends[1].is_empty());
}

#[tokio::test]
async fn mixed_providers_route_redacted_messages_only_to_consumers() {
    let (none_p, none_log) = ConfigurableProvider::new("none", ConsumptionMode::None);
    let (all_p, all_log) = ConfigurableProvider::new("all", ConsumptionMode::AllViaDefault);
    let (end_p, end_log) =
        ConfigurableProvider::with_prepare("end-only", ConsumptionMode::SessionEndOnly);
    let (compress_p, compress_log) =
        ConfigurableProvider::new("compress-only", ConsumptionMode::PreCompressOnly);

    let mut mm = MemoryManager::new();
    mm.add_provider(none_p);
    mm.add_provider(all_p);
    mm.add_provider(end_p);
    mm.add_provider(compress_p);

    let msgs = build_session_messages(8, true);
    mm.sync_all_with_messages("user", "assistant", "sess-mix", &msgs);
    assert!(none_log.turns.lock().expect("none")[0].3.is_empty());
    assert!(end_log.turns.lock().expect("end")[0].3.is_empty());
    assert!(compress_log.turns.lock().expect("compress")[0].3.is_empty());
    {
        let all_turns = all_log.turns.lock().expect("all");
        let all_turn_msgs = &all_turns[0].3;
        assert_eq!(all_turn_msgs.len(), msgs.len());
        assert_redacted(&serde_json::to_string(all_turn_msgs).expect("json"));
    }

    let raw_values = vec![json!({"role": "user", "content": format!("api_key={FAKE_SECRET}")})];
    mm.on_session_end(&raw_values);
    assert!(none_log.session_ends.lock().expect("none")[0].is_empty());
    assert!(compress_log.session_ends.lock().expect("compress")[0].is_empty());
    assert_eq!(all_log.session_ends.lock().expect("all")[0].len(), 1);
    assert_eq!(end_log.session_ends.lock().expect("end")[0].len(), 1);
    assert_redacted(&end_log.session_ends.lock().expect("end")[0][0].to_string());

    let _ = mm.on_pre_compress(&raw_values);
    assert!(none_log.pre_compresses.lock().expect("none")[0].is_empty());
    assert!(end_log.pre_compresses.lock().expect("end")[0].is_empty());
    assert_eq!(all_log.pre_compresses.lock().expect("all")[0].len(), 1);
    assert_eq!(
        compress_log.pre_compresses.lock().expect("compress")[0].len(),
        1
    );
    assert_redacted(&compress_log.pre_compresses.lock().expect("compress")[0][0].to_string());

    let shared = Arc::new(Mutex::new(mm));
    for task in MemoryManager::session_end_tasks(&shared, &msgs) {
        task.await;
    }
    assert!(none_log.session_ends.lock().expect("none")[1].is_empty());
    assert!(compress_log.session_ends.lock().expect("compress")[1].is_empty());
    assert_eq!(
        all_log.session_ends.lock().expect("all")[1].len(),
        msgs.len()
    );
    assert_eq!(
        end_log.session_ends.lock().expect("end")[1].len(),
        msgs.len()
    );
    assert_redacted(
        &serde_json::to_string(&end_log.session_ends.lock().expect("end")[1]).expect("json"),
    );
}
