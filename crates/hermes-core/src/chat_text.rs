/// `text` without C0, DEL or C1 controls (tab, line breaks and U+0085 count as whitespace) or
/// zero-width, bidi-override, object-replacement and annotation characters, each run of
/// whitespace one space, trimmed: the gateway and editor share these rules for a title, a
/// source and the start of a message.
pub fn visible_words(text: &str) -> String {
    let invisible = |c: &char| {
        matches!(c,
            '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}'
            | '\u{7f}'..='\u{84}' | '\u{86}'..='\u{9f}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}'
            | '\u{feff}' | '\u{fff9}'..='\u{fffc}')
    };
    let kept: String = text.chars().filter(|c| !invisible(c)).collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_hidden_characters_and_normalises_runs_of_whitespace() {
        assert_eq!(
            visible_words(" \u{0}A\u{7f}B\u{200b}\u{202e}\u{2069}\u{feff}\u{fffc} \t\nÅ \u{85}中 "),
            "AB Å 中"
        );
    }
}
