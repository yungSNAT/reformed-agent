// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

pub const KNOWN_PROVIDERS: &[&str] = &[
    "openai",
    "anthropic",
    "openrouter",
    "trustedrouter",
    "moa",
    "codex",
    "openai-codex",
    "custom",
    "qwen",
    "qwen-oauth",
    "google-gemini-cli",
    "gemini",
    "vertex",
    "kimi",
    "kimi-coding",
    "kimi-coding-cn",
    "minimax",
    "minimax-cn",
    "minimax-oauth",
    "novita",
    "stepfun",
    "nous",
    "nous-api",
    "copilot",
    "copilot-acp",
    "ai-gateway",
    "alibaba",
    "alibaba-cn",
    "alibaba-coding-plan",
    "alibaba-token-plan",
    "alibaba-token-plan-cn",
    "arcee",
    "azure-foundry",
    "bf16",
    "coreweave",
    "deepinfra",
    "fireworks",
    "upstage",
    "reka",
    "together",
    "bedrock",
    "deepseek",
    "huggingface",
    "kilocode",
    "gmi",
    "nodecode",
    "nvidia",
    "ollama-cloud",
    "ollama-local",
    "llama-cpp",
    "vllm",
    "mlx",
    "apple-ane",
    "sglang",
    "tgi",
    "lmstudio",
    "lmdeploy",
    "localai",
    "koboldcpp",
    "text-generation-webui",
    "tabbyapi",
    "opencode-go",
    "opencode-zen",
    "xai",
    "xiaomi",
    "tencent-tokenhub",
    "zai",
];

pub const OAUTH_CAPABLE_PROVIDERS: &[&str] = &[
    "openai",
    "anthropic",
    "nous",
    "openai-codex",
    "qwen-oauth",
    "google-gemini-cli",
];

pub const MODELS_DEV_MERGED_PROVIDERS: &[&str] = &[
    "opencode-go",
    "opencode-zen",
    "deepseek",
    "kilocode",
    "fireworks",
    "mistral",
    "cohere",
    "perplexity",
    "groq",
    "nvidia",
    "huggingface",
    "zai",
    "minimax",
    "minimax-cn",
    "gemini",
    "google",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCapability {
    pub id: String,
    pub oauth_supported: bool,
    pub models_dev_merged: bool,
    pub managed_tools_supported: bool,
}

pub fn known_providers() -> Vec<&'static str> {
    KNOWN_PROVIDERS.to_vec()
}

pub fn oauth_capable_providers() -> Vec<&'static str> {
    OAUTH_CAPABLE_PROVIDERS.to_vec()
}

/// Providers whose aliases every provider-name normaliser shares: the
/// canonical id, then its aliases. Each normaliser falls back to this table.
pub const PROVIDER_ALIASES: &[(&str, &[&str])] = &[
    ("trustedrouter", &["trusted-router", "trustedrouter.com"]),
    ("alibaba-cn", &["dashscope-cn", "alibaba-cloud-cn"]),
    ("alibaba-token-plan", &["dashscope-token-plan"]),
    ("alibaba-token-plan-cn", &["dashscope-token-plan-cn"]),
    ("deepinfra", &["deep-infra", "deepinfra-ai"]),
    ("fireworks", &["fireworks-ai", "fw"]),
    ("upstage", &["solar"]),
    ("together", &["together-ai", "togetherai"]),
    ("reka", &["reka-ai"]),
    ("bf16", &["bf16.ai", "bf16-ai"]),
    ("nodecode", &["nodecode.ai", "nodecode-ai"]),
    ("minimax", &["mini-max"]),
    (
        "minimax-oauth",
        &["minimax_oauth", "minimax-portal", "minimax-global"],
    ),
];

/// The canonical id of a lowercase alias listed in `PROVIDER_ALIASES`.
pub fn provider_for_alias(alias: &str) -> Option<&'static str> {
    PROVIDER_ALIASES
        .iter()
        .find(|(_, aliases)| aliases.contains(&alias))
        .map(|(id, _)| *id)
}

/// The aliases `PROVIDER_ALIASES` lists for a canonical id.
pub fn provider_aliases(id: &str) -> &'static [&'static str] {
    PROVIDER_ALIASES
        .iter()
        .find(|(provider, _)| *provider == id)
        .map_or(&[], |(_, aliases)| aliases)
}

const QWEN_DASHSCOPE_ALIASES: &[&str] = &[
    "alibaba",
    "alibaba-coding-plan",
    "dashscope",
    "alibaba-cloud",
    "qwen-dashscope",
    "aliyun",
];

const ALIBABA_TOKEN_PLAN_CN_KEYS: &[&str] = &[
    "ALIBABA_TOKEN_PLAN_CN_API_KEY",
    "ALIBABA_TOKEN_PLAN_API_KEY",
];

fn is_qwen_dashscope_alias(provider: &str) -> bool {
    QWEN_DASHSCOPE_ALIASES.contains(&provider)
}

