---
sidebar_position: 2
title: "Environment Variables"
description: "Environment variables that this version of Reformed Agent reads"
---

# Environment Variables Reference

This page lists environment variables that this version of Reformed Agent reads. It does not name every one. Other settings live in `config.yaml`: see [Configuration](../user-guide/configuration.md).

Put variables in `~/.reformed-agent/.env`, or export them in the shell that starts Reformed Agent. When both set the same variable, the file wins. Run `reformed config env-path` to print the path of the file. A `.env` file in the folder you start from is ignored unless `HERMES_ENABLE_PROJECT_ENV` is on.

`reformed config set NAME value` saves API keys and tokens to that file: names that end in `_API_KEY` or `_TOKEN`, and a few others. It saves most other names to `config.yaml`, where they do not act as environment variables, so add those to the file by hand.

## LLM Providers

For chat requests, a `base_url` under `llm_providers` in `config.yaml` is used before the provider's `*_BASE_URL` variable. The variables for Arcee, GMI Cloud, Xiaomi MiMo, Tencent TokenHub, Together AI, Reka, bf16.ai, TrustedRouter and local Ollama work the other way round: they replace the `config.yaml` value.

Azure AI Foundry has no variables of its own. For an OpenAI-style endpoint, set `llm_providers.azure-foundry.base_url` in `config.yaml`, and set `llm_providers.azure-foundry.api_key_env` to the name of the variable that holds your key. For an Anthropic-style endpoint, set `llm_providers.anthropic.base_url` and use `ANTHROPIC_API_KEY`.

