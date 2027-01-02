// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[test]
fn select_hint_shows_the_option_count_and_propagates_a_full_output_buffer() {
    // The palette test changes the colour setting of the whole process.
    let _lock = crate::test_env_lock::lock();
    let mut output = Vec::new();
    render_select_hint(&mut output, &skin_colors(), 3).unwrap();
    assert!(std::str::from_utf8(&output)
        .unwrap()
        .contains("3 option(s)"));

    let mut limited = [0; 4];
    let err = render_select_hint(&mut limited.as_mut_slice(), &skin_colors(), 3).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WriteZero);
    assert_eq!(limited.as_slice(), &output[..4]);
}

#[test]
fn picker_text_sets_both_palette_colours_on_dark_and_light_skins() {
    let _lock = crate::test_env_lock::lock();
    let _env = crate::test_env_lock::EnvGuard::capture(&["HERMES_THEME"]);
    crossterm::style::force_color_output(true);
    let (black, platinum, gold, tyrian) = ("0;0;0", "229;228;226", "255;211;42", "102;2;60");
    for (skin, header, note, row) in [
        (
            "reformation",
            (gold, black),
            ("168;168;180", black),
            (black, gold),
        ),
        (
            "light",
            (tyrian, platinum),
            ("42;39;39", platinum),
            (platinum, tyrian),
        ),
    ] {
        std::env::set_var("HERMES_THEME", skin);
        // Each opening reads the settings afresh, so a changed skin shows.
        let colors = skin_colors();
        let mut output = Vec::new();
        render_header_line(&mut output, &colors, 0, "Title", 80).unwrap();
        render_note(&mut output, &colors, "Note").unwrap();
        render_current_row(&mut output, &colors, "Row").unwrap();
        let output = String::from_utf8(output).unwrap();
        for ((fg, bg), text) in [
            (header, "\x1b[1mTitle"),
            (note, "Note"),
            (row, "\x1b[1mRow"),
        ] {
            let styled = format!("\x1b[48;2;{bg}m\x1b[38;2;{fg}m{text}\x1b[");
            assert!(output.contains(&styled), "{skin}: {styled:?} in {output:?}");
        }
    }
}

#[test]
fn rows_start_below_the_header_and_only_the_current_one_is_marked() {
    let _lock = crate::test_env_lock::lock();
    crossterm::style::force_color_output(true);
    let mut output = Vec::new();
    let label = |i: usize| format!("item {i}");
    render_rows(&mut output, &skin_colors(), 4..7, 5, 80, label).unwrap();
    let output = String::from_utf8(output).unwrap();
    let rows: Vec<_> = output
        .split("\x1b[")
        .filter(|part| part.contains('H'))
        .collect();
    assert_eq!(rows, ["4;1H   item 4", "5;1H", "6;1H   item 6"]);
    assert_eq!(output.matches('❯').count(), 1);
    assert!(output.contains("\x1b[1m ❯ item 5\x1b["), "{output:?}");
}

#[test]
fn a_key_release_is_not_a_key_press() {
    let key = |kind| {
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Down,
            crossterm::event::KeyModifiers::NONE,
            kind,
        ))
    };
    assert_eq!(pressed_key(key(KeyEventKind::Press)), Some(KeyCode::Down));
    assert_eq!(pressed_key(key(KeyEventKind::Repeat)), Some(KeyCode::Down));
    assert_eq!(pressed_key(key(KeyEventKind::Release)), None);
}

#[test]
fn ctrl_c_cancels_menus_only_on_key_down() {
    let key = |ch, modifiers, kind| {
        pressed_key(Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(ch),
            modifiers,
            kind,
        )))
    };
    for (ch, modifiers) in [
        ('c', KeyModifiers::CONTROL),
        ('C', KeyModifiers::CONTROL | KeyModifiers::SHIFT),
        ('\u{3}', KeyModifiers::NONE),
    ] {
        assert_eq!(key(ch, modifiers, KeyEventKind::Press), Some(KeyCode::Esc));
        assert_eq!(key(ch, modifiers, KeyEventKind::Release), None);
    }
    for (ch, modifiers) in [('c', KeyModifiers::NONE), ('d', KeyModifiers::CONTROL)] {
        assert_eq!(
            key(ch, modifiers, KeyEventKind::Press),
            Some(KeyCode::Char(ch))
        );
    }
}

