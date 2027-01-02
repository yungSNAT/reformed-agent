# SPDX-License-Identifier: MIT
# See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

"""Small Harbor-compatible fallback modules for running the adapter self-check
without a Harbor installation. When Harbor is importable, self_check uses the
real classes instead of these modules.
"""

from __future__ import annotations

import functools
import logging
import os
import sys
import types
from dataclasses import dataclass, field, replace
from enum import StrEnum
from pathlib import Path, PurePosixPath
from typing import Any, Callable


class ModelApiFormat(StrEnum):
    OPENAI_CHAT_COMPLETIONS = "openai_chat_completions"
    OPENAI_RESPONSES = "openai_responses"
    ANTHROPIC_MESSAGES = "anthropic_messages"
    GOOGLE_GENERATE_CONTENT = "google_generate_content"
    BEDROCK_CONVERSE = "bedrock_converse"


SKIP_MODEL_PARSING_PROVIDER = "harbor-skip-parsing"

_PROVIDER_ALIASES = {
    "google": "gemini",
    "openai_responses": "openai-responses",
    "together_ai": "together",
    "vercel": "vercel_ai_gateway",
}

_PROVIDER_API_KEYS: dict[str, list[str]] = {
    "anthropic": ["ANTHROPIC_API_KEY"],
    "deepseek": ["DEEPSEEK_API_KEY"],
    "gemini": ["GOOGLE_API_KEY", "GEMINI_API_KEY", "GOOGLE_GENERATIVE_AI_API_KEY"],
    "meta": ["META_API_KEY", "MODEL_API_KEY"],
    "minimax": ["MINIMAX_API_KEY"],
    "openai": ["OPENAI_API_KEY"],
    "openai-responses": ["OPENAI_API_KEY"],
    "openrouter": ["OPENROUTER_API_KEY"],
    "zai": ["ZAI_API_KEY"],
}

_PROVIDER_URL_KEYS: dict[str, list[str]] = {
    "anthropic": ["ANTHROPIC_BASE_URL", "ANTHROPIC_API_BASE"],
    "deepseek": ["DEEPSEEK_BASE_URL", "DEEPSEEK_API_BASE"],
    "gemini": ["GOOGLE_BASE_URL", "GEMINI_API_BASE", "GOOGLE_GEMINI_BASE_URL"],
    "meta": ["META_BASE_URL"],
    "minimax": ["MINIMAX_BASE_URL", "MINIMAX_API_BASE"],
    "openai": ["OPENAI_BASE_URL", "OPENAI_API_BASE"],
    "openai-responses": ["OPENAI_BASE_URL", "OPENAI_API_BASE"],
    "openrouter": ["OPENROUTER_BASE_URL", "OPENROUTER_API_BASE"],
}

_PROVIDER_BASE_URLS: dict[str, dict[ModelApiFormat, str]] = {
    "anthropic": {ModelApiFormat.ANTHROPIC_MESSAGES: "https://api.anthropic.com"},
    "deepseek": {ModelApiFormat.OPENAI_CHAT_COMPLETIONS: "https://api.deepseek.com"},
    "gemini": {
        ModelApiFormat.GOOGLE_GENERATE_CONTENT: "https://generativelanguage.googleapis.com"
    },
    "meta": {ModelApiFormat.OPENAI_RESPONSES: "https://api.meta.ai/v1"},
    "minimax": {
        ModelApiFormat.ANTHROPIC_MESSAGES: "https://api.minimax.io/anthropic",
        ModelApiFormat.OPENAI_CHAT_COMPLETIONS: "https://api.minimax.io/v1",
    },
    "openai": {
        ModelApiFormat.OPENAI_CHAT_COMPLETIONS: "https://api.openai.com/v1",
        ModelApiFormat.OPENAI_RESPONSES: "https://api.openai.com/v1",
    },
    "openai-responses": {ModelApiFormat.OPENAI_RESPONSES: "https://api.openai.com/v1"},
    "openrouter": {
        ModelApiFormat.OPENAI_CHAT_COMPLETIONS: "https://openrouter.ai/api/v1",
        ModelApiFormat.OPENAI_RESPONSES: "https://openrouter.ai/api/v1",
        ModelApiFormat.ANTHROPIC_MESSAGES: "https://openrouter.ai/api",
    },
}


class MissingModelCredentialError(ValueError):
    pass


