// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

fn ref_extract_urls(text: &str) -> Vec<String> {
    let re = Regex::new(r"https?://[^\s<>\[\](){}]+").expect("valid regex");
    re.find_iter(text).map(|m| m.as_str().to_string()).collect()
}

fn ref_extract_markdown_images(text: &str) -> (String, Vec<String>) {
    let image_re = Regex::new(r"!\[[^\]]*\]\(([^)]+)\)").expect("valid regex");
    let mut images = Vec::new();
    let cleaned = image_re
        .replace_all(text, |caps: &regex::Captures| {
            if let Some(url) = caps.get(1).map(|m| m.as_str().trim()) {
                images.push(url.to_string());
            }
            ""
        })
        .to_string();
    let cleaned = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string();
    (cleaned, images)
}

fn ref_looks_like_image_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if lower.contains("fal.media")
        || lower.contains("fal-cdn")
        || lower.contains("replicate.delivery")
    {
        return true;
    }
    let base = lower.split('?').next().unwrap_or(lower.as_str());
    [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".svg", ".avif", ".heic", ".heif",
        ".tiff", ".tif",
    ]
    .iter()
    .any(|ext| base.ends_with(ext))
}

fn ref_strip_md_images(text: &str, images: &mut Vec<InlineImageRef>) -> String {
    let md_re =
        Regex::new(r"([ \t]*)!\[([^\]]*)\]\((https?://[^\s)]+)\)([ \t]*)").expect("valid regex");
    md_re
        .replace_all(text, |caps: &regex::Captures| {
            let url = &caps[3];
            if ref_looks_like_image_url(url) {
                let alt = caps[2].trim();
                images.push(InlineImageRef {
                    url: url.to_string(),
                    alt_text: (!alt.is_empty()).then(|| alt.to_string()),
                });
                inline_image_gap(&caps[1], &caps[4]).to_string()
            } else {
                caps[0].to_string()
            }
        })
        .to_string()
}

fn ref_strip_html_images(text: &str, images: &mut Vec<InlineImageRef>) -> String {
    let html_re =
        Regex::new(r#"([ \t]*)<img[^>]*\bsrc=["']?(https?://[^"' >]+)["']?[^>]*>([ \t]*)"#)
            .expect("valid regex");
    html_re
        .replace_all(text, |caps: &regex::Captures| {
            let url = &caps[2];
            if ref_looks_like_image_url(url) {
                images.push(InlineImageRef {
                    url: url.to_string(),
                    alt_text: None,
                });
                inline_image_gap(&caps[1], &caps[3]).to_string()
            } else {
                caps[0].to_string()
            }
        })
        .to_string()
}

fn ref_extract_inline_images(text: &str) -> (String, Vec<InlineImageRef>) {
    let mut images = Vec::new();
    let without_md = ref_strip_md_images(text, &mut images);
    let without_html = ref_strip_html_images(&without_md, &mut images);
    if images.is_empty() {
        return (text.to_string(), images);
    }
    let mut cleaned = media_markers::collapse_blank_lines(&without_html)
        .trim()
        .to_string();
    if cleaned.chars().all(media_markers::is_marker_residue) {
        cleaned.clear();
    }
    (cleaned, images)
}

#[test]
fn extract_urls_matches_reference_on_normal_and_near_miss_inputs() {
    let cases = [
        "",
        "Plain reply talking about http and www.example.com without schemes.",
        "Ignore ftp://files.example.com/a and mailto:user@example.com",
        "Bare schemes http:// and https:// without host characters",
        "Mixed <https://example.com/a?x=1> (http://sub.example.org/b) [https://x.io/c]",
        "Uppercase HTTP://EXAMPLE.COM/A stays unmatched while https://ok.test/x matches",
        "Unicode https://example.com/café.png trailing",
    ];
    for input in cases {
        assert_eq!(extract_urls(input), ref_extract_urls(input), "{input:?}");
    }
    let huge_plain = "ordinary assistant prose ".repeat(4_096);
    assert!(extract_urls(&huge_plain).is_empty());
    let huge_with_tail = format!("{huge_plain} https://tail.example.com/final");
    assert_eq!(
        extract_urls(&huge_with_tail),
        vec!["https://tail.example.com/final"]
    );
}

#[test]
fn extract_markdown_images_matches_reference_including_whitespace_collapse() {
    let cases = [
        "",
        "   \t\r\n   ",
        "plain single spaced ascii text",
        "  two  spaces  only  ",
        "  plain   text\n\twith   extra\u{00A0}spaces  ",
        "Rust code vec![1, 2, 3] and #![allow(dead_code)]",
        "Near miss ![unclosed and [normal](https://example.com/doc)",
        "Padded ![ alt ](  https://cdn.example.com/pic.png  ) tail",
        "Empty url ![alt](   ) keeps empty trimmed entry",
        "Two ![a](https://i.test/1.png) mid ![b](https://i.test/2.jpg) end",
    ];
    for input in cases {
        assert_eq!(
            extract_markdown_images(input),
            ref_extract_markdown_images(input),
            "{input:?}"
        );
    }
}

#[test]
fn extract_inline_images_matches_reference_across_normal_and_adversarial_cases() {
    let cases = [
        "",
        "Plain 500B prose without schemes or tags.",
        "Plain text with https://example.com/docs and no image tags.",
        "Rust snippet `vec![1, 2, 3]` with no URL.",
        "Rust snippet `vec![1, 2, 3]` plus https://example.com/a.png link.",
        "Only markdown ![chart](https://cdn.example.com/PIC.PNG?w=100) here.",
        "Only HTML <img alt=\"x\" src='https://FAL-CDN.example/a'> here.",
        "Replicate ![gen](https://REPLICATE.DELIVERY/pbxt/out) ok.",
        "Non-image ![doc](https://example.com/report.pdf) and <img src=\"https://example.com/x\">",
        "Uppercase <IMG SRC=\"https://example.com/a.png\"> remains untouched.",
        "Near miss <img alt=\"no-src\"> with https://example.com/a.png elsewhere.",
        "Split tag <im![a](https://example.com/a.png)g src=\"https://example.com/b.png\"> end",
        "Residue only (  ![a](https://example.com/a.png)  ).",
    ];
    for input in cases {
        assert_eq!(
            extract_inline_images(input),
            ref_extract_inline_images(input),
            "{input:?}"
        );
    }
}

#[test]
fn extract_inline_images_handles_huge_replies_with_and_without_images() {
    let plain_100k = "Assistant prose with **markdown** and `code` blocks.\n".repeat(2_000);
    let (cleaned, images) = extract_inline_images(&plain_100k);
    assert!(images.is_empty());
    assert_eq!(cleaned, plain_100k);

    let with_tail = format!("{plain_100k}\n![tail](https://cdn.example.com/final.webp)");
    let (cleaned_tail, tail_images) = extract_inline_images(&with_tail);
    assert_eq!(tail_images.len(), 1);
    assert_eq!(tail_images[0].url, "https://cdn.example.com/final.webp");
    assert_eq!(tail_images[0].alt_text.as_deref(), Some("tail"));
    assert_eq!(cleaned_tail, plain_100k.trim());
}
