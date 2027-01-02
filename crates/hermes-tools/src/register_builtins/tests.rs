// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

use crate::test_env::lock_env;
use async_trait::async_trait;
use hermes_core::{AgentError, CommandOutput, Skill, SkillMeta, ToolError, ToolSchema};
use serde_json::Value;

mod host_policy;
mod surfaces;

pub(super) struct EnvGuard(&'static str, Option<String>);

impl EnvGuard {
    pub(super) fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self(key, prev)
    }

    pub(super) fn remove(key: &'static str) -> Self {
        let prev = std::env::var(key).ok();
        std::env::remove_var(key);
        Self(key, prev)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.1.as_deref() {
            Some(v) => std::env::set_var(self.0, v),
            None => std::env::remove_var(self.0),
        }
    }
}

type MockRes<T> = Result<T, AgentError>;

fn make_skill(name: &str, content: &str, category: Option<&str>) -> Skill {
    Skill {
        name: name.to_owned(),
        content: content.to_owned(),
        category: category.map(str::to_owned),
        description: None,
    }
}

pub(crate) struct MockSkillProvider;

#[async_trait]
impl SkillProvider for MockSkillProvider {
    async fn delete_skill(&self, _: &str) -> MockRes<()> {
        Ok(())
    }

    async fn list_skills(&self) -> MockRes<Vec<SkillMeta>> {
        Ok(vec![])
    }

    async fn get_skill(&self, _: &str) -> MockRes<Option<Skill>> {
        Ok(None)
    }

    async fn update_skill(&self, name: &str, content: &str) -> MockRes<Skill> {
        Ok(make_skill(name, content, None))
    }

    async fn create_skill(&self, name: &str, content: &str, cat: Option<&str>) -> MockRes<Skill> {
        Ok(make_skill(name, content, cat))
    }
}

pub(crate) struct MockTerminalBackend;

#[async_trait]
impl TerminalBackend for MockTerminalBackend {
    async fn poll_process(&self, _: &str) -> MockRes<Value> {
        Ok(serde_json::json!({ "command": "bash" }))
    }

    async fn list_processes(&self) -> MockRes<Value> {
        Ok(Value::Array(vec![]))
    }

    async fn file_exists(&self, _: &str) -> MockRes<bool> {
        Ok(false)
    }

    async fn write_file(&self, _: &str, _: &str) -> MockRes<()> {
        Ok(())
    }

    async fn read_file(&self, _: &str, _: Option<u64>, _: Option<u64>) -> MockRes<String> {
        Ok(String::new())
    }