@dataclass
class ProviderAccess:
    api_key_candidate_names: list[str] = field(default_factory=list)
    base_url_candidate_names: list[str] = field(default_factory=list)
    extra_env_names: list[str] = field(default_factory=list)
    base_urls: dict[ModelApiFormat, str] = field(default_factory=dict)
    default_api_format: ModelApiFormat | None = None


@dataclass
class ModelConnectionSpec:
    default_provider: str | None = None
    agent_provider_access: ProviderAccess = field(default_factory=ProviderAccess)
    supported_api_formats: list[ModelApiFormat] = field(default_factory=list)
    api_key_destination_names: dict[str, str] = field(default_factory=dict)
    base_url_destination_names: dict[str, str | None] = field(default_factory=dict)
    inject_default_base_url: bool = False
    base_url_overrides: dict[tuple[str, ModelApiFormat | None], str | None] = field(
        default_factory=dict
    )
    default_api_format_by_provider: dict[str, ModelApiFormat] = field(
        default_factory=dict
    )

    def default_base_url(
        self,
        provider: str | None,
        api_format: ModelApiFormat | None = None,
        *,
        skip_model_parsing: bool = False,
    ) -> str | None:
        if skip_model_parsing:
            return None
        provider = _PROVIDER_ALIASES.get(provider or "", provider)
        if not provider or provider == SKIP_MODEL_PARSING_PROVIDER:
            return None
        key = (provider, api_format)
        if key in self.base_url_overrides:
            return self.base_url_overrides[key]
        access = _PROVIDER_BASE_URLS.get(provider)
        if (
            api_format is not None
            and access is not None
            and api_format not in access
        ):
            return None
        if (provider, None) in self.base_url_overrides:
            return self.base_url_overrides[provider, None]
        if access is None:
            return None
        if api_format is None:
            return next(iter(access.values()), None)
        return access.get(api_format)


@dataclass
class ResolvedModelConnection:
    provider: str | None = None
    api_key: str | None = field(default=None, repr=False)
    candidate_base_url: str | None = None
    user_supplied_base_url: str | None = None
    env: dict[str, str] = field(default_factory=dict, repr=False)
    model_api_format: ModelApiFormat | None = None
    api_key_source_name: str | None = None
    base_url_source_name: str | None = None
    api_key_destination_name: str | None = None
    base_url_destination_names: list[str] = field(default_factory=list)
    model_id: str | None = None
    api_key_candidate_names: list[str] = field(default_factory=list)
    base_url_candidate_names: list[str] = field(default_factory=list)
    resolved_base_url: str | None = None
    inferred_base_url: str | None = None
    inject_default_base_url: bool = False
    can_configure_base_url: bool = False

    @property
    def inference_base_url(self) -> str | None:
        return self.resolved_base_url or self.inferred_base_url

    @property
    def execution_base_url(self) -> str | None:
        if self.resolved_base_url is not None:
            return self.resolved_base_url
        return self.user_supplied_base_url

    @property
    def base_url_is_default(self) -> bool:
        return self.candidate_base_url is not None and self.user_supplied_base_url is None


def parse_model_name(
    model_name: str, *, skip_model_parsing: bool = False
) -> tuple[str | None, str]:
    if skip_model_parsing:
        return SKIP_MODEL_PARSING_PROVIDER, model_name
    provider, separator, model = model_name.partition("/")
    if separator and provider:
        return provider, model
    return None, model_name


def require_model_api_key(
    connection: ResolvedModelConnection, agent_name: str, *, allow_empty: bool = False
) -> None:
    if connection.api_key or (allow_empty and connection.api_key is not None):
        return
    names = " or ".join(connection.api_key_candidate_names)
    hint = f"Set {names}, or use" if names else "Use"
    raise MissingModelCredentialError(
        f"{agent_name}: no {'' if allow_empty else 'nonempty '}model API key selected. "
        f"{hint} --api-key-name to select a credential."
    )


def _resolve_connection_input(
    name_groups: list[list[str]],
    explicit_env: dict[str, str],
    resolve_env: Callable[..., tuple[str, str] | None],
) -> tuple[str | None, Any] | None:
    for names in name_groups:
        for name in names:
            if name in explicit_env:
                return name, explicit_env[name]
    for names in name_groups:
        if names and (resolved := resolve_env(*names)) is not None:
            return resolved
    return None


