// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Closest-span hint for a patch whose search text was not found.
//!
//! Scores every window of the file with as many lines as the search text,
//! plus or minus one, by character-bigram Dice similarity on
//! whitespace-collapsed lines. Windows slide incrementally, so the cost is
//! linear in the file size for each of the 3 window heights.

use std::collections::HashMap;
use std::path::Path;

/// Minimum similarity for a window to be shown.
const MIN_SIMILARITY: f64 = 0.5;
/// Bound the optional scan while a file edit is waiting on this result.
const MAX_INPUT_BYTES: usize = 131_072;
/// Direct lookup table size for ASCII `(prev, curr)` character bigrams.
const ASCII_SLOTS: usize = 128 * 128;
/// Sentinel marking an ASCII bigram absent from the search needle.
const MISSING_GRAM_ID: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct GramSlot {
    want: u32,
    have: [u32; 3],
}

fn for_each_line_bigram(line: &str, mut visit: impl FnMut((char, char))) {
    let mut prev: Option<char> = None;
    let mut push = |ch: char| {
        if let Some(p) = prev {
            visit((p, ch));
        }
        prev = Some(ch);
    };
    for (idx, word) in line.split_whitespace().enumerate() {
        if idx > 0 {
            push(' ');
        }
        word.chars().for_each(&mut push);
    }
    if let Some(p) = prev {
        visit((p, '\n'));
    }
}

#[inline(always)]
fn push_ascii_gram(lut: &[u32], a: usize, b: usize, out: &mut Vec<u32>) {
    let id = lut[(a << 7) | b];
    if id != MISSING_GRAM_ID {
        out.push(id);
    }
}

fn encode_ascii_line(bytes: &[u8], lut: &[u32], out: &mut Vec<u32>) -> u64 {
    let mut total = 0u64;
    let mut prev: Option<usize> = None;
    let mut saw_space = false;
    for &byte in bytes {
        if byte == b' ' || (0x09..=0x0d).contains(&byte) {
            saw_space = true;
            continue;
        }
        let curr = byte as usize;
        if let Some(p) = prev {
            if saw_space {
                total += 2;
                push_ascii_gram(lut, p, b' ' as usize, out);
                push_ascii_gram(lut, b' ' as usize, curr, out);
            } else {
                total += 1;
                push_ascii_gram(lut, p, curr, out);
            }
        }
        saw_space = false;
        prev = Some(curr);
    }
    if let Some(p) = prev {
        total += 1;
        push_ascii_gram(lut, p, b'\n' as usize, out);
    }
    total
}

struct NeedleIndex {
    ascii_lut: Vec<u32>,
    non_ascii: HashMap<(char, char), u32>,
    slots: Vec<GramSlot>,
    wanted_total: u64,
    needle_lines: usize,
}

impl NeedleIndex {
    fn build(needle: &str, needle_lines: usize) -> Self {
        let mut index = Self {
            ascii_lut: vec![MISSING_GRAM_ID; ASCII_SLOTS],
            non_ascii: HashMap::new(),
            slots: Vec::new(),
            wanted_total: 0,
            needle_lines,
        };
        for line in needle.lines() {
            for_each_line_bigram(line, |gram| index.insert(gram));
        }
        index
    }

    fn insert(&mut self, gram: (char, char)) {
        let id = if gram.0.is_ascii() && gram.1.is_ascii() {
            let slot = &mut self.ascii_lut[((gram.0 as usize) << 7) | (gram.1 as usize)];
            if *slot == MISSING_GRAM_ID {
                *slot = self.slots.len() as u32;
                self.slots.push(GramSlot {
                    want: 0,
                    have: [0; 3],
                });
            }
            *slot
        } else {
            *self.non_ascii.entry(gram).or_insert_with(|| {
                let id = self.slots.len() as u32;
                self.slots.push(GramSlot {
                    want: 0,
                    have: [0; 3],
                });
                id
            })
        };
        self.slots[id as usize].want += 1;
        self.wanted_total += 1;
    }

    #[inline(always)]
    fn lookup(&self, gram: (char, char)) -> Option<u32> {
        if gram.0.is_ascii() && gram.1.is_ascii() {
            let id = self.ascii_lut[((gram.0 as usize) << 7) | (gram.1 as usize)];
            (id != MISSING_GRAM_ID).then_some(id)
        } else if self.non_ascii.is_empty() {
            None
        } else {
            self.non_ascii.get(&gram).copied()
        }
    }

    fn encode_line(&self, line: &str, out: &mut Vec<u32>) -> u64 {
        if line.is_ascii() {
            return encode_ascii_line(line.as_bytes(), &self.ascii_lut, out);
        }
        let mut total = 0u64;
        for_each_line_bigram(line, |gram| {
            total += 1;
            if let Some(id) = self.lookup(gram) {
                out.push(id);
            }
        });
        total
    }
}

/// Compare candidate `(start, height, score)` against current best:
/// higher score wins, then height closer to `needle_lines`, then earliest start.
fn is_better(
    candidate: (usize, usize, f64),
    best: Option<(usize, usize, f64)>,
    needle_lines: usize,
) -> bool {
    let Some((bs, bh, bscore)) = best else {
        return true;
    };
    let (cs, ch, cscore) = candidate;
    match cscore.total_cmp(&bscore) {
        std::cmp::Ordering::Equal => {
            (ch.abs_diff(needle_lines), cs) < (bh.abs_diff(needle_lines), bs)
        }
        ord => ord.is_gt(),
    }
}

