//! The system's own UI font, with CJK and emoji fallbacks; no font ships with
//! the app.

use std::sync::Arc;

use eframe::egui::{FontData, FontDefinitions, FontFamily};
use fontdb::{Database, Family, Query};

/// Shown in the window and on stderr when no usable font is found.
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
/// proportional and monospace text. If the preferred UI family is missing,
/// try the system sans-serif or another face before the CJK and emoji fonts.
pub fn ui_font_definitions(database: &Database) -> Option<FontDefinitions> {
    let [ui, cjk, emoji] = FALLBACK_CHAINS;
    definitions_from(database, ui, &[cjk, emoji])
}

fn definitions_from(
    database: &Database,
    ui: &[&str],
    fallbacks: &[&[&str]],
) -> Option<FontDefinitions> {
    let mut definitions = FontDefinitions::empty();
    let first_in = |chain: &[&str]| chain.iter().find_map(|name| load(database, name));
    let primary = first_in(ui).or_else(|| any_face(database, fallbacks));
    for (name, data) in primary
        .into_iter()
        .chain(fallbacks.iter().filter_map(|chain| first_in(chain)))
    {
        definitions.font_data.insert(name.clone(), Arc::new(data));
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            definitions
                .families
                .entry(family)
                .or_default()
                .push(name.clone());
        }
    }
    (!definitions.font_data.is_empty()).then_some(definitions)
}

fn load(database: &Database, name: &str) -> Option<(String, FontData)> {
    let families = [Family::Name(name)];
    let id = database.query(&Query {
        families: &families,
        ..Query::default()
    })?;
    face(database, id, name)
}

/// Leave named fallback faces to their own chains, even if one is installed first.
fn any_face(database: &Database, fallbacks: &[&[&str]]) -> Option<(String, FontData)> {
    let families = [Family::SansSerif];
    let configured = database
        .query(&Query {
            families: &families,
            ..Query::default()
        })
        .and_then(|id| database.face(id));
    configured
        .into_iter()
        .chain(database.faces())
        .filter(|info| {
            !info
                .families
                .iter()
                .any(|(name, _)| fallbacks.iter().any(|chain| chain.contains(&name.as_str())))
        })
        .find_map(|info| face(database, info.id, &info.post_script_name))
}

fn face(database: &Database, id: fontdb::ID, name: &str) -> Option<(String, FontData)> {
    database.with_face_data(id, |bytes, index| {
        (
            name.to_owned(),
            FontData {
                index,
                ..FontData::from_owned(bytes.to_vec())
            },
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A database holding only the first installed face, whatever its name.
    fn single_face() -> Database {
        let mut installed = Database::new();
        installed.load_system_fonts();
        let id = installed.faces().next().expect("an installed font").id;
        let mut one = Database::new();
        installed.with_face_data(id, |bytes, _| one.load_font_data(bytes.to_vec()));
        assert_eq!(one.len(), 1);
        one
    }

    #[test]
    fn a_font_on_no_list_is_used_rather_than_none() {
        let unlisted = ["No Such Family"];
        let mut database = single_face();
        // Generic sans-serif names no family here, so any face serves.
        let any = definitions_from(&database, &unlisted, &[]).expect("the only face");
        assert_eq!(any.font_data.len(), 1);

        let family = database.faces().next().unwrap().families[0].0.clone();
        database.set_sans_serif_family(family);
        let sans = definitions_from(&database, &unlisted, &[]).expect("the sans-serif face");
        assert_eq!(sans.font_data.len(), 1);

        assert!(definitions_from(&Database::new(), &unlisted, &[]).is_none());
    }

    #[test]
    fn an_unlisted_text_face_precedes_a_listed_symbol_face() {
        let source = single_face().faces().next().unwrap().clone();
        let mut database = Database::new();
        for name in ["Symbols", "Unlisted UI"] {
            let mut face = source.clone();
            face.families.truncate(1);
            face.families[0].0 = name.into();
            face.post_script_name = name.into();
            database.push_face_info(face);
        }
        let fonts = definitions_from(&database, &["Missing UI family"], &[&["Symbols"]]).unwrap();
        assert_eq!(
            fonts.families[&FontFamily::Proportional],
            ["Unlisted UI", "Symbols"]
        );
    }
}
