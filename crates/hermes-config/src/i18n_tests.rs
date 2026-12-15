//! Catalogue parity, language resolution, overlays, placeholders and the call sites that
//! read the catalogue.

use super::*;
use std::sync::Mutex as StdMutex;

const RETRY: &str = "gateway.retry.no_previous";
const RETRY_EN: &str = "No previous message to retry.";
const RETRY_DE: &str = "Keine vorherige Nachricht zum Wiederholen.";
const RETRY_FR: &str = "Aucun message précédent à réessayer.";
const HEADER: &str = "approval.dangerous_header";

fn home() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn write_overlay(home: &Path, name: &str, contents: &[u8]) {
    std::fs::create_dir_all(home.join("locales")).unwrap();
    std::fs::write(home.join("locales").join(name), contents).unwrap();
}

fn bundled(lang: &str) -> HashMap<String, String> {
    let (_, text) = BUNDLED.iter().find(|(id, _)| *id == lang).unwrap();
    parse_catalog(text).unwrap()
}

#[derive(Clone, Default)]
struct Logs(Arc<StdMutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `run`'s result and the warnings it logged on this thread.
fn with_logs<R>(run: impl FnOnce() -> R) -> (R, String) {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let result = tracing::subscriber::with_default(subscriber, run);
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    (result, text)
}

#[test]
fn bundled_catalogues_match_english() {
    let english = bundled("en");
    assert!(english.len() > 3_000, "{} English keys", english.len());
    assert_eq!(english[RETRY], RETRY_EN);
    for (lang, _) in BUNDLED {
        let catalogue = bundled(lang);
        let mut missing: Vec<_> = english
            .keys()
            .filter(|key| !catalogue.contains_key(*key))
            .collect();
        missing.sort();
        assert!(missing.is_empty(), "{lang} lacks {missing:?}");
        assert_eq!(catalogue.len(), english.len(), "{lang} has extra keys");
        for (key, text) in &english {
            assert_eq!(
                placeholders(&catalogue[key]),
                placeholders(text),
                "{lang} {key}"
            );
        }
    }
    let h = home();
    for lang in ["en", "fr"] {
        for (key, needle) in [
            ("cli.commands.diff.not_enabled", "{ enabled: true }"),
            ("cli.commands.rollback.not_enabled", "{ enabled: true }"),
            ("tips.t256", "{telegram: {tool_progress: all}}"),
        ] {
            assert!(
                translate(h.path(), lang, key, &[]).contains(needle),
                "{lang} {key}"
            );
        }
    }
}

#[test]
fn language_names_resolve_as_upstream() {
    let home = home();
    let h = home.path();
    for (value, want) in [
        ("de", Some("de")),
        (" DE ", Some("de")),
        ("zh_CN", Some("zh")),
        ("zh-TW", Some("zh-hant")),
        ("ZH-Hant", Some("zh-hant")),
        ("Traditional_Chinese", Some("zh-hant")),
        ("chinese", Some("zh")),
        ("Español", Some("es")),
        ("pt-BR", Some("pt")),
        ("es-419", Some("es")),
        ("en-AU", Some("en")),
        ("klingon", None),
        ("", None),
        ("../de", None),
    ] {
        assert_eq!(resolve_language_id(value, h).as_deref(), want, "{value:?}");
    }
    assert_eq!(normalize_lang("klingon", h), "en");
    assert_eq!(normalize_lang("ja-JP", h), "ja");
}

#[test]
fn language_ids_cannot_name_a_path() {
    for id in ["en", "ast", "zh-hant", "es-419", "de-ch", "de-abcdefgh"] {
        assert!(is_language_id(id), "{id}");
    }
    for id in [
        "",
        "e",
        "engl",
        "DE",
        "d1",
        "de-",
        "de-a",
        "de-abcdefghi",
        "de-AT",
        "../de",
        "..",
        "de/..",
        "a/b",
        "a\\b",
        "de.tui",
        "de_at",
    ] {
        assert!(!is_language_id(id), "{id:?}");
    }

    let home = home();
    let h = home.path();
    std::fs::write(
        h.join("x.yaml"),
        "gateway:\n  retry:\n    no_previous: outside\n",
    )
    .unwrap();
    assert_eq!(translate(h, "../x", RETRY, &[]), RETRY_EN);
    assert_eq!(resolve_language_id("../x", h), None);
}

#[test]
fn overlay_files_name_languages() {
    let _guard = crate::managed_gateway::test_lock::lock();
    let home = home();
    let h = home.path();
    write_overlay(h, "pl.yaml", b"a: b\n");
    write_overlay(h, "pl.tui.yaml", b"a: b\n");
    write_overlay(h, "QQ1.yaml", b"a: b\n");
    write_overlay(h, "sv.yml", b"a: b\n");
    write_overlay(h, "notes.txt", b"a: b\n");
    std::fs::create_dir_all(h.join("locales/fi.yaml")).unwrap();
    let ids: Vec<String> = overlay_languages(h).iter().cloned().collect();
    assert_eq!(ids, ["pl"]);
    assert_eq!(resolve_language_id("pl-PL", h).as_deref(), Some("pl"));
    assert_eq!(resolve_language_id("fi", h), None);
    assert!(overlay_languages(&h.join("absent")).is_empty());
}

#[test]
fn overlay_wins_key_by_key_and_english_fills_the_rest() {
    let _guard = crate::managed_gateway::test_lock::lock();
    let home = home();
    let h = home.path();
    write_overlay(
        h,
        "de.yaml",
        "gateway:\n  retry:\n    no_previous: Overlay\n".as_bytes(),
    );
    write_overlay(
        h,
        "pl.yaml",
        "gateway:\n  undo:\n    nothing: Nic\n".as_bytes(),
    );
    assert_eq!(translate(h, "de", RETRY, &[]), "Overlay");
    assert_eq!(
        translate(h, "de", "gateway.undo.nothing", &[]),
        "Nichts zum Rückgängigmachen."
    );
    assert_eq!(translate(h, "pl", "gateway.undo.nothing", &[]), "Nic");
    assert_eq!(translate(h, "pl", RETRY, &[]), RETRY_EN);
    assert_eq!(translate(h, "fr", RETRY, &[]), RETRY_FR);
    assert_eq!(translate(h, "de", "no.such.key", &[]), "no.such.key");
    assert_eq!(
        translate(h, "de", "no.such.key", &[("x", &1)]),
        "no.such.key"
    );
}

#[test]
fn english_overlays_cannot_change_the_background_fields() {
    let _guard = crate::managed_gateway::test_lock::lock();
    let home = home();
    let h = home.path();
    let key = "gateway.background.started";
    let args: &[Arg] = &[("preview", &"sum up"), ("task_id", &"bg_1")];
    let original = translate(h, "en", key, args);
    assert!(original.contains("Task ID: bg_1"));
    for bad in [
        "{preview}",
        "{preview} {task_id} {other}",
        "{preview} {task_id} }",
    ] {
        write_overlay(
            h,
            "en.yaml",
            format!("gateway.background.started: '{bad}'\ngateway.retry.no_previous: Custom\n")
                .as_bytes(),
        );
        reset_language_cache(h);
        assert_eq!(translate(h, "en", key, args), original);
        assert_eq!(translate(h, "pl", key, args), original);
        assert_eq!(translate(h, "en", RETRY, &[]), "Custom");
        write_overlay(h, "fr.yaml", b"gateway.background.started: '{preview}'\n");
        assert_eq!(translate(h, "fr", key, args), original);
        assert!(translate(h, "de", key, args).contains("bg_1"));
    }
    write_overlay(
        h,
        "en.yaml",
        b"gateway.background.started: '{task_id}: {preview}'\n",
    );
    reset_language_cache(h);
    for lang in ["en", "pl", "fr"] {
        assert_eq!(translate(h, lang, key, args), "bg_1: sum up");
    }
}

#[test]
fn concurrent_first_reads_warn_once() {
    let _guard = crate::managed_gateway::test_lock::lock();
    let home = home();
    let h = home.path();
    write_overlay(h, "de.yaml", b"bad: [\n");
    let start = std::sync::Barrier::new(8);
    let (_, logs) = with_logs(|| {
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    tracing::dispatcher::with_default(&dispatch, || {
                        start.wait();
                        assert_eq!(translate(h, "de", RETRY, &[]), RETRY_DE);
                    })
                });
            }
        });
    });
    assert_eq!(
        logs.matches("Failed to load the i18n overlay").count(),
        1,
        "{logs}"
    );
}

