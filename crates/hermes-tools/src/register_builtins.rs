// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Registers all built-in tool handlers into a [`ToolRegistry`].

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use hermes_core::{SkillProvider, TerminalBackend, ToolHandler};

use crate as c;
use crate::gateway_approval::GatewayApprovalBinding;
use crate::tools::memory::MemoryContextProvider;
use crate::tools::terminal::TerminalProcessBackendAdapter;
use crate::tools::x_search::XSearchHandler;
use crate::ToolRegistry;

mod policy;
pub use policy::WITHHELD_TOOLS;
use policy::{
    ultra_feature_gate, Gate, CUA, HOST, HOST_WITHHELD, IMAGE_GATE, TERM, TTS_GATE, VISION_GATE,
};

struct Ctx<'a> {
    reg: &'a ToolRegistry,
    term: Arc<dyn TerminalBackend>,
    skills: Arc<dyn SkillProvider>,
    dir: PathBuf,
    vis: Arc<dyn c::VisionBackend>,
    tts: Arc<c::MultiTtsBackend>,
    ha: Arc<dyn c::HomeAssistantBackend>,
    spotify: Arc<dyn c::SpotifyBackend>,
}

impl<'a> Ctx<'a> {
    fn new(
        reg: &'a ToolRegistry,
        term: Arc<dyn TerminalBackend>,
        skills: Arc<dyn SkillProvider>,
        dir: PathBuf,
    ) -> Self {
        let vis = Arc::new(c::OpenAiVisionBackend::from_env().unwrap_or_else(|_| {
            c::OpenAiVisionBackend::new(
                String::new(),
                "https://api.openai.com/v1".into(),
                hermes_core::model_capabilities::DEFAULT_OPENAI_MODEL.into(),
            )
        }));
        let ha = Arc::new(
            c::HaRestBackend::from_env()
                .unwrap_or_else(|_| c::HaRestBackend::new(String::new(), String::new())),
        );
        let spotify = Arc::new(
            c::SpotifyWebApiBackend::from_env_or_auth_store()
                .unwrap_or_else(|_| c::SpotifyWebApiBackend::unconfigured()),
        );
        let tts = Arc::new(c::MultiTtsBackend::new());
        Self {
            reg,
            term,
            skills,
            dir,
            vis,
            tts,
            ha,
            spotify,
        }
    }
}

struct Spec(
    &'static str,
    &'static str,
    &'static [&'static str],
    Gate,
    fn(&Ctx<'_>) -> Arc<dyn ToolHandler>,
);

fn h<T: ToolHandler + 'static>(v: T) -> Arc<dyn ToolHandler> {
    Arc::new(v)
}