pub fn canonical_provider_id(provider: &str) -> String {
    let normalized = provider.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "codex" => "openai-codex".to_string(),
        "claude" | "claude-code" => "anthropic".to_string(),
        "mixture" | "mixture-of-agents" | "mixture_of_agents" => "moa".to_string(),
        "qwen-cli" | "qwen-portal" => "qwen-oauth".to_string(),
        "nous_api" | "nousapi" | "nous-portal-api" => "nous-api".to_string(),
        "gemini-cli" | "gemini-oauth" => "google-gemini-cli".to_string(),
        "google" | "google-gemini" | "google-ai-studio" => "gemini".to_string(),
        "google-vertex" | "vertex-ai" | "gcp-vertex" | "vertexai" => "vertex".to_string(),
        "azure" | "azure-ai-foundry" | "azure_ai_foundry" => "azure-foundry".to_string(),
        "step" | "step-plan" => "stepfun".to_string(),
        "moonshot" | "kimi-coding" | "kimi-coding-cn" => "kimi".to_string(),
        name if is_qwen_dashscope_alias(name) => "qwen".to_string(),
        "minimax_cn" | "minimax-china" => "minimax-cn".to_string(),
        "novita-ai" | "novitaai" => "novita".to_string(),
        "glm" | "z-ai" | "z_ai" | "zhipu" => "zai".to_string(),
        "aigateway" | "vercel" => "ai-gateway".to_string(),
        "github-copilot" | "github-models" => "copilot".to_string(),
        "github-copilot-acp" | "copilot-acp-agent" => "copilot-acp".to_string(),
        "hf" | "hugging-face" | "huggingface-hub" => "huggingface".to_string(),
        "gmi-cloud" | "gmicloud" => "gmi".to_string(),
        "arcee-ai" | "arceeai" => "arcee".to_string(),
        "mimo" | "xiaomi-mimo" => "xiaomi".to_string(),
        "tencent" | "tokenhub" | "tencent-cloud" | "tencentmaas" => "tencent-tokenhub".to_string(),
        "aws" | "aws-bedrock" | "amazon-bedrock" | "amazon" => "bedrock".to_string(),
        "kilo" | "kilo-code" | "kilo-gateway" => "kilocode".to_string(),
        "opencode" | "opencode-zen" | "zen" => "opencode-zen".to_string(),
        "go" => "opencode-go".to_string(),
        "ollama" => "ollama-local".to_string(),
        "llama.cpp" | "llamacpp" | "llamafile" => "llama-cpp".to_string(),
        "ollvm" | "llvm" => "vllm".to_string(),
        "mlx-lm" | "apple-mlx" | "vmlx" | "omlx" | "mlx-vlm" | "mlxvlm" | "mlx-openai-server" => {
            "mlx".to_string()
        }
        "ane" | "apple-neural-engine" | "neural-engine" => "apple-ane".to_string(),
        "text-generation-inference" => "tgi".to_string(),
        "lm-studio" | "lm_studio" | "lm studio" => "lmstudio".to_string(),
        "lm-deploy" | "lm_deploy" => "lmdeploy".to_string(),
        "local-ai" | "local_ai" => "localai".to_string(),
        "kobold-cpp" | "kobold" => "koboldcpp".to_string(),
        "oobabooga" | "textgen-webui" | "textgen_webui" | "text-generation-web-ui" => {
            "text-generation-webui".to_string()
        }
        "tabby-api" | "tabby_api" | "exllama" | "exllamav2" => "tabbyapi".to_string(),
        _ => provider_for_alias(&normalized).map_or(normalized, str::to_string),
    }
}

/// Whether `provider` names a built-in provider or one of its known aliases.
pub fn is_known_provider(provider: &str) -> bool {
    let trimmed = provider.trim();
    if trimmed.is_empty() {
        return false;
    }
    let canonical = canonical_provider_id(trimmed);
    KNOWN_PROVIDERS
        .iter()
        .chain(MODELS_DEV_MERGED_PROVIDERS.iter())
        .any(|known| known.eq_ignore_ascii_case(&canonical))
}

/// Whether `prefix` resolves to a known provider, one of `configured_providers`,
/// or `explicit_provider`.
pub fn is_provider_prefix<S: AsRef<str>>(
    prefix: &str,
    configured_providers: &[S],
    explicit_provider: Option<&str>,
) -> bool {
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_known_provider(trimmed) {
        return true;
    }
    let canonical = canonical_provider_id(trimmed);
    explicit_provider.is_some_and(|explicit| canonical_provider_id(explicit) == canonical)
        || configured_providers
            .iter()
            .any(|candidate| canonical_provider_id(candidate.as_ref()) == canonical)
}

/// Split `spec` into `(provider, model)` only when the substring before the
/// first `:` identifies a known, configured, or explicit provider.
pub fn split_qualified_provider_model<'a, S: AsRef<str>>(
    spec: &'a str,
    configured_providers: &[S],
    explicit_provider: Option<&str>,
) -> Option<(&'a str, &'a str)> {
    let trimmed = spec.trim();
    let (left, right) = trimmed.split_once(':')?;
    let left = left.trim();
    if is_provider_prefix(left, configured_providers, explicit_provider) {
        Some((left, right.trim()))
    } else {
        None
    }
}