def resolve_model_connection(
    model_name: str | None,
    spec: ModelConnectionSpec,
    resolve_env: Callable[..., tuple[str, str] | None],
    *,
    supports_overriding_base_url: bool = True,
    explicit_env: dict[str, str] | None = None,
    base_url: str | None = None,
    model_api_key_name: str | None = None,
    model_api_format: ModelApiFormat | str | None = None,
    skip_model_parsing: bool = False,
    parsed_model: tuple[str | None, str | None] | None = None,
    **_: Any,
) -> ResolvedModelConnection:
    if model_api_format is not None:
        model_api_format = ModelApiFormat(model_api_format)
    if parsed_model is not None and not skip_model_parsing:
        explicit_provider, model_id = parsed_model
    else:
        explicit_provider, model_id = (
            parse_model_name(model_name, skip_model_parsing=skip_model_parsing)
            if model_name
            else (None, None)
        )
    provider = _PROVIDER_ALIASES.get(
        explicit_provider or spec.default_provider, explicit_provider or spec.default_provider
    )
    native_default = spec.default_api_format_by_provider.get(
        provider or "", spec.default_api_format_by_provider.get("default")
    )
    if model_api_format is not None:
        if model_api_format not in spec.supported_api_formats:
            raise ValueError(f"Unsupported API format '{model_api_format}'")
        selected_format = model_api_format
    else:
        selected_format = (
            ModelApiFormat(native_default) if native_default is not None else None
        )
    provider_key_names = _PROVIDER_API_KEYS.get(provider or "", [])
    key_names = list(
        dict.fromkeys(
            [*provider_key_names, *spec.agent_provider_access.api_key_candidate_names]
        )
    )
    if model_api_key_name is not None:
        resolved_key = resolve_env(model_api_key_name)
        if resolved_key is None:
            raise MissingModelCredentialError(
                f"Environment variable '{model_api_key_name}' selected by --api-key-name is not set"
            )
    else:
        resolved_key = _resolve_connection_input(
            [key_names], explicit_env or {}, resolve_env
        )
    key_source, api_key = resolved_key if resolved_key is not None else (None, None)
    if not isinstance(api_key, str):
        api_key = None
    provider_url_names = _PROVIDER_URL_KEYS.get(provider or "", [])
    url_names = list(
        dict.fromkeys(
            [*provider_url_names, *spec.agent_provider_access.base_url_candidate_names]
        )
    )
    resolved_url = _resolve_connection_input(
        [url_names], explicit_env or {}, resolve_env
    )
    supplied_url = (
        base_url
        if base_url is not None
        else (resolved_url[1] if resolved_url else None)
    )
    url_source = resolved_url[0] if base_url is None and resolved_url else None
    default_url = (
        spec.default_base_url(
            provider, selected_format, skip_model_parsing=skip_model_parsing
        )
        if supports_overriding_base_url
        else None
    )
    native_provider = _PROVIDER_ALIASES.get(
        spec.default_provider or "", spec.default_provider
    )
    external_provider = explicit_provider not in (
        None,
        SKIP_MODEL_PARSING_PROVIDER,
    ) and provider != native_provider
    selected_base_url = (
        supplied_url
        if supplied_url is not None
        else (
            default_url
            if api_key
            or model_api_format is not None
            or any(
                name != "default"
                for name in spec.default_api_format_by_provider
            )
            or external_provider
            else None
        )
    )

    def destination_name(names: dict[str, str | None]) -> str | None:
        return names.get(
            selected_format or "",
            names.get(provider or "", names.get("default")),
        )

    env: dict[str, str] = {}
    key_destination = destination_name(spec.api_key_destination_names)
    if api_key is not None and key_destination is not None:
        env[key_destination] = api_key
    url_destination = destination_name(spec.base_url_destination_names)
    declares_url_destination = any(
        route in spec.base_url_destination_names
        for route in (selected_format or "", provider or "", "default")
    )
    if url_destination is None and not declares_url_destination:
        if provider_url_names:
            url_destination = (
                url_source if url_source in provider_url_names else provider_url_names[0]
            )
        elif url_source in spec.agent_provider_access.base_url_candidate_names:
            url_destination = url_source
        elif spec.agent_provider_access.base_url_candidate_names:
            url_destination = spec.agent_provider_access.base_url_candidate_names[0]
    url_destinations: list[str] = []
    if selected_base_url is not None and url_destination is not None:
        if supplied_url is not None or spec.inject_default_base_url:
            env[url_destination] = selected_base_url
        url_destinations.append(url_destination)
    return ResolvedModelConnection(
        provider=provider,
        model_id=model_id,
        api_key_candidate_names=key_names,
        base_url_candidate_names=url_names,
        api_key=api_key,
        candidate_base_url=selected_base_url,
        user_supplied_base_url=supplied_url,
        env=env,
        model_api_format=selected_format,
        api_key_source_name=key_source,
        base_url_source_name=url_source,
        api_key_destination_name=key_destination if api_key is not None else None,
        base_url_destination_names=url_destinations,
        can_configure_base_url=supports_overriding_base_url,
        inject_default_base_url=spec.inject_default_base_url,
    )


