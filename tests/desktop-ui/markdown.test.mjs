// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import { history, message, openDesktop, outcome } from "./shell.mjs";

const text = (value) => [{ kind: "text", text: value }];

test("Markdown builds semantic nodes and displays literal markup as text", async (t) => {
  const blocks = [
    { kind: "heading", level: 7, children: text("Heading") },
    { kind: "heading", level: -1, children: text("Top") },
    { kind: "paragraph", children: [
      { kind: "strong", children: [{ kind: "emphasis", children: text("<b>plain</b>") }] },
      { kind: "code", text: "<script>" },
      { kind: "link", href: "https://example.test/", children: text("Link") },
      { kind: "unsupported", text: "ignore" },
    ] },
    { kind: "blockquote", children: text("Quote") },
    { kind: "code_block", language: "html", code: "<img>" },
    { kind: "list", ordered: true, start: 3, items: [text("First"), text("Next")] },
    { kind: "list", ordered: false, start: 1, items: [text("Bullet")] },
    { kind: "table", headers: [text("Column")], rows: [[text("Cell")]] },
    { kind: "thematic_break" },
    { kind: "unsupported", children: text("ignore") },
  ];
  const { document, emit } = await openDesktop(t);
  const reply = { ...message("a", ""), blocks };
  emit("desktop://gateway-connected", outcome({ active_session: history("current", [reply]) }));
  const pane = document.querySelector(".chat-message .prose");
  const content = (selector) => pane.querySelector(selector).textContent;
  assert.equal(content("h6"), "Heading");
  assert.equal(content("h1"), "Top");
  assert.equal(content("strong em"), "<b>plain</b>");
  assert.equal(content("p code"), "<script>");
  assert.equal(content("blockquote p"), "Quote");
  assert.equal(content('pre code[data-language="html"]'), "<img>");
  assert.equal(content("ol li:nth-child(2)"), "Next");
  assert.equal(pane.querySelector("ol").start, 3);
  assert.equal(content("ul li"), "Bullet");
  assert.equal(content('thead th[scope="col"]'), "Column");
  assert.equal(content(".table-scroll > table > tbody td"), "Cell");
  assert.ok(pane.querySelector("hr"));
  assert.equal(pane.querySelector("script, img, b"), null);
  assert.doesNotMatch(pane.textContent, /ignore/);
  assert.equal(pane.querySelector("a").target, "_blank");
  assert.equal(pane.querySelector("a").rel, "noopener noreferrer");
  assert.equal(pane.querySelector("a").href, "https://example.test/");
});
