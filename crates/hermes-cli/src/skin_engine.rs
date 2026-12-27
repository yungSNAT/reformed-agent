// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::path::{Path, PathBuf};

use crate::theme::Theme;

pub const DEFAULT_SKIN: &str = "reformation";

/// Detail shown for a skin loaded from `<home>/skins/<name>.json`.
pub const CUSTOM_SKIN_DETAIL: &str = "Custom skin";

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
        "default" => Some(DEFAULT_SKIN),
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

/// Lower-case, file-safe name for a custom skin under `<home>/skins/`.
fn custom_skin_key(name: &str) -> Option<String> {
    let key = name.trim().to_ascii_lowercase();
    hermes_config::paths::is_profile_name(&key).then_some(key)
}

fn custom_skin_path(home: &Path, requested: &str) -> Option<(String, PathBuf)> {
    let key = custom_skin_key(requested)?;
    let path = home.join("skins").join(format!("{key}.json"));
    path.is_file().then_some((key, path))
}

/// Resolve a requested skin to its canonical built-in name or the name of an
/// existing custom skin file. Returns `None` for unknown or unsafe names.
pub fn resolve_skin_name(home: &Path, requested: &str) -> Option<String> {
    if let Some(canonical) = canonical_skin_name(requested) {
        return Some(canonical.to_string());
    }
    let (key, path) = custom_skin_path(home, requested)?;
    Theme::load_theme(&path).ok().map(|_| key)
}

/// Why the custom skin called `requested` cannot be used, or `None` when it
/// can or there is no such file.
pub fn skin_refusal(home: &Path, requested: &str) -> Option<String> {
    if canonical_skin_name(requested).is_some() {
        return None;
    }
    let (key, path) = custom_skin_path(home, requested)?;
    let error = Theme::load_theme(&path).err()?;
    Some(format!("Skin `{key}` cannot be used. {error}"))
}

/// Why the selected skin gave way to [`DEFAULT_SKIN`], for the chat to show.
pub fn active_skin_refusal() -> Option<String> {
    let home = hermes_config::hermes_home();
    let requested = std::env::var("HERMES_THEME")
        .ok()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| configured_skin_name(&home))?;
    skin_refusal(&home, &requested)
}

/// Names of custom skin files in `<home>/skins/`, sorted and excluding names
/// claimed by a built-in skin.
fn custom_skin_names(home: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(home.join("skins")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            if !entry.path().is_file() {
                return None;
            }
            let filename = entry.file_name();
            let stem = filename.to_str()?.strip_suffix(".json")?;
            if canonical_skin_name(stem).is_some() || !hermes_config::paths::is_profile_name(stem) {
                return None;
            }
            Theme::load_theme(&entry.path())
                .ok()
                .map(|_| stem.to_string())
        })
        .collect();
    names.sort();
    names
}

/// Built-in skins followed by custom skins available from `<home>`.
pub fn available_skins(home: &Path) -> Vec<(String, String)> {
    let mut skins: Vec<(String, String)> = BUILTIN_SKINS
        .iter()
        .map(|&(name, detail)| (name.to_string(), detail.to_string()))
        .collect();
    for name in custom_skin_names(home) {
        skins.push((name, CUSTOM_SKIN_DETAIL.to_string()));
    }
    skins
}

