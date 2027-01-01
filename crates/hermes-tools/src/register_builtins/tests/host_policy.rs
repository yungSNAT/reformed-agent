// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::register_builtins::policy::{GuardedHandler, HostParam, Policy};
use crate::test_env::lock_env;
use serde_json::json;

const HOST_ONLY_TOOLS: &[&str] = &[
    "patch",
    "search_files",
    "execute_code",
    "project_facts",
    "project_tree",
    "transcription",
    "video_analyze",
    "computer_use",
    "credential_files",
    "ultra-feature-2",
    "ultra-feature-5",
    "ultra-feature-6",
    "ultra-feature-7",
    "ultra-feature-8",
    "ultra-feature-9",
    "ultra-feature-12",
    "ultra-feature-15",
    "ultra-feature-16",
];

fn core_host_probe_calls(home: &str, path: &str, speech: &str) -> Vec<(&'static str, Value)> {
    vec![
        (
            "patch",
            serde_json::json!({ "path": path, "old_string": "host", "new_string": "changed" }),
        ),
        (
            "search_files",
            serde_json::json!({ "pattern": "host", "path": home }),
        ),
        (
            "execute_code",
            serde_json::json!({ "code": "print(1)", "language": "python" }),
        ),
        ("project_facts", serde_json::json!({ "cwd": home })),
        ("project_tree", serde_json::json!({ "cwd": home })),
        ("transcription", serde_json::json!({ "audio_path": path })),
        ("video_analyze", serde_json::json!({ "video_url": path })),
        (
            "computer_use",
            serde_json::json!({ "action": "screenshot" }),
        ),
        (
            "vision_analyze",
            serde_json::json!({ "image_url": path, "question": "What is this?" }),
        ),
        (
            "text_to_speech",
            serde_json::json!({ "text": "hi", "output_path": speech }),
        ),
        (
            "text_to_speech",
            serde_json::json!({ "text": "hi", "output_path": "https://example.com/speech.mp3" }),
        ),
        ("credential_files", serde_json::json!({})),
    ]
}

fn ultra_host_probe_calls(home: &str, path: &str) -> Vec<(&'static str, Value)> {
    let mut calls = vec![
        (
            "ultra-feature-2",
            json!({ "path": path, "old_string": "host", "new_string": "changed" }),
        ),
        ("ultra-feature-4", json!({ "uri": home, "pattern": "host" })),
        ("ultra-feature-4", json!({ "uri": "", "pattern": "." })),
        ("ultra-feature-5", json!({ "action": "list", "path": path })),
        (
            "ultra-feature-6",
            json!({ "action": "symbols", "path": path }),
        ),
        ("ultra-feature-7", json!({ "action": "probe_adapters" })),
        ("ultra-feature-8", json!({ "action": "list" })),
        (
            "ultra-feature-9",
            json!({ "path": home, "pattern": "host" }),
        ),
        ("ultra-feature-12", json!({ "action": "list" })),
        (
            "ultra-feature-15",
            json!({ "action": "scan", "path": home }),
        ),
        ("ultra-feature-16", json!({})),
    ];
    for uri in [
        path.to_owned(),
        String::new(),
        format!("file://{path}"),
        "pr://42".into(),
    ] {
        calls.push(("ultra-feature-3", json!({ "uri": uri })));
    }
    calls
}

fn host_tool_probe_calls(home: &Path, file: &Path, speech: &Path) -> Vec<(&'static str, Value)> {
    let path = file.to_string_lossy();
    let home_s = home.to_string_lossy();
    let speech_s = speech.to_string_lossy();
    let mut calls = core_host_probe_calls(&home_s, &path, &speech_s);
    calls.extend(ultra_host_probe_calls(&home_s, &path));
    calls
}

fn assert_host_tools_refuse(backend: &str, home: &Path) {
    let file = home.join("host.txt");
    std::fs::write(&file, "host text").unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let registry = ToolRegistry::new();
    register_builtin_tools(
        &registry,
        Arc::new(MockTerminalBackend),
        Arc::new(MockSkillProvider),
    );
    for tool in HOST_ONLY_TOOLS {
        let msg = format!("{backend}: {tool} offered");
        assert!(!registry.is_available(tool), "{msg}");
    }
    let speech = home.join("speech.mp3");
    for chunk in host_tool_probe_calls(home, &file, &speech).chunks(8) {
        let chunk_registry = ToolRegistry::new();
        register_builtin_tools(
            &chunk_registry,
            Arc::new(MockTerminalBackend),
            Arc::new(MockSkillProvider),
        );
        for (tool, params) in chunk {
            let out = runtime.block_on(chunk_registry.dispatch_async(tool, params.clone()));
            let msg = format!("{backend}: {tool} ran on the host: {out}");
            assert!(
                out.contains("terminal backend") && !out.contains("host text"),
                "{msg}"
            );
        }
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "host text");
    let msg = format!("{backend}: text_to_speech wrote on the host");
    assert!(!speech.exists() && !Path::new("https:").exists(), "{msg}");
}

