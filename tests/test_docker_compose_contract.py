# SPDX-License-Identifier: MIT
# See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

"""Contracts for the Reformed Agent Compose services."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parent.parent
COMPOSE = REPO_ROOT / "docker-compose.yml"


def test_compose_uses_the_canonical_image_and_profile_volume() -> None:
    text = COMPOSE.read_text()

    assert "image: reformed-agent" in text
    assert "container_name: reformed-agent" in text
    assert 'source: "${HERMES_HOME:-${REFORMED_AGENT_HOME:-${HERMES_AGENT_ULTRA_HOME:-~/.reformed-agent}}}"' in text
    assert "target: /data" in text
    assert "HERMES_UID=${HERMES_UID:-10000}" in text
    assert "HERMES_GID=${HERMES_GID:-10000}" in text


def test_compose_mounts_the_selected_profile_once(tmp_path: Path) -> None:
    docker = shutil.which("docker")
    if docker is None or subprocess.run(
        [docker, "compose", "version"], capture_output=True, check=False, timeout=15
    ).returncode:
        pytest.skip("Docker Compose is unavailable")
    env = {**os.environ, "HOME": str(tmp_path), "USERPROFILE": str(tmp_path), "DOCKER_CONFIG": str(tmp_path)}
    env.pop("REFORMED_AGENT_HOME", None)
    env.pop("HERMES_HOME", None)
    env.pop("HERMES_AGENT_ULTRA_HOME", None)
    variables = tmp_path / "compose-vars"
    variables.touch()
    for key, path in [(None, tmp_path / ".reformed-agent"),
                      ("REFORMED_AGENT_HOME", tmp_path / "selected"),
                      ("HERMES_HOME", tmp_path / "existing profile")]:
        if key:
            env[key] = str(path)
        command = [docker, "compose", "--env-file", str(variables), "-f", str(COMPOSE), "config", "--format", "json"]
        result = subprocess.run(command, env=env, check=True, capture_output=True, text=True, timeout=30)
        services = json.loads(result.stdout)["services"]
        assert set(services) == {"gateway"}
        volume, = services["gateway"]["volumes"]
        assert Path(volume["source"]).resolve() == path.resolve()
        assert volume["target"] == "/data"
        assert not volume.get("bind", {}).get("create_host_path", False)


def test_compose_limits_what_the_container_can_do() -> None:
    settings = [line for line in COMPOSE.read_text().splitlines() if not line.lstrip().startswith("#")]
    text = "\n".join(settings)
    hardening = """    cap_drop:
      - ALL
    cap_add:
      - CHOWN
      - DAC_OVERRIDE
      - FOWNER
      - KILL
      - SETGID
      - SETUID
    security_opt:
      - no-new-privileges:true
"""

    assert hardening in text
    for setting in ("network_mode:", "privileged:", "pid:", "user:", "entrypoint:"):
        assert setting not in text
    guide = (REPO_ROOT / "website/docs/user-guide/docker.md").read_text(encoding="utf-8")
    shared = "".join(line[2:] for line in hardening.splitlines(keepends=True))
    assert "x-hardening: &hardening\n" + shared in guide
    assert guide.count("    <<: *hardening\n") == 2
    assert guide.count("    network_mode: host\n") == 1


def test_guides_match_the_gateway_network_and_profile() -> None:
    compose = COMPOSE.read_text()
    guide = (REPO_ROOT / "website/docs/user-guide/docker.md").read_text(encoding="utf-8")
    teams = (REPO_ROOT / "website/docs/user-guide/messaging/teams.md").read_text(encoding="utf-8")

    for heading in ("## Running the dashboard", "### A server on the host with Compose"):
        assert f"\n{heading}\n" in guide
        assert f'"{heading.lstrip("# ")}"' in compose
    assert '         - "host.docker.internal:host-gateway"\n' in guide
    assert "\n### Compose no longer uses the host network\n" in guide
    assert "\n### `HERMES_UID=0` is refused\n" in guide
    assert "`~/.reformed-agent/.env` unless you set `HERMES_HOME`" in teams
    assert "~/.hermes/" not in teams
    assert "docker logs -f reformed-agent" in teams


def test_egress_guide_leaves_the_proxy_as_the_only_way_out() -> None:
    guide = (REPO_ROOT / "docs/security/network-egress-isolation.md").read_text(encoding="utf-8")

    assert guide.count("  gateway:\n") == 1
    assert "  gateway:\n    networks:\n      - internal\n    environment:\n" in guide
    assert "    networks:\n      - internal\n      - egress\n    volumes:\n      - ./config/squid-allowlist.conf:" in guide
    assert "curl -" not in guide


def test_compose_runs_the_gateway_with_the_api_server_off_by_default() -> None:
    text = COMPOSE.read_text()

    assert "  dashboard:" not in text
    assert text.count("    command:") == 1
    assert 'command: ["reformed", "gateway", "run"]' in text
    assert "off until platforms.api_server in the mounted config.yaml" in text
    assert "platforms.api_server.auth_token in the mounted config.yaml" in text
    assert "A network bind requires a token of 32 to 512 bytes" in text
    assert "API_SERVER_ENABLED" not in text
    assert "API_SERVER_HOST=" not in text
    assert "API_SERVER_KEY=" not in text
