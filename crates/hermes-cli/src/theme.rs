// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Theme / skin engine (Requirement 9.8).
//!
//! Defines color themes and text styles for the TUI. Supports loading
//! custom themes from TOML/JSON files and provides built-in dark and
//! light themes.

use std::path::Path;

use ratatui::style::{Color, Modifier, Style};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// ThemeError
// ---------------------------------------------------------------------------

/// Errors that can occur when loading a theme.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ThemeError {
    #[error("IO error: {0}")]
    Io(String),
    #[error("Parse error: {0}")]
    Parse(String),
    #[error("Validation error: {0}")]
    Validation(String),
}

// ---------------------------------------------------------------------------
// ThemeColors
// ---------------------------------------------------------------------------

/// Named color palette for a theme.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ThemeColors {
    pub primary: String,
    pub secondary: String,
    pub accent: String,
    pub background: String,
    pub foreground: String,
    pub error: String,
    pub warning: String,
    pub success: String,
    #[serde(default)]
    pub status_bar_bg: Option<String>,
    #[serde(default)]
    pub status_bar_text: Option<String>,
    #[serde(default)]
    pub status_bar_strong: Option<String>,
    #[serde(default)]
    pub status_bar_dim: Option<String>,
    #[serde(default)]
    pub status_bar_good: Option<String>,
    #[serde(default)]
    pub status_bar_warn: Option<String>,
    #[serde(default)]
    pub status_bar_bad: Option<String>,
    #[serde(default)]
    pub status_bar_critical: Option<String>,
}

impl ThemeColors {
    /// Parse a color string into a ratatui Color.
    ///
    /// Supports:
    /// - Named colors: "red", "blue", "green", etc.
    /// - Hex: "#ff0000", "#00ff00"
    /// - Indexed: "7" (ANSI index)
    ///
    /// Anything else is white. [`Theme::load_theme`] refuses such a skin first.
    pub fn parse_color(s: &str) -> Color {
        Self::known_color(s).unwrap_or(Color::White)
    }

    fn known_color(s: &str) -> Option<Color> {
        let lower = s.trim().to_lowercase();
        let color = match lower.as_str() {
            "black" => Color::Black,
            "red" => Color::Red,
            "green" => Color::Green,
            "yellow" => Color::Yellow,
            "blue" => Color::Blue,
            "magenta" => Color::Magenta,
            "cyan" => Color::Cyan,
            "white" => Color::White,
            "gray" | "grey" => Color::Gray,
            "darkgray" | "dark_gray" | "dark-gray" | "darkgrey" | "dark_grey" | "dark-grey" => {
                Color::DarkGray
            }
            "lightred" | "light_red" | "light-red" => Color::LightRed,
            "lightgreen" | "light_green" | "light-green" => Color::LightGreen,
            "lightyellow" | "light_yellow" | "light-yellow" => Color::LightYellow,
            "lightblue" | "light_blue" | "light-blue" => Color::LightBlue,
            "lightmagenta" | "light_magenta" | "light-magenta" => Color::LightMagenta,
            "lightcyan" | "light_cyan" | "light-cyan" => Color::LightCyan,
            other => {
                return match other.strip_prefix('#') {
                    Some(hex) => parse_hex(hex).ok().map(|(r, g, b)| Color::Rgb(r, g, b)),
                    None => other.parse().ok().map(Color::Indexed),
                }
            }
        };
        Some(color)
    }

    /// Convert the entire color palette to ratatui Colors.
    pub fn to_ratatui_colors(&self) -> RatatuiColors {
        RatatuiColors {
            primary: Self::parse_color(&self.primary),
            secondary: Self::parse_color(&self.secondary),
            accent: Self::parse_color(&self.accent),
            background: Self::parse_color(&self.background),
            foreground: Self::parse_color(&self.foreground),
            error: Self::parse_color(&self.error),
            warning: Self::parse_color(&self.warning),
            success: Self::parse_color(&self.success),
            status_bar_bg: self
                .status_bar_bg
                .as_deref()
                .map(Self::parse_color)
                .unwrap_or_else(|| Self::parse_color(&self.primary)),
            status_bar_text: self
                .status_bar_text
                .as_deref()
                .map(Self::parse_color)
                .unwrap_or_else(|| Self::parse_color(&self.foreground)),
            status_bar_strong: self
                .status_bar_strong
                .as_deref()
                .map(Self::parse_color)
                .unwrap_or_else(|| Self::parse_color(&self.accent)),
            status_bar_dim: self
                .status_bar_dim
                .as_deref()
                .map(Self::parse_color)
                .unwrap_or_else(|| Self::parse_color(&self.secondary)),
            status_bar_good: self
                .status_bar_good
                .as_deref()
                .map(Self::parse_color)
                .unwrap_or_else(|| Self::parse_color(&self.success)),
            status_bar_warn: self
                .status_bar_warn
                .as_deref()
                .map(Self::parse_color)
                .unwrap_or_else(|| Self::parse_color(&self.warning)),
            status_bar_bad: self
                .status_bar_bad
                .as_deref()
                .map(Self::parse_color)
                .unwrap_or_else(|| Self::parse_color(&self.error)),
            status_bar_critical: self
                .status_bar_critical
                .as_deref()
                .map(Self::parse_color)
                .unwrap_or_else(|| Self::parse_color(&self.error)),
        }
    }
}

