// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Document archives: a shared decompression budget and part paths.

use std::collections::HashMap;
use std::io::{Cursor, Read};

use super::xml::{attr, walk_xml, Xml};
use super::Budget;

/// Most members a document archive may list.
pub(super) const MAX_ARCHIVE_MEMBERS: usize = 10_000;
/// Most bytes decompressed from one document archive, all members together.
pub(super) const MAX_UNCOMPRESSED_BYTES: u64 = 200 << 20;

/// A document archive whose reads share one decompression budget, and whose
/// text shares one text budget.
pub(super) struct Package<'a> {
    zip: zip::ZipArchive<Cursor<&'a [u8]>>,
    pub(super) left: u64,
    pub(super) text: Budget,
}

impl<'a> Package<'a> {
    pub(super) fn open(data: &'a [u8], kind: &str) -> Result<Self, String> {
        let zip = zip::ZipArchive::new(Cursor::new(data))
            .map_err(|e| format!("Not a valid {kind}: {e}"))?;
        if zip.len() > MAX_ARCHIVE_MEMBERS {
            return Err(format!(
                "{kind} archive lists {} members, more than the limit of {MAX_ARCHIVE_MEMBERS}",
                zip.len()
            ));
        }
        Ok(Self {
            zip,
            left: MAX_UNCOMPRESSED_BYTES,
            text: Budget::default(),
        })
    }

    /// The member `name`, or `None` when the archive has none. Reading stops
    /// one byte past the budget, so a decompression bomb costs at most that.
    pub(super) fn read(&mut self, name: &str) -> Result<Option<Vec<u8>>, String> {
        let left = self.left;
        let mut bytes = Vec::new();
        let read = match self.zip.by_name(name) {
            Err(zip::result::ZipError::FileNotFound) => return Ok(None),
            member => member
                .map_err(std::io::Error::from)
                .and_then(|member| member.take(left + 1).read_to_end(&mut bytes)),
        };
        read.map_err(|e| format!("Cannot read {name}: {e}"))?;
        self.left = left.checked_sub(bytes.len() as u64).ok_or_else(|| {
            format!("Document expands past the limit of {MAX_UNCOMPRESSED_BYTES} bytes at {name}")
        })?;
        Ok(Some(bytes))
    }

    /// The member `name`, which the format requires.
    pub(super) fn member(&mut self, name: &str) -> Result<Vec<u8>, String> {
        self.read(name)?.ok_or_else(|| format!("Missing {name}"))
    }

    /// Relationship ids and targets from the optional part `name`; a missing
    /// or malformed part gives what could be read.
    pub(super) fn relationships(&mut self, name: &str) -> Result<HashMap<String, String>, String> {
        let mut rels = HashMap::new();
        if let Some(xml) = self.read(name)? {
            let _ = walk_xml(&xml, name, |node| {
                if let Xml::Open("Relationship", tag) = node {
                    let target = attr(tag, "Target", false).unwrap_or_default();
                    rels.extend(attr(tag, "Id", false).map(|id| (id, target)));
                }
            });
        }
        Ok(rels)
    }
}

/// The archive path `target` names, relative to the folder `dir` unless it
/// is absolute or already starts with that folder.
pub(super) fn part_path(dir: &str, target: &str) -> String {
    let bare = target.trim_start_matches('/');
    let joined = if target.starts_with('/') || bare.starts_with(&format!("{dir}/")) {
        bare.to_owned()
    } else {
        format!("{dir}/{bare}")
    };
    let mut parts: Vec<String> = Vec::new();
    for part in joined.split('/') {
        let part = percent_decoded(part);
        match part.as_str() {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

/// One URI path segment as the archive member name it denotes: manifest
/// hrefs and relationship targets are URIs, so a name with a space or a
/// non-ASCII character arrives percent-encoded (`Chapter%201.xhtml`,
/// `caf%C3%A9.xhtml`) while the member carries the decoded name. A `%`
/// that does not start a valid escape, or escapes that are not UTF-8,
/// leave the segment as written.
fn percent_decoded(part: &str) -> String {
    if !part.contains('%') {
        return part.to_owned();
    }
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' && at + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_digit(bytes[at + 1]), hex_digit(bytes[at + 2])) {
                out.push(hi * 16 + lo);
                at += 3;
                continue;
            }
        }
        out.push(bytes[at]);
        at += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| part.to_owned())
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