@dataclass
class AgentCapabilities:
    base_url: bool = False
    atif: bool = False
    resume: bool = False
    skills: bool = False
    mcp_servers: bool = False
    native_config: bool = False


class Cli:
    def __init__(self, flag: str, **_: Any) -> None:
        self.flag = flag


class InstalledAgentOptions:
    base_url: str | None = None
    version: str | None = None
    skip_install: bool = False
    prompt_template_path: str | None = None
    config: Any = None
    reasoning_effort: str | None = None
    disable_web_search: bool = False


class AgentContext:
    def __init__(self) -> None:
        self.n_input_tokens: int | None = None
        self.n_cache_tokens: int | None = None
        self.n_output_tokens: int | None = None
        self.cost_usd: float | None = None


class BaseEnvironment:
    pass


class BaseAgent:
    MODEL_CONNECTION: ModelConnectionSpec | None = None
    options_model: type[InstalledAgentOptions] | None = None
    capabilities = AgentCapabilities()

    def __init__(
        self,
        logs_dir: Path,
        model_name: str | None = None,
        logger: logging.Logger | None = None,
        mcp_servers: list[Any] | None = None,
        skills_dir: str | None = None,
        *,
        extra_env: dict[str, str] | None = None,
        base_url: str | None = None,
        model_api_key_name: str | None = None,
        model_api_format: ModelApiFormat | str | None = None,
        skip_model_parsing: bool = False,
        load_trajectory: str | Path | None = None,
        environment_logs_dir: PurePosixPath | None = None,
        **kwargs: Any,
    ) -> None:
        self.logs_dir = Path(logs_dir)
        self.environment_logs_dir = environment_logs_dir or PurePosixPath("/logs/agent")
        self.model_name = model_name
        self.skip_model_parsing = skip_model_parsing
        self.logger = logger or logging.getLogger(__name__)
        self.mcp_servers = mcp_servers or []
        self.skills_dir = skills_dir
        self.load_trajectory = Path(load_trajectory) if load_trajectory else None
        self._extra_env = dict(extra_env) if extra_env else {}
        self._base_url = base_url
        self._model_api_key_name = model_api_key_name
        self._model_api_format = (
            ModelApiFormat(model_api_format) if model_api_format is not None else None
        )
        self._model_connection_kwargs = dict(kwargs)
        if base_url is not None:
            kwargs["base_url"] = base_url
        self.options = type(self).parse_options(kwargs, self._extra_env)
        self._parsed_model_provider: str | None = None
        self._parsed_model_name: str | None = None
        if self.model_name:
            self._parsed_model_provider, self._parsed_model_name = self._parse_model_name(
                self.model_name
            )

    @classmethod
    def parse_options(
        cls, kwargs: dict[str, Any] | None = None, env: dict[str, str] | None = None
    ) -> InstalledAgentOptions | None:
        if cls.options_model is None:
            return None
        raw = dict(kwargs or {})
        options = cls.options_model()
        allowed = set(vars(InstalledAgentOptions)) | set(
            getattr(cls.options_model, "__annotations__", {})
        )
        for key, value in raw.items():
            if key not in allowed:
                raise ValueError(f"Unknown option '{key}'")
            setattr(options, key, value)
        return options

    @staticmethod
    def _parse_model_name_for_connection(
        model_name: str, *, skip_model_parsing: bool = False
    ) -> tuple[str | None, str]:
        return parse_model_name(model_name, skip_model_parsing=skip_model_parsing)

    def _parse_model_name(self, model_name: str) -> tuple[str | None, str]:
        return self._parse_model_name_for_connection(
            model_name, skip_model_parsing=self.skip_model_parsing
        )

    @classmethod
    def resolve_model_connection_config(
        cls,
        model_name: str | None,
        resolve_env: Callable[..., tuple[str, str] | None],
        **connection_kwargs: Any,
    ) -> ResolvedModelConnection:
        if cls.MODEL_CONNECTION is None:
            return ResolvedModelConnection()
        return resolve_model_connection(
            model_name,
            cls.MODEL_CONNECTION,
            resolve_env,
            supports_overriding_base_url=cls.capabilities.base_url,
            skip_model_parsing=connection_kwargs.get("skip_model_parsing", False),
            explicit_env=connection_kwargs.get("explicit_env"),
            base_url=connection_kwargs.get("base_url"),
            model_api_key_name=connection_kwargs.get("model_api_key_name"),
            model_api_format=connection_kwargs.get("model_api_format"),
            parsed_model=(
                cls._parse_model_name_for_connection(
                    model_name,
                    skip_model_parsing=connection_kwargs.get("skip_model_parsing", False),
                )
                if model_name
                else None
            ),
        )

    @classmethod
    def resolve_model_connection_for_execution(
        cls,
        model_name: str | None,
        resolve_env: Callable[..., tuple[str, str] | None],
        **options: Any,
    ) -> ResolvedModelConnection:
        connection = cls.resolve_model_connection_config(
            model_name, resolve_env, **options
        )
        spec = options.get("spec") or cls.MODEL_CONNECTION
        if (
            spec is None
            or not connection.can_configure_base_url
            or connection.user_supplied_base_url == ""
        ):
            return connection
        if connection.user_supplied_base_url is not None:
            return replace(connection, resolved_base_url=connection.candidate_base_url)
        if options.get("skip_model_parsing") or not model_name:
            return connection
        endpoint = spec.default_base_url(
            connection.provider,
            connection.model_api_format,
            skip_model_parsing=options.get("skip_model_parsing", False),
        )
        if not endpoint or (
            connection.candidate_base_url is None and not connection.api_key
        ):
            return connection
        if not connection.inject_default_base_url:
            if options.get("model_api_format") is not None:
                return connection
            return replace(connection, inferred_base_url=endpoint)
        selected_options = {**options, "base_url": endpoint}
        selected = cls.resolve_model_connection_config(
            model_name, resolve_env, **selected_options
        )
        if not selected.can_configure_base_url:
            return connection
        return replace(
            selected,
            resolved_base_url=selected.candidate_base_url,
            user_supplied_base_url=connection.user_supplied_base_url,
            base_url_source_name=connection.base_url_source_name,
        )

    @classmethod
    def check_model_credentials(
        cls,
        connection: ResolvedModelConnection,
        *,
        kwargs: dict[str, Any],
        env: dict[str, str],
        explicit_env: dict[str, str] | None = None,
    ) -> None:
        return None

    @property
    def model_connection(self) -> ResolvedModelConnection:
        if self.MODEL_CONNECTION is None:
            return ResolvedModelConnection()

        def resolve_connection_env(*names: str) -> tuple[str, str] | None:
            for source in (self._extra_env, os.environ):
                for name in names:
                    if name in source:
                        return name, source[name]
            return None

        return type(self).resolve_model_connection_for_execution(
            self.model_name,
            resolve_connection_env,
            skip_model_parsing=self.skip_model_parsing,
            explicit_env=self._extra_env,
            base_url=self._base_url,
            model_api_key_name=self._model_api_key_name,
            model_api_format=self._model_api_format,
            kwargs=self._model_connection_kwargs,
        )


