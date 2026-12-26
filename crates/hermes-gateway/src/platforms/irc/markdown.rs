// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Markdown to plain IRC text, leaving code untouched.

use std::sync::OnceLock;

use regex::{Captures, Regex};

struct MarkdownRegexes {
    verbatim: Regex,
    placeholder: Regex,
    bold_star: Regex,
    bold_under: Regex,
    italic_star: Regex,
    image: Regex,
    link: Regex,
}

fn markdown_regexes() -> &'static MarkdownRegexes {
    static RE: OnceLock<MarkdownRegexes> = OnceLock::new();
    RE.get_or_init(|| MarkdownRegexes {
        // Code or a URL. A fence left open protects the rest of the text. Asterisks belong to
        // a URL only when more of it follows, as closing emphasis can touch its end.
        verbatim: Regex::new(
            r"(?s)```(?:[A-Za-z0-9_+-]*\n)?(.*?)(?:```|\z)|`([^`\n]+)`|(https?://(?:[^\s)\]*`]|\*+[A-Za-z0-9/])+)",
        )
        .expect("valid verbatim regex"),
        placeholder: Regex::new("\0([0-9]+)\0").expect("valid placeholder regex"),
        bold_star: Regex::new(r"\*\*(\S(?:.*?\S)??)\*\*").expect("valid bold regex"),
        bold_under: Regex::new(r"__(\S(?:.*?\S)??)__").expect("valid bold under regex"),
        italic_star: Regex::new(r"\*([^\s*](?:.*?[^\s*])??)\*").expect("valid italic regex"),
        image: Regex::new(r"!\[([^\]]*)\]\(([^)]+)\)").expect("valid image regex"),
        link: Regex::new(r"\[([^\]]+)\]\(([^)]+)\)").expect("valid link regex"),
    })
}

/// Strip basic Markdown syntax into plain IRC text whilst preserving URLs and code.
#[must_use]
pub fn strip_markdown(content: &str) -> String {
    let re = markdown_regexes();
    // IRC cannot carry NUL, so once removed from the text it can mark where code and URLs go back.
    let content = content.replace('\0', "");
    let mut verbatim = Vec::new();
    let s = re.verbatim.replace_all(&content, |found: &Captures<'_>| {
        let body = found.iter().skip(1).flatten().next();
        verbatim.push(body.map_or("", |text| text.as_str()).to_owned());
        format!("\0{}\0", verbatim.len() - 1)
    });
    let s = re.image.replace_all(&s, "$2");
    let s = re.link.replace_all(&s, "$1 ($2)");
    let s = re.bold_star.replace_all(&s, "$1");
    let s = re.bold_under.replace_all(&s, "$1");
    let s = re.italic_star.replace_all(&s, "$1");
    let restore = |found: &Captures<'_>| {
        let index = found[1].parse::<usize>().ok();
        index
            .and_then(|i| verbatim.get(i))
            .cloned()
            .unwrap_or_default()
    };
    re.placeholder.replace_all(&s, restore).into_owned()
}
