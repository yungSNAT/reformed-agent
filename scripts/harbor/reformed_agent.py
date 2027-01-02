# SPDX-License-Identifier: MIT
# See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

"""Harbor installed-agent adapter for Reformed Agent."""

from __future__ import annotations

import json
import math
import shlex
from pathlib import Path
from typing import Annotated, Any

from harbor.agents.agent_auth_resolution import (
    ModelConnectionSpec,
    ProviderAccess,
    ResolvedModelConnection,
    parse_model_name,
    require_model_api_key,
)
from harbor.agents.capabilities import AgentCapabilities
from harbor.agents.installed.base import BaseInstalledAgent, with_prompt_template
from harbor.agents.options import Cli, InstalledAgentOptions
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext
from harbor.models.model_api_format import ModelApiFormat

_INSTALL_SCRIPT_URL = (
    "https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/scripts/install.sh"
)
_RUNTIME_HOME = "/tmp/reformed-agent"
_CONFIG_PATH = f"{_RUNTIME_HOME}/config.yaml"
_LOG_NAME = "reformed-agent.ndjson"
_API_KEY_ENV = "REFORMED_AGENT_API_KEY"

_OPENAI_CHAT = ModelApiFormat.OPENAI_CHAT_COMPLETIONS
_OPENAI_RESPONSES = ModelApiFormat.OPENAI_RESPONSES
_ANTHROPIC_MESSAGES = ModelApiFormat.ANTHROPIC_MESSAGES


def _route_for_api_format(api_format: ModelApiFormat | str) -> tuple[str, str]:
    """Map a Harbor API format to a Reformed Agent provider route and api_mode."""
    if api_format == _ANTHROPIC_MESSAGES:
        return "anthropic", "anthropic_messages"
    if api_format == _OPENAI_RESPONSES:
        return "openai-codex", "codex_responses"
    if api_format == _OPENAI_CHAT:
        return "openai", "chat_completions"
    raise ValueError(
        f"Reformed Agent does not support Harbor API format '{api_format}'. "
        "Supported formats: openai_chat_completions, openai_responses, anthropic_messages."
    )


def _yaml_string(value: str) -> str:
    """Render a JSON string as a YAML double-quoted scalar."""
    return json.dumps(value, ensure_ascii=False)


def _non_negative_int(value: Any) -> int | None:
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        return None
    return value


def _non_negative_float(value: Any) -> float | None:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    number = float(value)
    if not math.isfinite(number) or number < 0:
        return None
    return number


class ReformedAgentOptions(InstalledAgentOptions):
    max_turns: Annotated[int | None, Cli("--max-turns")] = None