#[test]
fn an_unreadable_overlay_warns_but_a_missing_file_does_not() {
    let _guard = crate::managed_gateway::test_lock::lock();
    let home = home();
    let h = home.path();
    std::fs::create_dir_all(h.join("locales/de.yaml")).unwrap();
    let (text, logs) = with_logs(|| translate(h, "de", RETRY, &[]));
    assert_eq!(text, RETRY_DE);
    assert!(logs.contains("expected a regular file"), "{logs}");
    // Windows reports a non-directory parent as NotFound.
    #[cfg(unix)]
    {
        let other = self::home();
        std::fs::write(other.path().join("locales"), b"not a directory").unwrap();
        let (text, logs) = with_logs(|| translate(other.path(), "en", RETRY, &[]));
        assert_eq!(text, RETRY_EN);
        assert!(logs.contains("Failed to load the i18n overlay"), "{logs}");
    }
}

#[test]
fn a_malformed_overlay_falls_back_to_bundled_text_and_logs_once() {
    let _guard = crate::managed_gateway::test_lock::lock();
    let home = home();
    let h = home.path();
    write_overlay(h, "de.yaml", b"gateway: [unclosed\n");
    let (texts, logs) = with_logs(|| {
        [
            translate(h, "de", RETRY, &[]),
            translate(h, "de", RETRY, &[]),
        ]
    });
    assert_eq!(texts, [RETRY_DE, RETRY_DE]);
    assert_eq!(
        logs.matches("Failed to load the i18n overlay").count(),
        1,
        "{logs}"
    );

    for (lang, contents) in [
        ("fr", b"- a list\n- not a mapping\n".as_slice()),
        ("es", b"just text\n".as_slice()),
        (
            "it",
            b"gateway: {retry: {no_previous: \"\xff\xfe\"}}\n".as_slice(),
        ),
    ] {
        let home = self::home();
        write_overlay(home.path(), &format!("{lang}.yaml"), contents);
        let (text, logs) = with_logs(|| translate(home.path(), lang, RETRY, &[]));
        assert_eq!(text, bundled(lang)[RETRY], "{lang}");
        assert_eq!(logs.matches("i18n overlay").count(), 1, "{lang}: {logs}");
    }

    let clean = self::home();
    write_overlay(clean.path(), "ja.yaml", b"# only a comment\n");
    let (text, logs) = with_logs(|| translate(clean.path(), "ko", RETRY, &[]));
    assert_eq!(text, bundled("ko")[RETRY]);
    assert_eq!(logs, "");
    let (text, logs) = with_logs(|| translate(clean.path(), "ja", RETRY, &[]));
    assert_eq!(text, bundled("ja")[RETRY]);
    assert_eq!(logs, "");
}

