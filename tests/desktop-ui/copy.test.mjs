// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import assert from "node:assert/strict";
import test from "node:test";
import { connected, history, message, openDesktop, outcome, session, settle } from "./shell.mjs";

const stream = "desktop://chat-stream";
const status = "desktop://gateway-status";
const failure = "Could not copy. Select the text and copy it instead.";
const code = 'if (a < b) {\n  say("<b>&amp;</b>");\n}\n';
const paragraph = (...children) => ({ kind: "paragraph", children });
const reply = (id, content, ...blocks) => ({ ...message(id, content), blocks });
const linked = () => reply("a", "x", paragraph({
  kind: "link", href: "https://example.com/a b", children: [{ kind: "text", text: "x" }],
}));
const event = (kind, data = {}) => ({
  kind, session_id: "current", message_id: "reply", seq: null, ...data,
});
const delta = event("message_delta", {
  delta: "Part", blocks: [{ kind: "code_block", language: "", code }],
});
const completed = event("message_complete", {
  content: "Done", blocks: [], status: "complete", reply_saved: true, error: null, warning: null,
});

async function open(t, { commands = {}, messages = [], clipboard } = {}) {
  const copied = [];
  const timers = [];
  const desktop = await openDesktop(t, {
    list_sessions: () => ({ sessions: [session("current")], next_offset: null }), ...commands,
  }, {
    before(window) {
      const value = clipboard === undefined ? { writeText: async (text) => copied.push(text) } : clipboard;
      Object.defineProperty(window.navigator, "clipboard", { value });
      window.setTimeout = (run, delay) => timers.push({ run, delay });
      window.clearTimeout = (id) => id && (timers[id - 1].run = () => {});
    },
  });
  desktop.emit("desktop://gateway-connected", outcome({
    sessions: [session("current")], active_session: history("current", messages),
  }));
  await settle();
  const transcript = desktop.get("chat-transcript");
  return {
    ...desktop,
    copied,
    timers,
    showLink: () => transcript.querySelector("a").click(),
    buttons: () => Array.from(transcript.querySelectorAll("button")),
    labels: () => Array.from(transcript.querySelectorAll("button"), (button) => button.textContent),
    async press(button) {
      button.focus();
      button.click();
      await settle();
    },
  };
}

test("a message copies its text as written and a code block copies only its code", async (t) => {
  const content = `**Bold** <i>\n\`\`\`\n${code}\`\`\``;
  const { buttons, copied, get, labels, press } = await open(t, {
    messages: [
      reply("a", content, paragraph({ kind: "text", text: "Bold <i>" }), { kind: "code_block", code }),
      message("b", "Plain"),
      message("c", ""),
    ],
  });
  assert.deepEqual(labels(), ["Copy message", "Copy code", "Copy message"]);
  const [whole, block, plain] = buttons();
  assert.equal(whole.parentElement.className, "chat-message-head");
  assert.equal(block.nextElementSibling.tagName, "PRE");
  for (const button of buttons()) {
    assert.equal(button.type, "button");
    assert.equal(button.getAttribute("aria-live"), "off");
  }
  await press(whole);
  await press(block);
  await press(plain);
  assert.deepEqual(copied, [content, code, "Plain"]);
  assert.equal(get("sr-live").textContent, "Copied.");
});

test("a button says 'Copied' for 2 seconds after the last press", async (t) => {
  const { buttons, press, timers } = await open(t, { messages: [message("a", "Text")] });
  const [button] = buttons();
  await press(button);
  assert.equal(button.textContent, "Copied");
  await press(button);
  assert.deepEqual(timers.map(({ delay }) => delay), [2000, 2000]);
  timers[0].run();
  assert.equal(button.textContent, "Copied");
  timers[1].run();
  assert.equal(button.textContent, "Copy message");
});

