# SPDX-License-Identifier: MIT
# See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

"""Local self-check for the Reformed Agent Harbor adapter.

Runs against the real Harbor classes when Harbor is importable, and against the
bundled fallback classes otherwise. It exercises installation, version parsing,
model routing, configuration generation, run command construction and usage
reporting without contacting a model provider.
"""

from __future__ import annotations

import asyncio
import json
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

_adapter = None
_ModelApiFormat = None
_AgentContext = None


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def _load_harbor() -> str:
    try:
        import harbor.agents.agent_auth_resolution  # noqa: F401
        import harbor.agents.installed.base  # noqa: F401
        import harbor.agents.options  # noqa: F401
        import harbor.models.agent.context  # noqa: F401
        import harbor.models.model_api_format  # noqa: F401
        import reformed_agent

        mode = "real"
    except Exception:
        for name in list(sys.modules):
            if name == "harbor" or name.startswith("harbor.") or name == "reformed_agent":
                sys.modules.pop(name, None)
        import harbor_fallback

        harbor_fallback.install()
        import reformed_agent

        mode = "fallback"
    global _adapter, _ModelApiFormat, _AgentContext
    _adapter = reformed_agent
    _ModelApiFormat = sys.modules["harbor.models.model_api_format"].ModelApiFormat
    _AgentContext = sys.modules["harbor.models.agent.context"].AgentContext
    return mode


@dataclass
class ExecResult:
    return_code: int = 0
    stdout: str = ""
    stderr: str = ""


class FakeEnvironment:
    def __init__(self) -> None:
        self.calls: list[dict[str, Any]] = []
        self.system_dependencies: tuple[str, ...] = ()

    async def exec(
        self,
        command: str,
        user: str | int | None = None,
        env: dict[str, str] | None = None,
        cwd: str | None = None,
        timeout_sec: int | None = None,
    ) -> ExecResult:
        self.calls.append(
            {
                "command": command,
                "user": user,
                "env": dict(env or {}),
                "cwd": cwd,
                "timeout_sec": timeout_sec,
            }
        )
        if "for manager in apt-get" in command:
            return ExecResult(0, "apt-get", "")
        return ExecResult(0, "", "")


def _new_agent(
    logs_dir: Path,
    model_name: str = "openai/gpt-4o",
    extra_env: dict[str, str] | None = None,
    **kwargs: Any,
) -> Any:
    return _adapter.ReformedAgent(
        logs_dir=logs_dir,
        model_name=model_name,
        extra_env=extra_env or {},
        **kwargs,
    )


def _resolve_env(env: dict[str, str]) -> Any:
    def resolve(*names: str) -> tuple[str, str] | None:
        for name in names:
            if name in env:
                return name, env[name]
        return None

    return resolve


def _resolve_connection(
    model_name: str, env: dict[str, str], **kwargs: Any
) -> Any:
    return _adapter.ReformedAgent.resolve_model_connection_for_execution(
        model_name, _resolve_env(env), **kwargs
    )


def _expect_value_error(callable_obj: Any, needle: str) -> None:
    try:
        callable_obj()
    except ValueError as exc:
        check(needle in str(exc), f"unexpected error message: {exc}")
        return
    raise AssertionError(f"expected ValueError containing {needle!r}")


def test_metadata_and_version(tmp: Path) -> None:
    ReformedAgent = _adapter.ReformedAgent
    check(ReformedAgent.name() == "reformed-agent", "agent name")
    check(ReformedAgent.capabilities.base_url is True, "base_url capability")
    agent = _new_agent(tmp / "logs", extra_env={"REFORMED_AGENT_API_KEY": "sk-test"})
    version_command = agent.get_version_command() or ""
    check("reformed --version" in version_command, "version command")
    check(agent.parse_version("Reformed Agent 1.2.3\n") == "1.2.3", "version parse")
    check(agent.parse_version("1.2.3") == "1.2.3", "plain version parse")


