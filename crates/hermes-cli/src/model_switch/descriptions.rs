// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use crate::providers::canonical_provider_id;

/// Pipe-delimited provider descriptions (`slug|comma-aliases|description`).
const PROVIDER_DESCRIPTIONS: &str = "\
alibaba-coding-plan||Alibaba Coding Plan (coding models via DashScope Coding Plan API)\n\
google-gemini-cli|gemini-cli,gemini-oauth|Google Gemini via OAuth + Code Assist (Code Assist OAuth flow)\n\
kimi-coding||Kimi Coding Plan (api.kimi.com & Moonshot API)\n\
kimi-coding-cn||Kimi / Moonshot China (Domestic direct API)\n\
minimax-cn|minimax_cn|MiniMax China (Domestic direct API)\n\
xai-oauth||xAI Grok OAuth (SuperGrok / Premium+ subscription)\n\
nous-api|nous_api,nousapi,nous-portal-api|Nous Portal API key (direct API key access to Nous inference)\n\
nous||Nous Portal (Everything your agent needs, 300+ models with bundled tool use)\n\
openrouter||OpenRouter (Pay-per-use API aggregator)\n\
trustedrouter||TrustedRouter (OpenAI-compatible gateway to many providers)\n\
moa||Mixture of Agents (virtual provider backed by Rust quorum fan-out)\n\
novita||NovitaAI (Cloud: Model API, Agent Sandbox, GPU Cloud)\n\
anthropic||Anthropic (Claude models via API key or Claude Code)\n\
openai-codex||OpenAI Codex (Codex CLI via ChatGPT subscription or API key)\n\
openai||OpenAI API (api.openai.com, API key)\n\
qwen||Qwen Cloud / DashScope (Qwen + multi-provider)\n\
qwen-oauth||Qwen OAuth (Reuses local Qwen CLI login)\n\
xiaomi||Xiaomi MiMo (MiMo-V2.5 and V2 models: pro, omni, flash)\n\
tencent-tokenhub||Tencent TokenHub (Hy3 Preview via tokenhub.tencentmaas.com)\n\
nvidia||NVIDIA NIM (Nemotron models via build.nvidia.com or local NIM)\n\
copilot||GitHub Copilot (Uses GITHUB_TOKEN or gh auth token)\n\
copilot-acp||GitHub Copilot ACP (Spawns copilot --acp --stdio)\n\
huggingface||Hugging Face Inference Providers\n\
gemini||Google AI Studio (Native Gemini API)\n\
vertex||Google Vertex AI (Gemini via GCP; OAuth2 service account or ADC, GCP billing/quotas)\n\
deepseek||DeepSeek (V3, R1, coder, direct API)\n\
xai||xAI Grok (Direct API)\n\
zai||Z.AI / GLM (Zhipu direct API)\n\
kimi||Kimi Coding Plan (api.kimi.com & Moonshot API)\n\
stepfun||StepFun Step Plan (Agent / coding models via Step Plan API)\n\
minimax||MiniMax (Global direct API)\n\
ollama-cloud||Ollama Cloud (Cloud-hosted open models, ollama.com)\n\
arcee||Arcee AI (Trinity models, direct API)\n\
deepinfra||DeepInfra (100+ open models, pay-per-use)\n\
fireworks||Fireworks AI (OpenAI-compatible direct model API)\n\
upstage||Upstage Solar (Solar API)\n\
coreweave||CoreWeave Inference (OpenAI-compatible serverless inference)\n\
together||Together AI (Chat models on Together AI)\n\
reka||Reka (OpenAI-compatible API for open-weight models)\n\
bf16||bf16.ai (Uncensored open-weight models, 1M context)\n\
aiapi-network||AI API (aiapi.network) (OpenAI-compatible API, models from several labs)\n\
gmi||GMI Cloud (Multi-model direct API)\n\
kilocode||Kilo Code (Kilo Gateway API)\n\
opencode-zen||OpenCode Zen (Curated models, pay-as-you-go)\n\
opencode-go||OpenCode Go (Open models subscription)\n\
bedrock||AWS Bedrock (Claude, Nova, Llama, DeepSeek; IAM or API key)\n\
azure-foundry||Azure Foundry (OpenAI-style or Anthropic-style endpoint, your Azure AI deployment)\n\
ai-gateway||Vercel AI Gateway (OpenAI-compatible gateway)\n\
ollama-local||Ollama Local (local OpenAI-compatible server)\n\
llama-cpp||llama.cpp Server (local OpenAI-compatible endpoint)\n\
vllm||vLLM Server (local/self-host OpenAI-compatible endpoint)\n\
mlx||MLX Server (Apple Silicon local endpoint)\n\
apple-ane||Apple ANE Endpoint (private local endpoint)\n\
sglang||SGLang Server (local/self-host OpenAI-compatible endpoint)\n\
tgi||Text Generation Inference (local/self-host endpoint)\n\
lmstudio|lm-studio,lm_studio|LM Studio (local desktop OpenAI-compatible model server)\n\
lmdeploy|lm-deploy,lm_deploy|LMDeploy (self-host OpenAI-compatible inference server)\n\
localai|local-ai,local_ai|LocalAI (local/self-host OpenAI-compatible server)\n\
koboldcpp|kobold-cpp,kobold|KoboldCpp (single-binary local OpenAI-compatible server)\n\
text-generation-webui|text-generation-web-ui,textgen-webui,oobabooga|text-generation-webui / oobabooga (local OpenAI-compatible server)\n\
tabbyapi|tabby-api,exllama,exllamav2|TabbyAPI / ExLlamaV2 (local OpenAI-compatible server)\n";

fn lookup_provider_description(key: &str, match_aliases: bool) -> Option<&'static str> {
    PROVIDER_DESCRIPTIONS.lines().find_map(|row| {
        let (slug, rest) = row.split_once('|')?;
        let (aliases, description) = rest.split_once('|')?;
        let matched = slug.eq_ignore_ascii_case(key)
            || (match_aliases
                && aliases
                    .split(',')
                    .any(|alias| alias.eq_ignore_ascii_case(key)));
        matched.then_some(description)
    })
}

pub fn provider_picker_description(provider: &str) -> &'static str {
    let raw = provider.trim();
    if raw.is_empty() {
        return "Provider catalog entry";
    }
    if let Some(description) = lookup_provider_description(raw, true) {
        return description;
    }
    let canonical = canonical_provider_id(&raw.to_ascii_lowercase());
    lookup_provider_description(&canonical, false).unwrap_or("Provider catalog entry")
}
