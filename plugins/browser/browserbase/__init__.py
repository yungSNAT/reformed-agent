# SPDX-License-Identifier: MIT
# See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

"""Browserbase cloud browser plugin — bundled, auto-loaded.

Mirrors the ``plugins/web/<vendor>/`` and ``plugins/image_gen/openai/``
layout: ``provider.py`` holds the provider class; ``__init__.py::register``
instantiates and registers it via the plugin context.
"""

from __future__ import annotations

from plugins.browser.browserbase.provider import BrowserbaseBrowserProvider


def register(ctx) -> None:
    """Register the Browserbase provider with the plugin context."""
    ctx.register_browser_provider(BrowserbaseBrowserProvider())