async def test_install(tmp: Path) -> None:
    ReformedAgent = _adapter.ReformedAgent
    environment = FakeEnvironment()
    agent = _new_agent(tmp / "logs", extra_env={"REFORMED_AGENT_API_KEY": "sk-test"})
    await agent.install(environment)
    install_calls = [
        call for call in environment.calls if "curl -fsSL" in call["command"]
    ]
    check(len(install_calls) == 1, f"expected one install call: {environment.calls}")
    install = install_calls[0]
    command = install["command"]
    check(
        "https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/scripts/install.sh"
        in command,
        "install script URL",
    )
    check("--skip-setup" in command, "install skips setup")
    check('--dir "$HOME/.local/bin"' in command, "install directory")
    check(
        '--dir "$HOME/.local/bin" --version' not in command,
        "unpinned install has no version flag",
    )
    check("reformed --version" in command, "install verifies version")
    check(
        install["env"].get("HERMES_HOME") == "/tmp/reformed-agent",
        "install home",
    )
    deps = environment.system_dependencies
    if deps:
        for dep in ("curl", "bash", "ca_certificates", "coreutils", "tar", "xz"):
            check(dep in deps, f"missing system dependency {dep}")
    else:
        check(
            any("command -v stdbuf" in call["command"] for call in environment.calls),
            "real Harbor dependency checks include coreutils",
        )

    pinned_env = FakeEnvironment()
    pinned = ReformedAgent(
        logs_dir=tmp / "logs",
        model_name="openai/gpt-4o",
        version="1.2.3",
        extra_env={"REFORMED_AGENT_API_KEY": "sk-test"},
    )
    await pinned.install(pinned_env)
    pinned_command = next(
        call["command"] for call in pinned_env.calls if "curl -fsSL" in call["command"]
    )
    check(
        '--dir "$HOME/.local/bin" --version 1.2.3' in pinned_command,
        "pinned install version flag",
    )