def with_prompt_template(fn: Callable[..., Any]) -> Callable[..., Any]:
    @functools.wraps(fn)
    async def wrapper(self: Any, instruction: str, *args: Any, **kwargs: Any) -> Any:
        return await fn(self, self.render_instruction(instruction), *args, **kwargs)

    return wrapper


class BaseInstalledAgent(BaseAgent):
    SYSTEM_PACKAGES: dict[str, Any] = {}

    def __init__(
        self,
        logs_dir: Path,
        prompt_template_path: str | Path | None = None,
        version: str | None = None,
        extra_env: dict[str, str] | None = None,
        *,
        config: Path | str | dict[str, Any] | None = None,
        skip_install: bool = False,
        **kwargs: Any,
    ) -> None:
        super().__init__(
            logs_dir,
            extra_env=extra_env,
            version=version,
            prompt_template_path=prompt_template_path,
            config=config,
            skip_install=skip_install,
            **kwargs,
        )
        if self.options is not None:
            version = self.options.version
            prompt_template_path = self.options.prompt_template_path
            skip_install = self.options.skip_install
        self._version = version
        self._skip_install = skip_install
        self._prompt_template_path = (
            Path(prompt_template_path) if prompt_template_path else None
        )
        self._config = config

    def version(self) -> str | None:
        return self._version

    def get_version_command(self) -> str | None:
        return None

    def parse_version(self, stdout: str) -> str:
        return stdout.strip()

    def render_instruction(self, instruction: str) -> str:
        return instruction

    async def ensure_system_dependencies(
        self, environment: Any, dependencies: tuple[str, ...]
    ) -> None:
        environment.system_dependencies = tuple(dependencies)

    async def exec_as_agent(
        self,
        environment: Any,
        command: str,
        env: dict[str, str] | None = None,
        cwd: str | None = None,
        timeout_sec: int | None = None,
    ) -> Any:
        return await environment.exec(
            command=command,
            user=None,
            env=env,
            cwd=cwd,
            timeout_sec=timeout_sec,
        )

    async def exec_as_root(
        self,
        environment: Any,
        command: str,
        env: dict[str, str] | None = None,
        cwd: str | None = None,
        timeout_sec: int | None = None,
    ) -> Any:
        return await environment.exec(
            command=command,
            user="root",
            env=env,
            cwd=cwd,
            timeout_sec=timeout_sec,
        )


