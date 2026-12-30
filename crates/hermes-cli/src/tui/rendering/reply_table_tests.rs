// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::reply_format_tests::reply_lines;
use super::*;

/// The lines of a reply without their margin.
fn text(content: &str) -> Vec<String> {
    let lines = reply_lines(content);
    let lines = lines.iter().map(Line::to_string);
    lines.map(|line| line.replacen("    ", "", 1)).collect()
}

#[test]
fn a_table_lines_up_at_every_point_as_it_arrives() {
    let table = "| Label | Amount |\n| --- | --- |\n| G1 | **$48,210** |\n| 1A | -$4,382 |";
    let arrived = |lines: usize| {
        let lines: Vec<&str> = table.lines().take(lines).collect();
        text(&lines.join("\n"))
    };
    assert_eq!(arrived(1), ["│ Label │ Amount │"]);
    assert_eq!(arrived(2), ["│ Label │ Amount │", "├───────┼────────┤"]);
    assert_eq!(
        arrived(3),
        [
            "│ Label │  Amount │",
            "├───────┼─────────┤",
            "│ G1    │ $48,210 │",
        ]
    );
    assert_eq!(
        arrived(4),
        [
            "│ Label │  Amount │",
            "├───────┼─────────┤",
            "│ G1    │ $48,210 │",
            "│ 1A    │ -$4,382 │",
        ]
    );
    let first_dash = table.find('-').unwrap();
    for end in first_dash..table.len() {
        let lines = text(&table[..=end]);
        assert!(lines[0].ends_with(" Amount │"), "{lines:?}");
        assert!(lines[1].starts_with('├'), "{lines:?}");
        for line in &lines {
            assert_eq!(line.width(), lines[0].width(), "{lines:?}");
        }
        for row in &lines[2..] {
            assert!(row.starts_with('│'), "{lines:?}");
        }
    }
}

#[test]
fn blank_cells_stay_in_their_columns() {
    assert_eq!(
        text("| | 2025 | 2026 |\n|---|---|---|\n| Rent | | $300 |\n| Power | $1,200 | |"),
        [
            "│       │   2025 │ 2026 │",
            "├───────┼────────┼──────┤",
            "│ Rent  │        │ $300 │",
            "│ Power │ $1,200 │      │",
        ]
    );
}

#[test]
fn the_line_under_the_header_sets_the_alignment() {
    assert_eq!(
        text(concat!(
            "| Aaaaaa | Bbbbbb | Cccccc | Dddddd |\n",
            "| :--- | :---: | ---: | --- |\n",
            "| 12 | 34 | x | y |\n",
            "| 6 | 5 | 7 | 8 |",
        )),
        [
            "│ Aaaaaa │ Bbbbbb │ Cccccc │ Dddddd │",
            "├────────┼────────┼────────┼────────┤",
            "│ 12     │   34   │      x │ y      │",
            "│ 6      │   5    │      7 │ 8      │",
        ]
    );
}

#[test]
fn an_unmarked_column_of_amounts_is_aligned_right() {
    let row = |cells: &[&str]| {
        let body: String = cells.iter().map(|cell| format!("| {cell} |\n")).collect();
        text(&format!("| A wide header |\n| --- |\n{body}")).remove(2)
    };
    for cells in [
        &["48,210"][..],
        &["$4,382.10"],
        &["(1,200)"],
        &["-3.5%"],
        &["12"],
        &["-$ 5"],
        &["$(5)"],
        &["−5"],
        &["+5 %"],
        &["€5"],
        &["£5"],
        &["**$5**"],
        &["5*"],
        &["5", ""],
        &["5", "-"],
        &["5", "–"],
        &["5", "—"],
        // The start of an amount.
        &["5", "**$4"],
        &["5", "("],
    ] {
        let line = row(cells);
        assert!(line.starts_with("│  "), "{cells:?}: {line}");
        assert!(!line.ends_with("  │"), "{cells:?}: {line}");
    }
    for cells in [
        &["G1"][..],
        &["1A"],
        &["2025-26"],
        &["1.2.3"],
        &["01/07/2026"],
        &["12 days"],
        &["-"],
        &["5", "n/a"],
    ] {
        let line = row(cells);
        assert!(!line.starts_with("│  "), "{cells:?}: {line}");
        assert!(line.ends_with("  │"), "{cells:?}: {line}");
    }
}