class ReformedAgent(BaseInstalledAgent):
    """Install and run Reformed Agent inside a Harbor task environment."""

    capabilities = AgentCapabilities(base_url=True)

    MODEL_CONNECTION = ModelConnectionSpec(
        default_provider="openai",
        agent_provider_access=ProviderAccess(
            api_key_candidate_names=[
                _API_KEY_ENV,
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "OPENROUTER_API_KEY",
            ],
            base_url_candidate_names=[
                "REFORMED_AGENT_BASE_URL",
                "OPENAI_BASE_URL",
                "ANTHROPIC_BASE_URL",
                "OPENROUTER_BASE_URL",
            ],
        ),
        supported_api_formats=[
            _OPENAI_CHAT,
            _OPENAI_RESPONSES,
            _ANTHROPIC_MESSAGES,
        ],
        api_key_destination_names={"default": _API_KEY_ENV},
        base_url_destination_names={"default": None},
        inject_default_base_url=True,
        base_url_overrides={
            ("gemini", _OPENAI_CHAT): "https://generativelanguage.googleapis.com/v1beta/openai",
            ("deepseek", None): "https://api.deepseek.com/v1",
            ("openai-codex", _OPENAI_RESPONSES): "https://chatgpt.com/backend-api/codex",
            ("codex", _OPENAI_RESPONSES): "https://chatgpt.com/backend-api/codex",
        },
        default_api_format_by_provider={
            "default": _OPENAI_CHAT,
            "anthropic": _ANTHROPIC_MESSAGES,
            "minimax": _ANTHROPIC_MESSAGES,
            "openai-responses": _OPENAI_RESPONSES,
            "openai-codex": _OPENAI_RESPONSES,
            "codex": _OPENAI_RESPONSES,
            "meta": _OPENAI_RESPONSES,
        },
    )
    options_model = ReformedAgentOptions
    options: ReformedAgentOptions

    @staticmethod
    def name() -> str:
        return "reformed-agent"

    def version(self) -> str | None:
        return self._version

    def get_version_command(self) -> str | None:
        return 'export PATH="$HOME/.local/bin:$PATH"; reformed --version'

    def parse_version(self, stdout: str) -> str:
        lines = [line.strip() for line in stdout.splitlines() if line.strip()]
        text = lines[-1] if lines else ""
        for prefix in ("Reformed Agent ", "reformed-agent ", "reformed "):
            if text.startswith(prefix):
                return text[len(prefix) :].strip()
        return text

    @classmethod
    def check_model_credentials(
        cls,
        connection: ResolvedModelConnection,
        *,
        kwargs: dict[str, Any],
        env: Any,
        explicit_env: Any = None,
    ) -> None:
        require_model_api_key(connection, cls.name(), allow_empty=True)

    @staticmethod
    def _parse_model_name_for_connection(
        model_name: str, *, skip_model_parsing: bool = False
    ) -> tuple[str | None, str]:
        if not skip_model_parsing:
            provider, separator, model = model_name.partition("/")
            if separator and provider and model:
                return provider, model
        return parse_model_name(model_name, skip_model_parsing=skip_model_parsing)

    @classmethod
    def resolve_model_connection_config(
        cls, model_name: str | None, resolve_env: Any, **connection_kwargs: Any
    ) -> ResolvedModelConnection:
        access = super().resolve_model_connection_config(
            model_name, resolve_env, **connection_kwargs
        )
        provider = (
            cls._parse_model_name_for_connection(
                model_name,
                skip_model_parsing=connection_kwargs.get("skip_model_parsing", False),
            )[0]
            if model_name
            else None
        )
        if (
            connection_kwargs.get("model_api_format") is not None
            and not access.candidate_base_url
        ):
            raise ValueError(
                "Reformed Agent requires --base-url to enforce --api-format when "
                "the provider has no resolved endpoint."
            )
        if (
            provider
            and not connection_kwargs.get("skip_model_parsing")
            and not access.candidate_base_url
        ):
            raise ValueError(
                f"Reformed Agent has no default endpoint for provider '{provider}'; "
                "pass --base-url or choose a provider with a known endpoint."
            )
        return access

    async def install(self, environment: BaseEnvironment) -> None:
        await self.ensure_system_dependencies(
            environment, ("curl", "bash", "ca_certificates", "coreutils", "tar", "xz")
        )
        version = (self._version or "").strip()
        version_flag = f" --version {shlex.quote(version)}" if version else ""
        command = (
            "set -euo pipefail; "
            'mkdir -p "$HOME/.local/bin"; '
            f"curl -fsSL {_INSTALL_SCRIPT_URL} | "
            f'bash -s -- --skip-setup --dir "$HOME/.local/bin"{version_flag} && '
            'export PATH="$HOME/.local/bin:$PATH" && '
            "reformed --version"
        )
        await self.exec_as_agent(
            environment,
            command=command,
            env={"HERMES_HOME": _RUNTIME_HOME},
            timeout_sec=600,
        )

    @staticmethod
    def _build_config_yaml(
        model_ref: str,
        model_id: str,
        route: str,
        api_mode: str,
        base_url: str | None,
    ) -> str:
        lines = [
            f"model: {_yaml_string(model_ref)}",
            "terminal:",
            '  backend: "local"',
            "  timeout: 180",
            "llm_providers:",
            f"  {route}:",
            f"    api_key_env: {_yaml_string(_API_KEY_ENV)}",
            f"    api_mode: {_yaml_string(api_mode)}",
        ]
        if base_url:
            lines.append(f"    base_url: {_yaml_string(base_url)}")
        lines.extend(
            [
                "    discover_models: false",
                "    models:",
                f"      - {_yaml_string(model_id)}",
                "",
            ]
        )
        return "\n".join(lines)

    def _runtime_env(
        self, instruction: str, model_ref: str, access: ResolvedModelConnection
    ) -> dict[str, str]:
        env = {
            **dict(access.env),
            "HERMES_HOME": _RUNTIME_HOME,
            "TERMINAL_ENV": "local",
            "HERMES_YOLO_MODE": "1",
            "HERMES_INTERACTIVE": "1",
            "HERMES_SKIP_MEMORY": "1",
            "REFORMED_AGENT_INSTRUCTION": instruction,
            "REFORMED_AGENT_MODEL": model_ref,
        }
        if self.options.max_turns is None:
            env["HERMES_MAX_TURNS_UNLIMITED"] = "1"
        return env

    @with_prompt_template
    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        if not self.model_name:
            raise ValueError("Model name must be in the format provider/model_name")
        access = self.model_connection
        model_id = access.model_id or self._parse_model_name(self.model_name)[1]
        if not model_id:
            raise ValueError("Model name must include a model identifier")
        if access.model_api_format is None:
            raise ValueError("Could not determine the model API format")
        route, api_mode = _route_for_api_format(access.model_api_format)
        base_url = access.execution_base_url or access.candidate_base_url
        if not base_url:
            raise ValueError(
                "Reformed Agent requires an inference endpoint; pass --base-url "
                "or use a provider with a known endpoint."
            )
        model_ref = f"{route}:{model_id}"
        config_yaml = self._build_config_yaml(
            model_ref, model_id, route, api_mode, base_url
        )
        env = self._runtime_env(instruction, model_ref, access)
        write_command = (
            f"mkdir -p {shlex.quote(_RUNTIME_HOME)} && "
            f"cat > {shlex.quote(_CONFIG_PATH)} << 'REFORMED_AGENT_CONFIG'\n"
            f"{config_yaml}REFORMED_AGENT_CONFIG"
        )
        await self.exec_as_agent(
            environment, command=write_command, env=env, timeout_sec=10
        )
        max_turns = self.options.max_turns
        max_turns_flag = f" --max-turns={int(max_turns)}" if max_turns is not None else ""
        log_path = str(self.environment_logs_dir / _LOG_NAME)
        run_command = (
            'export PATH="$HOME/.local/bin:$PATH" && '
            "unset HERMES_QUERY_DISABLE_TOOLS && "
            'reformed --oneshot="$REFORMED_AGENT_INSTRUCTION" '
            '--model="$REFORMED_AGENT_MODEL" '
            "--output-format=ndjson"
            f"{max_turns_flag} "
            f"2>&1 </dev/null | stdbuf -oL tee {shlex.quote(log_path)}"
        )
        await self.exec_as_agent(environment, command=run_command, env=env)

    @staticmethod
    def _read_result(path: Path) -> dict[str, Any] | None:
        if not path.is_file():
            return None
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            return None
        result: dict[str, Any] | None = None
        for line in text.splitlines():
            stripped = line.strip()
            if not stripped.startswith("{"):
                continue
            try:
                item = json.loads(stripped)
            except json.JSONDecodeError:
                continue
            if isinstance(item, dict) and item.get("type") == "result":
                result = item
        return result

    @staticmethod
    def _apply_usage(
        context: AgentContext, usage: dict[str, Any], result: dict[str, Any]
    ) -> None:
        prompt = _non_negative_int(usage.get("prompt_tokens"))
        if prompt is not None:
            context.n_input_tokens = prompt
        completion = _non_negative_int(usage.get("completion_tokens"))
        if completion is not None:
            context.n_output_tokens = completion
        cache = _non_negative_int(usage.get("cache_read_tokens"))
        if cache is not None:
            context.n_cache_tokens = cache
        cost = _non_negative_float(usage.get("estimated_cost"))
        if cost is None:
            cost = _non_negative_float(result.get("session_cost_usd"))
        if cost is not None:
            context.cost_usd = cost

    def populate_context_post_run(self, context: AgentContext) -> None:
        result = self._read_result(self.logs_dir / _LOG_NAME)
        if result is None:
            return
        usage = result.get("usage")
        if isinstance(usage, dict):
            self._apply_usage(context, usage, result)
        else:
            cost = _non_negative_float(result.get("session_cost_usd"))
            if cost is not None:
                context.cost_usd = cost