/// Resolved ratatui Color values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RatatuiColors {
    pub primary: Color,
    pub secondary: Color,
    pub accent: Color,
    pub background: Color,
    pub foreground: Color,
    pub error: Color,
    pub warning: Color,
    pub success: Color,
    pub status_bar_bg: Color,
    pub status_bar_text: Color,
    pub status_bar_strong: Color,
    pub status_bar_dim: Color,
    pub status_bar_good: Color,
    pub status_bar_warn: Color,
    pub status_bar_bad: Color,
    pub status_bar_critical: Color,
}

impl RatatuiColors {
    /// Keep a known fill when either ink reaches 4.5:1 on it.
    pub(crate) fn selection_style(&self) -> Style {
        let ink = match self.status_bar_strong {
            Color::Rgb(r, g, b) => selection_ink(luminance(r, g, b)),
            Color::Indexed(index @ 16..=231) => {
                let levels = [0, 95, 135, 175, 215, 255];
                let cube = usize::from(index - 16);
                selection_ink(luminance(
                    levels[cube / 36],
                    levels[cube / 6 % 6],
                    levels[cube % 6],
                ))
            }
            Color::Indexed(index @ 232..=255) => {
                let grey = 8 + 10 * (index - 232);
                selection_ink(luminance(grey, grey, grey))
            }
            // The terminal controls named colours, the first 16 slots and Reset.
            _ => None,
        };
        match ink {
            Some(text) => Style::default().fg(text).bg(self.status_bar_strong),
            None => Style::default().fg(PLATINUM).bg(Color::Rgb(102, 2, 60)),
        }
    }
}

const BLACK: Color = Color::Rgb(0, 0, 0);
const PLATINUM: Color = Color::Rgb(229, 228, 226);

fn selection_ink(fill: f64) -> Option<Color> {
    if fill >= 4.5 * 0.05 - 0.05 {
        Some(BLACK)
    } else if fill <= (luminance(229, 228, 226) + 0.05) / 4.5 - 0.05 {
        Some(PLATINUM)
    } else {
        None
    }
}