macro_rules! specs {
    (@fn -> $x:ident, $e:expr) => { |$x: &Ctx<'_>| h($e) };
    (@fn $e:expr) => { |_: &Ctx<'_>| h($e) };
    (@deps) => { &[] };
    (@deps $d:expr) => { $d };
    (@gate) => { Gate::Always };
    (@gate $g:ident) => { $g };
    ($($ts:literal $em:literal $([$d:expr])? $(@$g:ident)? : $(-> $x:ident,)? $e:expr;)*) => {
        &[$(Spec(
            $ts, $em, specs!(@deps $($d)?), specs!(@gate $($g)?), specs!(@fn $(-> $x,)? $e),
        )),*]
    };
}

const OPENAI_DEPS: &[&str] = &["HERMES_OPENAI_API_KEY", "OPENAI_API_KEY"];
const HA_DEPS: &[&str] = &["HASS_URL", "HASS_TOKEN"];
const SPOTIFY_DEPS: &[&str] = &[
    "HERMES_SPOTIFY_ACCESS_TOKEN",
    "SPOTIFY_ACCESS_TOKEN",
    "HERMES_AUTH_FILE",
];
const VISION_DEPS: &[&str] = &[
    "AUXILIARY_VISION_API_KEY",
    "AUXILIARY_VISION_PROVIDER",
    "AUXILIARY_VISION_MODEL",
    "AUXILIARY_VISION_BASE_URL",
    "HERMES_OPENAI_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "TRUSTEDROUTER_API_KEY",
    "NOUS_API_KEY",
    "GEMINI_API_KEY",
    "XAI_API_KEY",
];

const BUILTIN_SPECS: &[Spec] = specs![
    "web" "🔍": c::WebSearchHandler::new(c::search_backend_from_env_or_fallback());
    "web" "📄": c::WebExtractHandler::new(c::extract_backend_from_env_or_fallback());
    "web" "🕸️": c::WebCrawlHandler::new(c::crawl_backend_from_env_or_fallback());
    "file" "📖" @TERM: -> x, c::ReadFileHandler::new(x.term.clone());
    "file" "✏️" @TERM: -> x, c::WriteFileHandler::new(x.term.clone());
    "file" "🩹" @HOST: c::PatchHandler::new(Arc::new(c::LocalPatchBackend::new()));
    "file" "🔎" @HOST: c::SearchFilesHandler::new(Arc::new(c::LocalSearchBackend::new()));
    "project" "🗂️" @HOST: c::ProjectFactsHandler;
    "project" "🌳" @HOST: c::ProjectTreeHandler;
    "project" "🧭": c::HarnessCockpitHandler::new();
    "ultra_autonomy" "🧠": -> x, c::UltraAutonomyHandler::new(x.dir.clone());
    "vision" "👁️" [VISION_DEPS] @VISION_GATE: -> x, c::VisionAnalyzeHandler::new(x.vis.clone());
    "vision" "🎬" [OPENAI_DEPS] @HOST: -> x, c::VideoAnalyzeHandler::new(Arc::new(c::VisionFrameSamplingVideoBackend::new(x.vis.clone())));
    "spotify" "🎵" [SPOTIFY_DEPS]: -> x, c::SpotifyHandler::new(c::SpotifyTool::Playback, x.spotify.clone());
    "spotify" "🔈" [SPOTIFY_DEPS]: -> x, c::SpotifyHandler::new(c::SpotifyTool::Devices, x.spotify.clone());
    "spotify" "📻" [SPOTIFY_DEPS]: -> x, c::SpotifyHandler::new(c::SpotifyTool::Queue, x.spotify.clone());
    "spotify" "🔎" [SPOTIFY_DEPS]: -> x, c::SpotifyHandler::new(c::SpotifyTool::Search, x.spotify.clone());
    "spotify" "📚" [SPOTIFY_DEPS]: -> x, c::SpotifyHandler::new(c::SpotifyTool::Playlists, x.spotify.clone());
    "spotify" "💿" [SPOTIFY_DEPS]: -> x, c::SpotifyHandler::new(c::SpotifyTool::Albums, x.spotify.clone());
    "spotify" "❤️" [SPOTIFY_DEPS]: -> x, c::SpotifyHandler::new(c::SpotifyTool::Library, x.spotify.clone());
    "skills" "📚": -> x, c::SkillsListHandler::new(x.skills.clone());
    "skills" "📖": -> x, c::SkillViewHandler::new(x.skills.clone());
    "skills" "⚙️": -> x, c::SkillManageHandler::new(x.skills.clone());
    "memory" "🧠": build_memory_handler();
    "todo" "📋": -> x, c::TodoHandler::new(Arc::new(c::FileTodoBackend::new(x.dir.join("todos.json"))));
    "clarify" "❓": c::ClarifyHandler::new(Arc::new(c::SignalClarifyBackend::new()));
    "code_execution" "🖥️" @HOST_WITHHELD: c::ExecuteCodeHandler::new(Arc::new(c::LocalCodeExecutionBackend::default()));
    "delegation" "🤝": c::DelegateTaskHandler::new(Arc::new(c::SignalDelegationBackend::new()));
    "cronjob" "⏰": c::CronjobHandler::new(Arc::new(c::SignalCronjobBackend::new()));
    "messaging" "💬": c::SendMessageHandler::new(Arc::new(c::SignalMessagingBackend::new()));
    "dashboard" "🖥️": c::DashboardControlHandler;
    "homeassistant" "🏠" [HA_DEPS]: -> x, c::HaListEntitiesHandler::new(x.ha.clone());
    "homeassistant" "🏠" [HA_DEPS]: -> x, c::HaGetStateHandler::new(x.ha.clone());
    "homeassistant" "🏠" [HA_DEPS]: -> x, c::HaListServicesHandler::new(x.ha.clone());
    "homeassistant" "🏠" [HA_DEPS]: -> x, c::HaCallServiceHandler::new(x.ha.clone());
    "tts" "🔊" @TTS_GATE: -> x, c::TextToSpeechHandler::new(x.tts.clone());
    "mixture_of_agents" "🤖": c::MixtureOfAgentsHandler;
    "terminal" "📊" @TERM: c::ProcessRegistryHandler::default();
    "voice" "🎙️" [OPENAI_DEPS] @HOST: c::TranscriptionHandler;
    "voice" "🎤": c::VoiceModeHandler;
    "tts" "🎵" [&["ELEVENLABS_API_KEY"]]: -> x, c::TtsPremiumHandler::new(x.tts.clone());
    "security" "🛡️": c::OsvCheckHandler;
    "security" "🔒": c::UrlSafetyHandler;
    "computer_use" "🖱️" [&["HERMES_CUA_DRIVER_CMD"]] @CUA: c::ComputerUseHandler::new(Arc::new(c::CuaDriverBackend::from_env()));
    "system" "🔑" @HOST: c::CredentialFilesHandler;
    "system" "🔐": c::AuthSnapshotHandler;
    "system" "🧩": -> x, c::IntegrationsSnapshotHandler::new(x.reg);
    "system" "🎯": c::ObjectiveSnapshotHandler::new();
    "system" "🛰️": c::MissionSnapshotHandler::new();
    "system" "🧭": -> x, c::ToolPolicySimulateHandler::new(x.reg);
    "system" "🧾": -> x, c::RawTraceControlHandler::new(x.reg);
    "system" "🧬": c::ReplayTraceControlHandler::new();
    "system" "📘": c::RunbookControlHandler::new();
    "system" "📡": c::TelemetrySnapshotHandler::new();
    "system" "🛰️": -> x, c::OpsSnapshotHandler::new(x.reg);
    "system" "💾": c::ToolResultStorageHandler::default();
    "system" "🧹": c::DiskCleanupHandler::default();
];

struct Reg<'a>(&'a ToolRegistry);

impl Reg<'_> {
    fn add(&self, ts: &str, em: &str, handler: Arc<dyn ToolHandler>, deps: Vec<String>, g: Gate) {
        let (wrapped, avail) = g.apply(handler);
        let schema = wrapped.schema();
        let (name, desc) = (schema.name.clone(), schema.description.clone());
        self.0
            .register(name, ts, schema, wrapped, avail, deps, true, desc, em, None);
    }

    fn plain(&self, ts: &str, em: &str, handler: Arc<dyn ToolHandler>) {
        self.add(ts, em, handler, vec![], Gate::Always);
    }

    fn gated(&self, ts: &str, em: &str, handler: Arc<dyn ToolHandler>, gate: Gate) {
        self.add(ts, em, handler, vec![], gate);
    }
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|s| !s.trim().is_empty())
}