    async fn execute_command(
        &self,
        _: &str,
        _: Option<u64>,
        _: Option<&str>,
        _: bool,
        _: bool,
    ) -> MockRes<CommandOutput> {
        Ok(CommandOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

pub(super) fn registered_names() -> Vec<String> {
    let registry = ToolRegistry::new();
    register_builtin_tools(
        &registry,
        Arc::new(MockTerminalBackend),
        Arc::new(MockSkillProvider),
    );
    let mut names: Vec<String> = registry
        .get_definitions()
        .into_iter()
        .map(|s| s.name)
        .collect();
    names.sort();
    names
}

pub(super) fn registry_with_data_dir(data_dir: PathBuf, session_search: bool) -> ToolRegistry {
    let registry = ToolRegistry::new();
    register_builtin_tools_with_data_dir(
        &registry,
        Arc::new(MockTerminalBackend),
        Arc::new(MockSkillProvider),
        data_dir,
        c::SharedBrowser::lazy(c::browser_backend_from_env),
        session_search,
    );
    registry
}

pub(super) fn registered_all_names_with_data_dir(
    data_dir: PathBuf,
    session_search: bool,
) -> Vec<String> {
    let registry = registry_with_data_dir(data_dir, session_search);
    let mut names: Vec<String> = registry
        .list_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    names.sort();
    names
}

pub(super) const BROWSER_TOOLS: &[&str] = &[
    "browser_navigate",
    "browser_snapshot",
    "browser_click",
    "browser_type",
    "browser_scroll",
    "browser_back",
    "browser_press",
    "browser_get_images",
    "browser_vision",
    "browser_console",
];

const CORE_PARITY_TOOLS: &[&str] = &[
    "terminal",
    "process",
    "process_registry",
    "project_facts",
    "project_tree",
    "ultra_autonomy",
    "todo",
    "text_to_speech",
    "tts_premium",
    "ultra-feature-1",
    "ultra-feature-2",
    "ultra-feature-3",
    "ultra-feature-4",
    "ultra-feature-5",
    "ultra-feature-6",
    "ultra-feature-7",
    "ultra-feature-8",
    "ultra-feature-9",
    "ultra-feature-10",
    "ultra-feature-11",
    "ultra-feature-12",
    "ultra-feature-14",
    "ultra-feature-15",
    "ultra-feature-16",
];

#[test]
fn builtin_registry_registers_core_tool_surfaces_for_parity() {
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
    let _terminal_env = EnvGuard::set("TERMINAL_ENV", "local");
    let names = registered_names();

    for expected in CORE_PARITY_TOOLS.iter().chain(BROWSER_TOOLS) {
        let msg = format!("builtin registry should expose {expected}");
        assert!(names.contains(&(*expected).to_string()), "{msg}");
    }
}

#[test]
fn dropping_a_registry_frees_its_builtin_tools() {
    let registry = ToolRegistry::new();
    register_builtin_tools(
        &registry,
        Arc::new(MockTerminalBackend),
        Arc::new(MockSkillProvider),
    );
    let weak = registry.downgrade();
    drop(registry);
    assert!(
        weak.upgrade().is_none(),
        "a builtin tool keeps the registry that holds it alive"
    );
}

#[test]
fn command_tool_handlers_wires_gateway_approval_binding() {
    crate::test_env::without_approval_env(|| {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let confirm = "chmod 777 no-such-fixture";
        let cases = [
            (0usize, "terminal", serde_json::json!({"command": confirm})),
            (
                1usize,
                "process",
                serde_json::json!({"action": "submit", "session_id": "p1", "data": confirm}),
            ),
        ];
        for (idx, expected_name, params) in cases {
            let notified = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counter = Arc::clone(&notified);
            let binding = GatewayApprovalBinding {
                session_key: format!("sess-{expected_name}-{}", uuid::Uuid::new_v4()),
                user_id: "u1".into(),
                generation: crate::gateway_approval::SessionGeneration::default(),
                notify: crate::gateway_approval::notify_with(move |_| {
                    counter.fetch_add(1, Ordering::Relaxed);
                    async { true }
                }),
            };
            let handlers = command_tool_handlers(Arc::new(MockTerminalBackend), Some(binding));
            assert_eq!((handlers[0].0, handlers[1].0), ("terminal", "process"));
            let _ = runtime.block_on(handlers[idx].1.execute(params));
            assert_eq!(
                notified.load(Ordering::Relaxed),
                1,
                "{expected_name} should invoke gateway approval binding"
            );
        }
    });
}

#[test]
fn registered_command_tools_refuse_text_that_needs_approval() {
    crate::test_env::without_approval_env(|| {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let registry = ToolRegistry::new();
        register_builtin_tools(
            &registry,
            Arc::new(MockTerminalBackend),
            Arc::new(MockSkillProvider),
        );
        let confirm = "chmod 777 no-such-fixture";
        let calls = [
            ("terminal", serde_json::json!({"command": confirm})),
            (
                "process",
                serde_json::json!({"action": "submit", "session_id": "p1", "data": confirm}),
            ),
        ];
        for (tool, params) in calls {
            registry.reset_circuit_breaker();
            let output = runtime.block_on(registry.dispatch_async(tool, params.clone()));
            let msg = format!("{tool} {params}: {output}");
            assert!(output.contains("Silence is not consent"), "{msg}");
        }
    });
}
