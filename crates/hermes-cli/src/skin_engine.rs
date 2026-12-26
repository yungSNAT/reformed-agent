// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use crate::theme::Theme;

pub const DEFAULT_SKIN: &str = "reformation";

pub const BUILTIN_SKINS: &[(&str, &str)] = &[
    (DEFAULT_SKIN, "Reformation on pure black"),
    ("ultra-sunburst", "Gold accents and crimson replies"),
    ("ultra-cyberpunk", "Purple status bar and crimson replies"),
    (
        "ultra-32bit",
        "Black with purple replies and plain tool labels",
    ),
    ("ultra-64bit", "Neutral status bar and purple replies"),
    (
        "ultra-neon",
        "Black with a purple status bar and blue tool labels",
    ),
    (
        "neon-glow",
        "Neutral status bar with purple replies and blue tool labels",
    ),
    (
        "hyper-ultra-hyper-saturated",
        "Purple status bar and reply labels",
    ),
    ("bleeding-edges", "Crimson replies on black"),
    ("ultra-laserwave", "Purple status bar and plain labels"),
    ("ultra-voltage", "Neutral status bar and crimson replies"),
    ("ultra-amber", "Black with gold accents and plain replies"),
    ("ultra-ice", "Neutral status bar and blue tool labels"),
    ("ultra-hc", "High contrast on black"),
    ("dark", "Dark with a neutral status bar"),
    ("light", "Light with a platinum canvas"),
];

pub fn canonical_skin_name(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        DEFAULT_SKIN => Some(DEFAULT_SKIN),
        "ultra-sunburst" | "sunburst" | "desert-neon" => Some("ultra-sunburst"),
        "ultra-cyberpunk" | "cyberpunk" | "cyber" | "night-city" => Some("ultra-cyberpunk"),
        "ultra-32bit" | "32-bit" | "32bit" | "bit32" | "retro32" => Some("ultra-32bit"),
        "ultra-64bit" | "64-bit" | "64bit" | "bit64" | "chrome64" => Some("ultra-64bit"),
        "ultra" | "ultra-neon" | "neon" => Some("ultra-neon"),
        "neon-glow" | "glow" => Some("neon-glow"),
        "hyper-ultra-hyper-saturated" | "hyper-saturated" | "hypersat" => {
            Some("hyper-ultra-hyper-saturated")
        }
        "bleeding-edges" | "bleeding-edge" | "edge" => Some("bleeding-edges"),
        "ultra-laserwave" | "laserwave" => Some("ultra-laserwave"),
        "ultra-voltage" | "voltage" => Some("ultra-voltage"),
        "ultra-amber" | "amber" => Some("ultra-amber"),
        "ultra-ice" | "ice" => Some("ultra-ice"),
        "ultra-hc" | "hc" | "high-contrast" => Some("ultra-hc"),
        "light" => Some("light"),
        "dark" => Some("dark"),
        _ => None,
    }
}

pub fn active_skin_name() -> &'static str {
    hermes_core::runtime_env::var("HERMES_THEME")
        .ok()
        .as_deref()
        .and_then(canonical_skin_name)
        .unwrap_or(DEFAULT_SKIN)
}

pub fn resolve_theme(name: &str) -> Theme {
    match canonical_skin_name(name).unwrap_or(DEFAULT_SKIN) {
        "ultra-sunburst" => crate::theme::ultra_sunburst_theme(),
        "ultra-cyberpunk" => crate::theme::ultra_cyberpunk_theme(),
        "ultra-32bit" => crate::theme::ultra_32bit_theme(),
        "ultra-64bit" => crate::theme::ultra_64bit_theme(),
        "ultra-neon" => crate::theme::ultra_neon_theme(),
        "neon-glow" => crate::theme::neon_glow_theme(),
        "hyper-ultra-hyper-saturated" => crate::theme::hyper_ultra_hyper_saturated_theme(),
        "bleeding-edges" => crate::theme::bleeding_edges_theme(),
        "ultra-laserwave" => crate::theme::ultra_laserwave_theme(),
        "ultra-voltage" => crate::theme::ultra_voltage_theme(),
        "ultra-amber" => crate::theme::ultra_amber_theme(),
        "ultra-ice" => crate::theme::ultra_ice_theme(),
        "ultra-hc" => crate::theme::ultra_hc_theme(),
        "light" => crate::theme::light_theme(),
        "dark" => crate::theme::default_theme(),
        _ => crate::theme::reformation_theme(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_skin_aliases_resolve() {
        assert_eq!(canonical_skin_name("sunburst"), Some("ultra-sunburst"));
        assert_eq!(canonical_skin_name("cyberpunk"), Some("ultra-cyberpunk"));
        assert_eq!(canonical_skin_name("32-bit"), Some("ultra-32bit"));
        assert_eq!(canonical_skin_name("64bit"), Some("ultra-64bit"));
        assert_eq!(canonical_skin_name("neon"), Some("ultra-neon"));
        assert_eq!(canonical_skin_name("glow"), Some("neon-glow"));
        assert_eq!(
            canonical_skin_name("hyper-saturated"),
            Some("hyper-ultra-hyper-saturated")
        );
        assert_eq!(canonical_skin_name("bleeding-edge"), Some("bleeding-edges"));
        assert_eq!(canonical_skin_name("voltage"), Some("ultra-voltage"));
    }

    #[test]
    fn resolve_theme_uses_new_builtins() {
        assert_eq!(resolve_theme("ultra-sunburst").name, "ultra-sunburst");
        assert_eq!(resolve_theme("cyberpunk").name, "ultra-cyberpunk");
        assert_eq!(resolve_theme("32bit").name, "ultra-32bit");
        assert_eq!(resolve_theme("64-bit").name, "ultra-64bit");
        assert_eq!(resolve_theme("neon-glow").name, "neon-glow");
        assert_eq!(
            resolve_theme("hyper-ultra-hyper-saturated").name,
            "hyper-ultra-hyper-saturated"
        );
        assert_eq!(resolve_theme("bleeding-edges").name, "bleeding-edges");
    }
}
