//! Matches LF text, which is what models send, against files with CRLF or
//! mixed line endings, and writes edits back with the file's own endings.

/// `text` with every CRLF as LF.
pub(super) fn to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// `text` with the line ending most lines of `content` have. A `content`
/// without line breaks has no ending to follow, so `text` stays as it is.
pub(super) fn with_line_endings_of(content: &str, text: &str) -> String {
    let crlf = content.matches("\r\n").count();
    let lf = content.matches('\n').count() - crlf;
    if crlf > lf {
        to_lf(text).replace('\n', "\r\n")
    } else if lf > 0 {
        to_lf(text)
    } else {
        text.to_string()
    }
}

/// `content` for a whole-file write over `existing`, as upstream writes it:
/// models send LF text without a byte-order mark, so a CRLF file keeps its
/// endings and a marked file its mark, which Windows PowerShell 5.1 needs.
pub(crate) fn kept_format(existing: &str, content: &str) -> String {
    const MARK: char = '\u{feff}';
    let text = if with_line_endings_of(existing, "\n") == "\r\n" {
        with_line_endings_of(existing, content)
    } else {
        content.to_string()
    };
    if existing.starts_with(MARK) && !content.starts_with(MARK) {
        format!("{MARK}{text}")
    } else {
        text
    }
}

/// A file's text with LF endings, and the way back to the bytes on disk.
pub(super) struct LfView<'a> {
    original: &'a str,
    text: String,
    /// Where each LF in `text` that is a CRLF in `original` stands.
    crlf_at: Vec<usize>,
}

