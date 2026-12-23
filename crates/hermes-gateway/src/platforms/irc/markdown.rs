//! Markdown to plain IRC text, leaving code untouched.

use std::sync::OnceLock;

use regex::{Captures, Regex};

struct MarkdownRegexes {
    code: Regex,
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
        // A fence left open protects the rest of the text.
        code: Regex::new(r"(?s)```(?:[A-Za-z0-9_+-]*\n)?(.*?)(?:```|\z)|`([^`\n]+)`")
            .expect("valid code regex"),
        placeholder: Regex::new("\0([0-9]+)\0").expect("valid placeholder regex"),
        bold_star: Regex::new(r"\*\*(.+?)\*\*").expect("valid bold regex"),
        bold_under: Regex::new(r"__(.+?)__").expect("valid bold under regex"),
        italic_star: Regex::new(r"\*(.+?)\*").expect("valid italic regex"),
        image: Regex::new(r"!\[([^\]]*)\]\(([^)]+)\)").expect("valid image regex"),
        link: Regex::new(r"\[([^\]]+)\]\(([^)]+)\)").expect("valid link regex"),
    })
}

/// Strip basic Markdown syntax into plain IRC text whilst preserving URLs and code.
#[must_use]
pub fn strip_markdown(content: &str) -> String {
    let re = markdown_regexes();
    // IRC cannot carry NUL, so once removed from the text it can mark where code goes back.
    let content = content.replace('\0', "");
    let mut code = Vec::new();
    let s = re.code.replace_all(&content, |found: &Captures<'_>| {
        let body = found.get(1).or_else(|| found.get(2));
        code.push(body.map_or("", |text| text.as_str()).to_owned());
        format!("\0{}\0", code.len() - 1)
    });
    let s = re.image.replace_all(&s, "$2");
    let s = re.link.replace_all(&s, "$1 ($2)");
    let s = re.bold_star.replace_all(&s, "$1");
    let s = re.bold_under.replace_all(&s, "$1");
    let s = re.italic_star.replace_all(&s, "$1");
    let restore = |found: &Captures<'_>| {
        let index = found[1].parse::<usize>().ok();
        index.and_then(|i| code.get(i)).cloned().unwrap_or_default()
    };
    re.placeholder.replace_all(&s, restore).into_owned()
}