#[inline(always)]
fn add_to_windows(ids: &[u32], slots: &mut [GramSlot], num_heights: usize, shared: &mut [u64; 3]) {
    for &id in ids {
        let slot = &mut slots[id as usize];
        let want = slot.want;
        for (have, shared_count) in slot.have[..num_heights]
            .iter_mut()
            .zip(&mut shared[..num_heights])
        {
            if *have < want {
                *shared_count += 1;
            }
            *have += 1;
        }
    }
}

#[inline(always)]
fn remove_from_window(ids: &[u32], slots: &mut [GramSlot], h_idx: usize, shared: &mut u64) {
    for &id in ids {
        let slot = &mut slots[id as usize];
        slot.have[h_idx] -= 1;
        if slot.have[h_idx] < slot.want {
            *shared -= 1;
        }
    }
}

struct WindowRing {
    lines: Vec<Vec<u32>>,
    line_totals: Vec<u64>,
    shared: [u64; 3],
    totals: [u64; 3],
    min_height: usize,
    num_heights: usize,
    best: Option<(usize, usize, f64)>,
}

impl WindowRing {
    fn new(min_height: usize, max_height: usize) -> Self {
        let ring_cap = max_height + 1;
        Self {
            lines: (0..ring_cap).map(|_| Vec::new()).collect(),
            line_totals: vec![0u64; ring_cap],
            shared: [0u64; 3],
            totals: [0u64; 3],
            min_height,
            num_heights: max_height - min_height + 1,
            best: None,
        }
    }

    fn advance(&mut self, end: usize, line: &str, index: &mut NeedleIndex) {
        let ring_cap = self.lines.len();
        let cur = end % ring_cap;
        self.lines[cur].clear();
        let line_total = index.encode_line(line, &mut self.lines[cur]);
        self.line_totals[cur] = line_total;
        for total in &mut self.totals[..self.num_heights] {
            *total += line_total;
        }
        add_to_windows(
            &self.lines[cur],
            &mut index.slots,
            self.num_heights,
            &mut self.shared,
        );
        for h_idx in 0..self.num_heights {
            let height = self.min_height + h_idx;
            if end >= height {
                let old = (end - height) % ring_cap;
                self.totals[h_idx] -= self.line_totals[old];
                remove_from_window(
                    &self.lines[old],
                    &mut index.slots,
                    h_idx,
                    &mut self.shared[h_idx],
                );
            }
            if end + 1 >= height {
                let candidate = (
                    end + 1 - height,
                    height,
                    2.0 * self.shared[h_idx] as f64
                        / (self.totals[h_idx] + index.wanted_total) as f64,
                );
                if is_better(candidate, self.best, index.needle_lines) {
                    self.best = Some(candidate);
                }
            }
        }
    }
}

/// Highest-scoring window as (start line index, line count, similarity).
/// Ties prefer the height closest to the search line count, then earliest start.
fn best_window(lines: &[&str], needle: &str) -> Option<(usize, usize, f64)> {
    let needle_lines = needle.lines().count().max(1);
    let min_height = needle_lines.saturating_sub(1).max(1);
    let max_height = (needle_lines + 1).min(lines.len());
    if min_height > max_height {
        return None;
    }
    let mut index = NeedleIndex::build(needle, needle_lines);
    if index.wanted_total == 0 {
        return None;
    }
    let mut ring = WindowRing::new(min_height, max_height);
    for (end, line) in lines.iter().enumerate() {
        ring.advance(end, line, &mut index);
    }
    ring.best.filter(|(_, _, score)| *score >= MIN_SIMILARITY)
}

/// Location and character overlap of the closest candidate. Read the text
/// separately through the normal file-read tool.
fn closest_span_hint(content: &str, needle: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let Some((start, height, score)) = best_window(&lines, needle) else {
        return String::new();
    };
    format!(
        "\n\nClosest match (lines {}-{}, {:.0}% per-line text overlap). Use read_file to inspect those lines before retrying.",
        start + 1,
        start + height,
        score * 100.0,
    )
}

/// Edit permission does not grant read permission. Only add the hint when
/// the same path passes the read tool's checks.
pub(super) async fn readable_span_hint(path: &Path, content: &str, needle: &str) -> String {
    if content.len().saturating_add(needle.len()) > MAX_INPUT_BYTES {
        return String::new();
    }
    let Some(path) = path.to_str() else {
        return String::new();
    };
    let (path, content, needle) = (path.to_owned(), content.to_owned(), needle.to_owned());
    tokio::task::spawn_blocking(move || {
        let guard = crate::credential_guard::CredentialGuard::new();
        let safety = hermes_config::file_safety::ReadSafetyGuard::new();
        let readable = crate::tools::file::check_read_path_access_with(
            &path,
            true,
            cfg!(windows),
            &guard,
            &safety,
        );
        if !readable.is_ok_and(|resolved| Path::new(&resolved) == Path::new(&path)) {
            return String::new();
        }
        closest_span_hint(&content, &needle)
    })
    .await
    .unwrap_or_default()
}

#[cfg(test)]
#[path = "nearest_tests.rs"]
mod tests;
