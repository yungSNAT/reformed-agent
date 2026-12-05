"""Hermes home resolution for the Google Meet plugin.

This plugin can be imported in Reformed Agent where the upstream
Python ``hermes_constants`` module is intentionally not vendored.
"""

from __future__ import annotations

import os
from pathlib import Path


def get_hermes_home() -> Path:
    """Return the active Hermes home directory."""
    for key in ("HERMES_HOME", "REFORMED_AGENT_HOME"):
        override = os.environ.get(key, "").strip()
        if override:
            return Path(os.path.expandvars(override)).expanduser()
    root = Path.home()
    default = root / ".reformed-agent"
    if default.resolve().is_relative_to((root / ".hermes").resolve()):
        raise RuntimeError("The default points into the upstream Hermes profile. Select a profile with HERMES_HOME.")
    return default
