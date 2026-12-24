import assert from "node:assert/strict";
import test from "node:test";
import { openDesktop, settle } from "./shell.mjs";

const text = (value) => [{ kind: "text", text: value }];
const paragraph = (value) => ({ kind: "paragraph", children: text(value) });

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
    { kind: "list", ordered: true, items: [text("First"), text("Next")] },
    { kind: "list", ordered: false, items: [text("Bullet")] },
    { kind: "table", headers: [text("Column")], rows: [[text("Cell")]] },
    { kind: "thematic_break" },
    { kind: "unsupported", children: text("ignore") },
  ];
  const { get, calls } = await openDesktop(t, { render_markdown: () => ({ blocks }) });
  get("md-sample-btn").click();
  assert.equal(get("md-loading").hidden, false);
  assert.equal(get("md-render-btn").disabled, true);
  await settle();
  assert.deepEqual(calls("render_markdown"), [{ input: get("md-input").value }]);
  const pane = get("md-rendered");
  const content = (selector) => pane.querySelector(selector).textContent;
  assert.equal(content("h6"), "Heading");
  assert.equal(content("h1"), "Top");
  assert.equal(content("strong em"), "<b>plain</b>");
  assert.equal(content("p code"), "<script>");
  assert.equal(content("blockquote p"), "Quote");
  assert.equal(content('pre code[data-language="html"]'), "<img>");
  assert.equal(content("ol li:nth-child(2)"), "Next");
  assert.equal(content("ul li"), "Bullet");
  assert.equal(content('thead th[scope="col"]'), "Column");
  assert.equal(content("tbody td"), "Cell");
  assert.ok(pane.querySelector("hr"));
  assert.equal(pane.querySelector("script, img, b"), null);
  assert.doesNotMatch(pane.textContent, /ignore/);
  assert.equal(pane.querySelector("a").target, "_blank");
  assert.equal(pane.querySelector("a").rel, "noopener noreferrer");
  assert.equal(pane.querySelector("a").href, "https://example.test/");
});

test("a failed render can be retried, replaced and cleared", async (t) => {
  const { get, calls } = await openDesktop(t, {
    render_markdown({ input }) {
      if (input === "fail") throw new Error("parse failed");
      return { blocks: [paragraph(input)] };
    },
  });
  const input = get("md-input");
  const button = get("md-render-btn");
  input.value = "fail";
  button.click();
  await settle();
  assert.match(get("md-error").textContent, /parse failed/);
  assert.equal(get("md-error").hidden, false);
  assert.equal(get("md-rendered").hidden, true);
  assert.equal(get("md-loading").hidden, true);
  assert.equal(button.disabled, false);
  for (const value of ["first", "second"]) {
    input.value = value;
    button.click();
    await settle();
    assert.equal(get("md-error").hidden, true);
    assert.equal(get("md-rendered").hidden, false);
    assert.equal(get("md-rendered").textContent, value);
  }
  get("md-clear-btn").click();
  assert.equal(input.value, "");
  assert.equal(get("md-empty").hidden, false);
  assert.equal(get("md-rendered").textContent, "");
  assert.equal(calls("render_markdown").length, 3);
});

test("clearing a pending render keeps the cleared preview empty", async (t) => {
  const pending = Promise.withResolvers();
  const { get } = await openDesktop(t, { render_markdown: () => pending.promise });
  get("md-input").value = "old";
  get("md-render-btn").click();
  get("md-clear-btn").click();
  assert.equal(get("md-render-btn").disabled, false);
  assert.equal(get("md-loading").hidden, true);
  pending.resolve({ blocks: [paragraph("old")] });
  await settle();
  assert.equal(get("md-input").value, "");
  assert.equal(get("md-rendered").hidden, true);
  assert.equal(get("md-rendered").textContent, "");
  assert.equal(get("md-empty").hidden, false);
});

test("an older render error cannot hide a newer sample", async (t) => {
  const first = Promise.withResolvers();
  const { get } = await openDesktop(t, {
    render_markdown: ({ input }) => input === "old"
      ? first.promise
      : { blocks: [paragraph("newer")] },
  });
  get("md-input").value = "old";
  get("md-render-btn").click();
  get("md-sample-btn").click();
  await settle();
  assert.equal(get("md-rendered").textContent, "newer");
  first.reject(new Error("outdated"));
  await settle();
  assert.equal(get("md-error").hidden, true);
  assert.equal(get("md-rendered").hidden, false);
  assert.equal(get("md-rendered").textContent, "newer");
});