#[test]
fn an_enter_from_before_the_list_was_there_chooses_nothing() {
    let now = Instant::now();
    let hour = std::time::Duration::from_secs(3600);
    let read = |key, mut from: Option<Instant>| (without_early_enter(Some(key), &mut from), from);
    let later = Some(now + hour);
    assert_eq!(read(KeyCode::Down, later), (Some(KeyCode::Down), later));
    // A held Enter keeps coming, so each early one starts the half second again.
    let (key, from) = read(KeyCode::Enter, later);
    let rest = from.unwrap() - now;
    assert_eq!(key, None);
    assert!(
        rest >= std::time::Duration::from_millis(500) && rest < hour,
        "{rest:?}"
    );
    for usable in [None, Some(now - std::time::Duration::from_millis(1))] {
        assert_eq!(read(KeyCode::Enter, usable), (Some(KeyCode::Enter), usable));
        assert_eq!(read(KeyCode::Down, usable), (Some(KeyCode::Down), usable));
    }
}

#[test]
fn embedded_search_confirms_the_original_row_after_ranking_and_navigation() {
    use KeyCode::*;
    let models = ["alpha", "alphabet", "better", "Beta"].map(String::from);
    let cases: &[(&[KeyCode], usize)] = &[(&[], 3), (&[Down], 2), (&[Up], 1), (&[Up, Down], 3)];
    for &(keys, expected) in cases {
        let mut list = SelectList::new(&models, 0, SelectMode::Embedded);
        for key in "bet".chars().map(Char).chain(keys.iter().copied()) {
            assert!(list.step(key).is_none());
        }
        assert_eq!(list.rows, [3, 2, 1]);
        let chosen = list.step(Enter).expect("matching model");
        assert!(chosen.confirmed);
        assert_eq!(chosen.index, expected);
    }
}

#[test]
fn model_search_ranks_names_above_details_and_fuzzy_matches() {
    let models = [
        ("beast", ""),
        ("better", ""),
        ("bet", ""),
        ("alphabet", ""),
        ("model", "BET"),
        ("b-e-t", ""),
        ("be-t", ""),
        ("Beta", ""),
        ("boat", ""),
    ];
    assert_eq!(
        crate::tui::ranked_picker_indices(" bet ", models.into_iter()),
        [2, 7, 1, 3, 4, 5, 6, 0]
    );
}

#[test]
fn embedded_search_shows_the_query_and_only_rows_that_can_be_confirmed() {
    let _lock = crate::test_env_lock::lock();
    let colors = skin_colors();
    let models = ["alpha", "beta"].map(String::from);
    let mut list = SelectList::new(&models, 0, SelectMode::Embedded);
    let draw = |list: &mut SelectList<'_>, width| {
        let mut output = Vec::new();
        list.draw(&mut output, &colors, "Models", (width, 24))
            .unwrap();
        String::from_utf8(output).unwrap()
    };
    assert!(draw(&mut list, 80).contains("/ before j, k or q"));
    assert!(draw(&mut list, 59).contains("↑↓ move"));
    assert!(draw(&mut list, 60).contains("↑↓ navigate"));
    let mut standalone = SelectList::new(&models, 0, SelectMode::Plain);
    assert!(draw(&mut standalone, 40).contains("↑↓ navigate"));
    for ch in "bet".chars() {
        assert!(list.step(KeyCode::Char(ch)).is_none());
    }
    assert!(list.step(KeyCode::Char('\x7f')).is_none());
    assert_eq!(list.query.as_deref(), Some("bet"));
    let frame = draw(&mut list, 40);
    assert!(frame.contains("Search: bet"));
    assert!(frame.contains("❯ beta"));
    assert!(frame.contains("showing 1-1 of 1"));
    assert!(!frame.contains("alpha"));
    assert!(list.step(KeyCode::Char('x')).is_none());
    let empty = draw(&mut list, 40);
    assert!(empty.contains("No matches"));
    assert!(!empty.contains('❯'));
    assert!(!empty.contains("beta"));
    assert!(!empty.contains("showing"));
    assert_eq!(search_line("abc模型", 2), "型");
    assert_eq!(search_line("abc模型", 12), "Search: 模型");
    assert_eq!(search_line("abcde\u{301}", 10), "Search: de\u{301}");
}

