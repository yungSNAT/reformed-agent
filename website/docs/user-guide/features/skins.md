---
sidebar_position: 10
title: "Skins & Themes"
description: "Choose 1 of the 16 built-in terminal skins"
---

# Skins & Themes

A skin sets the colours of the terminal interface: the canvas, text, status bar, reply and tool labels, menus and setup pickers. [Personality](personality.md) sets the agent's tone and is a separate choice.

The default skin is `reformation`.

## Change the skin

```bash
/skin                # choose from a list
/skin ultra-amber    # switch by name
```

`/skins` is an alias for `/skin`. A switch applies at once and lasts for the session.

To start every session with a skin, set `HERMES_THEME` in your shell profile:

```bash
export HERMES_THEME=light
```

An unknown name in `HERMES_THEME` gives you the default skin.

## Built-in skins

| Skin | Description |
|------|-------------|
| `reformation` | Reformation on pure black |
| `ultra-sunburst` | Gold accents and crimson replies |
| `ultra-cyberpunk` | Purple status bar and crimson replies |
| `ultra-32bit` | Black with purple replies and plain tool labels |
| `ultra-64bit` | Neutral status bar and purple replies |
| `ultra-neon` | Black with a purple status bar and blue tool labels |
| `neon-glow` | Neutral status bar with purple replies and blue tool labels |
| `hyper-ultra-hyper-saturated` | Purple status bar and reply labels |
| `bleeding-edges` | Crimson replies on black |
| `ultra-laserwave` | Purple status bar and plain labels |
| `ultra-voltage` | Neutral status bar and crimson replies |
| `ultra-amber` | Black with gold accents and plain replies |
| `ultra-ice` | Neutral status bar and blue tool labels |
| `ultra-hc` | High contrast on black |
| `dark` | Dark with a neutral status bar |
| `light` | Light with a platinum canvas |

Use `light` for a light canvas. The other skins have a black canvas.

If `NO_COLOR` is set, the terminal shows no skin colours. A `▶` or `❯` still marks the selected row in menus and pickers.

## What skins do not cover

- The terminal does not read `display.skin` in `config.yaml` or skin files in `~/.hermes/skins/`. You cannot add your own skin.
- The [TypeScript TUI](../tui.md#light-terminal-detection) has its own dark and light colours.
- The web dashboard has its own [themes](web-dashboard.md#themes--plugins).