/// `typed` under the provider that `settings_model` names.
///
/// `typed` comes back unchanged when `settings_model` names no provider, and when
/// `typed` is empty, is `settings_model`, starts with a provider or asks for a list. A
/// provider's name alone, such as `qwen`, is a model name here.
pub fn keep_settings_provider<S: AsRef<str>>(
    settings_model: &str,
    typed: &str,
    configured_providers: &[S],
    is_local_or_custom: impl Fn(&str) -> bool,
) -> String {
    let name = typed.trim();
    let split = |model| split_qualified_provider_model(model, configured_providers, None);
    let Some((provider, _)) = split(settings_model) else {
        return typed.to_string();
    };
    let is_unchanged = name.is_empty()
        || name == settings_model.trim()
        || provider.eq_ignore_ascii_case("auto")
        || ["list", "ls"].contains(&name.to_ascii_lowercase().as_str())
        || split(name).is_some_and(|(prefix, tag)| {
            !(is_ollama_tag(prefix, tag, configured_providers) && is_local_or_custom(provider))
        });
    if is_unchanged {
        typed.to_string()
    } else {
        format!("{provider}:{name}")
    }
}

/// `model` on `provider`, instead of on the provider that its name starts with.
pub fn replace_provider<S: AsRef<str>>(
    provider: &str,
    model: &str,
    configured_providers: &[S],
    is_local_or_custom: impl Fn(&str) -> bool,
) -> String {
    let name = match split_qualified_provider_model(model, configured_providers, Some(provider)) {
        Some((prefix, tag))
            if !(is_ollama_tag(prefix, tag, configured_providers)
                && is_local_or_custom(provider)) =>
        {
            tag
        }
        _ => model.trim(),
    };
    format!("{provider}:{name}")
}

/// Whether `prefix:tag` is a name such as `mistral:7b`, whose family Ollama lists
/// under the name of a hosted provider.
fn is_ollama_tag<S: AsRef<str>>(prefix: &str, tag: &str, configured_providers: &[S]) -> bool {
    ["mistral", "qwen", "solar"].contains(&prefix)
        && (tag == "latest" || tag.starts_with(|first: char| first.is_ascii_digit()))
        && !configured_providers
            .iter()
            .any(|name| name.as_ref().eq_ignore_ascii_case(prefix))
}

pub fn provider_capability_for(provider: &str) -> Option<ProviderCapability> {
    let normalized = canonical_provider_id(provider);
    if normalized.is_empty() {
        return None;
    }
    Some(ProviderCapability {
        id: normalized.clone(),
        oauth_supported: OAUTH_CAPABLE_PROVIDERS
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(&normalized)),
        models_dev_merged: MODELS_DEV_MERGED_PROVIDERS
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(&normalized)),
        managed_tools_supported: normalized == "nous",
    })
}