impl<'a> LfView<'a> {
    pub(super) fn new(original: &'a str) -> Self {
        Self {
            original,
            text: to_lf(original),
            crlf_at: original
                .match_indices("\r\n")
                .enumerate()
                .map(|(earlier, (at, _))| at - earlier)
                .collect(),
        }
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    /// The original text with `new` in place of each of `spans`, which are
    /// ascending `(start, end)` offsets into [`Self::text`]. Every byte
    /// outside the spans stays, so a file with mixed endings keeps them.
    pub(super) fn replace(&self, spans: &[(usize, usize)], new: &str) -> String {
        let new = with_line_endings_of(self.original, new);
        let mut replaced = String::with_capacity(self.original.len());
        let mut kept_to = 0;
        for &(start, end) in spans {
            replaced.push_str(&self.original[kept_to..self.original_offset(start)]);
            replaced.push_str(&new);
            kept_to = self.original_offset(end);
        }
        replaced.push_str(&self.original[kept_to..]);
        replaced
    }

    fn original_offset(&self, at: usize) -> usize {
        at + self.crlf_at.partition_point(|&crlf| crlf < at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::file::LocalPatchBackend;
    use crate::tools::file::PatchBackend;
    use serde_json::Value;

    /// Patches a file holding `content`: the reply or the error, then the file.
    async fn patch(
        content: &str,
        old: &str,
        new: &str,
        replace_all: bool,
    ) -> (Result<Value, String>, String) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("notes.txt");
        std::fs::write(&path, content).unwrap();
        let reply = LocalPatchBackend::new()
            .patch_file(path.to_str().unwrap(), old, new, replace_all)
            .await
            .map(|reply| serde_json::from_str(&reply).unwrap())
            .map_err(|error| error.to_string());
        (reply, std::fs::read_to_string(&path).unwrap())
    }

    #[test]
    fn inserted_text_follows_the_ending_most_lines_have() {
        for (content, expected) in [
            ("a\r\nb\r\nc\n", "x\r\ny\r\n"),
            ("a\nb\nc\r\n", "x\ny\n"),
            // A tie is not a CRLF file.
            ("a\r\nb\n", "x\ny\n"),
            // Nothing to follow: the text stays as it was sent.
            ("no line break", "x\r\ny\n"),
        ] {
            assert_eq!(
                with_line_endings_of(content, "x\r\ny\n"),
                expected,
                "{content:?}"
            );
        }
    }

    #[test]
    fn replacing_maps_offsets_past_every_kind_of_ending() {
        let view = LfView::new("é\r\nb\nc\r\nd\r\n");
        assert_eq!(view.text(), "é\nb\nc\nd\n");
        // `b`, then `c` with its line ending: the bytes between them stay.
        assert_eq!(view.replace(&[(3, 4), (5, 7)], "X"), "é\r\nX\nXd\r\n");
        // A span that starts at a CRLF takes all of it.
        assert_eq!(view.replace(&[(2, 3)], ""), "éb\nc\r\nd\r\n");
        assert_eq!(view.replace(&[], "X"), "é\r\nb\nc\r\nd\r\n");
    }

    #[tokio::test]
    async fn a_patch_keeps_the_files_line_endings() {
        for (content, old, new, expected) in [
            (
                "a\r\nb\r\nc\r\n",
                "a\nb\n",
                "a\nX\nY\n",
                "a\r\nX\r\nY\r\nc\r\n",
            ),
            ("a\r\nb\r\nc\r\n", "a\r\nb", "X\nY", "X\r\nY\r\nc\r\n"),
            ("a\nb\nc\n", "a\r\nb\r\n", "X\r\nY\r\n", "X\nY\nc\n"),
            // Only the edited lines change in a file that already mixes them.
            (
                "a\r\nb\nc\r\nd\n\r\n",
                "b\nc",
                "X\nY",
                "a\r\nX\r\nY\r\nd\n\r\n",
            ),
        ] {
            let (reply, file) = patch(content, old, new, false).await;
            assert_eq!(reply.unwrap()["strategy"], "exact", "{content:?}");
            assert_eq!(file, expected);
        }

        let (reply, file) = patch("a\r\nb\r\n", "", "c\nd\n", false).await;
        reply.unwrap();
        assert_eq!(file, "a\r\nb\r\n\r\nc\r\nd\r\n");
    }

    #[test]
    fn write_file_keeps_the_line_endings_and_bom_of_the_file_it_replaces() {
        use crate::tools::file::WriteFileHandler;
        use hermes_core::ToolHandler;

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("script.ps1");
        let backend = hermes_environments::LocalBackend::new(30, 100_000);
        let handler = WriteFileHandler::new(std::sync::Arc::new(backend));
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let write = |content: &str, expected: &str| {
            let call = serde_json::json!({"path": path.to_str().unwrap(), "content": content});
            let reply = runtime.block_on(handler.execute(call)).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
            assert!(
                reply.contains(&format!("wrote {} bytes", expected.len())),
                "{reply}"
            );
        };
        let env = [
            ("TERMINAL_ENV", None),
            ("TERMINAL_BACKEND", None),
            ("HERMES_WRITE_SAFE_ROOT", None),
        ];
        crate::test_env::with_env(&env, || {
            for (existing, sent, expected) in [
                ("\u{feff}one\r\ntwo\r\n", "one\n2\n", "\u{feff}one\r\n2\r\n"),
                ("\u{feff}one\n", "\u{feff}1\n", "\u{feff}1\n"),
                ("one\r\ntwo\r\n", "one\r\n2\n", "one\r\n2\r\n"),
                // Endings are only added: a model may turn an LF file into CRLF,
                // and a CRLF line in a mostly LF file stays as it was sent.
                ("one\ntwo\n", "one\r\n2\r\n", "one\r\n2\r\n"),
                ("one\r\n2\n3\n", "one\r\n2\n4\n", "one\r\n2\n4\n"),
                ("one\ntwo\n", "one\n2\n", "one\n2\n"),
            ] {
                let _ = std::fs::remove_file(&path);
                write(existing, existing);
                // Twice: the session knows what it wrote, so it needs no new read.
                write(sent, expected);
                write(sent, expected);
            }
        });
    }

    #[tokio::test]
    async fn an_edit_that_differs_only_in_line_endings_is_refused() {
        let (reply, file) = patch("a\r\nb\r\n", "a\r\nb", "a\nb", false).await;
        assert!(reply.unwrap_err().contains("identical"));
        assert_eq!(file, "a\r\nb\r\n");
    }

    #[tokio::test]
    async fn a_repeated_multi_line_block_is_counted_in_crlf_files() {
        let content = "x\r\ny\r\n-\r\nx\r\ny\r\n";
        let (reply, file) = patch(content, "x\ny", "z", false).await;
        assert!(reply.unwrap_err().contains("Found 2 matches"));
        assert_eq!(file, content);

        let (reply, file) = patch(content, "x\ny", "z\nz", true).await;
        assert_eq!(reply.unwrap()["replacements"], 2);
        assert_eq!(file, "z\r\nz\r\n-\r\nz\r\nz\r\n");
    }

    #[tokio::test]
    async fn an_inexact_match_must_be_the_only_one() {
        for (block, old) in [
            // line_trimmed
            ("  if a:\n    b()\n", "if a:\nb()"),
            // whitespace_normalized
            ("a  =  1;\n", "a = 1;"),
            // escape_normalized
            ("one\ttwo\n", r"one\ttwo"),
            // unicode_normalized
            ("say \u{201c}hi\u{201d} now\n", "\"hi\""),
            // block_anchor
            (
                "begin\nThe counter was 7.\nend\n",
                "begin\nThe counter was 8.\nend",
            ),
            // context_aware
            ("let total = 1;\n", "let total = 2;"),
        ] {
            let once = format!("top\n{block}");
            let (reply, file) = patch(&once, old, "new", false).await;
            assert_eq!(reply.unwrap()["replacements"], 1, "{old:?}");
            assert!(file.contains("new"), "{file:?}");

            let twice = format!("{block}middle\n{block}");
            let (reply, file) = patch(&twice, old, "new", false).await;
            let error = reply.expect_err(old);
            assert!(error.contains("Found 2 matches"), "{old:?}: {error}");
            assert_eq!(file, twice);
        }
    }

    #[tokio::test]
    async fn an_inexact_match_replaces_the_line_breaks_it_was_sent_with() {
        for (content, old, new, strategy, expected) in [
            // The indentation differs, so whole lines are compared.
            (
                "a\r\n  b\r\nc\r\n",
                "a\nb\n",
                "a\nX\n",
                "line_trimmed",
                "a\r\nX\r\nc\r\n",
            ),
            // The blank line's own break counts too.
            ("  a\n\nb\n", "\ta\n\n", "X\n", "line_trimmed", "X\nb\n"),
            ("\ta b\nc\n", "  a b", "X", "line_trimmed", "X\nc\n"),
            // Nothing to replace after the last line.
            ("a\n  b", "a\nb\n", "X\n", "line_trimmed", "X\n"),
            // Spaces inside the line differ; trailing ones go with the break.
            (
                "f(a,  b)  \nc\n",
                "f(a, b)\n",
                "X\n",
                "whitespace_normalized",
                "X\nc\n",
            ),
            (
                "f(a,  b)\n\n  c\n",
                "f(a, b)\n\n",
                "X\n",
                "whitespace_normalized",
                "X\n  c\n",
            ),
            // More breaks than the file has there: the next line stays.
            (
                "f(a,  b)\nc\n",
                "f(a, b)\n\n",
                "X\n",
                "whitespace_normalized",
                "X\nc\n",
            ),
        ] {
            let (reply, file) = patch(content, old, new, false).await;
            assert_eq!(reply.unwrap()["strategy"], strategy, "{content:?}");
            assert_eq!(file, expected, "{content:?}");
        }
    }

    #[tokio::test]
    async fn an_escaped_crlf_matches_a_crlf_file() {
        let (reply, file) = patch("a\r\nb\r\nc\r\n", r"a\r\nb", "X", false).await;
        assert_eq!(reply.unwrap()["strategy"], "escape_normalized");
        assert_eq!(file, "X\r\nc\r\n");
    }

    #[tokio::test]
    async fn blank_search_text_does_not_match_text() {
        let (reply, file) = patch("ab\ncd\n", "\t\t", "X", false).await;
        assert!(reply.unwrap_err().contains("Could not find"));
        assert_eq!(file, "ab\ncd\n");
    }
}