#[test]
fn a_line_across_the_body_is_not_a_row_of_nil_amounts() {
    assert_eq!(
        text("| A | B |\n|-|-|\n| x --- y | 10 |\n| - | - |\n|---|---|\n| Total | 5 |"),
        [
            "│ A       │  B │",
            "├─────────┼────┤",
            "│ x --- y │ 10 │",
            "│ -       │  - │",
            "├─────────┼────┤",
            "│ Total   │  5 │",
        ]
    );
    assert_eq!(text("|---|---|"), ["├──┼──┤"]);
}

#[test]
fn wide_characters_take_2_columns() {
    assert_eq!(
        text("| 名前 | n |\n|---|---|\n| ab | 👍 |\n| 大阪市 | 1 |"),
        [
            "│ 名前   │ n  │",
            "├────────┼────┤",
            "│ ab     │ 👍 │",
            "│ 大阪市 │ 1  │",
        ]
    );
}

#[test]
fn short_rows_are_filled_and_long_rows_keep_their_cells() {
    assert_eq!(
        text("| A | B |\n|---|---|\n| x |\n| y | z | extra |\n|"),
        [
            "│ A │ B │       │",
            "├───┼───┼───────┤",
            "│ x │   │       │",
            "│ y │ z │ extra │",
            "│   │   │       │",
        ]
    );
}

#[test]
fn rows_without_borders_make_a_table() {
    assert_eq!(
        text("Label | Amount\n--- | ---\nG1 | 5\n1A | | x"),
        [
            "│ Label │ Amount │   │",
            "├───────┼────────┼───┤",
            "│ G1    │      5 │   │",
            "│ 1A    │        │ x │",
        ]
    );
    assert_eq!(
        text(concat!(
            " | 2025 | 2026\n--- | --- | ---\n",
            "Rent | $1 | $2\n | $5 | $6\n| Power | $7 | $8 |",
        )),
        [
            "│       │ 2025 │ 2026 │",
            "├───────┼──────┼──────┤",
            "│ Rent  │   $1 │   $2 │",
            "│       │   $5 │   $6 │",
            "│ Power │   $7 │   $8 │",
        ]
    );
}

#[test]
fn a_cell_is_cut_unless_it_is_a_link_or_alone_in_its_row() {
    assert_eq!(
        text(concat!(
            "| Item | 2025 |\n|---|---|\n",
            "| Current assets due within 12 months | |\n",
            "| A name that is 25 letters | $5 |\n",
            "| [report](docs/2026/annual.pdf) | $6 |",
        )),
        [
            "│ Item                                │ 2025 │",
            "├─────────────────────────────────────┼──────┤",
            "│ Current assets due within 12 months │      │",
            "│ A name that is 25 lette…            │   $5 │",
            "│ report (docs/2026/annual.pdf)       │   $6 │",
        ]
    );
}

#[test]
fn a_cell_longer_than_a_line_of_text_does_not_widen_its_column() {
    let table = |note: &str| text(&format!("| A | B |\n|---|---|\n| {note} |\n| x | 5 |"));
    let fits = "a".repeat(76);
    let lines = table(&fits);
    assert_eq!(lines[2], format!("│ {fits} │   │"));
    assert_eq!(lines[3], format!("│ {:76} │ 5 │", "x"));
    let long = "a".repeat(77);
    assert_eq!(
        table(&long),
        [
            "│ A │ B │",
            "├───┼───┤",
            &format!("│ {long} │   │"),
            "│ x │ 5 │",
        ]
    );
}

#[test]
fn a_runaway_row_does_not_fill_the_others() {
    // The header and the line under it have 1 cell, so each needs 1 less than the long row has.
    let table = |cells: usize| text(&format!("| A |\n|---|\n|{}", " |".repeat(cells)));
    let filled = table(5_001);
    assert_eq!(filled[0].width(), filled[2].width());
    let loose = table(5_002);
    assert_eq!(loose[..2], ["│ A │", "├──┤"]);
    assert_eq!(loose[2].matches('│').count(), 5_003);
}

#[test]
fn the_marker_of_a_list_item_is_not_a_header_cell() {
    assert_eq!(
        text("1. | Label | Amount |\n   |---|---|\n   | G1 | $5 |"),
        [
            "1.",
            "│ Label │ Amount │",
            "├───────┼────────┤",
            "│ G1    │     $5 │",
        ]
    );
    assert_eq!(
        text("1. Rent | $300\n---|---"),
        ["│ 1. Rent │ $300 │", "├─────────┼──────┤"]
    );
    assert_eq!(text("1. | a | b |"), ["│ 1. │ a │ b │"]);
}