fn build_memory_context_provider(
    session_id: String,
    workspace_id: Option<String>,
) -> MemoryContextProvider {
    let turns = Arc::new(AtomicU64::new(0));
    Arc::new(move || {
        let turn_index = turns.fetch_add(1, Ordering::Relaxed) + 1;
        let recorded_at_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Some(c::MemoryContext {
            session_id: session_id.clone(),
            turn_index,
            workspace_id: workspace_id.clone(),
            recorded_at_unix_ms,
            source_excerpt: None,
        })
    })
}

fn build_memory_handler() -> c::MemoryHandler {
    let workspace =
        non_empty_env("TERMINAL_CWD").and_then(|p| c::WorkspaceBinding::bind(Path::new(&p)).ok());
    let workspace_id = workspace.as_ref().map(|b| b.workspace_id().to_owned());
    let session_id = non_empty_env("HERMES_SESSION_ID")
        .unwrap_or_else(|| format!("rt_{}", uuid::Uuid::new_v4().simple()));
    let backend = Arc::new(c::FileMemoryBackend::with_workspace(
        hermes_config::hermes_home().join("memories"),
        workspace,
    ));
    c::MemoryHandler::with_context_provider(
        backend,
        build_memory_context_provider(session_id, workspace_id),
    )
}

fn register_media_and_search(reg: &Reg<'_>, data_dir: &Path, session_search: bool) {
    let x = XSearchHandler::from_env();
    let x_ok = x.is_configured();
    reg.add(
        "x_search",
        "🐦",
        h(x),
        vec!["XAI_API_KEY".into()],
        Gate::Flag(x_ok),
    );

    let img = c::ImageGenRuntimeBackend::from_env_or_managed();
    let img_deps = img.required_env_vars();
    let img_h = h(c::ImageGenerateHandler::new(Arc::new(img)));
    reg.add("image_gen", "🎨", img_h, img_deps, IMAGE_GATE);

    let vid = c::VideoGenBackend::from_env_or_managed();
    let vid_deps = vid.required_env_vars();
    let vid_h = h(c::VideoGenerateHandler::new(Arc::new(vid)));
    reg.add("video_gen", "🎞️", vid_h, vid_deps, Gate::Always);

    if session_search {
        match c::SqliteSessionSearchBackend::new_lazy(data_dir.join("sessions.db")) {
            Ok(b) => reg.plain(
                "session_search",
                "🔍",
                h(c::SessionSearchHandler::new(Arc::new(b))),
            ),
            Err(_) => tracing::warn!(
                "Failed to initialise session search DB; skipping session_search tool"
            ),
        }
    }
}

