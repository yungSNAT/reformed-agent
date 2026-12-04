//! The system's own UI font, with CJK and emoji fallbacks; no font ships with
//! the app.

use std::sync::Arc;

use eframe::egui::{FontData, FontDefinitions, FontFamily};
use fontdb::{Database, Family, Query};

/// Shown in the window and on stderr when no font in the lists below is found.
pub const NO_FONT_MESSAGE: &str = "No system font was found, so text may not show. \
     Install a common font such as Noto Sans or DejaVu Sans, then restart Reformed Agent Desktop.";

/// The first family found in each list is loaded, in this order. Colour-only
/// emoji fonts are left out: egui draws outlines.
const FALLBACK_CHAINS: [&[&str]; 3] = [
    &[
        "Segoe UI",
        "Helvetica Neue",
        "Cantarell",
        "Noto Sans",
        "Ubuntu",
        "DejaVu Sans",
        "Liberation Sans",
        "Arial",
    ],
    &[
        "Microsoft YaHei",
        "PingFang SC",
        "Hiragino Sans",
        "Noto Sans CJK SC",
        "Source Han Sans SC",
        "WenQuanYi Micro Hei",
    ],
    &[
        "Segoe UI Emoji",
        "Segoe UI Symbol",
        "Apple Symbols",
        "Noto Emoji",
        "Noto Sans Symbols 2",
    ],
];

/// The installed fonts, read once at start-up.
pub fn system_ui_fonts() -> Option<FontDefinitions> {
    let mut database = Database::new();
    database.load_system_fonts();
    ui_font_definitions(&database)
}

/// One font from each fallback chain that `database` holds, used for both
/// proportional and monospace text; `None` when it holds none of them.
pub fn ui_font_definitions(database: &Database) -> Option<FontDefinitions> {
    let mut definitions = FontDefinitions::empty();
    for chain in FALLBACK_CHAINS {
        let Some((name, data)) = chain.iter().find_map(|name| load(database, name)) else {
            continue;
        };
        definitions
            .font_data
            .insert(name.to_owned(), Arc::new(data));
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            definitions
                .families
                .entry(family)
                .or_default()
                .push(name.to_owned());
        }
    }
    (!definitions.font_data.is_empty()).then_some(definitions)
}

fn load<'a>(database: &Database, name: &'a str) -> Option<(&'a str, FontData)> {
    let families = [Family::Name(name)];
    let id = database.query(&Query {
        families: &families,
        ..Query::default()
    })?;
    database.with_face_data(id, |bytes, index| {
        (
            name,
            FontData {
                index,
                ..FontData::from_owned(bytes.to_vec())
            },
        )
    })
}