/// Environment variables holding a provider's API key, in the order a run
/// reads them; `auth` status checks read the same list. `configured` is the
/// provider name as configured, in lowercase, and `canonical` its canonical
/// id: `kimi-coding`, `kimi-coding-cn` and `minimax-cn` have their own order.
/// Providers whose key comes from elsewhere (local backends, Bedrock) have none.
pub fn provider_api_key_env_vars(configured: &str, canonical: &str) -> &'static [&'static str] {
    match configured {
        "kimi-coding" => return &["KIMI_CODING_API_KEY", "KIMI_API_KEY", "MOONSHOT_API_KEY"],
        "kimi-coding-cn" => return &["KIMI_CN_API_KEY", "KIMI_API_KEY", "MOONSHOT_API_KEY"],
        "minimax-cn" | "minimax_cn" | "minimax-china" => {
            return &["MINIMAX_CN_API_KEY", "MINIMAX_API_KEY"]
        }
        "alibaba-token-plan" | "dashscope-token-plan" => return &["ALIBABA_TOKEN_PLAN_API_KEY"],
        "alibaba-token-plan-cn" | "dashscope-token-plan-cn" => return ALIBABA_TOKEN_PLAN_CN_KEYS,
        _ => {}
    }
    match canonical {
        "openai" => &["HERMES_OPENAI_API_KEY", "OPENAI_API_KEY"],
        "openai-codex" => &["HERMES_OPENAI_CODEX_API_KEY"],
        "anthropic" => &[
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ],
        // Upstream `hermes_cli/auth.py` PROVIDER_REGISTRY["gemini"] reads these in this order.
        "gemini" => &["GOOGLE_API_KEY", "GEMINI_API_KEY"],
        "google-gemini-cli" => &[
            "HERMES_GEMINI_OAUTH_API_KEY",
            "GOOGLE_API_KEY",
            "GEMINI_API_KEY",
        ],
        "openrouter" => &["OPENROUTER_API_KEY"],
        "trustedrouter" => &["TRUSTEDROUTER_API_KEY"],
        "qwen" | "alibaba-cn" => &["DASHSCOPE_API_KEY"],
        "alibaba-token-plan" => &["ALIBABA_TOKEN_PLAN_API_KEY"],
        "alibaba-token-plan-cn" => ALIBABA_TOKEN_PLAN_CN_KEYS,
        "qwen-oauth" => &["HERMES_QWEN_OAUTH_API_KEY", "DASHSCOPE_API_KEY"],
        "kimi" => &[
            "KIMI_API_KEY",
            "KIMI_CODING_API_KEY",
            "MOONSHOT_API_KEY",
            "KIMI_CN_API_KEY",
        ],
        "minimax" => &["MINIMAX_API_KEY", "MINIMAX_CN_API_KEY"],
        "stepfun" => &["HERMES_STEPFUN_API_KEY", "STEPFUN_API_KEY"],
        "novita" => &["NOVITA_API_KEY"],
        "nous" | "nous-api" => &["NOUS_API_KEY"],
        "copilot" => &[
            "COPILOT_GITHUB_TOKEN",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GITHUB_COPILOT_TOKEN",
        ],
        "ai-gateway" => &["AI_GATEWAY_API_KEY"],
        "arcee" => &["ARCEEAI_API_KEY", "ARCEE_API_KEY"],
        "deepinfra" => &["DEEPINFRA_API_KEY"],
        "fireworks" => &["FIREWORKS_API_KEY"],
        "upstage" => &["UPSTAGE_API_KEY"],
        "coreweave" => &["COREWEAVE_API_KEY"],
        "together" => &["TOGETHER_API_KEY"],
        "reka" => &["REKA_API_KEY"],
        "bf16" => &["BF16_API_KEY"],
        "nodecode" => &["NODECODE_API_KEY"],
        "deepseek" => &["DEEPSEEK_API_KEY"],
        "huggingface" => &["HF_TOKEN"],
        "gmi" => &["GMI_API_KEY"],
        "kilocode" => &["KILOCODE_API_KEY"],
        "nvidia" => &["NVIDIA_API_KEY"],
        "ollama-cloud" => &["OLLAMA_API_KEY"],
        "opencode-go" => &["OPENCODE_GO_API_KEY"],
        "opencode-zen" => &["OPENCODE_ZEN_API_KEY"],
        "xai" => &["XAI_API_KEY"],
        "xiaomi" => &["XIAOMI_API_KEY"],
        "tencent-tokenhub" => &["TOKENHUB_API_KEY"],
        "zai" => &["GLM_API_KEY", "ZAI_API_KEY", "Z_AI_API_KEY"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use serde::Deserialize;

    use super::{
        canonical_provider_id, known_providers, oauth_capable_providers, provider_aliases,
        provider_capability_for, provider_for_alias, MODELS_DEV_MERGED_PROVIDERS, PROVIDER_ALIASES,
    };

    #[derive(Debug, Deserialize)]
    struct ProviderSnapshot {
        required_known_provider_ids: Vec<String>,
        required_oauth_provider_ids: Vec<String>,
    }

    fn snapshot_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/parity/upstream-provider-auth-snapshot.json")
    }

    fn load_snapshot() -> ProviderSnapshot {
        let path = snapshot_path();
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {} failed: {}", path.display(), err));
        serde_json::from_str(&raw)
            .unwrap_or_else(|err| panic!("parse {} failed: {}", path.display(), err))
    }

    #[test]
    fn shared_provider_aliases_normalise_to_their_provider() {
        for (id, aliases) in PROVIDER_ALIASES {
            assert_eq!(canonical_provider_id(id), *id);
            assert_eq!(provider_aliases(id), *aliases);
            for alias in *aliases {
                assert_eq!(canonical_provider_id(&alias.to_uppercase()), *id, "{alias}");
            }
        }
        assert_eq!(provider_for_alias("deepinfra"), None);
        assert!(provider_aliases("openai").is_empty());
    }

    #[test]
    fn catalogue_plugin_providers_are_known_with_their_keys() {
        for (configured, canonical, key) in [
            ("coreweave", "coreweave", "COREWEAVE_API_KEY"),
            ("together", "together", "TOGETHER_API_KEY"),
            ("together-ai", "together", "TOGETHER_API_KEY"),
            ("togetherai", "together", "TOGETHER_API_KEY"),
            ("reka", "reka", "REKA_API_KEY"),
            ("reka-ai", "reka", "REKA_API_KEY"),
            ("bf16", "bf16", "BF16_API_KEY"),
            ("bf16.ai", "bf16", "BF16_API_KEY"),
            ("bf16-ai", "bf16", "BF16_API_KEY"),
            ("nodecode", "nodecode", "NODECODE_API_KEY"),
            ("nodecode.ai", "nodecode", "NODECODE_API_KEY"),
            ("nodecode-ai", "nodecode", "NODECODE_API_KEY"),
            ("trustedrouter", "trustedrouter", "TRUSTEDROUTER_API_KEY"),
            ("trusted-router", "trustedrouter", "TRUSTEDROUTER_API_KEY"),
            (
                "trustedrouter.com",
                "trustedrouter",
                "TRUSTEDROUTER_API_KEY",
            ),
        ] {
            assert_eq!(canonical_provider_id(configured), canonical, "{configured}");
            assert_eq!(
                super::provider_api_key_env_vars(configured, canonical),
                &[key],
                "{configured}"
            );
            assert!(known_providers().contains(&canonical), "{canonical}");
        }
        // Their pickers list each provider's own catalogue, not models.dev's.
        for provider in [
            "coreweave",
            "togetherai",
            "reka",
            "bf16.ai",
            "trustedrouter",
            "nodecode.ai",
        ] {
            let capability = provider_capability_for(provider).expect("capability");
            assert!(!capability.models_dev_merged, "{provider}");
        }
        assert_eq!(
            provider_capability_for("togetherai").unwrap().id,
            "together"
        );
        assert_eq!(provider_capability_for("bf16.ai").unwrap().id, "bf16");
    }

    #[test]
    fn alibaba_dashscope_qwen_aliases_resolve_ids_and_api_keys() {
        assert_eq!(
            super::provider_api_key_env_vars("openrouter", "openrouter"),
            &["OPENROUTER_API_KEY"]
        );
        for alias in [
            "alibaba",
            "alibaba-coding-plan",
            "dashscope",
            "alibaba-cloud",
            "qwen-dashscope",
            "aliyun",
        ] {
            assert_eq!(canonical_provider_id(alias), "qwen", "{alias}");
            assert_eq!(
                super::provider_api_key_env_vars(alias, "qwen"),
                &["DASHSCOPE_API_KEY"],
                "{alias}"
            );
        }
    }

    #[test]
    fn alibaba_dashscope_regional_and_token_plan_profiles_resolve_keys() {
        let cn_keys: &[&str] = &["DASHSCOPE_API_KEY"];
        let plan_keys: &[&str] = &["ALIBABA_TOKEN_PLAN_API_KEY"];
        let plan_cn_keys: &[&str] = &[
            "ALIBABA_TOKEN_PLAN_CN_API_KEY",
            "ALIBABA_TOKEN_PLAN_API_KEY",
        ];
        for (configured, canonical, expected_keys) in [
            ("alibaba-cn", "alibaba-cn", cn_keys),
            ("dashscope-cn", "alibaba-cn", cn_keys),
            ("alibaba-cloud-cn", "alibaba-cn", cn_keys),
            ("alibaba-token-plan", "alibaba-token-plan", plan_keys),
            ("dashscope-token-plan", "alibaba-token-plan", plan_keys),
            (
                "alibaba-token-plan-cn",
                "alibaba-token-plan-cn",
                plan_cn_keys,
            ),
            (
                "dashscope-token-plan-cn",
                "alibaba-token-plan-cn",
                plan_cn_keys,
            ),
        ] {
            assert_eq!(canonical_provider_id(configured), canonical, "{configured}");
            assert!(known_providers().contains(&canonical), "{canonical}");
            assert_eq!(
                super::provider_api_key_env_vars(configured, "qwen"),
                expected_keys,
                "{configured} (via qwen runtime)"
            );
            assert_eq!(
                super::provider_api_key_env_vars("other", canonical),
                expected_keys,
                "{canonical} (via canonical)"
            );
        }
    }

    #[test]
    fn kimi_and_minimax_china_names_read_their_own_keys_first() {
        assert_eq!(
            super::provider_api_key_env_vars("kimi-coding-cn", "kimi"),
            &["KIMI_CN_API_KEY", "KIMI_API_KEY", "MOONSHOT_API_KEY"]
        );
        for name in ["minimax-cn", "minimax_cn", "minimax-china"] {
            assert_eq!(
                super::provider_api_key_env_vars(name, "minimax-cn"),
                &["MINIMAX_CN_API_KEY", "MINIMAX_API_KEY"],
                "{name}"
            );
        }
    }

    #[test]
    fn known_provider_registry_covers_upstream_snapshot_required_ids() {
        let snapshot = load_snapshot();
        let known: BTreeSet<String> = known_providers()
            .into_iter()
            .map(|provider| provider.to_string())
            .collect();

        let missing: Vec<String> = snapshot
            .required_known_provider_ids
            .into_iter()
            .filter(|provider| !known.contains(provider))
            .collect();

        assert!(
            missing.is_empty(),
            "missing providers from known_providers: {:?}",
            missing
        );
    }

    #[test]
    fn oauth_capable_provider_registry_matches_upstream_snapshot() {
        let snapshot = load_snapshot();
        let expected: BTreeSet<String> = snapshot.required_oauth_provider_ids.into_iter().collect();
        let actual: BTreeSet<String> = oauth_capable_providers()
            .into_iter()
            .map(|provider| provider.to_string())
            .collect();
        let missing: Vec<String> = expected
            .iter()
            .filter(|provider| !actual.contains(*provider))
            .cloned()
            .collect();
        assert!(
            missing.is_empty(),
            "missing upstream oauth-capable providers: {:?}",
            missing
        );
        assert!(
            actual.contains("openai"),
            "OpenAI OAuth capability should be enabled for Reformed Agent"
        );
    }

    #[test]
    fn known_provider_registry_has_no_duplicates() {
        let list = known_providers();
        let set: BTreeSet<&str> = list.iter().copied().collect();
        assert_eq!(
            list.len(),
            set.len(),
            "known provider registry contains duplicate ids"
        );
    }

    #[test]
    fn provider_capability_lookup_requires_an_id() {
        assert!(provider_capability_for("").is_none());
        assert!(provider_capability_for(" \t ").is_none());
    }

    #[test]
    fn provider_capability_registry_marks_nous_as_oauth_and_managed_tools() {
        let cap = provider_capability_for("nous").expect("nous capability");
        assert!(cap.oauth_supported);
        assert!(cap.managed_tools_supported);
        assert!(!cap.models_dev_merged);

        let direct = provider_capability_for("nous-portal-api").expect("nous-api capability");
        assert_eq!(direct.id, "nous-api");
        assert!(!direct.oauth_supported);
        assert!(!direct.managed_tools_supported);
    }

    #[test]
    fn provider_capability_registry_marks_models_dev_merged_providers() {
        for provider in MODELS_DEV_MERGED_PROVIDERS {
            let cap = provider_capability_for(provider).expect("capability");
            assert!(
                cap.models_dev_merged,
                "models.dev merged provider missing capability bit: {provider}"
            );
        }
    }

    #[test]
    fn the_minimax_sign_in_service_is_a_provider_under_each_name() {
        let keep = |settings: &str, typed: &str| {
            super::keep_settings_provider(settings, typed, &[] as &[&str], |_| false)
        };
        for name in [
            "minimax-oauth",
            "minimax_oauth",
            "minimax-portal",
            "minimax-global",
        ] {
            let typed = format!("{name}:MiniMax-M3");
            assert_eq!(keep("openai:gpt-5.5", &typed), typed);
            assert_eq!(keep(&format!("{name}:MiniMax-M2.5"), "MiniMax-M3"), typed);
        }
    }

    #[test]
    fn a_chosen_provider_replaces_the_one_in_the_name() {
        for (provider, model, expected) in [
            ("ollama", "anthropic:claude", "ollama:claude"),
            ("ollama", " claude ", "ollama:claude"),
            ("openai", "lab:tuned", "openai:tuned"),
            ("other", "other:tuned", "other:tuned"),
            ("openai", "llama3:8b", "openai:llama3:8b"),
            // An Ollama tag is not a provider for a local server.
            ("ollama", "mistral:7b", "ollama:mistral:7b"),
            ("openai", "mistral:7b", "openai:7b"),
        ] {
            let replaced =
                super::replace_provider(provider, model, &["lab"], |name| name == "ollama");
            assert_eq!(replaced, expected, "{provider} {model}");
        }
    }

    #[test]
    fn a_typed_model_keeps_the_provider_in_the_settings() {
        let keep = |settings: &str, typed: &str, providers: &[&str]| {
            super::keep_settings_provider(settings, typed, providers, |name| {
                ["ollama", "lab"].contains(&name)
            })
        };
        for (settings, typed, expected) in [
            ("ollama:qwen3:8b", "llama3.2", "ollama:llama3.2"),
            ("ollama:qwen3:8b", " llama3:8b ", "ollama:llama3:8b"),
            ("ollama:qwen3:8b", "org/model:tag", "ollama:org/model:tag"),
            ("anthropic:claude", "nosuch:x", "anthropic:nosuch:x"),
            // A provider in the name is a choice.
            ("ollama:qwen3:8b", "openai:gpt-4o", "openai:gpt-4o"),
            ("ollama:qwen3:8b", "claude:opus", "claude:opus"),
            ("ollama:qwen3:8b", "LAB:nova", "LAB:nova"),
            // These are the names of local models as well as of hosted providers.
            ("ollama:qwen3:8b", "mistral:7b", "ollama:mistral:7b"),
            ("lab:nova", "qwen:latest", "lab:qwen:latest"),
            ("ollama:qwen3:8b", "solar:10.7b", "ollama:solar:10.7b"),
            (
                "ollama:qwen3:8b",
                "mistral:mistral-large",
                "mistral:mistral-large",
            ),
            ("openai:gpt-5.5", "mistral:7b", "mistral:7b"),
            // Later steps explain or resolve these.
            ("ollama:qwen3:8b", "", ""),
            ("ollama:qwen3:8b", "list", "list"),
            // A provider's name alone is a model name.
            ("ollama:qwen3:8b", "qwen", "ollama:qwen"),
            ("openai:gpt-5.5", "mistral", "openai:mistral"),
            ("ollama:qwen3:8b", "AUTO", "ollama:AUTO"),
            // The settings name no provider, or the name is the one in use.
            ("gpt-5.5", "llama3:8b", "llama3:8b"),
            ("auto:gpt-4o", "gpt-4.1", "gpt-4.1"),
            ("ft:gpt-4o-mini:acme::abc", "gpt-4.1", "gpt-4.1"),
            ("qwen:30b", "qwen:30b", "qwen:30b"),
        ] {
            assert_eq!(
                keep(settings, typed, &["lab"]),
                expected,
                "{settings} {typed}"
            );
        }
        assert_eq!(
            keep("ollama:qwen3:8b", "mistral:7b", &["Mistral"]),
            "mistral:7b"
        );
        assert_eq!(keep("auto:x", "gpt-4.1", &["auto"]), "gpt-4.1");
    }

    #[test]
    fn local_backends_are_known_and_not_oauth() {
        for provider in [
            "ollama-local",
            "llama-cpp",
            "vllm",
            "mlx",
            "apple-ane",
            "sglang",
            "tgi",
            "lmstudio",
            "lmdeploy",
            "localai",
            "koboldcpp",
            "text-generation-webui",
            "tabbyapi",
        ] {
            let cap = provider_capability_for(provider).expect("capability");
            assert!(
                !cap.oauth_supported,
                "{provider} should not advertise oauth"
            );
            assert!(
                !cap.models_dev_merged,
                "{provider} should not require models.dev merge"
            );
        }
    }

    #[test]
    fn canonical_provider_id_normalizes_common_aliases() {
        assert_eq!(canonical_provider_id("moonshot"), "kimi");
        assert_eq!(canonical_provider_id("mixture"), "moa");
        assert_eq!(canonical_provider_id("mixture-of-agents"), "moa");
        assert_eq!(canonical_provider_id("mixture_of_agents"), "moa");
        assert_eq!(canonical_provider_id("gemini-cli"), "google-gemini-cli");
        assert_eq!(canonical_provider_id("ollama"), "ollama-local");
        assert_eq!(canonical_provider_id("llama.cpp"), "llama-cpp");
        assert_eq!(canonical_provider_id("llamafile"), "llama-cpp");
        assert_eq!(canonical_provider_id("llvm"), "vllm");
        assert_eq!(canonical_provider_id("vmlx"), "mlx");
        assert_eq!(canonical_provider_id("omlx"), "mlx");
        assert_eq!(canonical_provider_id("mlx-vlm"), "mlx");
        assert_eq!(canonical_provider_id("lm-studio"), "lmstudio");
        assert_eq!(canonical_provider_id("lm_deploy"), "lmdeploy");
        assert_eq!(canonical_provider_id("local-ai"), "localai");
        assert_eq!(canonical_provider_id("kobold-cpp"), "koboldcpp");
        assert_eq!(canonical_provider_id("oobabooga"), "text-generation-webui");
        assert_eq!(canonical_provider_id("tabby-api"), "tabbyapi");
        assert_eq!(canonical_provider_id("exllamav2"), "tabbyapi");
        assert_eq!(canonical_provider_id("glm"), "zai");
        assert_eq!(canonical_provider_id("z-ai"), "zai");
        assert_eq!(canonical_provider_id("zhipu"), "zai");
        assert_eq!(canonical_provider_id("github-copilot"), "copilot");
        assert_eq!(canonical_provider_id("github-models"), "copilot");
        assert_eq!(canonical_provider_id("github-copilot-acp"), "copilot-acp");
        assert_eq!(canonical_provider_id("copilot-acp-agent"), "copilot-acp");
        assert_eq!(canonical_provider_id("hf"), "huggingface");
        assert_eq!(canonical_provider_id("hugging-face"), "huggingface");
        assert_eq!(canonical_provider_id("huggingface-hub"), "huggingface");
        assert_eq!(canonical_provider_id("aigateway"), "ai-gateway");
        assert_eq!(canonical_provider_id("vercel"), "ai-gateway");
        assert_eq!(canonical_provider_id("gmi-cloud"), "gmi");
        assert_eq!(canonical_provider_id("gmicloud"), "gmi");
        assert_eq!(canonical_provider_id("google-ai-studio"), "gemini");
        assert_eq!(canonical_provider_id("arcee-ai"), "arcee");
        assert_eq!(canonical_provider_id("arceeai"), "arcee");
        assert_eq!(canonical_provider_id("azure"), "azure-foundry");
        assert_eq!(canonical_provider_id("azure-ai-foundry"), "azure-foundry");
        assert_eq!(canonical_provider_id("mimo"), "xiaomi");
        assert_eq!(canonical_provider_id("xiaomi-mimo"), "xiaomi");
        assert_eq!(canonical_provider_id("tencent-cloud"), "tencent-tokenhub");
        assert_eq!(canonical_provider_id("tokenhub"), "tencent-tokenhub");
        assert_eq!(canonical_provider_id("aws"), "bedrock");
        assert_eq!(canonical_provider_id("aws-bedrock"), "bedrock");
        assert_eq!(canonical_provider_id("amazon-bedrock"), "bedrock");
        assert_eq!(canonical_provider_id("amazon"), "bedrock");
        assert_eq!(canonical_provider_id("minimax_cn"), "minimax-cn");
        assert_eq!(canonical_provider_id("minimax-china"), "minimax-cn");
        for alias in [
            "vertex",
            "google-vertex",
            "vertex-ai",
            "gcp-vertex",
            "vertexai",
        ] {
            assert_eq!(canonical_provider_id(alias), "vertex");
        }
        // `google-vertex` is Vertex, not the AI Studio `gemini` provider.
        assert_eq!(canonical_provider_id("google-gemini"), "gemini");
    }

    #[test]
    fn bundled_model_provider_plugin_dirs_are_known() {
        let plugins_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/model-providers");
        let mut plugin_dirs = Vec::new();
        for entry in std::fs::read_dir(&plugins_dir)
            .unwrap_or_else(|err| panic!("read {} failed: {}", plugins_dir.display(), err))
        {
            let path = entry.expect("dir entry").path();
            if !path.is_dir() {
                continue;
            }
            assert!(
                path.join("__init__.py").exists(),
                "{path:?} missing __init__.py"
            );
            assert!(
                path.join("plugin.yaml").exists(),
                "{path:?} missing plugin.yaml"
            );
            plugin_dirs.push(
                path.file_name()
                    .and_then(|name| name.to_str())
                    .expect("utf8 provider dir")
                    .to_string(),
            );
        }
        let plugin_count = plugin_dirs.len();
        assert!(
            plugin_count >= 28,
            "expected at least 28 bundled provider plugins, got {plugin_count}"
        );

        let known: BTreeSet<String> = known_providers()
            .into_iter()
            .map(|provider| provider.to_string())
            .collect();
        let missing: Vec<String> = plugin_dirs
            .into_iter()
            .filter(|provider| !known.contains(provider))
            .collect();
        assert!(
            missing.is_empty(),
            "bundled model-provider plugin dirs missing from Rust known_providers: {:?}",
            missing
        );
    }

    #[test]
    fn split_qualified_provider_model_preserves_colon_bearing_model_ids() {
        let none: &[&str] = &[];
        assert!(super::is_known_provider("bf16"));
        assert!(super::is_known_provider("bf16.ai"));
        assert!(super::is_known_provider("BF16-AI"));
        assert!(super::is_known_provider("groq"));
        assert!(!super::is_known_provider(""));
        assert!(!super::is_known_provider("   "));
        assert!(!super::is_known_provider("bf16/auto"));

        assert!(!super::is_provider_prefix("", &[""], Some("")));
        assert!(!super::is_provider_prefix("   ", &["   "], Some("   ")));
        assert!(super::is_provider_prefix("bf16", none, None));
        assert!(super::is_provider_prefix("bf16.ai", none, None));
        assert!(super::is_provider_prefix(
            " CUSTOM-GW ",
            none,
            Some(" custom-gw ")
        ));
        assert!(super::is_provider_prefix(
            " CUSTOM-GW ",
            &["other-gw", " custom-gw "],
            None
        ));
        assert!(!super::is_provider_prefix(
            "bf16/auto",
            &["custom-gw", "  "],
            Some("other-gw")
        ));
        assert!(!super::is_provider_prefix("unknown-gw", none, Some("  ")));
        assert!(super::is_provider_prefix(
            "minimax-global",
            &["minimax-oauth"],
            None
        ));
        assert!(super::is_provider_prefix("minimax-global", none, None));
        assert_eq!(
            super::split_qualified_provider_model(
                "minimax-global:MiniMax-M3",
                &["minimax-oauth"],
                None
            ),
            Some(("minimax-global", "MiniMax-M3"))
        );
        assert_eq!(
            super::split_qualified_provider_model(
                "minimax-global:MiniMax-M3",
                none,
                Some("minimax-oauth")
            ),
            Some(("minimax-global", "MiniMax-M3"))
        );

        for model in [
            "bf16/auto:fast",
            "bf16/auto:coding",
            "bf16/auto:reasoning",
            "nvidia/nemotron-3.5-lightning:free",
            ":gpt-4o",
        ] {
            assert_eq!(
                super::split_qualified_provider_model(model, &["custom-gw"], Some("bf16")),
                None,
                "{model} must not be treated as provider-qualified"
            );
        }

        assert_eq!(
            super::split_qualified_provider_model("bf16:bf16/auto:fast", none, Some("bf16")),
            Some(("bf16", "bf16/auto:fast"))
        );
        assert_eq!(
            super::split_qualified_provider_model("bf16.ai:bf16/auto:coding", none, Some("bf16")),
            Some(("bf16.ai", "bf16/auto:coding"))
        );
        assert_eq!(
            super::split_qualified_provider_model("custom-gw:bf16/auto:fast", &["custom-gw"], None),
            Some(("custom-gw", "bf16/auto:fast"))
        );
        assert_eq!(
            super::split_qualified_provider_model(
                "custom-gw:bf16/auto:fast",
                none,
                Some("custom-gw")
            ),
            Some(("custom-gw", "bf16/auto:fast"))
        );
    }
}