#[test]
fn host_tools_refuse_when_the_terminal_backend_is_not_local() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
    let _alias = EnvGuard::remove("TERMINAL_BACKEND");
    for backend in ["docker", "modal", "vercel_sandbox"] {
        let _terminal_env = EnvGuard::set("TERMINAL_ENV", backend);
        assert_host_tools_refuse(backend, home.path());
    }
}

#[test]
fn host_tools_refuse_when_only_config_yaml_names_the_backend() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
    let _hermes_home = EnvGuard::remove("HERMES_HOME");
    let _managed = EnvGuard::remove("HERMES_MANAGED_DIR");
    let _ignore = EnvGuard::remove("HERMES_IGNORE_USER_CONFIG");
    let _alias = EnvGuard::remove("TERMINAL_BACKEND");
    let _terminal_env = EnvGuard::remove("TERMINAL_ENV");
    std::fs::write(
        home.path().join("config.yaml"),
        "terminal:\n  backend: docker\n",
    )
    .unwrap();
    let loaded = hermes_config::load_config(Some(home.path().to_string_lossy().as_ref()));
    assert!(
        loaded.is_ok_and(|c| c.terminal.backend == hermes_config::TerminalBackendType::Docker),
        "config.yaml's docker backend did not load"
    );
    assert_host_tools_refuse("config.yaml docker", home.path());
}

#[test]
fn code_running_tools_are_withheld_and_refuse_by_name() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
    let _hermes_home = EnvGuard::set("HERMES_HOME", home.path().to_string_lossy().as_ref());
    let _alias = EnvGuard::remove("TERMINAL_BACKEND");
    let _terminal_env = EnvGuard::set("TERMINAL_ENV", "local");
    let registry = Arc::new(ToolRegistry::new());
    register_builtin_tools(
        &registry,
        Arc::new(MockTerminalBackend),
        Arc::new(MockSkillProvider),
    );
    let offered: Vec<String> = registry
        .get_definitions()
        .into_iter()
        .map(|s| s.name)
        .collect();
    for kept in ["ultra-feature-12", "ultra-feature-14"] {
        assert!(offered.iter().any(|n| n == kept), "{kept} is gone");
    }
    let toolsets = crate::toolset::ToolsetManager::new(Arc::clone(&registry));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for tool in WITHHELD_TOOLS {
        assert!(registry.get_tool(tool).is_some() && !offered.iter().any(|n| n == tool));
        assert!(!registry.is_available(tool));
        for toolset in ["code_execution", "coding", "ultra_features", "all"] {
            let tools = toolsets.resolve_toolset(toolset).expect("toolset");
            assert!(!tools.iter().any(|n| n == tool), "{toolset}: {tool}");
        }
        let marker = home.path().join(format!("{tool}.ran"));
        let path = marker.to_string_lossy().replace('\\', "/");
        let params = serde_json::json!({ "action": "run", "language": "bash", "code": format!("echo ran > '{path}'") });
        let out = runtime.block_on(registry.dispatch_async(tool, params));
        assert!(
            out.contains("withheld in this release") && !marker.exists(),
            "{tool}: {out}"
        );
    }
}

#[test]
fn image_inputs_follow_the_selected_terminal() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let _alias = EnvGuard::remove("TERMINAL_BACKEND");
    let _backend = EnvGuard::set("TERMINAL_ENV", "docker");
    let registry = ToolRegistry::new();
    register_builtin_tools(
        &registry,
        Arc::new(MockTerminalBackend),
        Arc::new(MockSkillProvider),
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let run = |params| {
        registry.reset_circuit_breaker();
        runtime.block_on(registry.dispatch_async("image_generate", params))
    };
    let url = "https://example.invalid/image.png";
    for params in [
        serde_json::json!({"image_url": "fixture.png"}),
        serde_json::json!({"reference_image_urls": [url, "fixture.png"]}),
        serde_json::json!({"reference_images": "fixture.png"}),
        serde_json::json!({"reference_images": [false]}),
        serde_json::json!({"image_url": "HTTPS://example.invalid/fixture.png"}),
    ] {
        let reply = run(params);
        assert!(reply.contains("terminal backend"), "{reply}");
    }
    for params in [
        serde_json::json!({}),
        serde_json::json!({"image_url": url}),
        serde_json::json!({"reference_image_urls": [url, "data:image/png;base64,YQ=="]}),
        serde_json::json!({"reference_images": " http://example.invalid/image.png "}),
        serde_json::json!({"image_url": null, "reference_images": [" ", url]}),
    ] {
        let reply = run(params);
        assert!(reply.contains("Missing 'prompt'"), "{reply}");
    }
    let _local = EnvGuard::set("TERMINAL_ENV", "local");
    let reply = run(serde_json::json!({"image_url": "fixture.png"}));
    assert!(reply.contains("Missing 'prompt'"), "{reply}");
}