fn luminance(r: u8, g: u8, b: u8) -> f64 {
    let linear = |channel: u8| {
        let c = f64::from(channel) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

// ---------------------------------------------------------------------------
// ThemeStyles
// ---------------------------------------------------------------------------

/// Text styles for different content types in the TUI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ThemeStyles {
    pub user_input: StyleDef,
    pub assistant_response: StyleDef,
    /// Optional label fill. The reply itself keeps the configured colour pair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_label_bg: Option<String>,
    pub system_message: StyleDef,
    pub tool_call: StyleDef,
    pub tool_result: StyleDef,
    pub error: StyleDef,
}

/// Serializable style definition.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StyleDef {
    pub fg: Option<String>,
    pub bg: Option<String>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

impl StyleDef {
    /// Convert to a ratatui Style.
    pub fn to_style(&self) -> Style {
        let mut style = Style::default();
        if let Some(ref fg) = self.fg {
            style = style.fg(ThemeColors::parse_color(fg));
        }
        if let Some(ref bg) = self.bg {
            style = style.bg(ThemeColors::parse_color(bg));
        }
        if self.bold {
            style = style.add_modifier(Modifier::BOLD);
        }
        if self.italic {
            style = style.add_modifier(Modifier::ITALIC);
        }
        if self.underline {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        style
    }
}

// ---------------------------------------------------------------------------
// Theme
// ---------------------------------------------------------------------------

/// A complete theme definition.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Theme {
    /// Human-readable theme name.
    pub name: String,
    /// Named color palette.
    pub colors: ThemeColors,
    /// Text styles for content types.
    pub styles: ThemeStyles,
}

impl Default for Theme {
    fn default() -> Self {
        default_theme()
    }
}

impl Theme {
    /// Create a default theme.
    pub fn default_theme() -> Self {
        Self::default()
    }

    /// Load a theme from a file (JSON or TOML). A colour that cannot be read
    /// fails the whole theme, because guessing one could hide text.
    pub fn load_theme(path: &Path) -> Result<Self, ThemeError> {
        let content = std::fs::read_to_string(path).map_err(|e| ThemeError::Io(e.to_string()))?;

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();

        let theme: Self = match ext.as_str() {
            "json" => serde_json::from_str(&content).map_err(|e| ThemeError::Parse(e.to_string())),
            "toml" => {
                // TOML parsing requires the `toml` crate. If not available,
                // we return a parse error suggesting JSON.
                // In a full implementation, add `toml = "0.8"` to Cargo.toml.
                Err(ThemeError::Parse(
                    "TOML theme loading requires the `toml` crate. Use JSON format.".to_string(),
                ))
            }
            _ => {
                // Try JSON first, then TOML
                serde_json::from_str(&content).map_err(|_| {
                    ThemeError::Parse(format!(
                        "Unsupported theme file format: {}. Use .json or .toml",
                        ext
                    ))
                })
            }
        }?;
        theme.check_colors()?;
        Ok(theme)
    }

    /// Resolve all style definitions to ratatui Styles.
    pub fn resolved_styles(&self) -> ResolvedStyles {
        let canvas = Style::default().bg(ThemeColors::parse_color(&self.colors.background));
        let assistant_response = canvas.patch(self.styles.assistant_response.to_style());
        let mut assistant_label = assistant_response;
        if let Some(fill) = &self.styles.assistant_label_bg {
            assistant_label = assistant_label.bg(ThemeColors::parse_color(fill));
        }
        ResolvedStyles {
            user_input: canvas.patch(self.styles.user_input.to_style()),
            assistant_response,
            assistant_label,
            system_message: canvas.patch(self.styles.system_message.to_style()),
            tool_call: self.styles.tool_call.to_style(),
            tool_result: self.styles.tool_result.to_style(),
            error: self.styles.error.to_style(),
        }
    }
}

/// Resolved ratatui Styles for each content type.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedStyles {
    pub user_input: Style,
    pub assistant_response: Style,
    pub assistant_label: Style,
    pub system_message: Style,
    pub tool_call: Style,
    pub tool_result: Style,
    pub error: Style,
}

// ---------------------------------------------------------------------------
// Built-in themes
// ---------------------------------------------------------------------------

mod builtins;
mod validate;

pub use builtins::{
    bleeding_edges_theme, default_theme, hyper_ultra_hyper_saturated_theme, light_theme,
    neon_glow_theme, reformation_theme, ultra_32bit_theme, ultra_64bit_theme, ultra_amber_theme,
    ultra_cyberpunk_theme, ultra_hc_theme, ultra_ice_theme, ultra_laserwave_theme,
    ultra_neon_theme, ultra_sunburst_theme, ultra_voltage_theme,
};

/// Apply this theme's colors and styles to a Tui instance.
///
/// This sets the terminal background color and updates all rendering
/// styles used by the TUI components.
impl Theme {
    pub fn apply_theme_to_tui(&self, tui: &mut crate::tui::Tui) {
        tui.set_theme(self.clone());
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse a hex color string (without `#` prefix) into an RGB tuple.
fn parse_hex(hex: &str) -> Result<(u8, u8, u8), ()> {
    let hex = hex.trim();
    if !hex.is_ascii() {
        return Err(());
    }
    match hex.len() {
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).map_err(|_| ())?;
            let g = u8::from_str_radix(&hex[2..4], 16).map_err(|_| ())?;
            let b = u8::from_str_radix(&hex[4..6], 16).map_err(|_| ())?;
            Ok((r, g, b))
        }
        3 => {
            let r = u8::from_str_radix(&hex[0..1].repeat(2), 16).map_err(|_| ())?;
            let g = u8::from_str_radix(&hex[1..2].repeat(2), 16).map_err(|_| ())?;
            let b = u8::from_str_radix(&hex[2..3].repeat(2), 16).map_err(|_| ())?;
            Ok((r, g, b))
        }
        _ => Err(()),
    }
}