/// `display.skin` from `<home>/config.yaml`, trimmed; `None` when unset or
/// not a non-empty string.
fn configured_skin_name(home: &Path) -> Option<String> {
    let config = hermes_config::load_effective_config_yaml_value(&home.join("config.yaml"))?;
    let value = config["display"]["skin"].as_str()?.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn active_skin_name_from(home: &Path, env_skin: Option<&str>) -> String {
    let requested = env_skin
        .map(str::to_string)
        .or_else(|| configured_skin_name(home));
    requested
        .as_deref()
        .and_then(|name| resolve_skin_name(home, name))
        .unwrap_or_else(|| DEFAULT_SKIN.to_string())
}

/// The active skin for `<home>`: `HERMES_THEME` first, then `display.skin`,
/// then [`DEFAULT_SKIN`]. An unknown selection falls back to the default.
pub fn active_skin_name_in(home: &Path) -> String {
    let env_skin = std::env::var("HERMES_THEME").ok();
    active_skin_name_from(home, env_skin.as_deref())
}

/// The active skin for the current Hermes home.
pub fn active_skin_name() -> String {
    active_skin_name_in(&hermes_config::hermes_home())
}

/// Resolve a skin name to a theme, using the current Hermes home for custom
/// skins.
pub fn resolve_theme(name: &str) -> Theme {
    resolve_theme_in(&hermes_config::hermes_home(), name)
}

/// Resolve a skin name to a theme, reading custom skins from `<home>/skins/`.
pub fn resolve_theme_in(home: &Path, name: &str) -> Theme {
    if let Some(canonical) = canonical_skin_name(name) {
        return builtin_theme(canonical);
    }
    let Some((key, path)) = custom_skin_path(home, name) else {
        return crate::theme::reformation_theme();
    };
    match Theme::load_theme(&path) {
        Ok(theme) => theme,
        Err(error) => {
            tracing::warn!(skin = %key, %error, "could not load custom skin; using the default");
            crate::theme::reformation_theme()
        }
    }
}

fn builtin_theme(name: &str) -> Theme {
    match name {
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
    use crate::theme::{light_theme, reformation_theme};

    fn write_skin(home: &Path, file: &str, theme: &Theme) {
        let dir = home.join("skins");
        std::fs::create_dir_all(&dir).expect("create skins dir");
        let body = serde_json::to_string(theme).expect("serialize theme");
        std::fs::write(dir.join(file), body).expect("write skin");
    }

    fn custom_theme(name: &str) -> Theme {
        Theme {
            name: name.to_string(),
            ..light_theme()
        }
    }

    fn write_config(home: &Path, yaml: &str) {
        std::fs::create_dir_all(home).expect("create home");
        std::fs::write(home.join("config.yaml"), yaml).expect("write config");
    }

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

    #[test]
    fn custom_skins_load_from_the_home_skins_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let theme = custom_theme("catppuccin");
        write_skin(home, "catppuccin.json", &theme);

        assert_eq!(
            resolve_skin_name(home, "  CATPPUCCIN "),
            Some("catppuccin".to_string())
        );
        assert_eq!(
            resolve_skin_name(home, "default"),
            Some("reformation".to_string())
        );
        assert_eq!(resolve_skin_name(home, "dark"), Some("dark".to_string()));
        assert_eq!(resolve_skin_name(home, "missing"), None);
        assert_eq!(resolve_skin_name(home, "../escape"), None);
        assert_eq!(resolve_theme_in(home, "catppuccin"), theme);
        assert_eq!(resolve_theme_in(home, "missing"), reformation_theme());
    }

    #[test]
    fn custom_skin_files_with_unsafe_names_or_other_extensions_are_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        write_skin(home, "upper.json", &custom_theme("upper"));
        std::fs::create_dir_all(home.join("skins").join("bad.json")).expect("create dir");
        // These would load, so only their names keep them out.
        write_skin(home, "album.yaml", &custom_theme("album"));
        write_skin(home, "CAPS.JSON", &custom_theme("caps"));
        write_skin(home, "-bad.json", &custom_theme("-bad"));
        write_skin(home, "dark.json", &custom_theme("dark"));
        write_skin(home, "default.json", &custom_theme("default"));

        assert_eq!(
            custom_skin_names(home),
            vec!["upper".to_string()],
            "only lower-case .json files with free names are user skins"
        );
        assert_eq!(resolve_skin_name(home, "dark"), Some("dark".to_string()));
        assert_eq!(
            resolve_theme_in(home, "dark"),
            crate::theme::default_theme()
        );
    }

    #[test]
    fn custom_skin_files_are_listed_sorted_after_the_builtins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        for name in ["zeta", "omega", "beta", "kappa", "alpha", "gamma"] {
            write_skin(home, &format!("{name}.json"), &custom_theme(name));
        }
        let skins = available_skins(home);
        let names: Vec<&str> = skins.iter().map(|(name, _)| name.as_str()).collect();
        let mut expected: Vec<&str> = BUILTIN_SKINS.iter().map(|(name, _)| *name).collect();
        expected.extend(["alpha", "beta", "gamma", "kappa", "omega", "zeta"]);
        assert_eq!(names, expected);
        assert_eq!(skins.last().map(|(_, d)| d.as_str()), Some("Custom skin"));
        assert_eq!(skins[0].1, "Reformation on pure black");
        assert_eq!(
            available_skins(&dir.path().join("empty")),
            BUILTIN_SKINS
                .iter()
                .map(|&(name, detail)| (name.to_string(), detail.to_string()))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn invalid_custom_skin_json_falls_back_to_the_default() {
        let _lock = crate::test_env_lock::lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        std::fs::create_dir_all(home.join("skins")).expect("create skins");
        std::fs::write(home.join("skins").join("broken.json"), "{").expect("write broken");
        assert_eq!(resolve_skin_name(home, "broken"), None);
        assert!(custom_skin_names(home).is_empty());
        assert_eq!(available_skins(home).len(), BUILTIN_SKINS.len());
        assert_eq!(resolve_theme_in(home, "broken"), reformation_theme());
        write_config(home, "display:\n  skin: broken\n");
        assert_eq!(active_skin_name_from(home, None), DEFAULT_SKIN);
    }

    #[test]
    fn display_skin_is_the_default_when_hermes_theme_is_unset() {
        let _lock = crate::test_env_lock::lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        write_skin(home, "catppuccin.json", &custom_theme("catppuccin"));
        write_config(
            home,
            "display:\n  skin: \"  Catppuccin  \"\nother:\n  value: 1\n",
        );
        assert_eq!(active_skin_name_from(home, None), "catppuccin");
        assert_eq!(active_skin_name_from(home, Some("light")), "light");
        assert_eq!(
            active_skin_name_from(home, Some("not-a-skin")),
            DEFAULT_SKIN
        );
        assert!(configured_skin_name(home).is_some());
    }

    #[test]
    fn a_refused_skin_says_why() {
        if !crate::isolated_test_profile::enter("skin_engine::tests::a_refused_skin_says_why") {
            return;
        }
        std::env::remove_var("HERMES_THEME");
        let home = hermes_config::hermes_home();
        assert_eq!(active_skin_refusal(), None);
        let mut theme = custom_theme("odd");
        write_skin(&home, "fine.json", &theme);
        write_skin(&home, "dark.json", &theme);
        theme.colors.primary = "octarine".to_string();
        write_skin(&home, "odd.json", &theme);

        let reason = "Skin `odd` cannot be used. Validation error: unknown colour \"octarine\"";
        assert_eq!(skin_refusal(&home, " ODD ").as_deref(), Some(reason));
        for usable_or_absent in ["fine", "dark", "missing", "../odd"] {
            assert_eq!(skin_refusal(&home, usable_or_absent), None);
        }
        write_config(&home, "display:\n  skin: odd\n");
        assert_eq!(active_skin_refusal().as_deref(), Some(reason));
        std::env::set_var("HERMES_THEME", " ");
        assert_eq!(active_skin_refusal().as_deref(), Some(reason));
        std::env::set_var("HERMES_THEME", "fine");
        assert_eq!(active_skin_refusal(), None);
    }

    #[test]
    fn unset_missing_or_unusable_display_skin_falls_back_to_the_default() {
        let _lock = crate::test_env_lock::lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        assert_eq!(configured_skin_name(home), None);
        assert_eq!(active_skin_name_from(home, None), DEFAULT_SKIN);

        for yaml in [
            "display:\n  skin: \"\"\n",
            "display:\n  skin: \"   \"\n",
            "display:\n  skin: 7\n",
            "display: false\n",
            "model: only\n",
        ] {
            write_config(home, yaml);
            assert_eq!(configured_skin_name(home), None, "{yaml}");
            assert_eq!(active_skin_name_from(home, None), DEFAULT_SKIN, "{yaml}");
        }
    }

    #[test]
    fn active_skin_name_in_reads_the_environment_and_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        write_skin(home, "catppuccin.json", &custom_theme("catppuccin"));
        write_config(home, "display:\n  skin: catppuccin\n");
        let _lock = crate::test_env_lock::lock();
        let _env = crate::test_env_lock::EnvGuard::capture(&["HERMES_THEME"]);

        std::env::set_var("HERMES_THEME", "cyber");
        assert_eq!(active_skin_name_in(home), "ultra-cyberpunk");

        std::env::remove_var("HERMES_THEME");
        assert_eq!(active_skin_name_in(home), "catppuccin");
    }
}
