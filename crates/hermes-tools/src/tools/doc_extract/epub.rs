// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! EPUB books.

use std::borrow::Cow;
use std::collections::HashMap;

use super::archive::{part_path, Package};
use super::joined;
use super::xml::{attr, walk_xml, Xml};

const XHTML_BLOCKS: &[&str] = &[
    "p",
    "div",
    "li",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "tr",
    "section",
    "blockquote",
    "pre",
];

/// The visible text of an XHTML part: one line per block element, spacing
/// collapsed.
fn xhtml_text(xml: &[u8], part: &str) -> Result<Vec<String>, String> {
    let (mut text, mut hidden) = (String::new(), 0usize);
    walk_xml(xml, part, |node| match node {
        Xml::Open("head" | "script" | "style", _) => hidden += 1,
        Xml::Close("head" | "script" | "style") => hidden -= 1,
        Xml::Open("br", _) => text.push('\n'),
        Xml::Close(tag) if XHTML_BLOCKS.contains(&tag) => text.push('\n'),
        Xml::Text(chunk) if hidden == 0 => {
            text.extend(
                chunk
                    .chars()
                    .map(|c| if c.is_whitespace() { ' ' } else { c }),
            );
        }
        _ => {}
    })?;
    Ok(text
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect())
}

/// The chapters of an EPUB in reading (spine) order.
pub(super) fn epub(data: &[u8]) -> Result<String, String> {
    let mut package = Package::open(data, "EPUB")?;
    let container = "META-INF/container.xml";
    let mut package_path = None;
    walk_xml(&package.member(container)?, container, |node| {
        if let Xml::Open("rootfile", tag) = node {
            package_path = package_path
                .take()
                .or_else(|| attr(tag, "full-path", false));
        }
    })?;
    let package_path = package_path.ok_or("EPUB container names no package document")?;
    let (package_path, package_xml) = read_package_document(&mut package, package_path)?;
    let (mut manifest, mut spine) = (HashMap::new(), Vec::new());
    walk_xml(&package_xml, &package_path, |node| match node {
        Xml::Open("item", tag) => {
            if let (Some(id), Some(href)) = (attr(tag, "id", false), attr(tag, "href", false)) {
                manifest.insert(id, href);
            }
        }
        Xml::Open("itemref", tag) => spine.extend(attr(tag, "idref", false)),
        _ => {}
    })?;
    let dir = package_path.rsplit_once('/').map_or("", |(dir, _)| dir);
    let mut out = Vec::new();
    for id in spine {
        let Some(part) = manifest
            .get(&id)
            .map(|href| part_path(dir, &href_path(href)))
        else {
            continue;
        };
        let Some(xml) = package.read(&part)? else {
            continue;
        };
        let lines = xhtml_text(&xml, &part)?;
        out.extend(lines);
        out.push(String::new());
    }
    joined(out, "EPUB contains no extractable text", &mut package.text)
}

/// Reads the package document named by `container.xml`'s `full-path`, trying
/// the literal archive member name first and falling back to its normalized
/// percent-decoded path so both literal and URI-encoded `full-path` values
/// resolve without decoding the resolved directory again later.
fn read_package_document(
    package: &mut Package<'_>,
    raw_path: String,
) -> Result<(String, Vec<u8>), String> {
    if let Some(xml) = package.read(&raw_path)? {
        return Ok((raw_path, xml));
    }
    let decoded = part_path("", &href_path(&raw_path));
    let xml = package
        .read(&decoded)?
        .ok_or_else(|| format!("Missing {raw_path}"))?;
    Ok((decoded, xml))
}

/// A manifest href or container path as the archive member path it denotes.
/// Hrefs are URIs, so a name with a space or a non-ASCII character arrives
/// percent-encoded (`Chapter%201.xhtml`, `caf%C3%A9.xhtml`) while the member
/// carries the decoded name. Decoding runs segment by segment; a `%` that
/// does not start a valid escape stays literal while valid escapes in the
/// same segment still decode, and invalid UTF-8 leaves the whole segment as
/// written.
pub(super) fn href_path(href: &str) -> String {
    href.split('/')
        .map(|segment| urlencoding::decode(segment).unwrap_or(Cow::Borrowed(segment)))
        .collect::<Vec<_>>()
        .join("/")
}
