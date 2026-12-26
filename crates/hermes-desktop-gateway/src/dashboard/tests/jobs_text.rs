// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What becomes of the text that a job file holds.

use hermes_cron::persistence::JobFiles;
use hermes_cron::JobStatus;

use super::jobs::{assert_says, assert_silent, drawn, files, job, named, said};

fn key_shaped_text() -> String {
    // Keep distinct ends so the checks also verify which characters remain visible.
    format!("sk-Zq8{}5hJ0", "x".repeat(23))
}

#[test]
fn stored_text_is_cleaned_masked_cut_and_escaped() {
    let known = "quokka-4471-lantern-9920";
    hermes_core::secret_values::register("dashboard test", known);
    let shaped = key_shaped_text();
    let heading = |name: &str| {
        let page = drawn(&files(vec![named(job("a", JobStatus::Active, 5), name)]));
        let start = page.find("<h3>").unwrap() + 4;
        page[start..page.find("</h3>").unwrap()].to_string()
    };
    assert_eq!(heading("\u{1b}[31mRed\u{1b}[0m \n line"), "Red line");
    assert_eq!(heading("ab\u{202e}cd"), "abcd");
    assert_eq!(heading("<script>'\"&"), "&lt;script&gt;&#x27;&quot;&amp;");
    assert_eq!(heading(&"é".repeat(100)), "é".repeat(100));
    assert_eq!(
        heading(&"é".repeat(101)),
        format!("{}… (cut)", "é".repeat(100))
    );
    assert_eq!(heading(known), "***");
    let spaced = "quokka-4471  lantern-9920";
    hermes_core::secret_values::register("dashboard test", spaced);
    assert_eq!(heading(spaced), "***");
    // Masked first, or the cut would leave the start of the secret.
    let across = heading(&format!("{} {known}", "a".repeat(89)));
    assert_eq!(across, format!("{} ***", "a".repeat(89)));
    for split in [
        "",
        "\u{200b}",
        "\u{202e}",
        "\u{1b}[0m",
        "\u{ad}",
        "\u{61c}",
        "\u{3164}",
        "\u{fe0f}",
    ] {
        let shown = heading(&format!("{}{split}{}", &shaped[..15], &shaped[15..]));
        assert_eq!(shown, "sk-Zq8...5hJ0", "{split:?}");
    }
    // Text that is too long to clean quickly is left out.
    assert_eq!(
        heading(&"a".repeat(1000)),
        format!("{}… (cut)", "a".repeat(100))
    );
    assert_eq!(heading(&"a".repeat(1001)), "Too long to show here");
    assert_eq!(heading("\u{3164}\u{ad}"), "Unnamed job");

    // A UUID can hold what looks like a phone number.
    let uuid = "60e4e021-fc16-4e12-a388-261593297c0b";
    assert_eq!(heading(uuid), uuid);
    assert_eq!(heading(&format!("{uuid}.json")), format!("{uuid}.json"));
    assert!(heading(&format!("{uuid} copy.json")).contains("[REDACTED_PHONE]"));
    let known_uuid = "0b7d9a52-1c1e-4a7c-8d53-94f0a6c2e811";
    hermes_core::secret_values::register("dashboard test", known_uuid);
    assert_eq!(heading(known_uuid), "***");

    // Schedules and file names go the same way.
    let mut odd = job("a", JobStatus::Active, 5);
    odd.schedule = format!("<b>\u{1b}[1m{known}</b>");
    let page = drawn(&JobFiles {
        jobs: vec![odd],
        unreadable: vec![format!("<i>{known}.json")],
        too_large: vec![format!("\u{202e}{shaped}.json")],
        ..JobFiles::default()
    });
    for shown in [
        "<code>&lt;b&gt;***&lt;&#x2f;b&gt;</code> (UTC)",
        "<code>&lt;i&gt;***.json</code>",
        "<code>sk-Zq8...5hJ0.json</code>",
    ] {
        assert_says(&page, shown);
    }
    for hidden in [known, &shaped, "<b>", "<i>", "\u{1b}", "\u{202e}"] {
        assert_silent(&page, hidden);
    }
}

#[test]
fn an_id_that_is_unsafe_in_a_command_is_not_shown() {
    let known = "wombat-3382-harbour-7715";
    hermes_core::secret_values::register("dashboard test", known);
    let long = "a".repeat(101);
    for id in ["a;b", "-x", known, &key_shaped_text(), &long] {
        let page = said(named(job(id, JobStatus::Failed, -60), "Kept"));
        assert_says(
            &page,
            "Stopped (1) A stopped job does not run again by itself. The reason is not stored \
             here. Kept State Stopped after a failed run. This page cannot show its ID. Find the \
             job with reformed cron list. Was due",
        );
        for absent in ["reformed cron pause", id, "These jobs are in", "Run now"] {
            assert_silent(&page, absent);
        }
    }
    let page = said(job(&"a".repeat(100), JobStatus::Failed, -60));
    assert_says(&page, &format!("reformed cron run {} Was", "a".repeat(100)));
}