#[test]
fn overlay_keys_and_leaves_that_are_not_text_are_dropped() {
    let flat = parse_catalog("\u{feff}a:\n  b: text\n  n: 3\n  l: [x]\n  t: true\n1: one\nc: ''\n")
        .unwrap();
    let mut keys: Vec<_> = flat.keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["a.b", "c"]);
    assert_eq!(flat["a.b"], "text");
    assert_eq!(parse_catalog("").unwrap(), HashMap::new());
}

#[test]
fn every_alias_names_a_bundled_catalogue() {
    for (name, id) in ALIASES {
        assert!(
            BUNDLED.iter().any(|(bundled, _)| bundled == id),
            "{name} -> {id}"
        );
    }
}

#[test]
fn an_unclosed_brace_names_no_placeholder() {
    assert!(placeholders("left {open").is_empty());
    assert_eq!(placeholders("{a} then {b"), BTreeSet::from(["a"]));
    assert!(placeholders(&"{x".repeat(100_000)).is_empty());
    assert_eq!(
        placeholders("left {open {inner}"),
        BTreeSet::from(["inner"])
    );
}

#[test]
fn placeholders_are_filled_as_python_formats_them() {
    let n = 3;
    assert_eq!(
        fill("{a} and {_b1}, {{a}} }}", &[("a", &"x"), ("_b1", &n)]).as_deref(),
        Ok("x and 3, {a} }")
    );
    assert_eq!(fill("plain", &[("a", &1)]).as_deref(), Ok("plain"));
    for text in [
        "{0}",
        "{1a}",
        "{a-b}",
        "{a!r}",
        "{a:>3}",
        "{}",
        "a}b",
        "a{b",
        "{missing}",
    ] {
        assert!(fill(text, &[("a", &1)]).is_err(), "{text}");
    }
    let names: Vec<_> = placeholders("a {x} {{y}} {z:>3} {} {_w} {x}")
        .into_iter()
        .collect();
    assert_eq!(names, ["_w", "x"]);
}