#[cfg(test)]
mod builtin_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_theme() {
        let theme = default_theme();
        assert_eq!(theme.name, "dark");
        assert!(!theme.colors.primary.is_empty());
        assert!(theme.styles.user_input.fg.is_some());
    }

    #[test]
    fn test_light_theme() {
        let theme = light_theme();
        assert_eq!(theme.name, "light");
    }

    #[test]
    fn test_ultra_neon_theme() {
        let theme = ultra_neon_theme();
        assert_eq!(theme.name, "ultra-neon");
        assert_eq!(theme.colors.accent, "#FFD32A");
    }

    #[test]
    fn test_ultra_variants_have_distinct_names() {
        assert_eq!(ultra_amber_theme().name, "ultra-amber");
        assert_eq!(ultra_sunburst_theme().name, "ultra-sunburst");
        assert_eq!(ultra_cyberpunk_theme().name, "ultra-cyberpunk");
        assert_eq!(ultra_32bit_theme().name, "ultra-32bit");
        assert_eq!(ultra_64bit_theme().name, "ultra-64bit");
        assert_eq!(ultra_ice_theme().name, "ultra-ice");
        assert_eq!(ultra_hc_theme().name, "ultra-hc");
        assert_eq!(neon_glow_theme().name, "neon-glow");
        assert_eq!(
            hyper_ultra_hyper_saturated_theme().name,
            "hyper-ultra-hyper-saturated"
        );
        assert_eq!(bleeding_edges_theme().name, "bleeding-edges");
        assert_eq!(ultra_laserwave_theme().name, "ultra-laserwave");
        assert_eq!(ultra_voltage_theme().name, "ultra-voltage");
    }

    #[test]
    fn test_theme_serialization() {
        let theme = default_theme();
        let json = serde_json::to_string(&theme).unwrap();
        let back: Theme = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, "dark");
        assert_eq!(back.colors.primary, theme.colors.primary);
    }

    #[test]
    fn test_parse_color_named() {
        assert_eq!(ThemeColors::parse_color("red"), Color::Red);
        assert_eq!(ThemeColors::parse_color("blue"), Color::Blue);
        assert_eq!(ThemeColors::parse_color("Green"), Color::Green);
    }

    #[test]
    fn test_parse_color_hex() {
        assert_eq!(ThemeColors::parse_color("#ff0000"), Color::Rgb(255, 0, 0));
    }

    #[test]
    fn test_apply_theme_to_tui_updates_tui_theme() {
        let mut tui = crate::tui::Tui::for_test();
        let theme = light_theme();
        theme.apply_theme_to_tui(&mut tui);
        assert_eq!(tui.theme().name, "light");
    }

    #[test]
    fn test_parse_color_indexed() {
        assert_eq!(ThemeColors::parse_color("7"), Color::Indexed(7));
    }

    #[test]
    fn test_parse_hex() {
        assert_eq!(parse_hex("ff0000").unwrap(), (255, 0, 0));
        assert_eq!(parse_hex("f00").unwrap(), (255, 0, 0));
        assert!(parse_hex("xyz").is_err());
    }

    #[test]
    fn test_style_def_to_style() {
        let def = StyleDef {
            fg: Some("red".to_string()),
            bg: None,
            bold: true,
            italic: false,
            underline: false,
        };
        let style = def.to_style();
        assert!(style.fg.is_some());
    }

    #[test]
    fn test_load_theme_missing_file() {
        let result = Theme::load_theme(Path::new("/nonexistent/theme.json"));
        assert!(result.is_err());
    }

    #[test]
    fn test_resolved_styles() {
        let theme = default_theme();
        let styles = theme.resolved_styles();
        // Just verify that we can resolve all styles without panic
        assert!(styles.user_input.fg.is_some());
        assert!(styles.assistant_response.fg.is_some());
        assert!(styles.error.fg.is_some());
    }

    #[test]
    fn test_status_bar_color_fields_set_for_default_theme() {
        let colors = default_theme().colors.to_ratatui_colors();
        assert_eq!(colors.status_bar_bg, Color::Rgb(0x2a, 0x27, 0x27));
        assert_eq!(colors.status_bar_text, Color::Rgb(0xe5, 0xe4, 0xe2));
        assert_eq!(colors.status_bar_warn, Color::Rgb(0xff, 0xd3, 0x2a));
        assert_eq!(colors.status_bar_critical, Color::Rgb(0xe5, 0xe4, 0xe2));
    }

    #[test]
    fn test_status_bar_color_fields_respect_overrides() {
        let mut theme = default_theme();
        theme.colors.status_bar_bg = Some("#112233".to_string());
        theme.colors.status_bar_text = Some("#445566".to_string());
        theme.colors.status_bar_warn = Some("#778899".to_string());
        let colors = theme.colors.to_ratatui_colors();

        assert_eq!(colors.status_bar_bg, Color::Rgb(0x11, 0x22, 0x33));
        assert_eq!(colors.status_bar_text, Color::Rgb(0x44, 0x55, 0x66));
        assert_eq!(colors.status_bar_warn, Color::Rgb(0x77, 0x88, 0x99));
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "theme_coverage_gen.rs"]
mod coverage_gen_theme;
