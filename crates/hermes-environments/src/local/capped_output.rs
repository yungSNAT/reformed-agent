// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! One output stream of a foreground command, held within a size limit.

use std::collections::VecDeque;

use super::LocalBackend;

/// Keeps the start and the end of a stream that passes `max` bytes: the end
/// usually holds the error or the summary.
pub(super) struct CappedOutput {
    max: usize,
    /// Stands where the middle was left out. Empty when `max` has no room for it.
    note: String,
    head_cap: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
}

impl CappedOutput {
    pub(super) fn new(max: usize) -> Self {
        // "warning" keeps the line when the tool shortens long output by lines.
        let note = format!(
            "\n[warning: output passed the {max}-byte limit; the part that belongs here was left out]\n"
        );
        let (note, head_cap) = match max.checked_sub(note.len()) {
            Some(room) => (note, room / 2),
            None => (String::new(), 0),
        };
        Self {
            max,
            note,
            head_cap,
            head: Vec::new(),
            tail: VecDeque::new(),
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) {
        let to_head = bytes.len().min(self.head_cap - self.head.len());
        let (head, tail) = bytes.split_at(to_head);
        self.head.extend_from_slice(head);
        self.tail.extend(tail);
        // One byte over the limit stays, to show that the limit was passed.
        let keep = self.max - self.head_cap + 1;
        self.tail.drain(..self.tail.len().saturating_sub(keep));
    }

    /// The whole stream, or its first and last lines around the note.
    pub(super) fn text(&self) -> String {
        let (front, back) = self.tail.as_slices();
        if self.head.len() + self.tail.len() <= self.max {
            return String::from_utf8_lossy(&[&self.head, front, back].concat()).into_owned();
        }
        let head = String::from_utf8_lossy(&self.head);
        let whole_lines = head.rfind('\n').unwrap_or(head.len());
        let tail = LocalBackend::slice_to_tail_chars(
            &String::from_utf8_lossy(&[front, back].concat()),
            self.max - self.head_cap - self.note.len(),
        );
        format!("{}{}{tail}", &head[..whole_lines], self.note)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn captured(max: usize, chunks: &[&str]) -> String {
        let mut output = CappedOutput::new(max);
        for chunk in chunks {
            output.push(chunk.as_bytes());
            assert!(output.head.len() + output.tail.len() <= max + 1);
        }
        output.text()
    }

    #[test]
    fn output_within_the_limit_is_kept_whole() {
        for max in [0, 1, 7, 200] {
            let exact = "é".repeat(max / 2) + &"x".repeat(max % 2);
            assert_eq!(captured(max, &[&exact]), exact);
            let bytes = exact.as_bytes();
            let mut output = CappedOutput::new(max);
            bytes.chunks(3).for_each(|chunk| output.push(chunk));
            assert_eq!(output.text(), exact);
        }
    }

    #[test]
    fn output_over_the_limit_keeps_whole_lines_from_both_ends() {
        let lines: Vec<String> = (100..200).map(|i| format!("line {i}\n")).collect();
        let note =
            "[warning: output passed the 130-byte limit; the part that belongs here was left out]";
        // 130 bytes less the note's 86 leave 22 for each end: two whole lines.
        let expected = format!("line 100\nline 101\n{note}\nline 198\nline 199\n");
        assert_eq!(note.len() + 2, 86);
        assert_eq!(captured(130, &[&lines.concat()]), expected);
        let chunks: Vec<&str> = lines.iter().map(String::as_str).collect();
        assert_eq!(captured(130, &chunks), expected);
    }

    #[test]
    fn one_byte_over_the_limit_is_reported_and_stays_within_it() {
        let shown = captured(130, &[&"ab ".repeat(44)[..131]]);
        assert!(shown.contains("130-byte limit"), "{shown}");
        assert!(shown.len() <= 130, "{shown}");
        assert!(shown.starts_with("ab ab "), "{shown}");
        assert!(shown.ends_with(" ab ab"), "{shown}");
    }

    #[test]
    fn a_limit_without_room_for_the_note_keeps_the_end() {
        assert_eq!(captured(8, &["first\n", "second\n", "last\n"]), "last\n");
        assert_eq!(captured(0, &["first\n"]), "");
    }
}