#[test]
fn a_translation_that_cannot_be_filled_never_loses_the_value() {
    let _guard = crate::managed_gateway::test_lock::lock();
    let home = home();
    let h = home.path();
    let cmd: &dyn Display = &"rm -rf /";
    assert_eq!(
        translate(h, "de", HEADER, &[("description", cmd)]),
        "⚠️  GEFÄHRLICHER BEFEHL: rm -rf /"
    );

    write_overlay(h, "de.yaml", b"approval:\n  dangerous_header: Achtung\n");
    reset_language_cache(h);
    let (text, logs) = with_logs(|| translate(h, "de", HEADER, &[("description", cmd)]));
    assert_eq!(text, "⚠️  DANGEROUS COMMAND: rm -rf /");
    assert!(logs.contains("lacks description"), "{logs}");

    write_overlay(
        h,
        "fr.yaml",
        b"approval:\n  dangerous_header: \"{description} {inconnu}\"\n",
    );
    let (text, logs) = with_logs(|| translate(h, "fr", HEADER, &[("description", cmd)]));
    assert_eq!(text, "⚠️  DANGEROUS COMMAND: rm -rf /");
    assert!(logs.contains("no value for {inconnu}"), "{logs}");

    let (text, logs) = with_logs(|| translate(h, "en", HEADER, &[("other", cmd)]));
    assert_eq!(text, "⚠️  DANGEROUS COMMAND: {description}");
    assert!(logs.contains("format failed"), "{logs}");

    write_overlay(
        h,
        "pl.yaml",
        b"greet: \"Hej {name}\"\nraw: \"{{b}} { x }\"\n",
    );
    assert_eq!(translate(h, "pl", "greet", &[("other", cmd)]), "Hej {name}");
    assert_eq!(
        translate(h, "pl", "greet", &[("name", cmd)]),
        "Hej rm -rf /"
    );
    // Without values the text is not formatted at all, as upstream.
    let (text, logs) = with_logs(|| translate(h, "pl", "raw", &[]));
    assert_eq!(text, "{{b}} { x }");
    assert_eq!(logs, "");
}

#[test]
fn reset_forgets_only_that_home() {
    let _guard = crate::managed_gateway::test_lock::lock();
    let (a, b) = (home(), home());
    for home in [&a, &b] {
        write_overlay(
            home.path(),
            "de.yaml",
            b"gateway: {retry: {no_previous: one}}\n",
        );
        assert_eq!(translate(home.path(), "de", RETRY, &[]), "one");
        assert_eq!(resolve_language_id("pl", home.path()), None);
        write_overlay(
            home.path(),
            "de.yaml",
            b"gateway: {retry: {no_previous: two}}\n",
        );
        write_overlay(home.path(), "pl.yaml", b"a: b\n");
    }
    reset_language_cache(a.path());
    assert_eq!(translate(a.path(), "de", RETRY, &[]), "two");
    assert_eq!(resolve_language_id("pl", a.path()).as_deref(), Some("pl"));
    assert_eq!(translate(b.path(), "de", RETRY, &[]), "one");
    assert_eq!(resolve_language_id("pl", b.path()), None);
}