def test_auth_routing() -> None:
    ReformedAgent = _adapter.ReformedAgent
    chat = _resolve_connection("openai/gpt-4o", {"REFORMED_AGENT_API_KEY": "sk-test"})
    check(chat.provider == "openai", "chat provider")
    check(chat.model_id == "gpt-4o", "chat model id")
    check(
        chat.model_api_format == _ModelApiFormat.OPENAI_CHAT_COMPLETIONS,
        "chat api format",
    )
    check(chat.execution_base_url == "https://api.openai.com/v1", "chat endpoint")
    check(chat.env.get("REFORMED_AGENT_API_KEY") == "sk-test", "chat key destination")
    check("OPENAI_BASE_URL" not in chat.env, "no base URL env injection")

    anth = _resolve_connection(
        "anthropic/claude-sonnet-4", {"ANTHROPIC_API_KEY": "sk-ant"}
    )
    check(
        anth.model_api_format == _ModelApiFormat.ANTHROPIC_MESSAGES,
        "anthropic format",
    )
    check(anth.execution_base_url == "https://api.anthropic.com", "anthropic endpoint")
    check(anth.env.get("REFORMED_AGENT_API_KEY") == "sk-ant", "anthropic key destination")

    resp = _resolve_connection(
        "openai-responses/gpt-5", {"OPENAI_API_KEY": "sk-oai"}
    )
    check(resp.model_api_format == _ModelApiFormat.OPENAI_RESPONSES, "responses format")
    check(resp.execution_base_url == "https://api.openai.com/v1", "responses endpoint")

    custom = _resolve_connection(
        "openai/gpt-4o",
        {"OPENAI_API_KEY": "sk-oai", "OPENAI_BASE_URL": "http://127.0.0.1:9000/v1"},
        model_api_format="openai_responses",
    )
    check(custom.model_api_format == _ModelApiFormat.OPENAI_RESPONSES, "override format")
    check(custom.execution_base_url == "http://127.0.0.1:9000/v1", "override endpoint")

    acme = _resolve_connection(
        "acme/model-x",
        {
            "REFORMED_AGENT_API_KEY": "sk-custom",
            "REFORMED_AGENT_BASE_URL": "http://127.0.0.1:8080/v1",
        },
    )
    check(acme.provider == "acme", "custom provider")
    check(acme.execution_base_url == "http://127.0.0.1:8080/v1", "custom endpoint")
    _expect_value_error(
        lambda: _resolve_connection("acme/model-x", {"REFORMED_AGENT_API_KEY": "sk"}),
        "no default endpoint",
    )
    _expect_value_error(
        lambda: _resolve_connection(
            "openai/gpt-4o",
            {"OPENAI_API_KEY": "sk"},
            model_api_format="anthropic_messages",
        ),
        "requires --base-url",
    )

    gem = _resolve_connection("gemini/gemini-2.5-pro", {"GEMINI_API_KEY": "sk-g"})
    check(
        gem.execution_base_url
        == "https://generativelanguage.googleapis.com/v1beta/openai",
        "gemini endpoint",
    )
    deepseek = _resolve_connection(
        "deepseek/deepseek-chat", {"DEEPSEEK_API_KEY": "sk-d"}
    )
    check(deepseek.execution_base_url == "https://api.deepseek.com/v1", "deepseek endpoint")
    minimax = _resolve_connection("minimax/minimax-m1", {"MINIMAX_API_KEY": "sk-m"})
    check(
        minimax.model_api_format == _ModelApiFormat.ANTHROPIC_MESSAGES,
        "minimax format",
    )
    check(
        minimax.execution_base_url == "https://api.minimax.io/anthropic",
        "minimax endpoint",
    )
    openrouter = _resolve_connection(
        "openrouter/meta/llama-3", {"OPENROUTER_API_KEY": "sk-o"}
    )
    check(openrouter.model_id == "meta/llama-3", "openrouter model id")
    check(
        openrouter.execution_base_url == "https://openrouter.ai/api/v1",
        "openrouter endpoint",
    )
    codex = _resolve_connection(
        "openai-codex/gpt-5", {"REFORMED_AGENT_API_KEY": "sk-c"}
    )
    check(codex.model_api_format == _ModelApiFormat.OPENAI_RESPONSES, "codex format")
    check(
        codex.execution_base_url == "https://chatgpt.com/backend-api/codex",
        "codex endpoint",
    )

    keyless = _resolve_connection(
        "openai/gpt-4o",
        {
            "REFORMED_AGENT_API_KEY": "",
            "REFORMED_AGENT_BASE_URL": "http://127.0.0.1:1234/v1",
        },
    )
    check(keyless.api_key == "", "empty key selected")
    ReformedAgent.check_model_credentials(
        keyless, kwargs={}, env={"REFORMED_AGENT_API_KEY": ""}
    )
    missing = _resolve_connection(
        "openai/gpt-4o", {"REFORMED_AGENT_BASE_URL": "http://127.0.0.1:1234/v1"}
    )
    check(missing.api_key is None, "missing key")
    _expect_value_error(
        lambda: ReformedAgent.check_model_credentials(missing, kwargs={}, env={}),
        "API key",
    )


