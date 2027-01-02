// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Single-pass O(n) HTML comment, raw-text (`<script>`/`<style>`), and tag stripper.
//!
//! Handles HTML5 comments, bogus comments, attribute quoting, `<script>`
//! double-escaped comments (`<!--<script>...</script>-->`), RCDATA elements
//! (`<textarea>`, `<title>`), raw-text elements (`<style>`, `<iframe>`,
//! `<xmp>`), and obsolete `<plaintext>`.

const SCRIPT_TAG: &[u8] = b"script";

fn is_html_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b'\x0c')
}

fn is_tag_delim(byte: u8) -> bool {
    byte == b'>' || byte == b'/' || is_html_ws(byte)
}

fn matches_tag_prefix(bytes: &[u8], tag: &[u8]) -> bool {
    bytes
        .split_at_checked(tag.len())
        .is_some_and(|(name, rest)| {
            name.eq_ignore_ascii_case(tag) && rest.first().is_some_and(|&b| is_tag_delim(b))
        })
}

fn is_end_tag(rest: &[u8], tag: &[u8]) -> bool {
    rest.strip_prefix(b"</")
        .is_some_and(|after| matches_tag_prefix(after, tag))
}

#[derive(Clone, Copy)]
enum SpecialTag {
    Script,
    SkipRaw(&'static [u8]),
    Literal(&'static [u8]),
    Plaintext,
}

const SPECIAL_TAGS: &[(&[u8], SpecialTag)] = &[
    (SCRIPT_TAG, SpecialTag::Script),
    (b"style", SpecialTag::SkipRaw(b"style")),
    (b"iframe", SpecialTag::SkipRaw(b"iframe")),
    (b"textarea", SpecialTag::Literal(b"textarea")),
    (b"title", SpecialTag::Literal(b"title")),
    (b"xmp", SpecialTag::Literal(b"xmp")),
    (b"plaintext", SpecialTag::Plaintext),
];

fn classify_special_tag(after_lt: &[u8]) -> Option<SpecialTag> {
    SPECIAL_TAGS
        .iter()
        .find_map(|&(name, kind)| matches_tag_prefix(after_lt, name).then_some(kind))
}

fn skip_comment(bytes: &[u8], start: usize) -> usize {
    let body = start + 4;
    if bytes.get(body) == Some(&b'>') {
        return body + 1;
    }
    if bytes.get(body..body + 2) == Some(b"->") {
        return body + 2;
    }
    (body..bytes.len())
        .find_map(|j| {
            let rest = &bytes[j..];
            if rest.starts_with(b"-->") {
                Some(j + 3)
            } else if rest.starts_with(b"--!>") {
                Some(j + 4)
            } else {
                None
            }
        })
        .unwrap_or(bytes.len())
}

#[derive(Clone, Copy)]
enum AttrState {
    TagName,
    BeforeName,
    Name,
    BeforeValue,
    Unquoted,
    Quoted(u8),
}

fn step_before_value(ch: u8, ws: bool) -> AttrState {
    if ch == b'"' || ch == b'\'' {
        AttrState::Quoted(ch)
    } else if ws {
        AttrState::BeforeValue
    } else {
        AttrState::Unquoted
    }
}

fn step_name_or_value(state: AttrState, ch: u8, ws: bool) -> AttrState {
    match (state, ch) {
        (AttrState::Name, b'=') => AttrState::BeforeValue,
        (AttrState::Name, b'/') => AttrState::BeforeName,
        (AttrState::BeforeValue, _) => step_before_value(ch, ws),
        _ => state,
    }
}

fn step_open_attr_state(state: AttrState, ch: u8) -> AttrState {
    let ws = is_html_ws(ch);
    match state {
        AttrState::TagName | AttrState::BeforeName if ws || ch == b'/' => AttrState::BeforeName,
        AttrState::BeforeName => AttrState::Name,
        AttrState::Unquoted if ws => AttrState::BeforeName,
        _ => step_name_or_value(state, ch, ws),
    }
}

fn step_attr_state(state: AttrState, ch: u8) -> Option<AttrState> {
    match state {
        AttrState::Quoted(q) if ch == q => Some(AttrState::BeforeName),
        AttrState::Quoted(_) => Some(state),
        _ if ch == b'>' => None,
        _ => Some(step_open_attr_state(state, ch)),
    }
}

/// Tag scan following the HTML tokenizer's tag and attribute states: only an
/// `=` after an attribute name starts a value, and `=` or quotes inside an
/// unquoted value or a name stay literal (`<p data-x=a='b>` ends at `>`).
fn skip_tag(bytes: &[u8], start: usize) -> (usize, bool) {
    let mut state = AttrState::TagName;
    // The `/` of an end tag belongs to `</`, not to the tag name.
    let name_start = start + 1 + usize::from(bytes.get(start + 1) == Some(&b'/'));
    for (j, &ch) in bytes.iter().enumerate().skip(name_start) {
        let Some(next) = step_attr_state(state, ch) else {
            return (j + 1, true);
        };
        state = next;
    }
    (bytes.len(), false)
}

/// `<!x`, `<?x` and `</` before a non-letter open a bogus comment, which ends at
/// the first `>` with no quote handling.
fn skip_bogus_comment(bytes: &[u8], start: usize) -> usize {
    bytes[start..]
        .iter()
        .position(|&b| b == b'>')
        .map_or(bytes.len(), |p| start + p + 1)
}

fn is_bogus_comment_start(after_lt: &[u8]) -> bool {
    match after_lt {
        [b'!' | b'?', ..] => true,
        [b'/', rest @ ..] => !rest.first().is_some_and(u8::is_ascii_alphabetic),
        _ => false,
    }
}

fn find_raw_end_tag(bytes: &[u8], from: usize, tag: &[u8]) -> Option<usize> {
    (from..bytes.len()).find(|&j| is_end_tag(&bytes[j..], tag))
}

fn skip_raw_text(bytes: &[u8], from: usize, tag: &[u8]) -> usize {
    find_raw_end_tag(bytes, from, tag).map_or(bytes.len(), |j| skip_tag(bytes, j).0)
}

fn emit_literal_element(input: &str, after_open: usize, tag: &[u8], out: &mut String) -> usize {
    let bytes = input.as_bytes();
    let Some(end_start) = find_raw_end_tag(bytes, after_open, tag) else {
        out.push_str(&input[after_open..]);
        return bytes.len();
    };
    out.push_str(&input[after_open..end_start]);
    out.push(' ');
    skip_tag(bytes, end_start).0
}

#[derive(Clone, Copy)]
enum DashCount {
    Zero,
    One,
    Two,
}

#[derive(Clone, Copy)]
enum ScriptEscape {
    Data,
    Escaped(DashCount),
    DoubleEscaped(DashCount),
}

fn step_dash_exit(ch: u8, dashes: DashCount, stay: fn(DashCount) -> ScriptEscape) -> ScriptEscape {
    match (ch, dashes) {
        (b'-', DashCount::Zero) => stay(DashCount::One),
        (b'-', DashCount::One | DashCount::Two) => stay(DashCount::Two),
        (b'>', DashCount::Two) => ScriptEscape::Data,
        _ => stay(DashCount::Zero),
    }
}

fn step_script_byte(ch: u8, state: ScriptEscape) -> ScriptEscape {
    match state {
        ScriptEscape::Data => ScriptEscape::Data,
        ScriptEscape::Escaped(dashes) => step_dash_exit(ch, dashes, ScriptEscape::Escaped),
        ScriptEscape::DoubleEscaped(dashes) => {
            step_dash_exit(ch, dashes, ScriptEscape::DoubleEscaped)
        }
    }
}

fn step_script_data_lt(rest: &[u8], after_lt: &[u8]) -> Option<ScriptEscape> {
    if is_end_tag(rest, SCRIPT_TAG) {
        None
    } else if after_lt.starts_with(b"!--") {
        Some(ScriptEscape::Escaped(DashCount::Zero))
    } else {
        Some(ScriptEscape::Data)
    }
}

fn step_script_escaped_lt(rest: &[u8], after_lt: &[u8]) -> Option<ScriptEscape> {
    if is_end_tag(rest, SCRIPT_TAG) {
        None
    } else if matches_tag_prefix(after_lt, SCRIPT_TAG) {
        Some(ScriptEscape::DoubleEscaped(DashCount::Zero))
    } else {
        Some(ScriptEscape::Escaped(DashCount::Zero))
    }
}

/// Returns `None` when `bytes[j..]` begins the closing `</script>` end tag.
fn step_script_lt(bytes: &[u8], j: usize, state: ScriptEscape) -> Option<ScriptEscape> {
    let rest = &bytes[j..];
    let after_lt = &bytes[j + 1..];
    match state {
        ScriptEscape::Data => step_script_data_lt(rest, after_lt),
        ScriptEscape::Escaped(_) => step_script_escaped_lt(rest, after_lt),
        ScriptEscape::DoubleEscaped(_) => Some(if is_end_tag(rest, SCRIPT_TAG) {
            ScriptEscape::Escaped(DashCount::Zero)
        } else {
            ScriptEscape::DoubleEscaped(DashCount::Zero)
        }),
    }
}

/// Scans `<script>` content following HTML5 script data, escaped, and
/// double-escaped states so `<!--<script>...</script>-->` does not end the
/// outer `<script>` early.
fn skip_script_text(bytes: &[u8], from: usize) -> usize {
    let mut state = ScriptEscape::Data;
    for (j, &ch) in bytes.iter().enumerate().skip(from) {
        if ch != b'<' {
            state = step_script_byte(ch, state);
            continue;
        }
        let Some(next) = step_script_lt(bytes, j, state) else {
            return skip_tag(bytes, j).0;
        };
        state = next;
    }
    bytes.len()
}

#[derive(Clone, Copy)]
enum MarkupKind {
    Comment,
    BogusComment,
    Tag,
}

fn classify_markup(after_lt: &[u8]) -> Option<MarkupKind> {
    if after_lt == b"/" {
        return None;
    }
    if after_lt.starts_with(b"!--") {
        Some(MarkupKind::Comment)
    } else if is_bogus_comment_start(after_lt) {
        Some(MarkupKind::BogusComment)
    } else if after_lt
        .first()
        .is_some_and(|&c| c.is_ascii_alphabetic() || c == b'/')
    {
        Some(MarkupKind::Tag)
    } else {
        None
    }
}

fn consume_element(input: &str, i: usize, out: &mut String) -> usize {
    let bytes = input.as_bytes();
    let special = classify_special_tag(&bytes[i + 1..]);
    let (after_open, closed) = skip_tag(bytes, i);
    if !closed {
        return after_open;
    }
    match special {
        None => after_open,
        Some(SpecialTag::Script) => skip_script_text(bytes, after_open),
        Some(SpecialTag::SkipRaw(tag)) => skip_raw_text(bytes, after_open, tag),
        Some(SpecialTag::Literal(tag)) => emit_literal_element(input, after_open, tag, out),
        Some(SpecialTag::Plaintext) => {
            out.push_str(&input[after_open..]);
            bytes.len()
        }
    }
}

/// Strip markup, keeping adjacent text together across inline formatting.
pub fn strip_html_to_text(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    // Markup before `text_start` has been consumed; iterating over `<`
    // positions (not a hand-advanced index) guarantees the scan ends.
    let mut text_start = 0usize;
    for i in (0..bytes.len()).filter(|&i| bytes[i] == b'<') {
        if i < text_start {
            continue;
        }
        let Some(kind) = classify_markup(&bytes[i + 1..]) else {
            continue;
        };
        out.push_str(&input[text_start..i]);
        let tag = &bytes[i + 1..];
        let tag = tag.strip_prefix(b"/").unwrap_or(tag);
        if ![
            "a", "abbr", "b", "bdi", "bdo", "big", "cite", "code", "data", "del", "dfn", "em",
            "font", "i", "ins", "kbd", "label", "mark", "q", "s", "samp", "small", "span",
            "strike", "strong", "sub", "sup", "time", "tt", "u", "var", "wbr",
        ]
        .iter()
        .any(|inline| matches_tag_prefix(tag, inline.as_bytes()))
        {
            out.push(' ');
        }
        text_start = match kind {
            MarkupKind::Comment => skip_comment(bytes, i),
            MarkupKind::BogusComment => skip_bogus_comment(bytes, i),
            MarkupKind::Tag => consume_element(input, i, &mut out),
        };
    }
    out.push_str(&input[text_start..]);
    out
}
/// Strips HTML markup via [`strip_html_to_text`] and collapses runs of
/// whitespace to single spaces, trimming leading and trailing whitespace.
pub fn strip_html_to_normalized_text(input: &str) -> String {
    let stripped = strip_html_to_text(input);
    let mut normalized = String::with_capacity(stripped.len());
    for word in stripped.split_whitespace() {
        if !normalized.is_empty() {
            normalized.push(' ');
        }
        normalized.push_str(word);
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_text_respects_text_element_boundaries() {
        for (html, expected) in [
            ("kept<script><!--<script>x</script>", "kept"),
            ("<title>café <b>🌐</b></title>é", "café <b>🌐</b> é"),
            ("<TEXTAREA rows=2>1 < 2</TextArea >ok", "1 < 2 ok"),
            ("<xmp>a</textarea>b</XMP>ok", "a</textarea>b ok"),
            ("a<plaintext><b>x</b></plaintext>", "a <b>x</b></plaintext>"),
            ("a<IFRAME>x</iframe >b", "a b"),
        ] {
            assert_eq!(strip_html_to_normalized_text(html), expected, "{html}");
        }
    }

    #[test]
    fn inline_markup_preserves_words_and_amounts_across_block_boundaries() {
        assert_eq!(
            strip_html_to_normalized_text(
                "<p>A$<B class='price'>1,200</b>.00</p><p>re<em>form</em>ed<br>café<span>s</span></p>"
            ),
            "A$1,200.00 reformed cafés"
        );
    }

    #[test]
    fn strips_tags_scripts_styles_and_collapses_whitespace() {
        let html =
            " \n<p>Read <b>the docs</b></p>\t<SCRIPT type='text/javascript'>ignore()</SCRIPT>\
             <STYLE>.hidden { color: red; }</STYLE>\n <a href='/guide'>café guide</a>  ";
        assert_eq!(
            strip_html_to_normalized_text(html),
            "Read the docs café guide"
        );
        assert_eq!(strip_html_to_normalized_text("<style>hidden</style>"), "");
    }

    #[test]
    fn preserves_literal_end_tag_opener_at_eof() {
        assert_eq!(strip_html_to_text("café</"), "café</");
        assert_eq!(strip_html_to_normalized_text("</"), "</");
        assert_eq!(strip_html_to_normalized_text("a</1>b</i>c"), "a bc");
    }

    #[test]
    fn handles_comments_bogus_comments_and_attribute_quotes() {
        assert_eq!(
            strip_html_to_normalized_text("a<!-->b<!--->c<!-- mid -->d<!-- bang --!>e"),
            "a b c d e"
        );
        assert_eq!(
            strip_html_to_normalized_text("a<?xml version='1'?>b<!DOCTYPE html>c</1>d"),
            "a b c d"
        );
        assert_eq!(
            strip_html_to_normalized_text(
                r#"<div title="a>b" data-x=a='b data-y = 'c>d'>ok</div>"#
            ),
            "ok"
        );
        assert_eq!(
            strip_html_to_normalized_text("1 < 2 and 3 > 2"),
            "1 < 2 and 3 > 2"
        );
        assert_eq!(strip_html_to_normalized_text("keep <!-- unclosed"), "keep");
        assert_eq!(
            strip_html_to_normalized_text("keep <script>unclosed"),
            "keep"
        );
        assert_eq!(strip_html_to_normalized_text("keep <div unclosed"), "keep");
        // A `/` after an attribute name ends the name, so a following `=`
        // starts a new attribute name rather than a quoted value.
        assert_eq!(
            strip_html_to_normalized_text(r#"<p a/=">">ok</p>"#),
            r#"">ok"#
        );
    }
}
