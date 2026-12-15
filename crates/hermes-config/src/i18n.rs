//! Interface languages for static user-facing text (upstream `agent/i18n.py` and
//! `agent/i18n_layers.py`).
//!
//! Catalogues are flat dotted-key maps resolved through layers, top first: the profile's
//! overlay `<home>/locales/<lang>.yaml`, the bundled catalogue for `<lang>`, the same pair for
//! `en`, then the bare key. Each layer may be partial. The language comes from
//! `HERMES_LANGUAGE`, then `display.language`, then `en`; an id that no layer supplies falls
//! back to `en`. Upstream's plugin language packs are not ported.

use std::collections::{BTreeSet, HashMap};
use std::fmt::{Display, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

/// The language every lookup falls back to.
const DEFAULT_LANGUAGE: &str = "en";

/// A named value for a `{name}` placeholder.
pub type Arg<'a> = (&'a str, &'a dyn Display);

/// Upstream's `locales/<lang>.yaml`, embedded unchanged (`locales/README.md`).
const BUNDLED: [(&str, &str); 17] = [
    ("af", include_str!("../locales/af.yaml")),
    ("ar", include_str!("../locales/ar.yaml")),
    ("de", include_str!("../locales/de.yaml")),
    ("en", include_str!("../locales/en.yaml")),
    ("es", include_str!("../locales/es.yaml")),
    ("fr", include_str!("../locales/fr.yaml")),
    ("ga", include_str!("../locales/ga.yaml")),
    ("hu", include_str!("../locales/hu.yaml")),
    ("it", include_str!("../locales/it.yaml")),
    ("ja", include_str!("../locales/ja.yaml")),
    ("ko", include_str!("../locales/ko.yaml")),
    ("pt", include_str!("../locales/pt.yaml")),
    ("ru", include_str!("../locales/ru.yaml")),
    ("tr", include_str!("../locales/tr.yaml")),
    ("uk", include_str!("../locales/uk.yaml")),
    ("zh", include_str!("../locales/zh.yaml")),
    ("zh-hant", include_str!("../locales/zh-hant.yaml")),
];

/// Natural names and regional tags for the bundled ids (upstream `_LANGUAGE_ALIASES`).
const ALIASES: &[(&str, &str)] = &[
    ("english", "en"),
    ("en-us", "en"),
    ("en-gb", "en"),
    ("chinese", "zh"),
    ("mandarin", "zh"),
    ("zh-cn", "zh"),
    ("zh-hans", "zh"),
    ("zh-sg", "zh"),
    ("traditional-chinese", "zh-hant"),
    ("traditional_chinese", "zh-hant"),
    ("zh-tw", "zh-hant"),
    ("zh-hk", "zh-hant"),
    ("zh-mo", "zh-hant"),
    ("japanese", "ja"),
    ("jp", "ja"),
    ("ja-jp", "ja"),
    ("german", "de"),
    ("deutsch", "de"),
    ("de-de", "de"),
    ("de-at", "de"),
    ("de-ch", "de"),
    ("spanish", "es"),
    ("español", "es"),
    ("espanol", "es"),
    ("es-es", "es"),
    ("es-mx", "es"),
    ("es-ar", "es"),
    ("french", "fr"),
    ("français", "fr"),
    ("france", "fr"),
    ("fr-fr", "fr"),
    ("fr-be", "fr"),
    ("fr-ca", "fr"),
    ("fr-ch", "fr"),
    ("ukrainian", "uk"),
    ("ukrainisch", "uk"),
    ("українська", "uk"),
    ("uk-ua", "uk"),
    ("ua", "uk"),
    ("turkish", "tr"),
    ("türkçe", "tr"),
    ("tr-tr", "tr"),
    ("afrikaans", "af"),
    ("af-za", "af"),
    ("korean", "ko"),
    ("한국어", "ko"),
    ("ko-kr", "ko"),
    ("italian", "it"),
    ("italiano", "it"),
    ("it-it", "it"),
    ("it-ch", "it"),
    ("irish", "ga"),
    ("gaeilge", "ga"),
    ("ga-ie", "ga"),
    ("portuguese", "pt"),
    ("português", "pt"),
    ("portugues", "pt"),
    ("pt-pt", "pt"),
    ("pt-br", "pt"),
    ("brazilian", "pt"),
    ("brasileiro", "pt"),
    ("russian", "ru"),
    ("русский", "ru"),
    ("ru-ru", "ru"),
    ("hungarian", "hu"),
    ("magyar", "hu"),
    ("hu-hu", "hu"),
    ("arabic", "ar"),
    ("العربية", "ar"),
    ("ar-sa", "ar"),
    ("ar-eg", "ar"),
    ("ar-ae", "ar"),
    ("ar-ma", "ar"),
    ("ar-dz", "ar"),
];

type Catalog = Arc<HashMap<String, String>>;

/// Everything read from a profile home, kept until [`reset_language_cache`] for that home.
#[derive(Default)]
struct Cache {
    catalogs: HashMap<(PathBuf, String), Catalog>,
    config_language: HashMap<PathBuf, String>,
    overlay_languages: HashMap<PathBuf, Arc<BTreeSet<String>>>,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);

fn cache() -> MutexGuard<'static, Cache> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// `key` in the active language of the current profile, with `{name}` placeholders filled
/// from `args` (upstream `t`).
pub fn t(key: &str, args: &[Arg]) -> String {
    let home = crate::paths::hermes_home();
    translate(&home, &language_in(&home), key, args)
}

/// Forget what was read from `home`: its `display.language` and overlay files. `config set
/// display.language` calls this; edit an overlay file and the next process sees it.
pub fn reset_language_cache(home: &Path) {
    let mut cache = cache();
    cache.catalogs.retain(|(cached, _), _| cached != home);
    cache.config_language.remove(home);
    cache.overlay_languages.remove(home);
}

fn language_in(home: &Path) -> String {
    match std::env::var("HERMES_LANGUAGE") {
        Ok(value) if !value.is_empty() => normalize_lang(&value, home),
        _ => config_language(home),
    }
}

/// `display.language` of `home`, resolved; `en` when unset or not text.
fn config_language(home: &Path) -> String {
    if let Some(cached) = cache().config_language.get(home) {
        return cached.clone();
    }
    let config = crate::load_effective_config_yaml_value(&home.join("config.yaml"));
    let value = config
        .as_ref()
        .and_then(|config| config["display"]["language"].as_str())
        .unwrap_or_default();
    let language = normalize_lang(value, home);
    cache()
        .config_language
        .insert(home.to_path_buf(), language.clone());
    language
}

/// Lower case, `_` as `-`, surrounding whitespace dropped (upstream `normalize_language_id`).
fn normalize_language_id(value: &str) -> String {
    value.trim().to_lowercase().replace('_', "-")
}

/// `en`, `zh-hant`, `pt-br`: a 2 or 3 letter subtag, then subtags of 2 to 8 letters or digits.
/// Nothing else names an overlay file, so no id reaches outside `<home>/locales`.
fn is_language_id(id: &str) -> bool {
    let mut parts = id.split('-');
    let head = parts.next().unwrap_or_default();
    (2..=3).contains(&head.len())
        && head.bytes().all(|b| b.is_ascii_lowercase())
        && parts.all(|part| {
            (2..=8).contains(&part.len())
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn supports(home: &Path, id: &str) -> bool {
    BUNDLED.iter().any(|(bundled, _)| *bundled == id) || overlay_languages(home).contains(id)
}

/// The supported id `value` names (code, alias or regional tag), or `None`
/// (upstream `resolve_language_id`).
fn resolve_language_id(value: &str, home: &Path) -> Option<String> {
    let key = normalize_language_id(value);
    if supports(home, &key) {
        return Some(key);
    }
    // Every alias names a bundled catalogue (`every_alias_names_a_bundled_catalogue`).
    if let Some((_, alias)) = ALIASES.iter().find(|(name, _)| *name == key) {
        return Some((*alias).to_string());
    }
    let base = key.split('-').next().unwrap_or_default();
    supports(home, base).then(|| base.to_string())
}

fn normalize_lang(value: &str, home: &Path) -> String {
    resolve_language_id(value, home).unwrap_or_else(|| DEFAULT_LANGUAGE.to_string())
}

fn overlay_dir(home: &Path) -> PathBuf {
    home.join("locales")
}

/// Ids with a `<id>.yaml` overlay file in `home`.
fn overlay_languages(home: &Path) -> Arc<BTreeSet<String>> {
    if let Some(cached) = cache().overlay_languages.get(home) {
        return cached.clone();
    }
    let ids: BTreeSet<String> = std::fs::read_dir(overlay_dir(home))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = name.strip_suffix(".yaml")?;
            is_language_id(id).then(|| id.to_string())
        })
        .collect();
    let ids = Arc::new(ids);
    cache()
        .overlay_languages
        .insert(home.to_path_buf(), ids.clone());
    ids
}

/// The overlay over the bundled catalogue for `lang` in `home`, read once per (home, lang).
fn catalog(home: &Path, lang: &str) -> Catalog {
    let key = (home.to_path_buf(), lang.to_string());
    if let Some(cached) = cache().catalogs.get(&key) {
        return cached.clone();
    }
    // Every bundled catalogue parses: `bundled_catalogues_match_english` checks it.
    let mut merged = BUNDLED
        .iter()
        .find(|(id, _)| *id == lang)
        .and_then(|(_, text)| parse_catalog(text).ok())
        .unwrap_or_default();
    merged.extend(overlay(home, lang));
    let merged = Arc::new(merged);
    cache().catalogs.insert(key, merged.clone());
    merged
}

/// `<home>/locales/<lang>.yaml` flattened; empty when missing, and empty with one warning when
/// it cannot be read or parsed.
fn overlay(home: &Path, lang: &str) -> HashMap<String, String> {
    if !is_language_id(lang) {
        return HashMap::new();
    }
    let path = overlay_dir(home).join(format!("{lang}.yaml"));
    if !path.is_file() {
        return HashMap::new();
    }
    std::fs::read_to_string(&path)
        .map_err(|error| error.to_string())
        .and_then(|text| parse_catalog(&text))
        .unwrap_or_else(|error| {
            let path = path.display();
            tracing::warn!("Failed to load the i18n overlay {path}: {error}");
            HashMap::new()
        })
}

/// A locale document as `{dotted.key: text}`; leaves that are not text are dropped.
fn parse_catalog(text: &str) -> Result<HashMap<String, String>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let document: serde_yaml::Value = serde_yaml::from_str(text).map_err(|e| e.to_string())?;
    let mut flat = HashMap::new();
    match document {
        serde_yaml::Value::Null => {}
        serde_yaml::Value::Mapping(_) => flatten(&document, "", &mut flat),
        _ => return Err("the top level must be a mapping".to_string()),
    }
    Ok(flat)
}

fn flatten(node: &serde_yaml::Value, prefix: &str, out: &mut HashMap<String, String>) {
    match node {
        serde_yaml::Value::Mapping(map) => {
            for (key, value) in map {
                let Some(key) = key.as_str() else { continue };
                let path = if prefix.is_empty() {
                    key.to_string()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten(value, &path, out);
            }
        }
        serde_yaml::Value::String(text) => {
            out.insert(prefix.to_string(), text.clone());
        }
        _ => {}
    }
}

/// `key` in `lang`, else in `en`, else the key itself; then `args` filled in. A translation
/// that cannot be filled, or that lacks a placeholder English has, gives way to English, as
/// the value would otherwise be lost; text no layer can fill is returned unfilled, as
/// upstream does.
fn translate(home: &Path, lang: &str, key: &str, args: &[Arg]) -> String {
    let own = catalog(home, lang).get(key).cloned();
    let english = if lang == DEFAULT_LANGUAGE {
        None
    } else {
        catalog(home, DEFAULT_LANGUAGE).get(key).cloned()
    };
    let Some(text) = own.as_deref().or(english.as_deref()) else {
        tracing::debug!("i18n miss: key={key:?} lang={lang:?}");
        return key.to_string();
    };
    if args.is_empty() {
        return text.to_string();
    }
    if let (Some(own), Some(english)) = (own.as_deref(), english.as_deref()) {
        let dropped: Vec<&str> = placeholders(english)
            .difference(&placeholders(own))
            .copied()
            .collect();
        let filled = if dropped.is_empty() {
            fill(own, args)
        } else {
            Err(format!("it lacks {}", dropped.join(", ")))
        };
        match filled {
            Ok(filled) => return filled,
            Err(error) => {
                tracing::warn!("i18n: {lang} text for {key:?} unusable ({error}); using English");
            }
        }
    }
    let english = english.as_deref().unwrap_or(text);
    fill(english, args).unwrap_or_else(|error| {
        tracing::warn!("i18n format failed for {key:?} in {lang}: {error}");
        text.to_string()
    })
}

/// Names of the `{name}` placeholders in `text`.
fn placeholders(text: &str) -> BTreeSet<&str> {
    let mut names = BTreeSet::new();
    let mut rest = text;
    while let Some((_, after_open)) = rest.split_once('{') {
        rest = after_open;
        if let Some(after) = rest.strip_prefix('{') {
            rest = after;
            continue;
        }
        if let Some((candidate, _)) = rest.split_once('}') {
            if is_identifier(candidate) {
                names.insert(candidate);
            }
        }
    }
    names
}

fn is_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
        && bytes.all(|b| b == b'_' || b.is_ascii_alphanumeric())
}

/// Python's `str.format(**args)` for `{name}` fields, `{{` and `}}`. Any other field, a
/// stray brace or a name without a value is an error.
fn fill(text: &str, args: &[Arg]) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['{', '}']) {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        if let Some(after) = tail.strip_prefix("{{") {
            out.push('{');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("}}") {
            out.push('}');
            rest = after;
        } else if tail.starts_with('}') {
            return Err("single '}'".to_string());
        } else {
            let close = tail.find('}').ok_or("unclosed '{'")?;
            let name = &tail[1..close];
            if !is_identifier(name) {
                return Err(format!("unsupported field {{{name}}}"));
            }
            let (_, value) = args
                .iter()
                .find(|(arg, _)| *arg == name)
                .ok_or_else(|| format!("no value for {{{name}}}"))?;
            let _ = write!(out, "{value}");
            rest = &tail[close + 1..];
        }
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
#[path = "i18n_tests.rs"]
mod tests;