#[test]
fn cells_are_as_wide_as_they_show() {
    let table = "| Item | Sum |\n|---|---|\n| a\\|b | 100 |\n| **Total** | `100` |";
    assert_eq!(
        text(table),
        [
            "│ Item  │ Sum │",
            "├───────┼─────┤",
            "│ a|b   │ 100 │",
            "│ Total │ 100 │",
        ]
    );
    let line = reply_lines(table).remove(3);
    let bold = line
        .spans
        .iter()
        .find(|span| span.style.add_modifier.contains(Modifier::BOLD));
    assert_eq!(bold.unwrap().content, "Total");
    let colors = Theme::default_theme().colors.to_ratatui_colors();
    for (shown, colour) in [
        ("    │", colors.status_bar_dim),
        ("Total", colors.status_bar_text),
        ("100", colors.accent),
    ] {
        let span = line.spans.iter().find(|span| span.content == shown);
        assert_eq!(span.unwrap().style.fg, Some(colour), "{shown}");
    }
}

#[test]
fn each_table_in_a_reply_has_its_own_columns() {
    assert_eq!(
        text("| A | B |\n|---|---|\n| long one | 1 |\n\n| C | D |\n|---|---|\n| x | y |\nEnd"),
        [
            "│ A        │ B │",
            "├──────────┼───┤",
            "│ long one │ 1 │",
            "│ C │ D │",
            "├───┼───┤",
            "│ x │ y │",
            "End",
        ]
    );
}

#[test]
fn numbered_tables_stay_apart_and_a_first_column_keeps_its_numbers() {
    let rows = "|---|---|\n| x | y |";
    assert_eq!(
        text(&format!("1. | A | B |\n{rows}\n2. | C | D |\n{rows}")),
        [
            "1.",
            "│ A │ B │",
            "├───┼───┤",
            "│ x │ y │",
            "2.",
            "│ C │ D │",
            "├───┼───┤",
            "│ x │ y │",
        ]
    );
    assert_eq!(
        text("No. | Item\n--- | ---\n1. | Rent\n2. | Power"),
        [
            "│ No. │ Item  │",
            "├─────┼───────┤",
            "│  1. │ Rent  │",
            "│  2. │ Power │",
        ]
    );
}

#[test]
fn another_block_or_a_hidden_line_is_not_a_row() {
    let table = "| A | B |\n|---|---|\n| x | y |";
    for block in [
        "# a | b",
        "> a | b",
        "- a | b",
        "  - a | b",
        "* a | b",
        "+ a | b",
        "2. a | b",
        "  2) a | b",
        "```a|b",
        "~~~a|b",
    ] {
        let lines = text(&format!("{table}\n{block}"));
        assert_eq!(lines[..3], text(table));
        assert_eq!(lines[3..], text(block));
    }
    assert_eq!(
        text("```\n| a | b |\n|---|---|\n```"),
        ["┌─ code", "│ | a | b |", "│ |---|---|", "└─ end code"]
    );
    assert_eq!(
        text("| A | B |\n|---|---|\nto=functions.memory a | b\n| long | y |"),
        [
            "│ A    │ B │",
            "├──────┼───┤",
            "│ long │ y │",
            "[internal orchestration scaffold hidden: 1 lines]",
        ]
    );
    assert_eq!(
        text("| A | B |\n|---|---|\n<tool_call>\n| long | y |"),
        ["│ A    │ B │", "├──────┼───┤", "│ long │ y │"]
    );
}

#[test]
fn text_with_a_stray_sign_is_not_a_table() {
    for plain in ["cat notes |", "| sort", "a ||", "| | a |", "|", "||"] {
        assert_eq!(text(plain), [plain]);
    }
    assert_eq!(text("a | b\n---"), ["│ a │ b │", "---"]);
    assert_eq!(text("Title\n|---|---|"), ["Title", "├──┼──┤"]);
    assert_eq!(
        text("a || b\nlonger | c"),
        ["│ a │  │ b │", "│ longer │ c │"]
    );
    assert_eq!(
        text("ls -a | wc\ncat x-y | sort"),
        ["│ ls -a │ wc │", "│ cat x-y │ sort │"]
    );
}
