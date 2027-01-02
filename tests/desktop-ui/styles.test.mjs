// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { history, message, openDesktop, outcome } from "./shell.mjs";

const css = readFileSync(new URL("../../desktop/ui/styles.css", import.meta.url), "utf8");

test("scrollbars and lists follow the theme, and a wide window keeps Send in view", () => {
  const rule = (name) => css.slice(css.indexOf(name)).split("}")[0];
  assert.match(rule(":root {"), /color-scheme: light dark;\s*scrollbar-color: var\(--neutral-text\) var\(--canvas\);/);
  assert.match(rule('html[data-theme="dark"] {'), /color-scheme: dark;/);
  assert.match(rule('html[data-theme="light"] {'), /color-scheme: light;/);

  // jsdom has no layout, so read the rules that let the messages give way to the message box.
  const wide = css.slice(css.indexOf("@media (min-width: 721px)"));
  assert.match(wide, /\.chat-transcript,\s*\.session-list \{\s*flex: 1 1 0;\s*min-height: 6rem;\s*max-height: none;/);
  // The focus ring is 2px wide and 2px out, and the chat list would cut it off at its own edge.
  assert.match(css, /--space-1: 4px;/);
  assert.match(rule(".session-list {"), /padding: var\(--space-1\);\s*scroll-padding: var\(--space-1\);/);
  assert.match(wide, /#chat-empty,\s*\.chat-composer \{\s*flex-shrink: 0;/);
});

test("a bar marks the open page and chat, whose purple is hard to tell from black", () => {
  // jsdom drops a shadow with a named colour, so read the rules themselves.
  assert.match(css, /\.nav-btn\[aria-current="page"\] \{\s*box-shadow: inset 0 -4px 0 var\(--color-bright-gold\);/);
  assert.match(css, /\.session-item\[aria-current="true"\] \{\s*box-shadow: inset 4px 0 0 var\(--color-bright-gold\);/);
});

test("a wide table scrolls instead of breaking its words", () => {
  assert.match(css, /\.table-scroll \{\s*overflow-x: auto;/);
  assert.match(css, /\.prose table \{\s*max-width: none;/);
  assert.match(css, /\.prose th,\s*\.prose td \{[^}]*min-width: 6rem;/);
});

test("many images scroll, and a long name wraps beside its whole button", () => {
  assert.match(css, /\.chat-images \{[^}]*flex-wrap: wrap;[^}]*max-height: 12rem;[^}]*overflow-y: auto;/);
  assert.match(css, /\.chat-images\[hidden\] \{\s*display: none;/);
  assert.match(css, /\.chat-images button \{\s*flex: none;/);
  assert.match(css, /\.chat-images span \{\s*min-width: 0;\s*overflow-wrap: anywhere;/);
  // A contrast theme replaces a background and a shadow, but not an outline.
  assert.match(css, /\.drop-target \{\s*outline: 2px dashed/);
});

test("a contrast theme still shows which page and chat are open", () => {
  // jsdom has no contrast themes, so read the rule itself.
  const [, forced] = css.match(/@media \(forced-colors: active\) \{\s*([^}]*\})/);
  for (const open of ['.nav-btn[aria-current="page"]', '.session-item[aria-current="true"]']) {
    assert.ok(forced.includes(`${open},`));
  }
  assert.match(forced, /forced-color-adjust: none;\s*background-color: Highlight;\s*color: HighlightText;/);
});

test("a waiting command stays in view, one at a time, and hides nothing past its edge", async (t) => {
  const { document, window } = await openDesktop(t);
  const sheet = document.createElement("style");
  sheet.textContent = css;
  document.head.append(sheet);
  const style = (el) => window.getComputedStyle(el);
  const waiting = document.getElementById("approval-requests");
  const { firstElementChild } = document.getElementById("approval-template").content;
  const [first, second] = [firstElementChild.cloneNode(true), firstElementChild.cloneNode(true)];
  waiting.append(first, second);
  assert.equal(style(waiting).position, "sticky");
  // Any other scrolling box around it would hold it instead of the window.
  for (let el = waiting; el !== document.documentElement; el = el.parentElement) {
    assert.match(style(el).overflowX, /^(visible)?$/);
    assert.match(style(el).overflowY, /^(visible)?$/);
  }
  assert.equal(style(first).display, "block");
  assert.equal(style(second).display, "none");
  // A press on Allow once whilst it is off must still reach the page, which times presses.
  const [refuse, allow] = first.querySelectorAll("button");
  assert.equal(style(refuse).pointerEvents, "auto");
  assert.equal(style(allow).pointerEvents, "none");
  const value = document.createElement("dd");
  first.querySelector("dl").append(value);
  assert.equal(style(value).whiteSpace, "break-spaces");
  assert.equal(style(value).overflowWrap, "anywhere");
});

test("the message box starts low, and its placeholder is easy to read in both themes", async (t) => {
  // jsdom does not know these properties, so read the rule itself.
  const [box] = css.match(/#chat-input \{[^}]*\}/);
  assert.match(box, /field-sizing: content;\s*min-height: calc\(1lh .*\s*max-height: calc\(6lh /);

  const { document, get } = await openDesktop(t);
  const label = document.querySelector('label[for="chat-input"]');
  assert.equal(label.textContent, "Message");
  assert.equal(label.className, "sr-only");
  assert.equal(get("chat-input").placeholder, "Write a message");

  assert.match(css, /::placeholder \{\s*color: var\(--neutral-text\);\s*opacity: 1;/);
  const block = (name) => css.slice(css.indexOf(name)).split("}")[0];
  const light = (name, theme) => {
    const values = Object.fromEntries(
      Array.from((block(":root {") + block(theme)).matchAll(/(--[\w-]+): ([^;]+);/g), ([, key, value]) => [key, value])
    );
    const parts = values[values[name].slice(4, -1)].match(/\w\w/g).map((part) => {
      const share = parseInt(part, 16) / 255;
      return share <= 0.04045 ? share / 12.92 : ((share + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * parts[0] + 0.7152 * parts[1] + 0.0722 * parts[2] + 0.05;
  };
  for (const theme of ['html[data-theme="dark"] {', 'html[data-theme="light"] {']) {
    const [low, high] = [light("--neutral-text", theme), light("--canvas", theme)].sort((a, b) => a - b);
    assert.ok(high / low >= 4.5, `${theme} ${high / low}`);
  }
});

test("the stylesheet marks fields that are off, cut names and separate tool calls", async (t) => {
  const { document, get, window } = await openDesktop(t);
  const sheet = document.createElement("style");
  sheet.textContent = css;
  document.head.append(sheet);
  const style = (el) => window.getComputedStyle(el);

  const [off, on] = [get("provider-key"), get("provider-model")];
  assert.equal(off.disabled, true);
  assert.notEqual(style(off).backgroundColor, style(on).backgroundColor);
  assert.notEqual(style(off).color, style(on).color);

  // The browser's own search field is too low to touch and has its own colours.
  for (const part of ["minHeight", "borderRadius", "color", "backgroundColor"]) {
    assert.equal(style(get("sessions-search"))[part], style(on)[part], part);
  }
  // jsdom does not style the parts inside a field, so read the rule itself.
  assert.match(css, /::-webkit-search-cancel-button \{\s*display: none;/);
  for (const id of ["sessions-loading", "sessions-error"]) {
    assert.notEqual(style(get(id)).marginBottom, "0px", id);
  }

  assert.equal(style(get("chat-model")).textOverflow, "ellipsis");
  const share = (id) => Number(style(get(id).parentElement).flexGrow);
  assert.ok(share("chat-model") > share("chat-effort"));


  // The notice about a previous reply can name a long path.
  const lines = get("recovery-notice").querySelectorAll("p");
  assert.ok(Array.from(lines).every((line) => style(line).overflowWrap === "anywhere"));

  // Only the more urgent of 2 notices has the strong colour.
  const [gateway, setup] = [get("gateway-notice"), get("onboarding-banner")];
  gateway.hidden = setup.hidden = false;
  assert.notEqual(style(setup).backgroundColor, style(gateway).backgroundColor);
  // Focus must show on the background that its notice has.
  const outline = (notice) => {
    const control = notice.querySelector("button, [tabindex]");
    control.focus();
    return style(control).outlineColor;
  };
  const strong = outline(gateway);
  assert.notEqual(outline(setup), strong);
  gateway.hidden = true;
  assert.equal(style(setup).backgroundColor, style(gateway).backgroundColor);
  assert.equal(outline(setup), strong);

  // It can hold a whole reply, which must not push the chat away or run together.
  const copy = get("recovery-copy");
  assert.equal(copy.tabIndex, 0);
  assert.deepEqual([style(copy).maxHeight, style(copy).overflowY], ["192px", "auto"]);
  assert.ok(Array.from(lines).every((line) => style(line).whiteSpace === "pre-wrap"));

  const reason = style(get("gateway-reason"));
  assert.equal(reason.overflowWrap, "anywhere");
  assert.equal(reason.overflowY, "auto");
  assert.notEqual(reason.marginBottom, "0px");
  assert.equal(reason.maxHeight, "144px");

  const calls = document.createElement("div");
  calls.className = "tool-calls";
  calls.innerHTML = "<ol><li></li><li></li></ol>";
  document.body.append(calls);
  const [first, second] = calls.querySelectorAll("li");
  assert.notEqual(style(first).marginTop, style(second).marginTop);
});

test("a person's own message keeps the line breaks and spaces that they typed", async (t) => {
  const { document, emit, window } = await openDesktop(t);
  const sheet = document.createElement("style");
  sheet.textContent = css;
  document.head.append(sheet);
  const typed = "if x:\n    y = 1";
  const messages = [{ ...message("u", typed), role: "user" }, message("a", typed)];
  emit("desktop://gateway-connected", outcome({ active_session: history("current", messages) }));
  const [mine, reply] = document.querySelectorAll(".chat-message .prose p");
  assert.equal(mine.textContent, typed);
  assert.equal(window.getComputedStyle(mine).whiteSpace, "pre-wrap");
  assert.notEqual(window.getComputedStyle(reply).whiteSpace, "pre-wrap");
});