#[test]
fn empty_search_cannot_confirm_and_can_be_edited_or_cancelled() {
    use KeyCode::*;
    let models = ["alpha", "模型", "omega"].map(String::from);
    let mut list = SelectList::new(&models, 2, SelectMode::Embedded);
    for ch in "模e\u{301}".chars() {
        assert!(list.step(Char(ch)).is_none());
    }
    for key in [Enter, Up, Down, Enter] {
        assert!(list.step(key).is_none());
        assert!(list.rows.is_empty());
    }
    assert!(list.step(Backspace).is_none());
    assert_eq!(list.rows, [1]);
    let chosen = list.step(Enter).expect("one match");
    assert!(chosen.confirmed);
    assert_eq!(chosen.index, 1);
    assert!(list.step(Char('x')).is_none());
    let cancelled = list.step(Esc).expect("cancel without matches");
    assert!(!cancelled.confirmed);
    assert_eq!(cancelled.index, 2);
}

#[test]
fn embedded_shortcuts_are_literal_after_slash_or_inside_a_query() {
    use KeyCode::*;
    let providers = ["plain", "qjk", "kqj", "jkq"].map(String::from);
    for (index, name) in providers.iter().enumerate().skip(1) {
        let mut list = SelectList::new(&providers, 0, SelectMode::Embedded);
        for ch in format!("/{name}").chars() {
            assert!(list.step(Char(ch)).is_none());
        }
        assert_eq!(list.rows, [index]);
        let chosen = list.step(Enter).expect("literal provider");
        assert!(chosen.confirmed);
        assert_eq!(chosen.index, index);
    }
    let mut list = SelectList::new(&providers, 2, SelectMode::Embedded);
    for key in [Backspace, Char('p'), Backspace, Char('j')] {
        assert!(list.step(key).is_none());
    }
    assert_eq!(list.cursor, 3);
    assert!(list.step(Char('k')).is_none());
    assert_eq!(list.cursor, 2);
    let cancelled = list.step(Char('q')).expect("bare q cancels");
    assert!(!cancelled.confirmed);
    assert_eq!(cancelled.index, 2);
}

#[test]
fn provider_search_does_not_match_letters_scattered_through_descriptions() {
    use KeyCode::*;
    let labels = [
        "Cloud (optional local language models available locally via proxy)",
        "Ollama Local (no key required)",
    ]
    .map(String::from);
    let names = ["Cloud", "Ollama Local"];
    let mut list = SelectList::new(&labels, 0, SelectMode::Searchable(Some(&names)));
    for ch in "ollama lx".chars() {
        assert!(list.step(Char(ch)).is_none());
    }
    assert!(list.rows.is_empty());
    assert!(list.step(Enter).is_none());
    assert!(list.step(Backspace).is_none());
    assert_eq!(list.step(Enter).unwrap().index, 1);
    let mut detail = SelectList::new(&labels, 1, SelectMode::Searchable(Some(&names)));
    for ch in "proxy".chars() {
        assert!(detail.step(Char(ch)).is_none());
    }
    assert_eq!(detail.step(Enter).unwrap().index, 0);
}

#[test]
fn clearing_a_provider_filter_restores_the_initial_choice() {
    use KeyCode::*;
    let providers = ["LocalAI", "Ollama Local", "Custom"].map(String::from);
    let mut list = SelectList::new(&providers, 2, SelectMode::Searchable(None));
    for key in "oll".chars().map(Char) {
        assert!(list.step(key).is_none());
    }
    assert_eq!(list.rows, [1]);
    for _ in 0..3 {
        assert!(list.step(Backspace).is_none());
    }
    assert_eq!(list.rows, [0, 1, 2]);
    let chosen = list.step(Enter).expect("initial provider");
    assert!(chosen.confirmed);
    assert_eq!(chosen.index, 2);
}

#[test]
fn standalone_selection_still_ignores_typing() {
    use KeyCode::*;
    let items = ["alpha", "beta"].map(String::from);
    let mut list = SelectList::new(&items, 0, SelectMode::Plain);
    for key in [Char('b'), Char('/'), Backspace, Char('x')] {
        assert!(list.step(key).is_none());
    }
    let chosen = list.step(Enter).expect("unfiltered selection");
    assert!(chosen.confirmed);
    assert_eq!(chosen.index, 0);
}

