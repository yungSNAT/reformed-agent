// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Built-in skins share the same colour roles. Custom theme files keep their
//! own colour values and the usual status bar fallbacks.

use super::{StyleDef, Theme, ThemeColors, ThemeStyles};

const BLACK: &str = "#000000";
const PLATINUM: &str = "#E5E4E2";
const ONYX: &str = "#2A2727";
const MUTED: &str = "#A8A8B4";
const GOLD: &str = "#FFD32A";
const TYRIAN: &str = "#66023C";
const CRIMSON: &str = "#990024";
const NHS_BLUE: &str = "#005EB8";

fn text(foreground: &str, background: Option<&str>) -> StyleDef {
    StyleDef {
        fg: Some(foreground.into()),
        bg: background.map(String::from),
        bold: false,
        italic: false,
        underline: false,
    }
}

fn base(name: &str, canvas: &str, foreground: &str, muted: &str, accent: &str) -> Theme {
    Theme {
        name: name.into(),
        colors: ThemeColors {
            primary: canvas.into(),
            secondary: muted.into(),
            accent: accent.into(),
            background: canvas.into(),
            foreground: foreground.into(),
            error: foreground.into(),
            warning: accent.into(),
            success: foreground.into(),
            status_bar_bg: None,
            status_bar_text: None,
            status_bar_strong: None,
            status_bar_dim: None,
            status_bar_good: None,
            status_bar_warn: None,
            status_bar_bad: None,
            status_bar_critical: None,
        },
        styles: ThemeStyles {
            user_input: StyleDef {
                bold: true,
                ..text(foreground, None)
            },
            assistant_response: text(foreground, None),
            assistant_label_bg: None,
            system_message: StyleDef {
                italic: true,
                ..text(muted, None)
            },
            tool_call: text(foreground, None),
            tool_result: text(foreground, None),
            error: StyleDef {
                bold: true,
                ..text(PLATINUM, Some(CRIMSON))
            },
        },
    }
}

fn dark(name: &str, status: &str, reply: Option<&str>, tool: Option<&str>) -> Theme {
    let mut theme = base(name, BLACK, PLATINUM, MUTED, GOLD);
    theme.colors.status_bar_bg = Some(status.into());
    theme.styles.assistant_label_bg = reply.map(String::from);
    theme.styles.tool_call.bg = tool.map(String::from);
    theme
}

pub fn reformation_theme() -> Theme {
    dark("reformation", BLACK, Some(TYRIAN), Some(NHS_BLUE))
}

pub fn default_theme() -> Theme {
    dark("dark", ONYX, None, None)
}

pub fn ultra_neon_theme() -> Theme {
    dark("ultra-neon", TYRIAN, None, Some(NHS_BLUE))
}

pub fn ultra_sunburst_theme() -> Theme {
    dark("ultra-sunburst", BLACK, Some(CRIMSON), Some(NHS_BLUE))
}

pub fn ultra_cyberpunk_theme() -> Theme {
    dark("ultra-cyberpunk", TYRIAN, Some(CRIMSON), Some(NHS_BLUE))
}

pub fn ultra_32bit_theme() -> Theme {
    dark("ultra-32bit", BLACK, Some(TYRIAN), None)
}

pub fn ultra_64bit_theme() -> Theme {
    dark("ultra-64bit", ONYX, Some(TYRIAN), None)
}

pub fn ultra_amber_theme() -> Theme {
    dark("ultra-amber", BLACK, None, Some(NHS_BLUE))
}

pub fn ultra_ice_theme() -> Theme {
    dark("ultra-ice", ONYX, None, Some(NHS_BLUE))
}

pub fn ultra_hc_theme() -> Theme {
    dark("ultra-hc", BLACK, None, None)
}

pub fn neon_glow_theme() -> Theme {
    dark("neon-glow", ONYX, Some(TYRIAN), Some(NHS_BLUE))
}

pub fn hyper_ultra_hyper_saturated_theme() -> Theme {
    dark(
        "hyper-ultra-hyper-saturated",
        TYRIAN,
        Some(TYRIAN),
        Some(NHS_BLUE),
    )
}

pub fn bleeding_edges_theme() -> Theme {
    dark("bleeding-edges", BLACK, Some(CRIMSON), None)
}

pub fn ultra_laserwave_theme() -> Theme {
    dark("ultra-laserwave", TYRIAN, None, None)
}

pub fn ultra_voltage_theme() -> Theme {
    dark("ultra-voltage", ONYX, Some(CRIMSON), Some(NHS_BLUE))
}

pub fn light_theme() -> Theme {
    let mut theme = base("light", PLATINUM, BLACK, ONYX, TYRIAN);
    theme.colors.error = CRIMSON.into();
    theme.styles.user_input.fg = Some(TYRIAN.into());
    theme.styles.tool_call.fg = Some(NHS_BLUE.into());
    theme
}
