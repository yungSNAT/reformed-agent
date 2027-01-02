// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Joins UTF-8 characters that a read cut in two.

/// Holds back the unfinished character at the end of a chunk until the next one.
#[derive(Default)]
pub(super) struct WholeCharacters {
    held: Vec<u8>,
}

impl WholeCharacters {
    pub(super) fn push(&mut self, chunk: &[u8]) -> String {
        self.held.extend_from_slice(chunk);
        let unfinished = self.held.utf8_chunks().last().map_or(0, |last| {
            let invalid = last.invalid();
            match std::str::from_utf8(invalid) {
                Err(error) if error.error_len().is_none() => invalid.len(),
                _ => 0,
            }
        });
        let rest = self.held.split_off(self.held.len() - unfinished);
        let whole = std::mem::replace(&mut self.held, rest);
        String::from_utf8_lossy(&whole).into_owned()
    }

    /// What is left when the stream ends, with a replacement character for it.
    pub(super) fn finish(self) -> String {
        String::from_utf8_lossy(&self.held).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unfinished_character_waits_for_the_next_chunk() {
        let mut characters = WholeCharacters::default();
        assert_eq!(characters.push(b"caf\xc3"), "caf");
        assert_eq!(characters.push(b""), "");
        assert_eq!(characters.push(b"\xa9 \xf0\x9f"), "é ");
        assert_eq!(characters.push(b"\xa6"), "");
        assert_eq!(characters.push(b"\x80\xff"), "🦀\u{fffd}");
        assert_eq!(characters.push(b"\xe6"), "");
        assert_eq!(characters.push(b"b\xe6\xbc"), "\u{fffd}b");
        assert_eq!(characters.finish(), "\u{fffd}");
    }
}