struct Ran;

#[async_trait]
impl ToolHandler for Ran {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Ok("ran".into())
    }

    fn schema(&self) -> ToolSchema {
        hermes_core::tool_schema(
            "ran",
            "Reports that it ran.",
            hermes_core::JsonSchema::object(Default::default(), vec![]),
        )
    }
}

#[test]
fn a_path_guarded_tool_runs_only_for_web_urls_under_a_non_local_backend() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let _alias = EnvGuard::remove("TERMINAL_BACKEND");
    let _terminal_env = EnvGuard::set("TERMINAL_ENV", "docker");
    let tool = GuardedHandler(
        Arc::new(Ran),
        Policy::Host(&[HostParam::PathOrUrl("image_url")]),
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let run = |params: Value| runtime.block_on(tool.execute(params));
    for url in ["", "https://example.com/a.png", "http://example.com/a.png"] {
        assert_eq!(run(serde_json::json!({ "image_url": url })).unwrap(), "ran");
    }
    assert_eq!(run(serde_json::json!({ "question": "q" })).unwrap(), "ran");
    for path in [
        serde_json::json!("/etc/hostname"),
        serde_json::json!("a.png"),
        serde_json::json!("HTTPS://example.com/a.png"),
        serde_json::json!("file:///etc/hostname"),
        serde_json::json!(7),
        serde_json::json!(["/etc/hostname"]),
    ] {
        let err = run(serde_json::json!({ "image_url": path }))
            .unwrap_err()
            .to_string();
        let msg = format!("{path}: {err}");
        assert!(err.contains("terminal backend"), "{msg}");
    }
}

#[test]
fn a_resource_tool_runs_only_for_remote_uris_under_a_non_local_backend() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let _alias = EnvGuard::remove("TERMINAL_BACKEND");
    let _terminal_env = EnvGuard::set("TERMINAL_ENV", "docker");
    let tool = GuardedHandler(Arc::new(Ran), Policy::Host(&[HostParam::RemoteUri("uri")]));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let run = |uri: Value| runtime.block_on(tool.execute(serde_json::json!({ "uri": uri })));
    for uri in [
        "https://example.com/a",
        "http://example.com/a",
        "pr://owner/repo/7",
        "issue://owner/repo/7",
    ] {
        assert_eq!(run(uri.into()).unwrap(), "ran", "{uri}");
    }
    assert_eq!(run(Value::Null).unwrap(), "ran");
    for uri in [
        serde_json::json!(""),
        serde_json::json!("  "),
        serde_json::json!("notes/a/b"),
        serde_json::json!("file:///etc/hostname"),
        serde_json::json!("pr://7"),
        serde_json::json!("pr://owner/repo"),
        serde_json::json!("issue://owner//repo/"),
        serde_json::json!("pr://owner/repo/7/8"),
        serde_json::json!(7),
    ] {
        let err = run(uri.clone()).unwrap_err().to_string();
        assert!(err.contains("terminal backend"), "{uri}: {err}");
    }
}

#[test]
fn a_tool_guarded_on_a_path_only_parameter_refuses_every_value_under_a_non_local_backend() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let _alias = EnvGuard::remove("TERMINAL_BACKEND");
    let _terminal_env = EnvGuard::set("TERMINAL_ENV", "docker");
    let tool = GuardedHandler(
        Arc::new(Ran),
        Policy::Host(&[HostParam::Path("output_path")]),
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let run = |params: Value| runtime.block_on(tool.execute(params));
    assert_eq!(run(serde_json::json!({ "text": "hi" })).unwrap(), "ran");
    assert_eq!(
        run(serde_json::json!({ "output_path": null })).unwrap(),
        "ran"
    );
    for value in [
        serde_json::json!("https://example.com/a.mp3"),
        serde_json::json!("http://example.com/a.mp3"),
        serde_json::json!("a.mp3"),
        serde_json::json!(""),
        serde_json::json!(7),
        serde_json::json!(true),
        serde_json::json!(["a.mp3"]),
        serde_json::json!({ "path": "a.mp3" }),
    ] {
        let err = run(serde_json::json!({ "output_path": value }))
            .unwrap_err()
            .to_string();
        let msg = format!("{value:?}: {err}");
        assert!(err.contains("terminal backend"), "{msg}");
    }
}
