"""Resolve the Reformed Agent profile for standalone Google Workspace scripts."""

from __future__ import annotations

import os
from pathlib import Path

def get_hermes_home() -> Path:
    for key in ("HERMES_HOME", "REFORMED_AGENT_HOME"):
        val = os.environ.get(key, "").strip()
        if val:
            return Path(os.path.expandvars(val)).expanduser()
    root = Path.home()
    default = root / ".reformed-agent"
    if default.resolve().is_relative_to((root / ".hermes").resolve()):
        raise RuntimeError("The default points into the upstream Hermes profile. Select a profile with HERMES_HOME.")
    return default


def display_hermes_home() -> str:
    home = get_hermes_home()
    try:
        return "~/" + home.relative_to(Path.home()).as_posix()
    except ValueError:
        return str(home)