#[test]
fn pasted_text_filters_searchable_lists_without_shortcuts_or_control_chars() {
    let models = ["alpha", "beta", "qwen"].map(String::from);
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    let mut list = SelectList::new(&models, 0, SelectMode::Embedded);
    assert!(list.step_event(key(KeyCode::Down), &mut None).is_none());
    assert_eq!(list.cursor, 1);
    assert!(list
        .step_event(Event::Paste("\r\n".into()), &mut None)
        .is_none());
    assert_eq!(list.cursor, 1);
    assert_eq!(list.query.as_deref(), Some(""));
    assert!(list
        .step_event(Event::Paste("qwen\n".into()), &mut None)
        .is_none());
    assert_eq!(list.query.as_deref(), Some("qwen"));
    assert_eq!(list.rows, [2]);
    let mut future = Some(Instant::now() + std::time::Duration::from_secs(60));
    assert!(list.step_event(key(KeyCode::Enter), &mut future).is_none());
    let chosen = list
        .step_event(key(KeyCode::Enter), &mut None)
        .expect("pasted match");
    assert!(chosen.confirmed);
    assert_eq!(chosen.index, 2);

    let mut plain = SelectList::new(&models, 0, SelectMode::Plain);
    assert!(plain
        .step_event(Event::Paste("beta".into()), &mut None)
        .is_none());
    let kept = plain
        .step_event(key(KeyCode::Enter), &mut None)
        .expect("plain selection");
    assert!(kept.confirmed);
    assert_eq!(kept.index, 0);
}

#[test]
fn test_checklist_result_default() {
    let result = ChecklistResult {
        selected: HashSet::new(),
        confirmed: true,
    };
    assert!(result.confirmed);
    assert!(result.selected.is_empty());
}

#[test]
fn empty_checklist_confirms_without_requesting_status() {
    let status = |_: &HashSet<usize>| -> String { panic!("empty checklist requested status") };
    let result = curses_checklist("Test", &[], &HashSet::new(), Some(&status));
    assert!(result.confirmed);
    assert!(result.selected.is_empty());
}

#[test]
fn test_curses_select_empty_items() {
    let result = curses_select("Select", &[], 0);
    assert!(!result.confirmed);
    assert_eq!(result.index, 0);
}

#[test]
fn numbered_pickers_preserve_selection_and_handle_piped_input() {
    if !crate::isolated_test_profile::enter_with_input(
        "checklist::tests::numbered_pickers_preserve_selection_and_handle_piped_input",
        b"invalid\n99\n1\n2\n\n1\n\n99\n2\n\ninvalid\n",
    ) {
        return;
    }
    assert!(!atty_is_tty());
    let items = ["Daily report".into(), "Weekly summary".into()];
    let selections = std::cell::RefCell::new(Vec::new());
    let status = |selected: &HashSet<usize>| {
        selections.borrow_mut().push(selected.clone());
        format!("Selected {}", selected.len())
    };
    let result = curses_checklist("Reports", &items, &HashSet::from([0]), Some(&status));
    assert!(result.confirmed);
    assert_eq!(result.selected, HashSet::from([1]));
    let selections = selections.into_inner();
    assert_eq!(selections.first(), Some(&HashSet::from([0])));
    assert!(selections.iter().any(HashSet::is_empty));
    assert_eq!(selections.last(), Some(&HashSet::from([1])));

    let selected = curses_select("Choose a report", &items, 1);
    assert!(selected.confirmed);
    assert_eq!(selected.index, 0);

    let default = curses_select_embedded("Keep a report", &items, 99);
    assert!(default.confirmed);
    assert_eq!(default.index, 1);

    let invalid = curses_select_embedded("Choose a report", &items, 0);
    assert!(!invalid.confirmed);
    assert_eq!(invalid.index, 0);

    let chosen = searchable_select("Provider", &items, None, 0);
    assert!(chosen.confirmed);
    assert_eq!(chosen.index, 1);
    let default = searchable_select("Model", &items, None, 99);
    assert!(default.confirmed);
    assert_eq!(default.index, 1);
    let cancelled = searchable_select("Model", &items, None, 1);
    assert!(!cancelled.confirmed);
    assert_eq!(cancelled.index, 1);
}

#[test]
fn sanitize_display_text_flattens_multiline_labels() {
    let raw = "line1\nline2\tline3\rline4";
    let clean = sanitize_display_text(raw);
    assert_eq!(clean, "line1 line2 line3 line4");
}