fn register_dynamic_groups(
    reg: &Reg<'_>,
    term_backend: Arc<dyn TerminalBackend>,
    data_dir: &Path,
    browser: c::SharedBrowser,
    session_search: bool,
) {
    let [(_, term), (_, proc_h)] = command_tool_handlers(term_backend, None);
    reg.gated("terminal", "💻", term, Gate::Terminal);
    reg.gated("terminal", "🧵", proc_h, Gate::Terminal);

    for (tool, ts, em) in c::builtin_ultra_feature_handlers(data_dir.to_path_buf()) {
        let gate = ultra_feature_gate(&tool.schema().name);
        reg.gated(ts, em, tool, gate);
    }
    register_media_and_search(reg, data_dir, session_search);
    for (tool, em) in browser_tool_handlers(browser) {
        reg.plain("browser", em, tool);
    }
}

/// The handlers that give the model's text to a shell or an interpreter, by tool name: `terminal`
/// and `process` on `terminal_backend`. Text that needs confirmation is put to the user
/// `approval` names, or refused without one.
pub fn command_tool_handlers(
    terminal_backend: Arc<dyn TerminalBackend>,
    approval: Option<GatewayApprovalBinding>,
) -> [(&'static str, Arc<dyn ToolHandler>); 2] {
    let mut terminal = c::TerminalHandler::new(terminal_backend.clone());
    let mut process = c::ProcessHandler::new(Arc::new(TerminalProcessBackendAdapter::new(
        terminal_backend,
    )));
    if let Some(binding) = approval {
        terminal = terminal.with_gateway_approval(binding.clone());
        process = process.with_gateway_approval(binding);
    }
    [("terminal", h(terminal)), ("process", h(process))]
}

/// The 10 browser tools, all driving `browser`, each with its emoji.
pub fn browser_tool_handlers(
    browser: c::SharedBrowser,
) -> [(Arc<dyn ToolHandler>, &'static str); 10] {
    use crate::tools::browser::*;
    let vision = c::OpenAiVisionBackend::from_env()
        .map(|b| Arc::new(b) as Arc<dyn c::VisionBackend>)
        .map_err(|e| e.to_string());
    let b = &browser;
    [
        (h(BrowserNavigateHandler::new(b.clone())), "🌐"),
        (h(BrowserSnapshotHandler::new(b.clone())), "📸"),
        (h(BrowserClickHandler::new(b.clone())), "🖱️"),
        (h(BrowserTypeHandler::new(b.clone())), "⌨️"),
        (h(BrowserScrollHandler::new(b.clone())), "📜"),
        (h(BrowserBackHandler::new(b.clone())), "⬅️"),
        (h(BrowserPressHandler::new(b.clone())), "🔘"),
        (h(BrowserGetImagesHandler::new(b.clone())), "🖼️"),
        (h(BrowserVisionHandler::new(b.clone(), vision)), "👁️"),
        (h(BrowserConsoleHandler::new(browser)), "🔧"),
    ]
}

/// Register all built-in tool handlers into the given registry.
pub fn register_builtin_tools(
    registry: &ToolRegistry,
    terminal_backend: Arc<dyn TerminalBackend>,
    skill_provider: Arc<dyn SkillProvider>,
) {
    let browser = c::SharedBrowser::lazy(c::browser_backend_from_env);
    register_builtin_tools_with_browser(registry, terminal_backend, skill_provider, browser);
}

/// [`register_builtin_tools`], with the browser tools driving `browser`.
pub fn register_builtin_tools_with_browser(
    registry: &ToolRegistry,
    terminal_backend: Arc<dyn TerminalBackend>,
    skill_provider: Arc<dyn SkillProvider>,
    browser: c::SharedBrowser,
) {
    let dir = hermes_data_dir();
    register_builtin_tools_with_data_dir(
        registry,
        terminal_backend,
        skill_provider,
        dir,
        browser,
        true,
    );
}

/// [`register_builtin_tools_with_browser`], keeping the tools' own data under `data_dir`.
pub fn register_builtin_tools_with_data_dir(
    registry: &ToolRegistry,
    terminal_backend: Arc<dyn TerminalBackend>,
    skill_provider: Arc<dyn SkillProvider>,
    data_dir: PathBuf,
    browser: c::SharedBrowser,
    session_search: bool,
) {
    let ctx = Ctx::new(
        registry,
        terminal_backend.clone(),
        skill_provider,
        data_dir.clone(),
    );
    let reg = Reg(registry);
    for spec in BUILTIN_SPECS {
        let deps = spec.2.iter().map(|&d| d.into()).collect();
        reg.add(spec.0, spec.1, (spec.4)(&ctx), deps, spec.3);
    }
    register_dynamic_groups(&reg, terminal_backend, &data_dir, browser, session_search);
    tracing::info!("Registered {} built-in tools", registry.list_tools().len());
}

fn hermes_data_dir() -> PathBuf {
    let dir = hermes_config::hermes_home();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[cfg(test)]
pub(crate) mod tests;
