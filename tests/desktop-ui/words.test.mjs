// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import { connected, history, message, openDesktop, outcome, session, settle } from "./shell.mjs";

const stream = "desktop://chat-stream";
const attached = "desktop://gateway-connected";

test("the page never shows a developer's words", async (t) => {
  const { document } = await openDesktop(t);
  const seen = [document.body.textContent];
  for (const el of document.querySelectorAll("[aria-label]")) seen.push(el.getAttribute("aria-label"));
  assert.doesNotMatch(
    seen.join("\n"),
    /\b(IPC|AST|CSP|Rust|Web(View|Socket)|GFM|shell|boundary|loopback|endpoint|sessions?|sanitised|onboarding|engine|turns?|msgs?)\b/i
  );
});

test("the gateway card says how the app connects and where it can connect", async (t) => {
  for (const [mode, loopback_only, automatic, reach] of [
    ["owned", true, "Not automatically", "This computer only"],
    ["attached", false, "Automatically", "Any computer"],
  ]) {
    const { get } = await openDesktop(t, {
      gateway_status: () => ({ ...connected, state: "connecting", mode, loopback_only }),
    });
    assert.equal(get("gw-mode").textContent, automatic);
    assert.equal(get("gw-boundary").textContent, reach);
    assert.equal(get("gw-state").textContent, "Connecting");
  }
});

test("each message names its writer, and its status only when there is one to tell", async (t) => {
  const sending = Promise.withResolvers();
  const { document, emit, get } = await openDesktop(t, {
    list_sessions: () => ({ sessions: [], next_offset: null }),
    send_message: () => sending.promise,
  });
  const heads = () => Array.from(document.querySelectorAll(".chat-message-head"), (head) =>
    Array.from(head.querySelectorAll("span"), (label) => label.textContent).join(": "));
  const messages = [
    { ...message("u", "Hi"), role: "user" },
    message("a", "Hello"),
    { ...message("n", "Note"), role: "system" },
  ];
  emit(attached, outcome({ active_session: history("current", messages) }));
  assert.deepEqual(heads(), ["You", "Assistant", "Notice"]);

  emit(attached, outcome({ active_session: history("current") }));
  assert.equal(get("sr-live").textContent, "Connected to the gateway.");
  const reply = (kind, message_id, more) =>
    emit(stream, { kind, session_id: "current", message_id, ...more });
  reply("message_complete", "stopped", { content: "Part", status: "interrupted" });
  reply("message_complete", "broken", { content: "Part", status: "failed", error: "No answer" });
  reply("message_delta", "running", { content: "The" });
  assert.deepEqual(heads(), [
    "Assistant: Stopped", "Assistant: Failed", "Error", "Assistant: Replying",
  ]);

  get("chat-input").value = "Next";
  get("chat-send-btn").click();
  get("chat-input").value = "Draft";
  sending.reject(new Error("no answer"));
  await settle();
  assert.equal(heads().at(-1), "You: Not sent");

  emit(stream, { kind: "gateway_disconnected" });
  assert.equal(heads()[3], "Assistant: Not finished");
});

test("a message still on its way when the connection drops says it may not have been sent", async (t) => {
  const sending = Promise.withResolvers();
  const { document, emit, get } = await openDesktop(t, { send_message: () => sending.promise });
  emit(attached, outcome());
  get("chat-input").value = "Compare the budgets";
  get("chat-send-btn").click();
  const head = () => document.querySelector(".chat-message-head").textContent;
  assert.doesNotMatch(head(), /May not/);
  emit(stream, { kind: "gateway_disconnected" });
  assert.match(head(), /^YouMay not have been sent/);
  sending.resolve({ session_id: "made", submission_id: "sub", admission_id: null, status: "unconfirmed" });
  await settle();
  assert.match(head(), /^YouMay not have been sent/);
  assert.equal(document.querySelector(".chat-message p").textContent, "Compare the budgets");
  assert.equal(get("chat-input").value, "");
});

test("an empty page offers only what works with or without a gateway", async (t) => {
  const { emit, get } = await openDesktop(t);
  const texts = () => ["sessions-empty", "chat-empty"].map((id) => get(id).textContent);
  const without = [
    "No saved chats to show. They appear here when the app is connected to a gateway.",
    "You can start a chat when the app is connected to a gateway.",
  ];
  assert.deepEqual(texts().map((text) => text.trim()), without);
  emit(attached, outcome());
  assert.deepEqual(texts(), [
    "No saved chats to show.",
    "Type a message below to start a chat, or choose a saved chat from the list.",
  ]);
  emit("desktop://gateway-status", { ...connected, state: "stopped", detail: "It ended" });
  assert.deepEqual(texts(), without);
});

test("a new chat gets its name in the heading once the list has it", async (t) => {
  let sessions = [];
  const { get } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => ({ sessions, next_offset: null }),
    send_message: () => {
      sessions = [{ ...session("abc", ""), preview: "Hello there" }];
      return { session_id: "abc", submission_id: "sub", admission_id: "reply", status: "ok" };
    },
  });
  get("chat-input").value = "Hello there";
  get("chat-send-btn").click();
  await settle();
  assert.equal(get("session-list").querySelector(".session-item-title").textContent, "Hello there");
  assert.equal(get("workspace-heading").textContent, "Hello there");
});

test("a new chat and a chat that is not listed have headings of their own", async (t) => {
  const { emit, get } = await openDesktop(t);
  assert.equal(get("workspace-heading").textContent, "New chat");
  emit(attached, outcome({ active_session: history("abc") }));
  assert.equal(get("workspace-heading").textContent, "Chat");
  get("new-chat-btn").click();
  assert.equal(get("workspace-heading").textContent, "New chat");
  assert.equal(get("sr-live").textContent, "New chat started.");
});
