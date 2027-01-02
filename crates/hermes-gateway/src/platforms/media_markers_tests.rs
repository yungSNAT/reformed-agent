// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

fn paths(media: &[MediaMarkerRef]) -> Vec<&str> {
    media.iter().map(|m| m.path.as_str()).collect()
}

#[test]
fn strips_markdown_emphasis_and_quote_wrappers() {
    let text = "Intro\n***MEDIA:/tmp/triple.pdf***\n****MEDIA:/tmp/four.pdf****\n*MEDIA:/tmp/chart.png*\n_MEDIA:/tmp/notes.txt_\n`MEDIA:/tmp/code.rs`\n'MEDIA:/tmp/single.png'\n**MEDIA:_/tmp/inner.png_**\n*MEDIA:*star.png*\nOutro";
    let (cleaned, media) = extract_media_markers(text);
    assert_eq!(cleaned, "Intro\n\n**\n\nOutro");
    assert_eq!(
        paths(&media),
        [
            "/tmp/triple.pdf",
            "/tmp/four.pdf",
            "/tmp/chart.png",
            "/tmp/notes.txt",
            "/tmp/code.rs",
            "/tmp/single.png",
            "_/tmp/inner.png_",
            "*star.png",
        ]
    );
    assert!(media.iter().all(|m| !m.as_voice));
}

#[test]
fn supports_inner_emphasis_and_protects_leading_underscore_paths() {
    let text = "Before\nMEDIA:**/tmp/bold.pdf** see above\nMEDIA:_/tmp/ital.pdf_ (draft)\nMEDIA:\t/tmp/tab.png\nMEDIA:_output/chart.png.\nMEDIA:__init__.py,\nMEDIA:**   **\nAfter";
    let (cleaned, media) = extract_media_markers(text);
    assert_eq!(
        cleaned,
        "Before\n see above\n (draft)\n\nMEDIA:**   **\nAfter"
    );
    assert_eq!(
        paths(&media),
        [
            "/tmp/bold.pdf",
            "/tmp/ital.pdf",
            "/tmp/tab.png",
            "_output/chart.png",
            "__init__.py",
        ]
    );
}

#[test]
fn preserves_spaced_unicode_paths_and_underscore_backup_suffixes() {
    let text = "Here.\nMEDIA:/tmp/My Documents/report.pdf_backup\n_MEDIA:/tmp/report_日本語.pdf_\n_MEDIA:/tmp/dir_/a__b_.png_\nMEDIA:/tmp/keep_trailing_";
    let (cleaned, media) = extract_media_markers(text);
    assert_eq!(cleaned, "Here.");
    assert_eq!(
        paths(&media),
        [
            "/tmp/My Documents/report.pdf_backup",
            "/tmp/report_日本語.pdf",
            "/tmp/dir_/a__b_.png",
            "/tmp/keep_trailing_",
        ]
    );
}

#[test]
fn separates_multiple_media_markers_on_the_same_line() {
    let text = "Here.\nMEDIA:/tmp/My Documents/report.pdf_backup MEDIA:/tmp/other.pdf **MEDIA:/tmp/third.png**\nMEDIA:\"/tmp/a.png\"**MEDIA:/tmp/b.png**\nDone";
    let (cleaned, media) = extract_media_markers(text);
    assert_eq!(cleaned, "Here.\n\nDone");
    assert_eq!(
        paths(&media),
        [
            "/tmp/My Documents/report.pdf_backup",
            "/tmp/other.pdf",
            "/tmp/third.png",
            "/tmp/a.png",
            "/tmp/b.png",
        ]
    );
}

#[test]
fn preserves_balanced_brackets_whilst_stripping_unbalanced_containers() {
    let text = "(see MEDIA:/tmp/photo (2).png) and [MEDIA:/tmp/archive[1].pdf] and {\"file\": MEDIA:/tmp/set{a}.txt}";
    let (cleaned, media) = extract_media_markers(text);
    assert_eq!(cleaned, "(see ) and [] and {\"file\": }");
    assert_eq!(
        paths(&media),
        [
            "/tmp/photo (2).png",
            "/tmp/archive[1].pdf",
            "/tmp/set{a}.txt",
        ]
    );
}

