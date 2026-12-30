// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import {
  history, info, message, openDesktop, outcome, ready, session, settle,
} from "./shell.mjs";

const stream = "desktop://chat-stream";
const text = (value) => [{ kind: "text", text: value }];
const link = (href, label = "Label") => ({ kind: "link", href, children: text(label) });
const reply = (id, ...children) => ({
  ...message(id, "content"), blocks: [{ kind: "paragraph", children }],
});
const delta = (data = {}) => ({
  kind: "message_delta", session_id: "current", message_id: "reply", seq: null, content: "More",
  blocks: [], ...data,
});

async function open(t, commands, ...messages) {
  const desktop = await openDesktop(t, commands);
  desktop.emit("desktop://gateway-connected", outcome({
    sessions: [session("current")], active_session: history("current", messages), onboarding: null,
  }));
  await settle();
  const transcript = desktop.get("chat-transcript");
  return {
    ...desktop,
    transcript,
    dialog: desktop.get("link-dialog"),
    links: () => Array.from(transcript.querySelectorAll("a")),
    // A keyboard or a mouse puts the focus on the link before it is chosen.
    choose(el = transcript.querySelector("a")) {
      el.focus();
      el.click();
    },
  };
}

test("a web link shows its real site and whole address, and only Open sends it", async (t) => {
  const { calls, choose, dialog, document, get, links, log, transcript } = await open(t, {
    open_link: () => null,
  }, reply("a",
    link("https://google.com@evil.example/x", "https://google.com"),
    link("https://b\u00fccher.example/\u202egpj.exe"),
    link("HTTP://example.com:8080/a?b=1&c=<i>#d"),
  ));
  assert.equal(transcript.querySelector("p").textContent, "https://google.comLabelLabel");
  const before = log.length;
  for (const [index, site, address] of [
    [0, "evil.example", "https://google.com@evil.example/x"],
    [1, "xn--bcher-kva.example", "https://xn--bcher-kva.example/%E2%80%AEgpj.exe"],
    [2, "example.com:8080", "http://example.com:8080/a?b=1&c=%3Ci%3E#d"],
  ]) {
    choose(links()[index]);
    assert.equal(dialog.open, true);
    assert.equal(get("link-site").textContent, `Site: ${site}`);
    assert.equal(get("link-address").textContent, address);
    assert.equal(document.activeElement, get("link-address"));
    get("link-cancel-btn").click();
    assert.equal(dialog.open, false);
    assert.equal(document.activeElement, links()[index]);
  }
  assert.equal(log.length, before);

  choose(links()[2]);
  get("link-open-btn").click();
  await settle();
  assert.deepEqual(calls("open_link"), [{ address: "http://example.com:8080/a?b=1&c=%3Ci%3E#d" }]);
});

test("a click on a link never moves the app window", async (t) => {
  const { document, links, window } = await open(t, {}, reply("a", {
    kind: "link", href: "https://example.com/", children: [{ kind: "code", text: "code" }],
  }));
  const allowed = (target) =>
    target.dispatchEvent(new window.MouseEvent("click", { bubbles: true, cancelable: true }));
  assert.equal(allowed(links()[0]), false);
  assert.equal(allowed(links()[0].firstChild), false);
  assert.equal(allowed(document.querySelector(".skip-link")), true);
});

test("the web view's own menu opens only for text, and never on a link", async (t) => {
  const { document, get, links, window } = await open(t, {}, reply("a", link("https://example.com/")));
  const allowed = (target) =>
    target.dispatchEvent(new window.MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
  const page = get("workspace-heading");
  assert.equal(allowed(get("chat-input")), true, "to paste");
  assert.equal(allowed(page), false, "it would offer to load the page again");
  document.getSelection().selectAllChildren(page);
  assert.equal(allowed(page), true, "to copy");
  assert.equal(allowed(links()[0]), false);
});

test("no key loads the page again, which would lose the answer to a message", async (t) => {
  const { document, window } = await open(t, {}, reply("a", link("https://example.com/")));
  const allowed = (key, held = {}) =>
    document.dispatchEvent(new window.KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...held }));
  assert.equal(allowed("F5"), false);
  assert.equal(allowed("F5", { ctrlKey: true }), false);
  assert.equal(allowed("r", { ctrlKey: true }), false);
  assert.equal(allowed("R", { ctrlKey: true, shiftKey: true }), false);
  assert.equal(allowed("r", { metaKey: true }), false);
  assert.equal(allowed("r"), true);
  assert.equal(allowed("f", { ctrlKey: true }), true, "to find text");
});

test("anything but a web address stays plain text with its address", async (t) => {
  const refused = [
    "src/main.rs", "#part", "//example.com", "mailto:a@example.com?attach=/etc/passwd",
    "http://[::1", "https://", "tauri://localhost/", "javascript:alert(1)", " https://example.com",
  ];
  const { links, transcript } = await open(t, {}, reply("a", ...refused.map((href) => link(href))));
  assert.deepEqual(links(), []);
  assert.equal(
    transcript.querySelector("p").textContent,
    refused.map((href) => `Label (${href})`).join("")
  );
});

test("the second click of a double-click on a link does not choose Open", async (t) => {
  const { calls, choose, dialog, get, window } = await open(t, { open_link: () => null },
    reply("a", link("https://example.com/")));
  const click = (detail) =>
    get("link-open-btn").dispatchEvent(new window.MouseEvent("click", { detail }));
  choose();
  click(2);
  assert.deepEqual(calls("open_link"), []);
  assert.equal(dialog.open, true);
  click(1);
  assert.deepEqual(calls("open_link"), [{ address: "https://example.com/" }]);
});

