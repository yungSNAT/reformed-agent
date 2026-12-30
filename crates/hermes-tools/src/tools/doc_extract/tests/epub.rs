// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::zip_of;
use crate::tools::doc_extract::epub::epub;

fn epub_fixture(container: &str) -> Vec<u8> {
    let opf = r#"<package><manifest>
<item id="c1" href="text/ch1.xhtml"/><item id="c2" href="text/ch2.xhtml"/><item id="gone" href="gone.xhtml"/><item href="noid.xhtml"/>
</manifest><spine><itemref idref="c2"/><itemref idref="c1"/><itemref idref="missing"/><itemref idref="gone"/></spine></package>"#;
    let ch1 = "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.1//EN\" \"http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd\"><html><head><title>T</title><style>p{}</style></head><body><h1>Chapter   One</h1><p>Hello\n  <b>bold</b>&nbsp;world&unknown;</p><script>var x;</script><div>a<br/>b</div></body></html>";
    zip_of(&[
        ("META-INF/container.xml", container),
        ("OEBPS/content.opf", opf),
        ("OEBPS/text/ch1.xhtml", ch1),
        (
            "OEBPS/text/ch2.xhtml",
            "<html><body><p>Second first</p></body></html>",
        ),
    ])
}

#[test]
fn epub_reads_chapters_in_spine_order() {
    let container = r#"<container><rootfiles><rootfile full-path="OEBPS/content.opf"/><rootfile full-path="other.opf"/></rootfiles></container>"#;
    let text = epub(&epub_fixture(container)).unwrap();
    assert_eq!(
        text,
        "Second first\n\nChapter One\nHello bold world\na\nb\n"
    );
}

#[test]
fn epub_errors_name_the_problem() {
    let no_root = epub_fixture("<container><rootfiles/></container>");
    assert_eq!(
        epub(&no_root).unwrap_err(),
        "EPUB container names no package document"
    );
    assert_eq!(
        epub(&zip_of(&[("a", "b")])).unwrap_err(),
        "Missing META-INF/container.xml"
    );
    let empty = zip_of(&[
        (
            "META-INF/container.xml",
            r#"<container><rootfile full-path="p.opf"/></container>"#,
        ),
        ("p.opf", "<package><manifest/><spine/></package>"),
    ]);
    assert_eq!(
        epub(&empty).unwrap_err(),
        "EPUB contains no extractable text"
    );
    let broken = zip_of(&[
        (
            "META-INF/container.xml",
            r#"<container><rootfile full-path="p.opf"/></container>"#,
        ),
        ("p.opf", "<package><manifest></spine></package>"),
    ]);
    let error = epub(&broken).unwrap_err();
    assert!(error.starts_with("Malformed XML in p.opf"), "{error}");
    let bad_chapter = zip_of(&[
        (
            "META-INF/container.xml",
            r#"<container><rootfile full-path="OEBPS/content.opf"/></container>"#,
        ),
        (
            "OEBPS/content.opf",
            r#"<package><manifest><item id="bad" href="bad.xhtml"/></manifest><spine><itemref idref="bad"/></spine></package>"#,
        ),
        ("OEBPS/bad.xhtml", "<html><body><p></body></html>"),
    ]);
    let error = epub(&bad_chapter).unwrap_err();
    assert!(
        error.starts_with("Malformed XML in OEBPS/bad.xhtml"),
        "{error}"
    );
}

#[test]
fn epub_reads_chapters_named_by_percent_encoded_hrefs() {
    let data = zip_of(&[
        (
            "META-INF/container.xml",
            r#"<container><rootfile full-path="OEBPS/content.opf"/></container>"#,
        ),
        (
            "OEBPS/content.opf",
            r#"<package><manifest><item id="c1" href="text/Chapter%201.xhtml"/><item id="c2" href="text/caf%C3%A9.xhtml"/></manifest><spine><itemref idref="c1"/><itemref idref="c2"/></spine></package>"#,
        ),
        (
            "OEBPS/text/Chapter 1.xhtml",
            "<html><body><p>First chapter</p></body></html>",
        ),
        (
            "OEBPS/text/café.xhtml",
            "<html><body><p>Second chapter</p></body></html>",
        ),
    ]);
    assert_eq!(
        epub(&data).unwrap(),
        "First chapter\n\nSecond chapter\n"
    );
}

#[test]
fn epub_keeps_container_path_and_package_folder_literal() {
    // The container full-path names the member literally, percent escapes
    // included, and the package folder is not decoded a second time when
    // a chapter href resolves against it.
    let data = zip_of(&[
        (
            "META-INF/container.xml",
            r#"<container><rootfile full-path="Books%2520/book%20edition.opf"/></container>"#,
        ),
        (
            "Books%2520/book%20edition.opf",
            r#"<package><manifest><item id="c1" href="Chapter%201.xhtml"/></manifest><spine><itemref idref="c1"/></spine></package>"#,
        ),
        (
            "Books%2520/Chapter 1.xhtml",
            "<html><body><p>Only chapter</p></body></html>",
        ),
    ]);
    assert_eq!(epub(&data).unwrap(), "Only chapter\n");
}