#[test]
fn handles_json_quoted_markers_and_inline_quoted_paths() {
    let json_wrapped = "{\"out\": \"MEDIA:/tmp/a.png\", \"ok\": true}";
    let (cleaned, media) = extract_media_markers(json_wrapped);
    assert_eq!(cleaned, "{\"out\": , \"ok\": true}");
    assert_eq!(paths(&media), ["/tmp/a.png"]);

    let quoted = "MEDIA: \"/tmp/My, File (1).png\", next\n**MEDIA:\"/tmp/wrapped.png\"**\n**MEDIA:\"/tmp/unclosed_wrap.png\"\nMEDIA:'/tmp/two.ogg'\nMEDIA:`/tmp/three.mp3`";
    let (cleaned2, media2) = extract_media_markers(quoted);
    assert_eq!(cleaned2, "next");
    assert_eq!(
        paths(&media2),
        [
            "/tmp/My, File (1).png",
            "/tmp/wrapped.png",
            "/tmp/unclosed_wrap.png",
            "/tmp/two.ogg",
            "/tmp/three.mp3",
        ]
    );
}

#[test]
fn stops_at_statement_semicolon_and_handles_edge_cases() {
    let shell =
        "echo hi MEDIA:/tmp/x.txt; rm -rf ~/y\nMEDIA:/tmp/eol.png;\nMEDIA:/tmp/tab.png;\trest";
    let (cleaned, media) = extract_media_markers(shell);
    assert_eq!(cleaned, "echo hi ; rm -rf ~/y\n;\n;\trest");
    assert_eq!(
        paths(&media),
        ["/tmp/x.txt", "/tmp/eol.png", "/tmp/tab.png"]
    );

    // Identifiers (ASCII and Unicode) before `_MEDIA:` keep their prefix intact.
    let ident = "foo_MEDIA:/tmp/bar.png.\ncafé_MEDIA:/tmp/cafe.png'\n__MEDIA:/tmp/mismatch.png_\nMEDIA:/tmp/bt.png`";
    let (cleaned_ident, media_ident) = extract_media_markers(ident);
    assert_eq!(cleaned_ident, "foo_\ncafé_");
    assert_eq!(
        paths(&media_ident),
        [
            "/tmp/bar.png",
            "/tmp/cafe.png",
            "/tmp/mismatch.png",
            "/tmp/bt.png",
        ]
    );

    // Empty markers, empty quotes followed by prose and EOF markers do not swallow prose.
    let empty = "Use MEDIA:\nMEDIA:   \nMEDIA:;\nMEDIA:\"\" hello world\n**MEDIA:**\n_MEDIA:_\n_MEDIA:/tmp/enddot.pdf_.\nMEDIA:...\nMEDIA:\"/tmp/unclosed.png\nMEDIA:/tmp/end;semicolon\nMEDIA:";
    let (cleaned_empty, media_empty) = extract_media_markers(empty);
    assert_eq!(
        cleaned_empty,
        "Use MEDIA:\nMEDIA:   \nMEDIA:;\nMEDIA:\"\" hello world\n**MEDIA:**\n_MEDIA:_\n.\nMEDIA:...\n\nMEDIA:"
    );
    assert_eq!(
        paths(&media_empty),
        ["/tmp/enddot.pdf", "/tmp/unclosed.png", "/tmp/end;semicolon",]
    );
}

#[test]
fn collapses_crlf_blank_lines_and_handles_windows_paths() {
    let crlf = "A\r\n**MEDIA:/tmp/a.png**\r\n_MEDIA:/tmp/b.png_\r\nMEDIA:\"/tmp/c.png\",tail\r\nMEDIA:C:\\Users\\Demo\\out.pdf\r\n";
    let (cleaned, media) = extract_media_markers(crlf);
    assert_eq!(cleaned, "A\n\n,tail");
    assert_eq!(
        paths(&media),
        [
            "/tmp/a.png",
            "/tmp/b.png",
            "/tmp/c.png",
            "C:\\Users\\Demo\\out.pdf",
        ]
    );
}