async def test_run_and_config(tmp: Path) -> None:
    logs = tmp / "logs"
    logs.mkdir(parents=True, exist_ok=True)
    secret = "sk-secret-test-key"
    environment = FakeEnvironment()
    agent = _new_agent(
        logs,
        extra_env={
            "REFORMED_AGENT_API_KEY": secret,
            "OPENAI_BASE_URL": "http://127.0.0.1:8080/v1",
        },
    )
    instruction = 'Fix "bug"\nand run tests'
    await agent.run(instruction, environment, _AgentContext())
    check(len(environment.calls) == 2, f"expected two calls: {environment.calls}")
    write_call, run_call = environment.calls
    write_command = write_call["command"]
    run_command = run_call["command"]
    check("cat > /tmp/reformed-agent/config.yaml" in write_command, "config path")
    check('model: "openai:gpt-4o"' in write_command, "config model")
    check('api_mode: "chat_completions"' in write_command, "config api mode")
    check(
        'base_url: "http://127.0.0.1:8080/v1"' in write_command, "config base URL"
    )
    check('api_key_env: "REFORMED_AGENT_API_KEY"' in write_command, "config key env")
    check("discover_models: false" in write_command, "config discovery off")
    check('      - "gpt-4o"' in write_command, "config model list")
    check(secret not in write_command, "secret must not appear in config")
    check("    api_key:" not in write_command, "config must not inline api_key")
    check(
        'reformed --oneshot="$REFORMED_AGENT_INSTRUCTION"' in run_command,
        "run command instruction env",
    )
    check('--model="$REFORMED_AGENT_MODEL"' in run_command, "run command model env")
    check("--output-format=ndjson" in run_command, "run command output format")
    check("unset HERMES_QUERY_DISABLE_TOOLS" in run_command, "tools enabled")
    check(
        "2>&1 </dev/null | stdbuf -oL tee /logs/agent/reformed-agent.ndjson"
        in run_command,
        "run command log tee",
    )
    check(secret not in run_command, "secret must not appear in run command")
    check("--max-turns" not in run_command, "unlimited turns by default")
    run_env = run_call["env"]
    check(run_env.get("REFORMED_AGENT_API_KEY") == secret, "run env api key")
    check(run_env.get("REFORMED_AGENT_INSTRUCTION") == instruction, "run env instruction")
    check(run_env.get("REFORMED_AGENT_MODEL") == "openai:gpt-4o", "run env model")
    check(run_env.get("HERMES_HOME") == "/tmp/reformed-agent", "run env home")
    check(run_env.get("HERMES_YOLO_MODE") == "1", "run env yolo")
    check(run_env.get("HERMES_INTERACTIVE") == "1", "run env interactive")
    check(run_env.get("HERMES_SKIP_MEMORY") == "1", "run env memory")
    check(run_env.get("TERMINAL_ENV") == "local", "run env terminal")
    check(run_env.get("HERMES_MAX_TURNS_UNLIMITED") == "1", "run env unlimited turns")

    limited_env = FakeEnvironment()
    limited = _new_agent(
        logs,
        extra_env={
            "REFORMED_AGENT_API_KEY": secret,
            "OPENAI_BASE_URL": "http://127.0.0.1:8080/v1",
        },
        max_turns=7,
    )
    await limited.run("hello", limited_env, _AgentContext())
    limited_run = limited_env.calls[1]
    check(" --max-turns=7" in limited_run["command"], "run command max turns")
    check(
        "HERMES_MAX_TURNS_UNLIMITED" not in limited_run["env"],
        "limited turns disables unlimited flag",
    )


async def test_route_configs(tmp: Path) -> None:
    logs = tmp / "routes"
    logs.mkdir(parents=True, exist_ok=True)
    anth_env = FakeEnvironment()
    anth = _new_agent(
        logs,
        model_name="anthropic/claude-sonnet-4",
        extra_env={"ANTHROPIC_API_KEY": "sk-ant"},
    )
    await anth.run("hello", anth_env, _AgentContext())
    anth_config = anth_env.calls[0]["command"]
    check('model: "anthropic:claude-sonnet-4"' in anth_config, "anthropic route")
    check('api_mode: "anthropic_messages"' in anth_config, "anthropic api mode")
    check('base_url: "https://api.anthropic.com"' in anth_config, "anthropic base URL")
    check("  anthropic:" in anth_config, "anthropic provider key")

    resp_env = FakeEnvironment()
    resp = _new_agent(
        logs,
        model_name="openai-responses/gpt-5",
        extra_env={"OPENAI_API_KEY": "sk-oai"},
    )
    await resp.run("hello", resp_env, _AgentContext())
    resp_config = resp_env.calls[0]["command"]
    check('model: "openai-codex:gpt-5"' in resp_config, "responses route")
    check('api_mode: "codex_responses"' in resp_config, "responses api mode")
    check("  openai-codex:" in resp_config, "responses provider key")
    check('base_url: "https://api.openai.com/v1"' in resp_config, "responses base URL")

    acme_env = FakeEnvironment()
    acme = _new_agent(
        logs,
        model_name="acme/model-x",
        extra_env={
            "REFORMED_AGENT_API_KEY": "sk-acme",
            "REFORMED_AGENT_BASE_URL": "http://127.0.0.1:9999/v1",
        },
    )
    await acme.run("hello", acme_env, _AgentContext())
    acme_config = acme_env.calls[0]["command"]
    check('model: "openai:model-x"' in acme_config, "custom route")
    check('api_mode: "chat_completions"' in acme_config, "custom api mode")
    check(
        'base_url: "http://127.0.0.1:9999/v1"' in acme_config, "custom base URL"
    )


