// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use std::fs;

fn assert_parse_error(path: &Path, expected: &str) {
    let err = Theme::load_theme(path).expect_err("invalid theme should not load");
    assert!(
        matches!(&err, ThemeError::Parse(message) if message == expected),
        "expected parse error {expected:?}, got {err:?}"
    );
}

#[test]
fn invalid_colors_fall_back_to_white() {
    for input in ["#ff00zz", "256", "not-a-color"] {
        assert_eq!(ThemeColors::parse_color(input), Color::White, "{input:?}");
    }
}

#[test]
fn a_skin_with_an_unknown_colour_in_any_field_does_not_load() {
    let dir = tempfile::tempdir().expect("create theme directory");
    let path = dir.path().join("custom.json");
    let mut skin = serde_json::to_value(light_theme()).expect("serialize theme");
    skin["styles"]["assistant_label_bg"] = "7".into();
    let mut fields = vec!["/styles/assistant_label_bg".to_string()];
    for (name, color) in skin["colors"].as_object_mut().expect("colours") {
        *color = " #ABC ".into();
        fields.push(format!("/colors/{name}"));
    }
    for (name, style) in skin["styles"].as_object_mut().expect("styles") {
        if style.is_object() {
            style["fg"] = "red".into();
            style["bg"] = "255".into();
            fields.extend(["fg", "bg"].map(|part| format!("/styles/{name}/{part}")));
        }
    }
    assert_eq!(fields.len(), 29);

    fs::write(&path, skin.to_string()).expect("write theme");
    let theme = Theme::load_theme(&path).expect("every colour is known");
    assert_eq!(
        theme.colors.to_ratatui_colors().background,
        Color::Rgb(0xaa, 0xbb, 0xcc)
    );

    for field in fields {
        let mut broken = skin.clone();
        *broken.pointer_mut(&field).expect("field") = "not-a-color".into();
        fs::write(&path, broken.to_string()).expect("write theme");
        let err = Theme::load_theme(&path).expect_err(&field);
        assert!(
            matches!(&err, ThemeError::Validation(m) if m == "unknown colour \"not-a-color\""),
            "{field}: {err:?}"
        );
    }
}

#[test]
fn common_spellings_of_a_colour_are_known() {
    for (name, color) in [
        (" Dark_Gray ", Some(Color::DarkGray)),
        ("dark-grey", Some(Color::DarkGray)),
        ("light red", Some(Color::LightRed)),
        ("bright-white", Some(Color::White)),
        ("lightgray", Some(Color::White)),
        ("grey", Some(Color::Gray)),
        ("7", Some(Color::Indexed(7))),
        ("#f00", Some(Color::Rgb(255, 0, 0))),
        ("256", None),
        ("reset", None),
        ("", None),
    ] {
        assert_eq!(ThemeColors::known_color(name), color, "{name:?}");
    }
}

#[test]
fn hex_parser_rejects_non_ascii_and_unsupported_lengths() {
    assert_eq!(parse_hex("aé123"), Err(()));
    assert_eq!(parse_hex("1234"), Err(()));
}

#[test]
fn underlined_style_preserves_colors_and_other_modifiers() {
    let definition = StyleDef {
        fg: Some("cyan".into()),
        bg: Some("black".into()),
        bold: true,
        italic: false,
        underline: true,
    };

    assert_eq!(
        definition.to_style(),
        Style::default()
            .fg(Color::Cyan)
            .bg(Color::Black)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    );
}

#[test]
fn loads_json_themes_with_or_without_a_json_extension() {
    let dir = tempfile::tempdir().expect("create theme directory");
    let expected = Theme {
        name: "Custom theme".into(),
        ..light_theme()
    };
    let json = serde_json::to_vec(&expected).expect("serialize custom theme");

    for filename in ["custom.JsOn", "custom.theme", "custom"] {
        let path = dir.path().join(filename);
        fs::write(&path, &json).expect("write custom theme");
        assert_eq!(
            Theme::load_theme(&path).expect("load custom theme"),
            expected,
            "{filename}"
        );
    }
}

#[test]
fn invalid_json_theme_reports_the_json_parser_error() {
    let dir = tempfile::tempdir().expect("create theme directory");
    let path = dir.path().join("broken.json");
    let contents = r#"{"name":"unfinished""#;
    fs::write(&path, contents).expect("write malformed JSON");

    let expected = serde_json::from_str::<Theme>(contents)
        .expect_err("fixture should be malformed")
        .to_string();
    assert_parse_error(&path, &expected);
}

#[test]
fn toml_theme_error_recommends_json() {
    let dir = tempfile::tempdir().expect("create theme directory");
    let path = dir.path().join("custom.ToMl");
    fs::write(&path, "name = \"Custom theme\"\n").expect("write TOML fixture");

    assert_parse_error(
        &path,
        "TOML theme loading requires the `toml` crate. Use JSON format.",
    );
}

#[test]
fn non_json_theme_with_unknown_extension_reports_unsupported_format() {
    let dir = tempfile::tempdir().expect("create theme directory");
    let path = dir.path().join("custom.ThEmE");
    fs::write(&path, "name: Custom theme\n").expect("write non-JSON fixture");

    assert_parse_error(
        &path,
        "Unsupported theme file format: theme. Use .json or .toml",
    );
}