const refuse = () => { throw new Error("refused"); };
for (const [end, commands, finish] of [
  ["it completes", {}, ({ emit }) => emit(stream, completed)],
  ["the connection closes", {}, ({ emit }) =>
    emit(stream, { kind: "gateway_disconnected" })],
  ["the gateway restarts", {}, ({ emit }) => emit(status, { ...connected, state: "restarting" })],
  ["a failed connection finds the gateway gone", {
    connect_gateway: refuse, gateway_status: () => ({ ...connected, state: "disconnected" }),
  }, ({ get }) => get("gateway-connect-btn").click()],
  ["the gateway state cannot be read", {
    // The start-up read works, so only the later one fails.
    connect_gateway: refuse, gateway_status: [() => ({ ...connected, state: "starting" }), refuse],
  }, ({ get }) => get("gateway-connect-btn").click()],
]) {
  test(`a running reply gets its buttons when ${end}`, async (t) => {
    const reads = commands.gateway_status;
    const desktop = await open(t, {
      commands: Array.isArray(reads) ? { ...commands, gateway_status: () => reads.shift()() } : commands,
    });
    desktop.emit(stream, delta);
    assert.deepEqual(desktop.labels(), []);
    finish(desktop);
    await settle();
    const expected = end === "it completes" ? ["Copy message"] : ["Copy message", "Copy code"];
    assert.deepEqual(desktop.labels(), expected);
  });
}

test("a later reply leaves the focus on a copy button", async (t) => {
  const { buttons, document, emit, press } = await open(t, { messages: [message("a", "Text")] });
  const [button] = buttons();
  await press(button);
  emit(stream, delta);
  emit(stream, completed);
  await settle();
  assert.equal(document.activeElement, button);
});

test("a refused copy says what to do, and a good copy hides only that message", async (t) => {
  let refused = true;
  const writeText = async () => refused && refuse();
  const { buttons, get, press } = await open(t, {
    messages: [message("a", "Text")], clipboard: { writeText },
  });
  const [button] = buttons();
  const error = get("chat-error");
  await press(button);
  assert.equal(error.hidden, false);
  assert.equal(error.textContent, failure);
  assert.equal(button.textContent, "Copy message");
  refused = false;
  await press(button);
  assert.equal(error.hidden, true);
  error.textContent = "Another problem";
  error.hidden = false;
  await press(button);
  assert.equal(error.hidden, false);
});

test("the link window copies the address and reports it inside the window", async (t) => {
  const { copied, get, press, showLink } = await open(t, { messages: [linked()] });
  showLink();
  await press(get("link-copy-btn"));
  assert.deepEqual(copied, ["https://example.com/a%20b"]);
  assert.equal(get("link-copy-btn").textContent, "Copied");
  assert.equal(get("link-status").textContent, "Copied.");
  assert.ok(get("link-dialog").contains(get("link-status")));
  assert.notEqual(get("sr-live").textContent, "Copied.");
  get("link-cancel-btn").click();
  showLink();
  assert.equal(get("link-copy-btn").textContent, "Copy address");
  assert.equal(get("link-status").textContent, "");
});

test("a late copy of an earlier address leaves the next link window alone", async (t) => {
  const answers = [Promise.withResolvers(), Promise.withResolvers()];
  const queue = [...answers];
  const { get, press, showLink } = await open(t, {
    messages: [linked()], clipboard: { writeText: () => queue.shift().promise },
  });
  for (const _ of answers) {
    showLink();
    await press(get("link-copy-btn"));
    get("link-cancel-btn").click();
  }
  showLink();
  answers[0].resolve();
  answers[1].reject(new Error("refused"));
  await settle();
  assert.equal(get("link-copy-btn").textContent, "Copy address");
  assert.equal(get("link-status").textContent, "");
  assert.equal(get("link-error").hidden, true);
});

test("a web view without a clipboard reports the failure where the button is", async (t) => {
  const { buttons, get, press, showLink } = await open(t, { messages: [linked()], clipboard: null });
  showLink();
  await press(get("link-copy-btn"));
  assert.equal(get("link-error").textContent, failure);
  assert.equal(get("link-error").hidden, false);
  assert.equal(get("chat-error").hidden, true);
  get("link-cancel-btn").click();
  await press(buttons()[0]);
  assert.equal(get("chat-error").textContent, failure);
  assert.equal(get("chat-error").hidden, false);
});