test("the window waits for the system and closes before it says that the link opened", async (t) => {
  const pending = Promise.withResolvers();
  const { choose, dialog, document, get, links } = await open(t, {
    open_link: () => pending.promise,
  }, reply("a", link("https://example.com/")));
  let openAtNews;
  const news = get("sr-live");
  Object.defineProperty(news, "textContent", { set() { openAtNews = dialog.open; } });
  choose();
  choose(get("link-open-btn"));
  assert.equal(get("link-open-btn").disabled, true);
  assert.equal(get("link-cancel-btn").disabled, false);
  assert.equal(document.activeElement, get("link-address"));
  assert.equal(dialog.open, true);
  pending.resolve(null);
  await settle();
  assert.equal(dialog.open, false);
  assert.equal(openAtNews, false);
  assert.equal(document.activeElement, links()[0]);
});

test("a failure keeps the window open with its reason until the next try or link", async (t) => {
  const results = [Promise.reject("Could not open your browser."), new Promise(() => {}), null];
  results[0].catch(() => {});
  const { choose, dialog, get } = await open(t, {
    open_link: () => results.shift(),
  }, reply("a", link("https://example.com/")));
  choose();
  get("link-open-btn").click();
  await settle();
  const error = get("link-error");
  assert.equal(dialog.open, true);
  assert.equal(error.hidden, false);
  assert.equal(error.textContent, "Could not open your browser.");
  assert.equal(get("link-open-btn").disabled, false);
  get("link-open-btn").click();
  assert.equal(error.hidden, true);
  error.hidden = false;
  get("link-cancel-btn").click();
  choose();
  assert.equal(error.hidden, true);
  assert.equal(get("link-open-btn").disabled, false);
  get("link-open-btn").click();
  await settle();
  assert.equal(get("sr-live").textContent, "Opened outside the app.");
});

test("a late answer for an earlier link leaves the next window alone", async (t) => {
  const answers = [Promise.withResolvers(), Promise.withResolvers()];
  const queue = [...answers];
  const { choose, dialog, get } = await open(t, {
    open_link: () => queue.shift().promise,
  }, reply("a", link("https://example.com/")));
  for (const _ of answers) {
    choose();
    get("link-open-btn").click();
    get("link-cancel-btn").click();
  }
  choose();
  answers[0].reject("late failure");
  answers[1].resolve(null);
  await settle();
  assert.equal(dialog.open, true);
  assert.equal(get("link-error").hidden, true);
  assert.notEqual(get("sr-live").textContent, "Opened outside the app.");
});

test("Escape in the link window leaves the setup notice alone", async (t) => {
  const { calls, choose, get, key } = await open(t, {
    onboarding_status: () => ({ reason: "no_key", visible: true, blocking: false }),
    dismiss_onboarding: () => ready,
  }, reply("a", link("https://example.com/")));
  choose();
  key("Escape");
  await settle();
  assert.equal(get("onboarding-banner").hidden, false);
  get("link-cancel-btn").click();
  key("Escape");
  await settle();
  assert.equal(get("onboarding-banner").hidden, true);
  assert.deepEqual(calls("dismiss_onboarding"), [{}]);
});

test("a finished reply keeps its nodes, and lost focus moves to the page", async (t) => {
  const { choose, document, emit, get, links, transcript } = await open(t, {},
    reply("earlier", link("https://example.com/")));
  const [first] = links();
  choose(first);
  emit(stream, delta({ blocks: [{ kind: "paragraph", children: [link("https://example.com/2")] }] }));
  assert.equal(links()[0], first);
  get("link-cancel-btn").click();
  assert.equal(document.activeElement, first);

  choose(links()[1]);
  emit(stream, delta({ content: "Changed", blocks: [{ kind: "paragraph", children: text("Changed") }] }));
  assert.equal(transcript.textContent.includes("Changed"), true);
  get("link-cancel-btn").click();
  assert.equal(document.activeElement, get("main-content"));
});

test("About opens the latest release through the link window", async (t) => {
  const details = Promise.withResolvers();
  const { calls, document, get, key } = await openDesktop(t, {
    app_info: () => details.promise,
    open_link: () => null,
  });
  document.querySelector('[data-view="about"]').click();
  assert.equal(get("about-release").hidden, true);
  details.resolve({ ...info, repository: "https://example.com/owner/app" });
  await settle();
  assert.equal(get("about-release").hidden, false);

  const button = get("about-release-btn");
  button.focus();
  button.click();
  const dialog = get("link-dialog");
  assert.equal(dialog.open, true);
  assert.equal(get("link-site").textContent, "Site: example.com");
  assert.equal(get("link-address").textContent, "https://example.com/owner/app/releases/latest");
  // The page sees the Escape that closes the window, and must stay in About.
  key("Escape");
  dialog.close();
  assert.equal(document.activeElement, button);
  assert.equal(get("view-about").hidden, false);
  assert.deepEqual(calls("open_link"), []);

  button.click();
  get("link-open-btn").click();
  await settle();
  assert.deepEqual(calls("open_link"), [
    { address: "https://example.com/owner/app/releases/latest" },
  ]);
});