#[test]
fn hermes_language_overrides_display_language() {
    let _guard = crate::managed_gateway::test_lock::lock();
    let saved = [
        "HERMES_HOME",
        "HERMES_LANGUAGE",
        "HERMES_IGNORE_USER_CONFIG",
    ]
    .map(|k| (k, std::env::var_os(k)));
    let home = home();
    let h = home.path();
    // SAFETY: tests that change the environment hold the crate's test lock.
    unsafe {
        std::env::set_var("HERMES_HOME", h);
        std::env::remove_var("HERMES_LANGUAGE");
    }
    assert_eq!(t(RETRY, &[]), RETRY_EN);

    crate::set_user_config_value(h, "display.language", "de").unwrap();
    assert_eq!(t(RETRY, &[]), RETRY_DE);

    for (env, want) in [
        ("fr", RETRY_FR),
        ("FR_ca", RETRY_FR),
        ("", RETRY_DE),
        ("klingon", RETRY_EN),
        ("../de", RETRY_EN),
    ] {
        // SAFETY: as above.
        unsafe { std::env::set_var("HERMES_LANGUAGE", env) };
        assert_eq!(t(RETRY, &[]), want, "HERMES_LANGUAGE={env:?}");
    }

    // SAFETY: as above.
    unsafe { std::env::remove_var("HERMES_LANGUAGE") };
    crate::set_user_config_value(h, "display.language", "klingon").unwrap();
    assert_eq!(t(RETRY, &[]), RETRY_EN);
    crate::set_user_config_value(h, "display.language", "true").unwrap();
    assert_eq!(t(RETRY, &[]), RETRY_EN);

    write_overlay(h, "en.yaml", b"gateway.retry.no_previous: Custom\n");
    write_overlay(h, "pl.yaml", b"gateway.retry.no_previous: Inne\n");
    reset_language_cache(h);
    assert_eq!(t(RETRY, &[]), "Custom");
    assert_eq!(resolve_language_id("pl", h).as_deref(), Some("pl"));
    // SAFETY: as above.
    unsafe { std::env::set_var("HERMES_IGNORE_USER_CONFIG", "1") };
    let ignored = t(RETRY, &[]);
    let custom = resolve_language_id("pl", h);
    // SAFETY: as above.
    unsafe { std::env::remove_var("HERMES_IGNORE_USER_CONFIG") };
    assert_eq!(ignored, RETRY_EN);
    assert_eq!(custom, None);
    assert_eq!(t(RETRY, &[]), "Custom");

    for (key, value) in saved {
        // SAFETY: as above.
        unsafe {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// Every converted call site: its key, sample values and the English text the code printed
/// before it read the catalogue. A new call site needs a row here.
#[allow(clippy::type_complexity)]
const CALL_SITES: &[(&str, &[(&str, &str)], &str)] = &[
    ("gateway.retry.no_previous", &[], "No previous message to retry."),
    ("gateway.undo.nothing", &[], "Nothing to undo."),
    ("gateway.model.provider_label", &[("provider", "openrouter")], "Provider: openrouter"),
    (
        "gateway.background.started",
        &[("preview", "sum up"), ("task_id", "bg_1")],
        "🔄 Background task started: \"sum up\"\nTask ID: bg_1\nYou can keep chatting — results will appear when done.",
    ),
    ("gateway.queue.usage", &[], "Usage: /queue <prompt>"),
    ("gateway.steer.usage", &[], "Usage: /steer <prompt>"),
    ("platform.discord.picker.switching", &[("model", "gpt-5.4")], "Switching to `gpt-5.4`..."),
    ("platform.discord.command.thread.failed", &[("error", "nope")], "Failed to create thread: nope"),
    (
        "gateway.model.err_switch_failed",
        &[("model", "a:b"), ("error", "boom"), ("current", "c:d")],
        "Model switch to a:b failed (boom); staying on c:d.",
    ),
    ("cli.model.switch_cancelled", &[], "Model switch cancelled."),
    ("cli.commands.snapshot.nothing_to_snapshot", &[], "No state files found to snapshot."),
    ("cli.billing.not_logged_in", &[], "Not logged into Nous Portal."),
    ("cli.billing.monthly_spend_limit", &[], "Monthly spend limit"),
    ("cli.billing.default_ceiling_suffix", &[], " (default ceiling)"),
    ("gateway.diff.no_changes", &[], "No changes."),
    ("platform.teams.summary.title", &[("meeting_id", "m-42")], "Meeting m-42"),
    ("platform.teams.summary.heading", &[], "Summary"),
    ("platform.teams.summary.empty", &[], "No summary available."),
    ("platform.teams.summary.none_item", &[], "None"),
    ("platform.teams.summary.risks", &[], "Risks"),
    ("cli.tui.secret_prompt", &[("var_name", "API_KEY")], "Enter value for API_KEY"),
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// The literal key of every `i18n::t(` call in the workspace's crates.
fn keys_used_in_rust() -> BTreeSet<String> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    rust_files(crates, &mut files);
    let mut keys = BTreeSet::new();
    let call = "i18n::t(";
    for file in files {
        if file.ends_with("hermes-config/src/i18n_tests.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for (at, _) in text.match_indices(call) {
            let rest = text[at + call.len()..].trim_start();
            let literal = rest.strip_prefix('"').unwrap_or_else(|| {
                panic!("{}: catalogue keys must be string literals", file.display())
            });
            keys.insert(literal[..literal.find('"').unwrap()].to_string());
        }
    }
    keys
}

#[test]
fn every_key_used_in_rust_is_in_english_and_renders_the_old_text() {
    let english = bundled("en");
    let used = keys_used_in_rust();
    let missing: Vec<_> = used
        .iter()
        .filter(|key| !english.contains_key(*key))
        .collect();
    assert!(missing.is_empty(), "not in en.yaml: {missing:?}");
    let listed: BTreeSet<String> = CALL_SITES.iter().map(|(key, ..)| key.to_string()).collect();
    assert_eq!(
        used, listed,
        "CALL_SITES must list exactly the keys Rust uses"
    );

    let home = home();
    for (key, values, old) in CALL_SITES {
        let args: Vec<Arg> = values
            .iter()
            .map(|(name, value)| (*name, value as &dyn Display))
            .collect();
        assert_eq!(translate(home.path(), "en", key, &args), *old, "{key}");
    }
}
