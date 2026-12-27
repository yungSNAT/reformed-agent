---
sidebar_position: 10
title: "Skins & Themes"
description: "Choose one of the built-in terminal skins or add your own"
---

# Skins & Themes

A skin sets the colours of the terminal interface: the canvas, text, status bar, reply and tool labels, menus and setup pickers. [Personality](personality.md) sets the agent's tone and is a separate choice.

The default skin is `reformation`.

## Change the skin

```bash
/skin                # choose from a list
/skin ultra-amber    # switch by name
```

`/skins` is an alias for `/skin`, and the list includes custom skins from your Hermes home. A switch applies at once and lasts for the session.

To start every session with a skin, set `display.skin` in `config.yaml`:

```yaml
display:
  skin: light
```

Or set `HERMES_THEME` in your shell profile:

```bash
export HERMES_THEME=light
```

`HERMES_THEME` overrides `display.skin`; when neither is set the default skin is used. An unknown or invalid name in either place gives you the default skin.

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

## Custom skins

Add a file named `<name>.json` under `skins/` in your Hermes home (by default
`~/.reformed-agent/skins/`). The name may use lower-case letters, digits, `_`
and `-`, up to 64 characters. Names used by a built-in skin cannot be
overridden. Select the skin with `/skin <name>`, `HERMES_THEME=<name>` or
`display.skin: <name>` in `config.yaml`.

Names that collide with a subcommand (`list`, `status`, `show`, `set`) are
selected with `/skin set <name>`: use `/skin set set` for a skin named `set`.

The file uses the same fields as the terminal theme model. It needs a top-level
`name` string plus `colors` and `styles`. `colors` needs `primary`, `secondary`,
`accent`, `background`, `foreground`, `error`, `warning` and `success`;
`status_bar_bg`, `status_bar_text`, `status_bar_strong`, `status_bar_dim`,
`status_bar_good`, `status_bar_warn`, `status_bar_bad` and `status_bar_critical`
are optional and fall back to those roles. `styles` needs `user_input`,
`assistant_response`, `system_message`, `tool_call`, `tool_result` and `error`;
`assistant_label_bg` is optional. Each style takes `fg`, `bg`, `bold`, `italic`
and `underline`. Colours may be hex (`#rrggbb`), a basic colour name or a quoted
ANSI index (for example `"7"`).

```json
{
  "name": "catppuccin",
  "colors": {
    "primary": "#313244",
    "secondary": "#585b70",
    "accent": "#89b4fa",
    "background": "#1e1e2e",
    "foreground": "#cdd6f4",
    "error": "#f38ba8",
    "warning": "#f9e2af",
    "success": "#a6e3a1"
  },
  "styles": {
    "user_input": { "fg": "#89b4fa", "bg": null, "bold": true, "italic": false, "underline": false },
    "assistant_response": { "fg": "#cdd6f4", "bg": null, "bold": false, "italic": false, "underline": false },
    "system_message": { "fg": "#bac2de", "bg": null, "bold": false, "italic": true, "underline": false },
    "tool_call": { "fg": "#f9e2af", "bg": null, "bold": false, "italic": false, "underline": false },
    "tool_result": { "fg": "#a6e3a1", "bg": null, "bold": false, "italic": false, "underline": false },
    "error": { "fg": "#f38ba8", "bg": null, "bold": true, "italic": false, "underline": false }
  }
}
```

A file that does not parse as a skin, or that has a colour the terminal does not
know, is not listed. If `display.skin` or `HERMES_THEME` selects one, the chat
opens with the default skin and says why. `/skin <name>` gives the reason too. A
custom skin is responsible for its own colour contrast.

## What skins do not cover

- Skins from upstream Hermes in `~/.hermes/skins/*.yaml` use a different schema
  and are not read; custom skins are JSON files under `skins/` in the active
  Hermes home.
- The [TypeScript TUI](../tui.md#light-terminal-detection) has its own dark and light colours.
- The web dashboard has its own [themes](web-dashboard.md#themes--plugins).