def install() -> None:
    """Register fallback Harbor modules in sys.modules."""
    modules = {
        "harbor": types.ModuleType("harbor"),
        "harbor.agents": types.ModuleType("harbor.agents"),
        "harbor.agents.agent_auth_resolution": types.ModuleType(
            "harbor.agents.agent_auth_resolution"
        ),
        "harbor.agents.capabilities": types.ModuleType("harbor.agents.capabilities"),
        "harbor.agents.installed": types.ModuleType("harbor.agents.installed"),
        "harbor.agents.installed.base": types.ModuleType(
            "harbor.agents.installed.base"
        ),
        "harbor.agents.options": types.ModuleType("harbor.agents.options"),
        "harbor.environments": types.ModuleType("harbor.environments"),
        "harbor.environments.base": types.ModuleType("harbor.environments.base"),
        "harbor.models": types.ModuleType("harbor.models"),
        "harbor.models.agent": types.ModuleType("harbor.models.agent"),
        "harbor.models.agent.context": types.ModuleType(
            "harbor.models.agent.context"
        ),
        "harbor.models.model_api_format": types.ModuleType(
            "harbor.models.model_api_format"
        ),
    }
    for name, module in modules.items():
        module.__path__ = []
        sys.modules[name] = module
    auth = modules["harbor.agents.agent_auth_resolution"]
    auth.ModelConnectionSpec = ModelConnectionSpec
    auth.ProviderAccess = ProviderAccess
    auth.ResolvedModelConnection = ResolvedModelConnection
    auth.parse_model_name = parse_model_name
    auth.require_model_api_key = require_model_api_key
    auth.resolve_model_connection = resolve_model_connection
    modules["harbor.agents.capabilities"].AgentCapabilities = AgentCapabilities
    installed_base = modules["harbor.agents.installed.base"]
    installed_base.BaseInstalledAgent = BaseInstalledAgent
    installed_base.with_prompt_template = with_prompt_template
    options = modules["harbor.agents.options"]
    options.Cli = Cli
    options.InstalledAgentOptions = InstalledAgentOptions
    modules["harbor.environments.base"].BaseEnvironment = BaseEnvironment
    modules["harbor.models.agent.context"].AgentContext = AgentContext
    modules["harbor.models.model_api_format"].ModelApiFormat = ModelApiFormat
    modules["harbor.models.model_api_format"].ApiFormatSource = StrEnum(
        "ApiFormatSource",
        {
            "CLI_FLAG_OVERRIDE": "cli_flag_override",
            "AGENT_CONFIGURATION": "agent_configuration",
            "AGENT_DEFAULT": "agent_default",
            "UNKNOWN": "unknown",
        },
    )
    modules["harbor.agents.agent_auth_resolution"].SKIP_MODEL_PARSING_PROVIDER = (
        SKIP_MODEL_PARSING_PROVIDER
    )
    modules["harbor.agents"].agent_auth_resolution = auth
    modules["harbor"].agents = modules["harbor.agents"]