#[test]
fn returns_text_without_a_marker_or_directive_unchanged() {
    for text in [
        "```python\ndef f():\n    a = 1\n    \n    return a\n```\n",
        "A\r\n\r\nB",
        "  A\n\n\n\nB  ",
        "Use MEDIA:\n\n\nor MEDIA:;",
        "...",
    ] {
        assert_eq!(extract_media_markers(text), (text.to_string(), Vec::new()));
    }
}

#[test]
fn delivers_filenames_that_hold_closing_punctuation() {
    for (marker, path) in [
        ("MEDIA:'/tmp/Ryan's file.png'", "/tmp/Ryan's file.png"),
        ("MEDIA:'/tmp/Ryan's LICENSE'", "/tmp/Ryan's LICENSE"),
        ("'MEDIA:/tmp/Ryan's file.png'", "/tmp/Ryan's file.png"),
        (
            "MEDIA:'/tmp/The Smiths' photo.png'",
            "/tmp/The Smiths' photo.png",
        ),
        (
            "'MEDIA:/tmp/The Smiths' photo.png'",
            "/tmp/The Smiths' photo.png",
        ),
        (
            "MEDIA:'/tmp/01.Livin' on a Prayer.mp3'",
            "/tmp/01.Livin' on a Prayer.mp3",
        ),
        (
            "MEDIA:'/tmp/J.Smiths' photo.png'",
            "/tmp/J.Smiths' photo.png",
        ),
        ("MEDIA:'/tmp/Rock 'n' Roll.mp3'", "/tmp/Rock 'n' Roll.mp3"),
        (
            "MEDIA:'/tmp/Livin'_on_a_Prayer_'Live'.mp3'",
            "/tmp/Livin'_on_a_Prayer_'Live'.mp3",
        ),
        ("MEDIA:/tmp/1.2) Intro.pdf", "/tmp/1.2) Intro.pdf"),
        ("_MEDIA:C:\\Users\\me_\\a.png_", "C:\\Users\\me_\\a.png"),
        ("MEDIA:/home/u/1) Intro.pdf", "/home/u/1) Intro.pdf"),
        ("(first) MEDIA:/home/u/1) Intro.pdf", "/home/u/1) Intro.pdf"),
        ("MEDIA:/home/u/Smith; Jones.pdf", "/home/u/Smith; Jones.pdf"),
        ("_MEDIA:/tmp/Artist_-_Title.mp3_", "/tmp/Artist_-_Title.mp3"),
        ("_MEDIA:/tmp/Artist_(live).mp3_", "/tmp/Artist_(live).mp3"),
    ] {
        let (cleaned, media) = extract_media_markers(marker);
        assert_eq!(paths(&media), [path], "{marker}");
        let before = if marker.starts_with("(first)") {
            "(first)"
        } else {
            ""
        };
        assert_eq!(cleaned, before, "{marker}");
    }
}

#[test]
fn stops_at_the_closer_of_a_container_opened_earlier_on_the_line() {
    let text = "(see MEDIA:/tmp/LICENSE) or [MEDIA:/tmp/a.png MEDIA:/tmp/NOTICE] or {MEDIA:/tmp/COPYING} then\n(open\nMEDIA:/tmp/1) Intro.pdf";
    let (cleaned, media) = extract_media_markers(text);
    assert_eq!(cleaned, "(see ) or [ ] or {} then\n(open");
    assert_eq!(
        paths(&media),
        [
            "/tmp/LICENSE",
            "/tmp/a.png",
            "/tmp/NOTICE",
            "/tmp/COPYING",
            "/tmp/1) Intro.pdf",
        ]
    );
}

#[test]
fn separates_adjacent_single_quoted_markers() {
    let (cleaned, media) = extract_media_markers("MEDIA:'/tmp/a.png'MEDIA:'/tmp/b.png'");
    assert_eq!(cleaned, "");
    assert_eq!(paths(&media), ["/tmp/a.png", "/tmp/b.png"]);
}

