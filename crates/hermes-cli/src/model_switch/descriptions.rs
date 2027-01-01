// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use crate::providers::canonical_provider_id;

const PROVIDER_DESCRIPTIONS: &[(&str, &[&str], &str)] = &[
    (
        "alibaba-coding-plan",
        &[],
        "Alibaba Coding Plan (coding models via DashScope Coding Plan API)",
    ),
    (
        "google-gemini-cli",
        &["gemini-cli", "gemini-oauth"],
        "Google Gemini via OAuth + Code Assist (Code Assist OAuth flow)",
    ),
    (
        "kimi-coding",
        &[],
        "Kimi Coding Plan (api.kimi.com & Moonshot API)",
    ),
    (
        "kimi-coding-cn",
        &[],
        "Kimi / Moonshot China (Domestic direct API)",
    ),
    (
        "minimax-cn",
        &["minimax_cn"],
        "MiniMax China (Domestic direct API)",
    ),
    (
        "xai-oauth",
        &[],
        "xAI Grok OAuth (SuperGrok / Premium+ subscription)",
    ),
    (
        "nous-api",
        &["nous_api", "nousapi", "nous-portal-api"],
        "Nous Portal API key (direct API key access to Nous inference)",
    ),
    (
        "nous",
        &[],
        "Nous Portal (Everything your agent needs, 300+ models with bundled tool use)",
    ),
    ("openrouter", &[], "OpenRouter (Pay-per-use API aggregator)"),
    (
        "trustedrouter",
        &[],
        "TrustedRouter (OpenAI-compatible gateway to many providers)",
    ),
    (
        "moa",
        &[],
        "Mixture of Agents (virtual provider backed by Rust quorum fan-out)",
    ),
    (
        "novita",
        &[],
        "NovitaAI (Cloud: Model API, Agent Sandbox, GPU Cloud)",
    ),
    (
        "anthropic",
        &[],
        "Anthropic (Claude models via API key or Claude Code)",
    ),
    (
        "openai-codex",
        &[],
        "OpenAI Codex (Codex CLI via ChatGPT subscription or API key)",
    ),
    ("openai", &[], "OpenAI API (api.openai.com, API key)"),
    (
        "qwen",
        &[],
        "Qwen Cloud / DashScope (Qwen + multi-provider)",
    ),
    (
        "qwen-oauth",
        &[],
        "Qwen OAuth (Reuses local Qwen CLI login)",
    ),
    (
        "xiaomi",
        &[],
        "Xiaomi MiMo (MiMo-V2.5 and V2 models: pro, omni, flash)",
    ),
    (
        "tencent-tokenhub",
        &[],
        "Tencent TokenHub (Hy3 Preview via tokenhub.tencentmaas.com)",
    ),
    (
        "nvidia",
        &[],
        "NVIDIA NIM (Nemotron models via build.nvidia.com or local NIM)",
    ),
    (
        "copilot",
        &[],
        "GitHub Copilot (Uses GITHUB_TOKEN or gh auth token)",
    ),
    (
        "copilot-acp",
        &[],
        "GitHub Copilot ACP (Spawns copilot --acp --stdio)",
    ),
    ("huggingface", &[], "Hugging Face Inference Providers"),
    ("gemini", &[], "Google AI Studio (Native Gemini API)"),
    (
        "vertex",
        &[],
        "Google Vertex AI (Gemini via GCP; OAuth2 service account or ADC, GCP billing/quotas)",
    ),
    ("deepseek", &[], "DeepSeek (V3, R1, coder, direct API)"),
    ("xai", &[], "xAI Grok (Direct API)"),
    ("zai", &[], "Z.AI / GLM (Zhipu direct API)"),
    (
        "kimi",
        &[],
        "Kimi Coding Plan (api.kimi.com & Moonshot API)",
    ),
    (
        "stepfun",
        &[],
        "StepFun Step Plan (Agent / coding models via Step Plan API)",
    ),
    ("minimax", &[], "MiniMax (Global direct API)"),
    (
        "ollama-cloud",
        &[],
        "Ollama Cloud (Cloud-hosted open models, ollama.com)",
    ),
    ("arcee", &[], "Arcee AI (Trinity models, direct API)"),
    (
        "deepinfra",
        &[],
        "DeepInfra (100+ open models, pay-per-use)",
    ),
    (
        "fireworks",
        &[],
        "Fireworks AI (OpenAI-compatible direct model API)",
    ),
    ("upstage", &[], "Upstage Solar (Solar API)"),
    (
        "coreweave",
        &[],
        "CoreWeave Inference (OpenAI-compatible serverless inference)",
    ),
    ("together", &[], "Together AI (Chat models on Together AI)"),
    (
        "reka",
        &[],
        "Reka (OpenAI-compatible API for open-weight models)",
    ),
    (
        "bf16",
        &[],
        "bf16.ai (Uncensored open-weight models, 1M context)",
    ),
    ("gmi", &[], "GMI Cloud (Multi-model direct API)"),
    ("kilocode", &[], "Kilo Code (Kilo Gateway API)"),
    (
        "opencode-zen",
        &[],
        "OpenCode Zen (Curated models, pay-as-you-go)",
    ),
    ("opencode-go", &[], "OpenCode Go (Open models subscription)"),
    (
        "bedrock",
        &[],
        "AWS Bedrock (Claude, Nova, Llama, DeepSeek; IAM or API key)",
    ),
    (
        "azure-foundry",
        &[],
        "Azure Foundry (OpenAI-style or Anthropic-style endpoint, your Azure AI deployment)",
    ),
    (
        "ai-gateway",
        &[],
        "Vercel AI Gateway (OpenAI-compatible gateway)",
    ),
    (
        "ollama-local",
        &[],
        "Ollama Local (local OpenAI-compatible server)",
    ),
    (
        "llama-cpp",
        &[],
        "llama.cpp Server (local OpenAI-compatible endpoint)",
    ),
    (
        "vllm",
        &[],
        "vLLM Server (local/self-host OpenAI-compatible endpoint)",
    ),
    ("mlx", &[], "MLX Server (Apple Silicon local endpoint)"),
    (
        "apple-ane",
        &[],
        "Apple ANE Endpoint (private local endpoint)",
    ),
    (
        "sglang",
        &[],
        "SGLang Server (local/self-host OpenAI-compatible endpoint)",
    ),
    (
        "tgi",
        &[],
        "Text Generation Inference (local/self-host endpoint)",
    ),
    (
        "lmstudio",
        &["lm-studio", "lm_studio"],
        "LM Studio (local desktop OpenAI-compatible model server)",
    ),
    (
        "lmdeploy",
        &["lm-deploy", "lm_deploy"],
        "LMDeploy (self-host OpenAI-compatible inference server)",
    ),
    (
        "localai",
        &["local-ai", "local_ai"],
        "LocalAI (local/self-host OpenAI-compatible server)",
    ),
    (
        "koboldcpp",
        &["kobold-cpp", "kobold"],
        "KoboldCpp (single-binary local OpenAI-compatible server)",
    ),
    (
        "text-generation-webui",
        &["text-generation-web-ui", "textgen-webui", "oobabooga"],
        "text-generation-webui / oobabooga (local OpenAI-compatible server)",
    ),
    (
        "tabbyapi",
        &["tabby-api", "exllama", "exllamav2"],
        "TabbyAPI / ExLlamaV2 (local OpenAI-compatible server)",
    ),
];

pub fn provider_picker_description(provider: &str) -> &'static str {
    let raw = provider.trim();
    if let Some((_, _, description)) = PROVIDER_DESCRIPTIONS.iter().find(|(slug, aliases, _)| {
        slug.eq_ignore_ascii_case(raw)
            || aliases.iter().any(|alias| alias.eq_ignore_ascii_case(raw))
    }) {
        return description;
    }
    let canonical = canonical_provider_id(&raw.to_ascii_lowercase());
    PROVIDER_DESCRIPTIONS
        .iter()
        .find(|(slug, _, _)| *slug == canonical)
        .map_or("Provider catalog entry", |(_, _, description)| description)
}