| Variable | Description |
|----------|-------------|
| `OPENROUTER_API_KEY` | OpenRouter API key (recommended for flexibility) |
| `OPENROUTER_BASE_URL` | Override the base URL for OpenRouter image generation (default: `https://openrouter.ai/api/v1`). Chat requests do not use it |
| `HERMES_OPENROUTER_RESPONSE_CACHE` | Enable OpenRouter response caching for non-streaming requests (`1`/`true`/`yes`/`on`; off by default). See [Response Caching](https://openrouter.ai/docs/guides/features/response-caching). |
| `HERMES_OPENROUTER_RESPONSE_CACHE_TTL_SECS` | How long Reformed Agent reuses a cached response, in seconds (default: `300`) |
| `NOUS_BASE_URL` | Override the base URL for the `nous-api` provider, the `mixture_of_agents` tool and Nous image generation (rarely needed) |
| `NOUS_INFERENCE_BASE_URL` | Override the inference URL used by Nous sign-in and the live model list (default: `https://inference-api.nousresearch.com/v1`). For chat requests, set `llm_providers.nous.base_url` in `config.yaml` |
| `AI_GATEWAY_API_KEY` | Vercel AI Gateway API key ([ai-gateway.vercel.sh](https://ai-gateway.vercel.sh)) |
| `AI_GATEWAY_BASE_URL` | Override AI Gateway base URL (default: `https://ai-gateway.vercel.sh/v1`) |
| `OPENAI_API_KEY` | API key for the `openai` provider, including custom OpenAI-compatible endpoints set with `OPENAI_BASE_URL`. `HERMES_OPENAI_API_KEY` is used first when both are set |
| `OPENAI_BASE_URL` | Base URL for the `openai` provider, for a custom endpoint (VLLM, SGLang, etc.). OpenAI speech, vision and image requests use it too |
| `COPILOT_GITHUB_TOKEN` | GitHub token for the Copilot API. Used before the other GitHub token variables |
| `GH_TOKEN` | GitHub token for Copilot, used when neither `COPILOT_GITHUB_TOKEN` nor `GITHUB_COPILOT_TOKEN` is set (also used by `gh` CLI) |
| `GITHUB_TOKEN` | GitHub token for Copilot, used when `GH_TOKEN` and the 2 Copilot variables are not set |
| `HERMES_COPILOT_ACP_COMMAND` | Command that must exist on this machine before smart model routing picks a `copilot-acp` model (default: `copilot`). Reformed Agent checks for it but does not start it |
| `COPILOT_CLI_PATH` | Used when `HERMES_COPILOT_ACP_COMMAND` is not set |
| `COPILOT_ACP_BASE_URL` | Override the base URL for `copilot-acp` models that smart model routing or a sub-agent uses (default: `acp://copilot`) |
| `GLM_API_KEY` | z.ai / ZhipuAI GLM API key ([z.ai](https://z.ai)) |
| `ZAI_API_KEY` | Alias for `GLM_API_KEY` |
| `Z_AI_API_KEY` | Alias for `GLM_API_KEY` |
| `GLM_BASE_URL` | Override z.ai base URL (default: `https://api.z.ai/api/paas/v4`) |
| `KIMI_API_KEY` | Kimi / Moonshot AI API key ([moonshot.ai](https://platform.moonshot.ai)) |
| `KIMI_BASE_URL` | Override Kimi base URL (default: `https://api.moonshot.ai/v1` for `kimi`, `https://api.kimi.com/coding/v1` for `kimi-coding` and `https://api.moonshot.cn/v1` for `kimi-coding-cn`) |
| `KIMI_CN_API_KEY` | Kimi / Moonshot China API key ([moonshot.cn](https://platform.moonshot.cn)) |
| `ARCEEAI_API_KEY` | Arcee AI API key ([chat.arcee.ai](https://chat.arcee.ai/)) |
| `ARCEE_BASE_URL` | Override Arcee base URL (default: `https://api.arcee.ai/api/v1`) |
| `GMI_API_KEY` | GMI Cloud API key ([gmicloud.ai](https://www.gmicloud.ai/)) |
| `GMI_BASE_URL` | Override GMI Cloud base URL (default: `https://api.gmi-serving.com/v1`) |
| `MINIMAX_API_KEY` | MiniMax API key for the global endpoint and for text-to-speech ([minimax.io](https://www.minimax.io)) |
| `MINIMAX_BASE_URL` | Override MiniMax base URL (default: `https://api.minimax.io/anthropic`). MiniMax text-to-speech reads the same variable as its full endpoint URL (default: `https://api.minimax.io/v1/t2a_v2`) |
| `MINIMAX_CN_API_KEY` | MiniMax API key for the China endpoint ([minimaxi.com](https://www.minimaxi.com)). The `minimax-cn` provider uses `MINIMAX_API_KEY` when this is not set. The standalone HTTP server and desktop gateway do not read this key from the vault, so there a key saved only in the vault counts as not set |
| `MINIMAX_CN_BASE_URL` | Override MiniMax China base URL (default: `https://api.minimaxi.com/anthropic`) |
| `KILOCODE_API_KEY` | Kilo Code API key ([kilo.ai](https://kilo.ai)) |
| `KILOCODE_BASE_URL` | Override Kilo Code base URL (default: `https://api.kilo.ai/api/gateway`) |
| `XIAOMI_API_KEY` | Xiaomi MiMo API key ([platform.xiaomimimo.com](https://platform.xiaomimimo.com)) |
| `XIAOMI_BASE_URL` | Override Xiaomi MiMo base URL (default: `https://api.xiaomimimo.com/v1`) |
| `TOKENHUB_API_KEY` | Tencent TokenHub API key ([tokenhub.tencentmaas.com](https://tokenhub.tencentmaas.com)) |
| `TOKENHUB_BASE_URL` | Override Tencent TokenHub base URL (default: `https://tokenhub.tencentmaas.com/v1`) |
| `HF_TOKEN` | Hugging Face token for Inference Providers ([huggingface.co/settings/tokens](https://huggingface.co/settings/tokens)) |
| `HF_BASE_URL` | Override Hugging Face base URL (default: `https://router.huggingface.co/v1`) |
| `GOOGLE_API_KEY` | Google AI Studio API key ([aistudio.google.com/app/apikey](https://aistudio.google.com/app/apikey)) |
| `GEMINI_API_KEY` | Another name for the Google AI Studio API key. The `gemini` provider reads `GOOGLE_API_KEY` first; vision requests read `GEMINI_API_KEY` first |
| `GEMINI_BASE_URL` | Override Google AI Studio base URL |
| `HERMES_GEMINI_CLIENT_ID` | OAuth client ID for `google-gemini-cli` PKCE login (optional; defaults to Google's public gemini-cli client) |
| `HERMES_GEMINI_CLIENT_SECRET` | OAuth client secret for `google-gemini-cli` (optional) |
| `ANTHROPIC_API_KEY` | Anthropic Console API key ([console.anthropic.com](https://console.anthropic.com/)) |
| `ANTHROPIC_TOKEN` | Anthropic OAuth or setup token, used when `ANTHROPIC_API_KEY` is not set |
| `DASHSCOPE_API_KEY` | Alibaba Cloud DashScope API key for Qwen models ([modelstudio.console.alibabacloud.com](https://modelstudio.console.alibabacloud.com/)) |
| `DASHSCOPE_BASE_URL` | Custom DashScope base URL (default: `https://dashscope-intl.aliyuncs.com/compatible-mode/v1`; use `https://dashscope.aliyuncs.com/compatible-mode/v1` for mainland-China region) |
| `DEEPSEEK_API_KEY` | DeepSeek API key for direct DeepSeek access ([platform.deepseek.com](https://platform.deepseek.com/api_keys)) |
| `DEEPSEEK_BASE_URL` | Custom DeepSeek API base URL |
| `NVIDIA_API_KEY` | NVIDIA NIM API key for Nemotron and open models ([build.nvidia.com](https://build.nvidia.com)) |
| `NVIDIA_BASE_URL` | Override NVIDIA base URL (default: `https://integrate.api.nvidia.com/v1`; set to `http://localhost:8000/v1` for a local NIM endpoint) |
| `COREWEAVE_API_KEY` | CoreWeave Inference API key for the `coreweave` provider (not live-tested) |
| `TOGETHER_API_KEY` | Together AI API key for the `together` provider (not live-tested) |
| `TOGETHER_BASE_URL` | Override Together AI base URL (default: `https://api.together.ai/v1`) |
| `REKA_API_KEY` | Reka API key for the `reka` provider (not live-tested) |
| `REKA_BASE_URL` | Override Reka base URL (default: `https://api.reka.ai/v1`) |
| `BF16_API_KEY` | bf16.ai API key for the `bf16` provider ([bf16.ai/docs](https://bf16.ai/docs)) |
| `BF16_BASE_URL` | Override bf16.ai base URL (default: `https://api.bf16.ai/v1`) |
| `TRUSTEDROUTER_API_KEY` | TrustedRouter API key for the `trustedrouter` provider ([trustedrouter.com/docs](https://trustedrouter.com/docs)) |
| `TRUSTEDROUTER_BASE_URL` | Override TrustedRouter base URL (default: `https://api.trustedrouter.com/v1`) |
| `STEPFUN_API_KEY` | StepFun API key for Step-series models ([platform.stepfun.com](https://platform.stepfun.com)) |
| `STEPFUN_BASE_URL` | Override StepFun base URL (default: `https://api.stepfun.ai/step_plan/v1`) |
| `OLLAMA_API_KEY` | Ollama Cloud API key, for hosted models without a local GPU ([ollama.com/settings/keys](https://ollama.com/settings/keys)) |
| `OLLAMA_BASE_URL` | Override the base URL for local Ollama, the `ollama-local` provider (default: `http://127.0.0.1:11434/v1`). For Ollama Cloud, set `llm_providers.ollama-cloud.base_url` in `config.yaml` |
| `XAI_API_KEY` | xAI (Grok) API key for chat, web search, X search, vision, image generation and video generation ([console.x.ai](https://console.x.ai/)) |
| `XAI_BASE_URL` | Override xAI base URL (default: `https://api.x.ai/v1`) |
| `HERMES_WEB_XAI_MODEL` | Override the xAI web-search model (default: `grok-build-0.1`) |
| `MISTRAL_API_KEY` | Mistral API key for Voxtral speech-to-text ([console.mistral.ai](https://console.mistral.ai)) |
| `AWS_REGION` | AWS region for Bedrock inference (e.g. `us-east-1`, `eu-central-1`). When it is not set, Reformed Agent uses `AWS_DEFAULT_REGION`, then the region in `~/.aws/config`, then `us-east-1` |
| `AWS_PROFILE` | AWS named profile for Bedrock authentication. When it is not set, Reformed Agent uses `AWS_DEFAULT_PROFILE`, then the profile named `default`. It reads the keys from `~/.aws/credentials`, unless `AWS_BEARER_TOKEN_BEDROCK` or both `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` are set |
| `BEDROCK_BASE_URL` | Override Bedrock runtime base URL (default: `https://bedrock-runtime.<region>.amazonaws.com`; usually leave unset and use `AWS_REGION` instead) |
| `HERMES_QWEN_BASE_URL` | Base URL for the `qwen-oauth` provider (default: `https://dashscope.aliyuncs.com/compatible-mode/v1`) |
| `OPENCODE_ZEN_API_KEY` | OpenCode Zen API key, for pay-as-you-go access to curated models ([opencode.ai](https://opencode.ai/auth)) |
| `OPENCODE_ZEN_BASE_URL` | Override OpenCode Zen base URL |
| `OPENCODE_GO_API_KEY` | OpenCode Go API key, for the open models subscription ([opencode.ai](https://opencode.ai/auth)) |
| `OPENCODE_GO_BASE_URL` | Override OpenCode Go base URL |
| `CLAUDE_CODE_OAUTH_TOKEN` | Claude Code token, used when neither `ANTHROPIC_API_KEY` nor `ANTHROPIC_TOKEN` is set |
| `HERMES_MODEL` | Model name for this process. A name without a provider [uses the one in your settings](../user-guide/configuring-models.md#which-provider-a-model-name-uses). Overrides `model` in `config.yaml`, which is the better place for normal use |
| `VOICE_TOOLS_OPENAI_KEY` | Preferred OpenAI key for OpenAI speech-to-text and text-to-speech providers |
| `HERMES_HOME` | Override the Reformed Agent home directory (default: `~/.reformed-agent`). It holds `config.yaml`, the variables file, the gateway PID file and the kanban boards, so several homes can run side by side. Set it in the shell that starts Reformed Agent, because it decides which variables file is read |
| `HERMES_KANBAN_BOARD` | Board that a kanban worker is held to. The dispatcher sets it for each worker, with `HERMES_KANBAN_TASK` and `HERMES_KANBAN_RUN_ID`. Do not set it yourself: it does not choose a board for `reformed kanban` |

## Provider Auth (OAuth)

When you run `reformed auth login anthropic`, Reformed Agent first looks for an existing Claude Code login and imports it. If it finds none, it starts its own sign-in. **OAuth against Anthropic requires a Claude Max plan with purchased extra usage credits.** Reformed Agent routes as Claude Code, which only draws from the Max plan's extra or overage credits, not the base Max allowance, and does not work on Claude Pro. Without Max and extra credits, use an API key instead. When Reformed Agent starts, a saved Anthropic login replaces both `ANTHROPIC_API_KEY` and `ANTHROPIC_TOKEN`. Without a saved login, `ANTHROPIC_API_KEY` takes precedence over `ANTHROPIC_TOKEN`.

| Variable | Description |
|----------|-------------|
| `HERMES_INFERENCE_PROVIDER` | Provider whose credentials `reformed acp` checks when it tells an editor which sign-in methods are ready. For that check only, it overrides the provider from `HERMES_MODEL` and `config.yaml`. To choose the provider for chats, put it in the model name, for example `reformed model openai:gpt-4o`. |
| `HERMES_PORTAL_BASE_URL` | Override Nous Portal URL (for development/testing) |
| `NOUS_INFERENCE_BASE_URL` | Nous inference API URL for the live model list. Signing in to Nous Portal saves it if the Portal does not return one, and a saved sign-in then replaces it at startup. To send chats to another URL, set `llm_providers.nous.base_url` in `config.yaml`. |
| `HERMES_PREFILL_MESSAGES_FILE` | Path to a JSON file of ephemeral prefill messages injected at API-call time |

## Tool APIs

| Variable | Description |
|----------|-------------|
| `PARALLEL_API_KEY` | AI-native web search ([parallel.ai](https://parallel.ai/)) |
| `FIRECRAWL_API_KEY` | Web scraping and cloud browser ([firecrawl.dev](https://firecrawl.dev/)) |
| `FIRECRAWL_API_URL` | Custom Firecrawl API endpoint for self-hosted instances (optional) |
| `TAVILY_API_KEY` | Tavily API key for AI-native web search, extract and crawl ([app.tavily.com](https://app.tavily.com/home)) |
| `SEARXNG_URL` | SearXNG instance URL for free self-hosted web search. No API key is required ([searxng.github.io](https://searxng.github.io/searxng/)). `SEARXNG_BASE_URL` takes precedence. |
| `TAVILY_BASE_URL` | Override the Tavily API endpoint. Useful for corporate proxies and self-hosted Tavily-compatible search backends. Same pattern as `GROQ_BASE_URL`. |
| `HERMES_WEB_SEARCH_BACKEND` | Search provider for `web_search`, the same as `web.search_backend`. Unset: the first provider with a key, else `keyless` (Keenable, then Exa, then Parallel, without a key). `none` turns web search off. |
| `KEENABLE_API_KEY` | Keenable API key (optional, [keenable.ai](https://keenable.ai/)). Without it, Keenable's public search endpoint is used. |
| `EXA_API_KEY` | Exa API key for AI-native web search and contents ([exa.ai](https://exa.ai/)) |
| `BROWSERBASE_API_KEY` | Browser automation ([browserbase.com](https://browserbase.com/)) |
| `BROWSERBASE_PROJECT_ID` | Browserbase project ID |
| `BROWSER_USE_API_KEY` | Browser Use cloud browser API key ([browser-use.com](https://browser-use.com/)) |
| `FIRECRAWL_BROWSER_TTL` | Firecrawl browser session TTL in seconds (default: 300) |
| `BROWSER_CDP_URL` | Chrome DevTools Protocol URL for a local browser (default: `http://localhost:9222`). `CHROME_CDP_URL`, which `/browser connect` saves, takes precedence. |
| `CAMOFOX_URL` | Any value selects the Camofox backend when no Chrome DevTools Protocol URL or cloud browser is configured. Set the address to connect to in `CAMOFOX_CDP_URL` (default: `http://localhost:9222`). |
| `FAL_KEY` | Image and video generation ([fal.ai](https://fal.ai/)) |
| `GROQ_API_KEY` | Groq Whisper STT API key ([groq.com](https://groq.com/)) |
| `ELEVENLABS_API_KEY` | ElevenLabs premium TTS voices ([elevenlabs.io](https://elevenlabs.io/)) |
| `STT_GROQ_MODEL` | Override the Groq STT model (default: `whisper-large-v3-turbo`) |
| `GROQ_BASE_URL` | Override the Groq OpenAI-compatible STT endpoint. `STT_GROQ_BASE_URL` takes precedence. |
| `STT_OPENAI_MODEL` | Override the OpenAI STT model (default: `whisper-1`) |
| `STT_OPENAI_BASE_URL` | Override the OpenAI-compatible STT endpoint |
| `GITHUB_TOKEN` | GitHub token for installing skills from GitHub and for reading pull requests and issues (higher API rate limits). `GH_TOKEN` is used when this is unset. |
| `HONCHO_API_KEY` | Cross-session user modelling ([honcho.dev](https://honcho.dev/)) |
| `HONCHO_BASE_URL` | Base URL for self-hosted Honcho instances (default: Honcho cloud). No API key required for local instances |
| `HINDSIGHT_TIMEOUT` | Timeout in seconds for Hindsight memory-provider API calls (default: `120`, minimum: `1`). `hindsight_timeout` in `~/.reformed-agent/hindsight/config.json` takes precedence. Increase it if your Hindsight instance is slow to respond. |
| `SUPERMEMORY_API_KEY` | Semantic long-term memory with profile recall and session ingest ([supermemory.ai](https://supermemory.ai)) |
| `DAYTONA_API_KEY` | Daytona API key ([daytona.io](https://daytona.io/)). Release builds do not include the Daytona backend. See [Daytona Backend](/user-guide/configuration#daytona-backend). |

### Langfuse Observability

These variables send traces to Langfuse. Release builds do not include trace export. To use it, build from source with `cargo build --locked -p hermes-cli --features otlp`. Set the variables in your environment or in `~/.reformed-agent/.env`. No plugin is needed. If `HERMES_OTLP_ENDPOINT`, `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` or `OTEL_EXPORTER_OTLP_ENDPOINT` is set, traces go to that endpoint instead of Langfuse.

| Variable | Description |
|----------|-------------|
| `HERMES_LANGFUSE_PUBLIC_KEY` | Langfuse project public key (`pk-lf-...`). Required. |
| `HERMES_LANGFUSE_SECRET_KEY` | Langfuse project secret key (`sk-lf-...`). Required. |
| `HERMES_LANGFUSE_BASE_URL` | Langfuse server URL (default: `https://cloud.langfuse.com`). Set for self-hosted. |
| `HERMES_LANGFUSE_ENV` | Environment tag on traces (`production`, `staging`, …) |
| `HERMES_LANGFUSE_RELEASE` | Release/version tag on traces |
| `HERMES_LANGFUSE_SAMPLE_RATE` | Trace sampling rate from `0.0` to `1.0`. Values outside that range are moved to the nearest limit. |
| `LANGFUSE_PUBLIC_KEY` / `LANGFUSE_SECRET_KEY` / `LANGFUSE_BASE_URL` | Standard Langfuse SDK names. Accepted as fallbacks when the `HERMES_LANGFUSE_*` equivalents are unset. |

### Nous Tool Gateway

These variables configure the [Tool Gateway](/user-guide/features/tool-gateway) for paid Nous subscribers or self-hosted gateway deployments. The gateway is off until you set `HERMES_ENABLE_NOUS_MANAGED_TOOLS` to `true`.

| Variable | Description |
|----------|-------------|
| `TOOL_GATEWAY_DOMAIN` | Base domain for Tool Gateway routing (default: `nousresearch.com`) |
| `TOOL_GATEWAY_SCHEME` | HTTP or HTTPS scheme for gateway URLs (default: `https`) |
| `TOOL_GATEWAY_USER_TOKEN` | Auth token for the Tool Gateway. When unset, Reformed Agent uses the token from your Nous Portal sign-in. |
| `FIRECRAWL_GATEWAY_URL` | Override URL for the Firecrawl gateway endpoint specifically |

## Terminal Backend

The `TERMINAL_` variables here and in the next 2 sections override the matching keys in the `terminal` section of `config.yaml`. For example, `TERMINAL_DOCKER_IMAGE` overrides `terminal.docker_image`.

| Variable | Description |
|----------|-------------|
| `TERMINAL_ENV` | Backend: `local` (default), `docker`, `ssh` or `singularity` (alias `apptainer`). `modal` and `daytona` need a build that includes them. `config.yaml` key: `terminal.backend`. |
| `TERMINAL_DOCKER_IMAGE` | Docker image (default: `ubuntu:22.04`) |
| `TERMINAL_DOCKER_FORWARD_ENV` | Names of environment variables to copy into the Docker container when it is created, as a JSON array or a comma-separated list |
| `TERMINAL_DOCKER_VOLUMES` | Additional Docker volume mounts, as a JSON array or a comma-separated list of `host:container` pairs |
| `TERMINAL_DOCKER_MOUNT_CWD_TO_WORKSPACE` | Advanced opt-in: mount the launch cwd into Docker `/workspace` (`true`/`false`, default: `false`) |
| `SINGULARITY_IMAGE` | Singularity image or `.sif` path. Required for the `singularity` backend. |
| `TERMINAL_TIMEOUT` | Command timeout in seconds (default: `120`) |
| `TERMINAL_CWD` | Working directory. The `docker`, `ssh` and `singularity` backends start commands in it, and the `local` backend starts them in the launch directory, unless the session or the command names another. This setting also applies to project context files, `/diff` and `/init`, and to relative file paths with the `local` backend. Prefer `terminal.cwd` in `config.yaml`. |
| `SUDO_PASSWORD` | Enable sudo without interactive prompt |

The Docker backend runs the `docker` command it finds on `PATH`. No setting selects another container program.

## SSH Backend

| Variable | Description |
|----------|-------------|
| `TERMINAL_SSH_HOST` | Remote server hostname |
| `TERMINAL_SSH_USER` | SSH username |
| `TERMINAL_SSH_PORT` | SSH port (default: 22) |
| `TERMINAL_SSH_KEY_PATH` | Path to private key |

## Container Resources (Docker) {#container-resources-docker-singularity-modal-daytona}

| Variable | Description |
|----------|-------------|
| `TERMINAL_CONTAINER_CPU` | CPU cores, as a whole number (default: no limit) |
| `TERMINAL_CONTAINER_MEMORY` | Memory in MiB (default: no limit) |
| `TERMINAL_CONTAINER_DISK` | Disk in MiB, passed to Docker as `--storage-opt size` (default: no limit) |
| `TERMINAL_CONTAINER_PERSISTENT` | Keep the container after it stops (default: `false`) |

## Messaging

| Variable | Description |
|----------|-------------|
| `TELEGRAM_BOT_TOKEN` | Telegram bot token (from @BotFather) |
| `TELEGRAM_ALLOWED_USERS` | Comma-separated user IDs allowed to use the bot (applies to DMs, groups and forums) |
| `TELEGRAM_GROUP_ALLOWED_USERS` | Comma-separated sender user IDs authorised in groups/forums only (does NOT grant DM access). For chat IDs, use `TELEGRAM_GROUP_ALLOWED_CHATS`. |
| `TELEGRAM_GROUP_ALLOWED_CHATS` | Comma-separated group/forum chat IDs; any member is authorised. When `TELEGRAM_ALLOWED_USERS` or `TELEGRAM_GROUP_ALLOWED_USERS` is also set, the sender must be on one of those lists too. For messages in a forum topic other than General, also list `<chat ID>:<topic ID>`. |
| `TELEGRAM_HOME_CHANNEL` | Default Telegram chat/channel for cron delivery |
| `TELEGRAM_WEBHOOK_URL` | Leave this unset. This version receives Telegram updates by polling, and setting a URL does not turn on webhook delivery. |
| `TELEGRAM_WEBHOOK_SECRET` | **Required whenever `TELEGRAM_WEBHOOK_URL` is set**: the gateway refuses to start without it (GHSA-3vpc-7q5r-276h). Generate with `openssl rand -hex 32`. |
| `TELEGRAM_REACTIONS` | Enable emoji reactions on direct messages during processing (default: `false`) |
| `TELEGRAM_IGNORED_THREADS` | Comma-separated Telegram forum topic/thread IDs where the bot never responds |
| `DISCORD_BOT_TOKEN` | Discord bot token |
| `DISCORD_ALLOWED_USERS` | Comma-separated Discord user IDs allowed to use the bot |
| `DISCORD_ALLOWED_ROLES` | Comma-separated Discord role IDs allowed to use the bot (OR with `DISCORD_ALLOWED_USERS`). |
| `DISCORD_ALLOWED_CHANNELS` | Comma-separated Discord channel IDs. When set, the bot only responds in these channels (plus DMs if allowed). Overrides `config.yaml` `discord.allowed_channels`. |
| `DISCORD_HOME_CHANNEL` | Default Discord channel for cron delivery |
| `DISCORD_REQUIRE_MENTION` | Require an @mention before responding in server channels |
| `DISCORD_FREE_RESPONSE_CHANNELS` | Comma-separated channel IDs where mention is not required |
| `DISCORD_AUTO_THREAD` | Answer server channel messages in a new thread (default: `true`) |
| `DISCORD_REACTIONS` | Enable emoji reactions on messages during processing (default: `true`) |
| `DISCORD_IGNORED_CHANNELS` | Comma-separated channel IDs where the bot never responds |
| `DISCORD_NO_THREAD_CHANNELS` | Comma-separated channel IDs where bot responds without auto-threading |
| `DISCORD_REPLY_TO_MODE` | Reply-reference behaviour: `off`, `first` (default) or `all` |
| `DISCORD_ALLOW_MENTION_EVERYONE` | Allow the bot to ping `@everyone`/`@here` (default: `false`). See [Mention Control](../user-guide/messaging/discord.md#mention-control). |
| `DISCORD_ALLOW_MENTION_ROLES` | Allow the bot to ping `@role` mentions (default: `false`). |
| `DISCORD_ALLOW_MENTION_USERS` | Allow the bot to ping individual `@user` mentions (default: `true`). |
| `DISCORD_ALLOW_MENTION_REPLIED_USER` | Ping the author when replying to their message (default: `true`). |
| `SLACK_BOT_TOKEN` | Slack bot token (`xoxb-...`) |
| `SLACK_APP_TOKEN` | Slack app-level token (`xapp-...`, required for Socket Mode) |
| `SLACK_ALLOWED_USERS` | Comma-separated Slack user IDs |
| `SLACK_HOME_CHANNEL` | Default Slack channel for cron delivery |
| `WHATSAPP_ALLOWED_USERS` | Comma-separated phone numbers for the gateway's user allowlist (with country code, no `+`), or `*` for all senders |
| `WHATSAPP_ALLOW_ALL_USERS` | Put all WhatsApp senders on the gateway's user allowlist (`true`/`false`) |
| `WHATSAPP_HOME_CHANNEL` | Phone number for cron delivery |
| `SIGNAL_ALLOWED_USERS` | Comma-separated E.164 phone numbers or UUIDs for the gateway's user allowlist |
| `SIGNAL_GROUP_ALLOWED_USERS` | Comma-separated sender phone numbers or UUIDs for the gateway's allowlist in groups only, or `*` for all senders |
| `SIGNAL_HOME_CHANNEL` | Default Signal recipient for cron delivery |
| `SIGNAL_ALLOW_ALL_USERS` | Put all Signal users on the gateway's user allowlist (`true`/`false`) |
| `TWILIO_ACCOUNT_SID` | Twilio Account SID for the optional telephony skill |
| `TWILIO_AUTH_TOKEN` | Twilio Auth Token for the optional telephony skill |
| `TWILIO_PHONE_NUMBER` | Twilio phone number in E.164 format for the optional telephony skill |
| `SMS_ALLOWED_USERS` | Comma-separated E.164 phone numbers for the gateway's user allowlist |
| `SMS_ALLOW_ALL_USERS` | Put all SMS senders on the gateway's user allowlist (`true`/`false`) |
| `SMS_HOME_CHANNEL` | Phone number for cron delivery |
| `EMAIL_ALLOWED_USERS` | Comma-separated email addresses for the gateway's user allowlist |
| `EMAIL_HOME_CHANNEL` | Default recipient address for cron delivery |
| `EMAIL_ALLOW_ALL_USERS` | Put all email senders on the gateway's user allowlist (`true`/`false`) |
| `DINGTALK_CLIENT_ID` | DingTalk bot AppKey from developer portal ([open.dingtalk.com](https://open.dingtalk.com)) |
| `DINGTALK_CLIENT_SECRET` | DingTalk bot AppSecret from developer portal |
| `DINGTALK_ALLOWED_USERS` | Comma-separated DingTalk user IDs allowed to message the bot |
| `FEISHU_ALLOWED_USERS` | Comma-separated Feishu user IDs for the gateway's user allowlist |
| `FEISHU_HOME_CHANNEL` | Feishu chat ID for cron delivery |
| `WECOM_ALLOWED_USERS` | Comma-separated WeCom user IDs for the gateway's user allowlist |
| `WECOM_HOME_CHANNEL` | WeCom user ID or group chat ID for cron delivery |
| `WEIXIN_ACCOUNT_ID` | Weixin account ID obtained via QR login through iLink Bot API |
| `WEIXIN_TOKEN` | Weixin authentication token obtained via QR login through iLink Bot API |
| `WEIXIN_BASE_URL` | Override Weixin iLink Bot API base URL (default: `https://ilinkai.weixin.qq.com`) |
| `WEIXIN_CDN_BASE_URL` | Override Weixin CDN base URL for media (default: `https://novac2c.cdn.weixin.qq.com/c2c`) |
| `WEIXIN_DM_POLICY` | Direct message policy: `open`, `allowlist`, `pairing`, `disabled` (default: `open`) |
| `WEIXIN_GROUP_POLICY` | Group message policy: `open`, `allowlist`, `disabled` (default: `disabled`) |
| `WEIXIN_ALLOWED_USERS` | Comma-separated Weixin user IDs allowed to DM the bot |
| `WEIXIN_GROUP_ALLOWED_USERS` | Comma-separated Weixin **group chat IDs** (not member user IDs) allowed to interact with the bot when `WEIXIN_GROUP_POLICY` is `allowlist`. The sender must also be allowed, for example through `WEIXIN_ALLOWED_USERS`. The variable name is legacy: it expects group IDs. Only takes effect when iLink actually delivers group events; QR-login iLink bot identities (`...@im.bot`) typically don't receive ordinary WeChat group messages. |
| `WEIXIN_HOME_CHANNEL` | Weixin chat ID for cron delivery |
| `WEIXIN_ALLOW_ALL_USERS` | Allow all Weixin users without an allowlist (`true`/`false`) |
| `BLUEBUBBLES_HOME_CHANNEL` | BlueBubbles chat GUID for cron delivery |
| `QQ_APP_ID` | QQ Bot App ID from [q.qq.com](https://q.qq.com). `reformed auth login qqbot` reads it and saves it as `platforms.qqbot.app_id` in `config.yaml`, where the gateway looks for it. |
| `QQ_CLIENT_SECRET` | QQ Bot App Secret from [q.qq.com](https://q.qq.com). `reformed auth login qqbot` reads it and saves it as `platforms.qqbot.client_secret` in `config.yaml`, where the gateway looks for it. |
| `QQ_ALLOWED_USERS` | Comma-separated QQ user openIDs for the gateway's user allowlist |
| `QQ_GROUP_ALLOWED_USERS` | Comma-separated QQ group IDs for the gateway's group allowlist |
| `QQ_ALLOW_ALL_USERS` | Put all QQ users on the gateway's user allowlist (`true`/`false`) |
| `QQ_PORTAL_HOST` | QQ portal host for `reformed auth login qqbot --qr` (default: `q.qq.com`). `platforms.qqbot.portal_host` in `config.yaml` overrides it. |
| `MATTERMOST_SERVER_URL` | Mattermost server URL (e.g. `https://mm.example.com`). Required. |
| `MATTERMOST_TOKEN` | Bot token or personal access token for Mattermost |
| `MATTERMOST_ALLOWED_USERS` | Comma-separated Mattermost user IDs for the gateway's user allowlist |
| `MATTERMOST_HOME_CHANNEL` | Channel ID for cron delivery |
| `MATRIX_HOMESERVER_URL` | Matrix homeserver URL without a trailing slash (e.g. `https://matrix.org`). Required. |
| `MATRIX_ACCESS_TOKEN` | Access token for the bot's Matrix account. Setting it enables Matrix. |
| `MATRIX_USER_ID` | User ID of the bot's Matrix account (e.g. `@reformed-bot:matrix.org`). Required. |
| `MATRIX_ALLOWED_USERS` | Comma-separated Matrix user IDs for the gateway's user allowlist (e.g. `@alice:matrix.org`) |
| `MATRIX_HOME_ROOM` | Room ID that receives scheduled job results sent with `--deliver matrix` (e.g. `!abc123:matrix.org`) |
| `HASS_TOKEN` | Home Assistant Long-Lived Access Token. The Home Assistant tools need it. The gateway platform uses it when `platforms.homeassistant.token` is not set in `config.yaml`. |
| `HASS_URL` | Home Assistant URL. The Home Assistant tools need it. The gateway platform uses it when `platforms.homeassistant.base_url` is not set in `config.yaml` (platform default: `http://homeassistant.local:8123`). |
| `API_SERVER_KEY` | Example variable for a Bearer token. Set `platforms.api_server.auth_token` to `${API_SERVER_KEY}` in [config.yaml](/user-guide/features/api-server#configyaml). Configure `enabled`, `host` and `port` in the same section. |
| `GATEWAY_ALLOWED_USERS` | Comma-separated user IDs allowed across all platforms |
| `GATEWAY_ALLOW_ALL_USERS` | Allow all users without allowlists (`true`/`false`, default: `false`) |

The gateway reads the connection settings of the platforms below from `config.yaml`, not from environment variables of their own. Put the keys under `platforms.<name>` and add `enabled: true`. Put phone numbers and numeric IDs in quotes, such as `agent_id: '1000002'`, so that they are read as text. A text value can still refer to an environment variable of your choice, such as `password: ${MAIL_PASSWORD}`. Use only capital letters, digits and underscores in the variable's name.

| `platforms.<name>` | Keys |
|--------------------|------|
| `whatsapp` | `token`, `phone_number_id` |
| `signal` | `phone_number`, `api_url` (default: `http://localhost:8080`) |
| `email` | `smtp_host`, `smtp_port` (default: `587`), `imap_host`, `imap_port` (default: `993`), `username`, `password` |
| `sms` | `account_sid`, `auth_token`, `from_number` |
| `feishu` | `app_id`, `app_secret` |
| `wecom` | `corp_id`, `agent_id`, `secret` |
| `wecom_callback` | `corp_id`, `corp_secret`, `agent_id`, `token`, `encoding_aes_key`, `host`, `port` (default: `8645`), `allowed_users` |
| `qqbot` | `app_id`, `client_secret` |
| `bluebubbles` | `server_url`, `password` |
| `webhook` | `secret`, `host`, `port` (default: `9000`) |

DingTalk, Home Assistant and Weixin also need `enabled: true` under `platforms.<name>`. `reformed auth login weixin` sets it for Weixin.

### Microsoft Graph (Teams Meetings)

Credentials for the Microsoft Graph REST client used by `reformed teams-pipeline`. See [Register a Microsoft Graph application](/guides/microsoft-graph-app-registration) for the Azure portal walkthrough and the exact API permissions required.

Commands that the agent runs do not inherit `MSGRAPH_ACCESS_TOKEN`, `MSGRAPH_CLIENT_SECRET` or `TEAMS_GRAPH_ACCESS_TOKEN`. `reformed teams-pipeline` reads them from the profile's `.env`. If you set them only in the agent's environment, for example with `docker run -e`, add their names to `terminal.env_passthrough` in `config.yaml`.

| Variable | Description |
|----------|-------------|
| `MSGRAPH_TENANT_ID` | Azure AD tenant ID (directory GUID) for the Graph app registration. |
| `MSGRAPH_CLIENT_ID` | Application (client) ID of the Azure app registration. |
| `MSGRAPH_CLIENT_SECRET` | Client secret value for the app registration. Store in `~/.reformed-agent/.env` with `chmod 600`; rotate periodically via the Azure portal. |
| `MSGRAPH_SCOPE` | OAuth2 scope for the client-credentials token request (default: `https://graph.microsoft.com/.default`). |
| `MSGRAPH_AUTHORITY_URL` | Microsoft identity platform authority (default: `https://login.microsoftonline.com`). Override only for national/sovereign clouds (e.g. `https://login.microsoftonline.us` for GCC High). |
| `TEAMS_GRAPH_ACCESS_TOKEN` | Access token you have already obtained. When set, it is used for every Graph request, so the tenant ID, client ID and client secret are not needed. |
| `MSGRAPH_WEBHOOK_CLIENT_STATE` | The `clientState` value that `reformed teams-pipeline maintain-subscriptions` uses to recognise its own Graph subscriptions. The `--client-state` flag takes priority. When you create a subscription with `reformed teams-pipeline subscribe`, pass the same value with `--client-state`. Generate with `openssl rand -hex 32`. |

### ntfy (push notifications)

[ntfy](https://ntfy.sh/) is a lightweight HTTP-based push notification service. Subscribe to a topic from the [ntfy mobile app](https://ntfy.sh/docs/subscribe/phone/), publish to that topic to talk to the agent.

| Variable | Description |
|----------|-------------|
| `NTFY_TOPIC` | Topic to subscribe to (incoming messages). Required. |
| `NTFY_SERVER_URL` | Server URL (default: `https://ntfy.sh`). Point at a self-hosted ntfy for privacy. |
| `NTFY_TOKEN` | Optional auth token. Bearer token (e.g. `tk_xyz`) or `user:pass` for Basic auth. |
| `NTFY_PUBLISH_TOPIC` | Topic for outgoing replies (defaults to `NTFY_TOPIC`). |
| `NTFY_MARKDOWN` | Set `true` to send replies with `X-Markdown: true` header. Default: `false`. |
| `NTFY_HOME_CHANNEL` | Default delivery target for cron jobs with `deliver: ntfy`. |

To choose who can talk to the agent, set `platforms.ntfy.allowed_users` in `config.yaml`. On ntfy the user ID is the topic name, so this is usually the same value as `NTFY_TOPIC`.

See [the ntfy messaging guide](/user-guide/messaging/ntfy), especially the identity model section, before deploying with untrusted topics.

### Advanced Messaging Tuning

Settings for how the gateway handles input whilst the agent is busy, and for cron scripts. Most users never need to change these.

| Variable | Description |
|----------|-------------|
| `HERMES_GATEWAY_BUSY_INPUT_MODE` | What happens to a message that arrives whilst the agent is busy: `queue`, `steer` or `interrupt`. Overrides `display.busy_input_mode` in `config.yaml`, in the chat as well as the gateway. The default is `interrupt` in the gateway and `queue` in the chat, where `interrupt` also works as `queue`. |
| `HERMES_GATEWAY_BUSY_ACK_ENABLED` | Whether the gateway sends an acknowledgment message when a user sends input whilst the agent is busy (default: `true`). Set to `false` to turn off these messages. The input is still queued, steered or used to interrupt as normal. Overrides `display.busy_ack_enabled` in `config.yaml`. |
| `HERMES_CRON_SCRIPT_TIMEOUT` | Timeout in seconds for scripts attached to cron jobs (default: `120`). Overrides the `--script-timeout-seconds` value saved with a job. |

The Telegram adapter waits briefly so that it can join text messages sent close together. Set the wait in milliseconds with `platforms.telegram.text_batch_delay_ms` in `config.yaml` (default: `750`).

## Agent Behavior

| Variable | Description |
|----------|-------------|
| `HERMES_INFERENCE_MODEL` | Set the model for `reformed chat` and `reformed -z` without changing `config.yaml`. A name without a provider [uses the one in your settings](../user-guide/configuring-models.md#which-provider-a-model-name-uses). Takes priority over `config.yaml`. `-m`/`--model` takes priority over it, and it is not used when you pass `--provider` without a model. Useful for scripts and CI that need a different model per run. |
| `HERMES_YOLO_MODE` | Set to `1` to run dangerous commands in a local session without approval. It takes effect only when `HERMES_INTERACTIVE` or `HERMES_EXEC_ASK` is also `1`. Some commands are still refused. |
| `HERMES_IGNORE_USER_CONFIG` | Skip `~/.reformed-agent/config.yaml` and use built-in defaults (credentials in `.env` still load). Equivalent to `--ignore-user-config`. |
| `HERMES_IGNORE_RULES` | Skip the project instruction files, such as `AGENTS.md`, `CLAUDE.md` and `.cursorrules`, and the files in `~/.reformed-agent/context/`. `SOUL.md` and memory still load. Equivalent to `--ignore-rules`. |
| `HERMES_STREAM_RETRIES` | Number of reconnect attempts after a transient network error in a stream (default: `2`, maximum: `10`). |
| `HERMES_EXEC_ASK` | Set to `1` to mark a session as attended, which means that a person is there to supervise it. Commands that are refused in unattended sessions, such as `git push`, can then run. Set it only for a session that you supervise. |
| `HERMES_WORKTREE` | Set by `--worktree` to the path of its worktree, for the commands it starts. Whilst it is set, no `.env` file or managed setting changes `TERMINAL_CWD`, and `worktree: true` creates no further worktree. No `.env` file can set it. |
| `HERMES_ENABLE_PROJECT_ENV` | Load the `.env` file in the folder you start from (`1`/`true`/`yes`/`on`, default: off). It works only from the environment that Reformed Agent starts with: no `.env` file and no `reformed config set` can set it. The file only fills in variables that are not set and is never rewritten. It cannot set variables that `reformed config set` refuses, such as `HERMES_YOLO_MODE` or `PATH`, or those that choose shell start-up files, approval, tool policy, credential passthrough names, the dashboard's sign-in or the HTTP server's address, keys and limits. It can still choose the server your keys are sent to, change how commands run and loosen some safety checks, so set this for one run in a folder you trust: an export in a shell profile opts in every folder. |
| `HERMES_ENABLE_PROJECT_PLUGINS` | Set to `true` to include plugins from `./.hermes/plugins/` when a desktop gateway client looks up the installed plugins (default: `false`). |
| `HERMES_PREFILL_MESSAGES_FILE` | Path to a JSON file of ephemeral prefill messages injected at API-call time. |
| `HERMES_ALLOW_PRIVATE_URLS` | `true`/`false`: allow tools to fetch localhost and private-network URLs (default: `false`). Overrides `security.allow_private_urls` in `config.yaml`. |
| `HERMES_WRITE_SAFE_ROOT` | Optional folder that limits where file tools such as `write_file`, `patch` and `text_to_speech` can write. Writes outside it are refused. |
| `HERMES_DISABLE_FILE_STATE_GUARD` | Set to `1` to let `write_file` replace a file that the session has not read in full, or that has changed since it was read. By default, `write_file` refuses to do this. |
| `HERMES_BUNDLED_SKILLS` | Folder that holds the bundled skills, used by `reformed skills sync`, `opt-out` and `opt-in` (default: `skills` in the source checkout). |
| `HERMES_OPTIONAL_SKILLS` | Folder that holds the optional skills. `reformed skills sync` uses it to recognise the ones you have installed (default: `optional-skills` in the source checkout). |
| `HERMES_SKILL_BOOTSTRAP_TIMEOUT_SECS` | Seconds a skill's bootstrap command (run by `skills install`) may take before it is stopped (default: `900`). Set a larger whole number for slow builds or large package installs. Bootstrap commands cannot prompt: they have no terminal or standard input, so one that asks for a password or sign-in fails. |

These related settings are in `config.yaml`:

- `max_turns` limits the turns in one agent run (default: `250`). The `HERMES_MAX_TURNS` variable overrides it.
- `display.tool_progress` sets how much tool activity the gateway shows in chats: `off`, `new`, `all` or `verbose`.
- `display.status_notices` set to `false` hides routine notices in chats, such as context checks and retries.
- `providers.<id>.request_timeout_seconds` limits how long each request to that provider can take, in seconds.

## Interface

| Variable | Description |
|----------|-------------|
| `HERMES_ALLOW_SECRET_STDOUT` | Set to `1` to let commands such as `reformed config show` print secret values in full. By default they are masked. |
| `HERMES_TUI_RESUME` | Session ID for the TypeScript TUI to resume at launch instead of starting a new session. Takes priority over `display.tui_auto_resume_recent`. The TypeScript TUI runs from the `ui-tui` folder of a source checkout. |
| `HERMES_TUI_LIGHT` | Set the TypeScript TUI to light (`1`) or dark (`0`). This setting takes priority over the other theme hints. |
| `HERMES_TUI_THEME` | Choose `light` or `dark` for the TypeScript TUI. |
| `HERMES_TUI_BACKGROUND` | Give the TypeScript TUI a 3 or 6 digit hexadecimal background hint such as `E5E4E2` or `000000`. |
| `HERMES_TUI_TAB_STATUS` | Set to `1` to show activity in a compatible terminal tab during a native Rust TUI session. Set to `0` to turn off both the indicator and the [tab title](../user-guide/cli.md#tab-title). A non-empty `NO_COLOR` value suppresses the indicator but not the title. |
| `HERMES_TUI_TRUECOLOR` | Set to `1` to use 24-bit colour in the native Rust TUI or `0` to keep its skins to 256 colours. If it is unset, the TUI follows `COLORTERM`, where `truecolor` and `24bit` mean 24-bit colour and any other value means 256 colours. If that is unset too, it goes by the terminal. In the TypeScript TUI, `1` also turns on 24-bit colour, except in tmux or when `NO_COLOR` is set, and `0` has no effect. |

## Session Settings

The gateway starts a fresh session after a quiet period or at a set hour. Set this under `session_reset` in `config.yaml`:

| Key | Description |
|-----|-------------|
| `mode` | `idle`, `daily`, `both` or `none`. The other keys apply only when this is set. Without it, sessions reset after 30 idle minutes. |
| `idle_minutes` | Minutes of inactivity before a reset, for `idle` and `both` (default: `30`) |
| `at_hour` | Hour of the daily reset in 24-hour UTC time, for `daily` and `both` (default: `0`) |

## Context Compression {#context-compression-configyaml-only}

Context compression is automatic and has no environment variables. When a conversation passes 80% of its context budget, Reformed Agent first shortens old tool results where it can. If that does not free enough space, it replaces older messages with a short text summary. The system prompt and at least the 4 most recent messages stay as they are. Use `/compress` to compress a conversation yourself.

## Auxiliary Task Overrides

| Variable | Description |
|----------|-------------|
| `AUXILIARY_VISION_PROVIDER` | Override provider for vision tasks (default: `openai`, or `custom` when `AUXILIARY_VISION_BASE_URL` is set) |
| `AUXILIARY_VISION_MODEL` | Override model for vision tasks |
| `AUXILIARY_VISION_BASE_URL` | Direct OpenAI-compatible endpoint for vision tasks |
| `AUXILIARY_VISION_API_KEY` | API key for vision tasks. Without it, the vision provider's own key is used. |

For a custom vision endpoint, Reformed Agent uses the first of these that is set: `AUXILIARY_VISION_API_KEY`, `VISION_API_KEY`, `HERMES_OPENAI_API_KEY` or `OPENAI_API_KEY`. It does not reuse `OPENROUTER_API_KEY` for custom endpoints.

## Fallback Providers {#fallback-providers-configyaml-only}

Set the fallback chain for the main model in `config.yaml`. Add a top-level `fallback_providers` list with `provider` and `model` keys to enable automatic failover when your main model encounters errors.

```yaml
fallback_providers:
  - provider: openrouter
    model: anthropic/claude-sonnet-4
```

The `HERMES_FALLBACK_MODELS` variable replaces this list for a run. It takes `provider:model` entries separated by commas.

The older top-level `fallback_model` single-provider shape is still read for backward compatibility, but new configuration should use `fallback_providers`.

See [Fallback Providers](/user-guide/features/fallback-providers) for full details.

## Provider Routing (config.yaml only)

When you use OpenRouter, you can choose which upstream providers serve your requests. Put the preferences in `~/.reformed-agent/config.yaml`:

```yaml
providers:
  openrouter:
    extra_body:
      provider_preferences:
        sort: throughput
        ignore: ["deepinfra"]
```

Reformed Agent sends this block to OpenRouter unchanged, as the `provider` field of each request. These are OpenRouter settings:

| Key | Description |
|-----|-------------|
| `sort` | Sort providers: `"price"`, `"throughput"` or `"latency"` |
| `only` | List of provider slugs to allow (e.g., `["anthropic", "google"]`) |
| `ignore` | List of provider slugs to skip |
| `order` | List of provider slugs to try in order |
| `require_parameters` | Only use providers supporting all request params (`true`/`false`) |
| `data_collection` | `"allow"` or `"deny"` to exclude data-storing providers |

:::tip
Use `reformed config set` to save API keys, tokens and `config.yaml` settings. Names that end in `_API_KEY` or `_TOKEN` go to `.env`, and `config.yaml` keys go to `config.yaml`. Add other variables to `.env` yourself.
:::