def test_metrics(tmp: Path) -> None:
    logs = tmp / "metrics"
    logs.mkdir(parents=True, exist_ok=True)
    log_path = logs / "reformed-agent.ndjson"
    log_path.write_text(
        "not json\n"
        '{"type":"tool_start"}\n'
        '{"type":"result","usage":{"prompt_tokens":120,"completion_tokens":30,'
        '"cache_read_tokens":20,"estimated_cost":0.0123},"session_cost_usd":0.0123}\n',
        encoding="utf-8",
    )
    agent = _new_agent(logs, extra_env={"REFORMED_AGENT_API_KEY": "sk"})
    context = _AgentContext()
    agent.populate_context_post_run(context)
    check(context.n_input_tokens == 120, "prompt tokens")
    check(context.n_output_tokens == 30, "completion tokens")
    check(context.n_cache_tokens == 20, "cache tokens")
    check(abs(context.cost_usd - 0.0123) < 1e-9, "estimated cost")

    log_path.write_text(
        json.dumps(
            {
                "type": "result",
                "usage": {"prompt_tokens": 1, "completion_tokens": 2},
                "session_cost_usd": 0.5,
            }
        )
        + "\n"
        + json.dumps(
            {
                "type": "result",
                "usage": {"prompt_tokens": 5, "completion_tokens": 6, "cache_read_tokens": 7},
                "session_cost_usd": 0.045,
            }
        )
        + "\n",
        encoding="utf-8",
    )
    last_context = _AgentContext()
    agent.populate_context_post_run(last_context)
    check(last_context.n_input_tokens == 5, "last result prompt tokens")
    check(last_context.n_output_tokens == 6, "last result completion tokens")
    check(last_context.n_cache_tokens == 7, "last result cache tokens")
    check(abs(last_context.cost_usd - 0.045) < 1e-9, "session cost fallback")

    log_path.write_text(
        '{"type":"result","usage":{"prompt_tokens":-1,"completion_tokens":true,'
        '"estimated_cost":"bad"},"session_cost_usd":-2}\n',
        encoding="utf-8",
    )
    invalid_context = _AgentContext()
    agent.populate_context_post_run(invalid_context)
    check(invalid_context.n_input_tokens is None, "negative tokens ignored")
    check(invalid_context.n_output_tokens is None, "boolean tokens ignored")
    check(invalid_context.cost_usd is None, "invalid cost ignored")

    missing_agent = _new_agent(
        tmp / "empty", extra_env={"REFORMED_AGENT_API_KEY": "sk"}
    )
    missing_context = _AgentContext()
    missing_agent.populate_context_post_run(missing_context)
    check(missing_context.n_input_tokens is None, "missing log leaves metrics unset")
    check(missing_context.cost_usd is None, "missing log leaves cost unset")


def main() -> None:
    mode = _load_harbor()
    with tempfile.TemporaryDirectory(prefix="reformed-agent-harbor-check-") as raw:
        tmp = Path(raw)
        test_metadata_and_version(tmp)
        test_auth_routing()
        test_metrics(tmp)
        asyncio.run(test_install(tmp))
        asyncio.run(test_run_and_config(tmp))
        asyncio.run(test_route_configs(tmp))
    print(f"harbor adapter self-check passed ({mode} Harbor API)")


if __name__ == "__main__":
    main()