#[test]
fn closes_a_single_quoted_path_before_later_text() {
    for (text, path, rest) in [
        ("MEDIA:'/tmp/LICENSE' attached", "/tmp/LICENSE", "attached"),
        (
            "MEDIA:'/tmp/LICENSE' for the Smiths' trip",
            "/tmp/LICENSE",
            "for the Smiths' trip",
        ),
        (
            "MEDIA:'/tmp/LICENSE' and 'b.png'",
            "/tmp/LICENSE",
            "and 'b.png'",
        ),
        (
            "['MEDIA:/tmp/LICENSE','b.png']",
            "/tmp/LICENSE",
            "[,'b.png']",
        ),
        (
            "MEDIA:'/tmp/a.png' and 'b.png'",
            "/tmp/a.png",
            "and 'b.png'",
        ),
        ("MEDIA:'/tmp/a.png'|'b.png'|", "/tmp/a.png", "|'b.png'|"),
        (
            "MEDIA:'/tmp/a.png' and _'b.png'_",
            "/tmp/a.png",
            "and _'b.png'_",
        ),
        (
            "MEDIA:'/tmp/a.png' and **'b.png'**",
            "/tmp/a.png",
            "and **'b.png'**",
        ),
        (
            "MEDIA:'/tmp/The Smiths' photo.png' and 'b.png'",
            "/tmp/The Smiths' photo.png",
            "and 'b.png'",
        ),
    ] {
        let (cleaned, media) = extract_media_markers(text);
        assert_eq!(paths(&media), [path], "{text}");
        assert_eq!(cleaned, rest, "{text}");
    }
    let empty = "MEDIA:'' see b.png'";
    assert_eq!(
        extract_media_markers(empty),
        (empty.to_string(), Vec::new())
    );
}

/// The search for a closing quote must not run past the next marker: that swallows the marker and
/// makes repeated unclosed quotes quadratic.
#[test]
fn an_unclosed_quote_stops_at_the_next_marker() {
    let (cleaned, media) = extract_media_markers("MEDIA:\"/tmp/a.png MEDIA:\"/tmp/b.png\"");
    assert_eq!(cleaned, "");
    assert_eq!(paths(&media), ["/tmp/a.png", "/tmp/b.png"]);

    let (cleaned, media) = extract_media_markers(&"MEDIA:\"/tmp/a.png ".repeat(1000));
    assert_eq!(cleaned, "");
    assert_eq!(paths(&media), ["/tmp/a.png"; 1000]);
}

#[test]
fn drops_punctuation_left_alone_by_a_marker_but_keeps_a_short_reply() {
    for (text, expected) in [
        ("MEDIA:/tmp/eol.png;", ""),
        ("_MEDIA:/tmp/enddot.pdf_.", ""),
        ("MEDIA:/tmp/a.png)", ""),
        ("- MEDIA:/tmp/a.png\n- MEDIA:/tmp/b.png", ""),
        ("🎉\nMEDIA:/tmp/a.png", "🎉"),
        (":)\nMEDIA:/tmp/a.png", ":)"),
    ] {
        let (cleaned, media) = extract_media_markers(text);
        assert_eq!(cleaned, expected, "{text}");
        assert!(!media.is_empty(), "{text}");
    }
}

#[test]
fn a_code_block_keeps_its_markers_and_blank_lines() {
    let code = "```text\n[[audio_as_voice]]\nMEDIA:/tmp/example.pdf\n\n\nMEDIA:/tmp/other.pdf\n```";
    assert_eq!(extract_media_markers(code), (code.to_string(), Vec::new()));

    let text = format!("(MEDIA:/tmp/a.png)\n{code}\n\n\nMEDIA:/tmp/b.png\nDone");
    let (cleaned, media) = extract_media_markers(&text);
    assert_eq!(cleaned, format!("()\n{code}\n\nDone"));
    assert_eq!(paths(&media), ["/tmp/a.png", "/tmp/b.png"]);
    assert!(media.iter().all(|marker| !marker.as_voice));

    let spoken = format!("[[audio_as_voice]]\n{code}\nMEDIA:/tmp/c.ogg[[audio_as_voice]]");
    let (cleaned, media) = extract_media_markers(&spoken);
    assert_eq!(cleaned, code);
    assert_eq!(paths(&media), ["/tmp/c.ogg"]);
    assert!(media[0].as_voice);
}
