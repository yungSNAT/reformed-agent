// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// A message sent whilst its chat still replies waits in the window and goes when the reply ends.

import assert from "node:assert/strict";
import test from "node:test";
import { history, message, openDesktop, outcome, session, settle } from "./shell.mjs";

const stream = "desktop://chat-stream";
const attached = "desktop://gateway-connected";
const WAITS = "Waiting for its turn";
const chats = () => ({ sessions: [session("current"), session("other")], next_offset: null });
const event = (kind, data = {}) => ({
  kind, session_id: "current", message_id: "r1", seq: null, ...data,
});
const ended = (id, data = {}) => event("message_complete", {
  message_id: id, content: `Reply ${id}`, blocks: [], status: "complete", reply_saved: true,
  error: null, warning: null, ...data,
});

// A window whose gateway runs one reply at a time, as the app allows. `replies` names the chat
// that still replies.
async function openChat(t, commands = {}) {
  const gateway = { replies: null, sent: [], next: 0 };
  const accept = ({ sessionId, text }) => {
    if (gateway.replies === sessionId) {
      return { session_id: sessionId, submission_id: "sub", admission_id: null, status: "held" };
    }
    gateway.replies = sessionId;
    gateway.sent.push(text);
    gateway.next += 1;
    return {
      session_id: sessionId, submission_id: "sub", admission_id: `r${gateway.next}`, status: "started",
    };
  };
  const desktop = await openDesktop(t, {
    list_sessions: chats,
    load_session_history: ({ sessionId }) => ({
      ...history(sessionId), running: gateway.replies === sessionId,
    }),
    send_message: accept,
    cancel_turn: () => ({ cancelled: true }),
    ...commands,
  });
  const { document, emit, get } = desktop;
  emit(attached, outcome({ ...chats(), active_session: history("current", []) }));
  await settle();
  const end = async (data = {}) => {
    const chat = gateway.replies;
    gateway.replies = null;
    emit(stream, ended(`r${gateway.next}`, { session_id: chat, ...data }));
    await settle();
  };
  const send = async (text) => {
    get("chat-input").value = text;
    get("chat-send-btn").click();
    await settle();
  };
  const open = async (id) => {
    for (const item of document.querySelectorAll(".session-item")) {
      if (item.textContent.includes(id)) item.click();
    }
    await settle();
  };
  const rows = () => [...get("chat-transcript").children].map((article) => {
    const [, status] = article.querySelectorAll(".chat-message-head > span");
    return [article.querySelector(".prose").textContent, status?.textContent ?? ""];
  });
  const button = (text, label) => {
    const row = [...get("chat-transcript").children].find(
      (article) => article.querySelector(".prose").textContent === text,
    );
    return [...row.querySelectorAll("button")].find(({ textContent }) => textContent === label);
  };
  return { ...desktop, accept, button, end, gateway, open, rows, send };
}

const said = ({ get }) => get("sr-live").textContent;
const unsent = ({ get }) =>
  [...get("unsent-messages").children].map((box) => [...box.querySelectorAll("p")].map((p) => p.textContent));

test("messages sent during a reply wait, then go one by one, oldest first", async (t) => {
  const desktop = await openChat(t);
  const { calls, end, gateway, get, rows, send } = desktop;
  await send("One");
  await send("Two");
  assert.equal(said(desktop), "Your message is waiting for its turn.");
  assert.equal(get("chat-input").value, "");
  await send("Three");
  assert.deepEqual(rows(), [["One", ""], ["Two", WAITS], ["Three", WAITS]]);
  assert.deepEqual(gateway.sent, ["One"]);

  await end();
  assert.deepEqual(gateway.sent, ["One", "Two"]);
  assert.deepEqual(rows(), [["One", ""], ["Reply r1", ""], ["Two", ""], ["Three", WAITS]]);
  await end();
  await end();
  assert.deepEqual(gateway.sent, ["One", "Two", "Three"]);
  assert.deepEqual(rows(), [
    ["One", ""], ["Reply r1", ""], ["Two", ""], ["Reply r2", ""], ["Three", ""], ["Reply r3", ""],
  ]);
  // Only the window's own sends say so, because they do not choose the chat that reopens.
  assert.deepEqual(
    calls("send_message").map(({ text, waited }) => [text, waited ?? false]),
    [["One", false], ["Two", false], ["Two", true], ["Three", true]],
  );
});

for (const [how, data] of [
  ["was stopped", { status: "interrupted" }],
  ["failed", { status: "failed", error: "It broke" }],
  ["reports an error", { error: "It broke" }],
  ["was not saved", { reply_saved: false }],
]) {
  test(`after a reply that ${how}, a waiting message stays until the person sends it`, async (t) => {
    const desktop = await openChat(t);
    const { button, document, end, gateway, get, rows, send } = desktop;
    await send("One");
    await send("Two");
    await send("Three");
    await end(data);
    assert.deepEqual(gateway.sent, ["One"]);
    assert.deepEqual(rows().slice(-2), [["Two", "Not sent"], ["Three", "Not sent"]]);
    assert.equal(said(desktop), "Your waiting message was not sent.");

    button("Two", "Send message").click();
    assert.equal(document.activeElement, get("chat-input"));
    await settle();
    assert.deepEqual(gateway.sent, ["One", "Two"]);
    assert.deepEqual(rows().slice(-2), [["Two", ""], ["Three", "Not sent"]]);
    // The one behind it was not asked for, so it does not follow by itself.
    await end();
    assert.deepEqual(gateway.sent, ["One", "Two"]);
    assert.deepEqual(rows().slice(-3), [["Two", ""], ["Reply r2", ""], ["Three", "Not sent"]]);
  });
}

test("nothing goes after Stop, even if the reply ends by itself first", async (t) => {
  const { button, end, gateway, get, rows, send } = await openChat(t);
  await send("One");
  await send("Two");
  get("chat-stop-btn").click();
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
  assert.deepEqual(rows().at(-1), ["Two", "Not sent"]);
  // Sent during a reply, it waits again.
  await send("Three");
  button("Two", "Send message").click();
  await settle();
  assert.deepEqual(rows().at(-1), ["Two", WAITS]);
  await end();
  assert.deepEqual(gateway.sent, ["One", "Three", "Two"]);
});

test("Stop also keeps a message that was on its way to wait", async (t) => {
  const answer = Promise.withResolvers();
  let held = false;
  const desktop = await openChat(t, {
    send_message: (args) => (held ? answer.promise : desktop.accept(args)),
  });
  const { accept, end, gateway, get, rows, send } = desktop;
  await send("One");
  held = true;
  await send("Two");
  get("chat-stop-btn").click();
  answer.resolve(accept({ sessionId: "current", text: "Two" }));
  await settle();
  assert.deepEqual(rows().at(-1), ["Two", "Not sent"]);
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
});

test("a waiting message can be taken back to edit, above what was typed since", async (t) => {
  const desktop = await openChat(t);
  const { button, document, end, gateway, get, rows, send } = desktop;
  await send("One");
  await send("Two");
  await send("Three");
  button("Two", "Edit message").click();
  assert.equal(get("chat-input").value, "Two");
  assert.equal(document.activeElement, get("chat-input"));
  assert.equal(said(desktop), "The message is back in the message box.");
  assert.deepEqual(rows(), [["One", ""], ["Three", WAITS]]);
  button("Three", "Edit message").click();
  assert.equal(get("chat-input").value, "Three\n\nTwo");
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
});

test("a message whose reply ended before its answer goes at once", async (t) => {
  const answer = Promise.withResolvers();
  let late = false;
  const desktop = await openChat(t, {
    send_message(args) {
      if (!late) return desktop.accept(args);
      late = false;
      return answer.promise;
    },
  });
  const { accept, end, gateway, rows, send } = desktop;
  await send("One");
  late = true;
  await send("Two");
  const held = accept({ sessionId: "current", text: "Two" });
  assert.equal(held.status, "held");
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
  answer.resolve(held);
  await settle();
  assert.deepEqual(gateway.sent, ["One", "Two"]);
  assert.deepEqual(rows(), [["One", ""], ["Reply r1", ""], ["Two", ""]]);
});

test("a message goes back to the front when its chat still replies", async (t) => {
  const desktop = await openChat(t);
  const { end, emit, gateway, rows, send } = desktop;
  await send("One");
  await send("Two");
  await send("Three");
  // Another program's reply ends first, whilst this window's own still runs.
  emit(stream, ended("theirs", { content: "Theirs" }));
  await settle();
  assert.deepEqual(gateway.sent, ["One"]);
  assert.deepEqual(rows(), [["One", ""], ["Theirs", ""], ["Two", WAITS], ["Three", WAITS]]);
  await end();
  await end();
  assert.deepEqual(gateway.sent, ["One", "Two", "Three"]);
});

test("a message keeps its chat when the person opens another one", async (t) => {
  const desktop = await openChat(t);
  const { end, gateway, get, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await send("Three");
  await open("other");
  assert.deepEqual(rows(), []);
  assert.deepEqual(unsent(desktop), []);
  await end();
  assert.deepEqual(gateway.sent, ["One", "Two"]);
  assert.equal(gateway.replies, "current");
  assert.deepEqual(rows(), [], "the other chat shows nothing of it");
  assert.equal(get("chat-send-btn").disabled, false);

  await open("current");
  assert.deepEqual(rows(), [["Three", WAITS]]);
  await open("other");
  await end({ status: "interrupted" });
  assert.deepEqual(gateway.sent, ["One", "Two"]);
  assert.deepEqual(unsent(desktop), [
    ["Your message to \u2018current\u2019 waited for its turn and was not sent.", "Three"],
  ]);
});

test("a message that stayed moves to the list below when another chat opens", async (t) => {
  const desktop = await openChat(t);
  const { end, get, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await end({ status: "interrupted" });
  await open("current");
  assert.deepEqual(rows(), [["Two", "Not sent"]], "the same chat keeps it");
  assert.deepEqual(unsent(desktop), []);
  get("new-chat-btn").click();
  await settle();
  assert.deepEqual(unsent(desktop).map(([, text]) => text), ["Two"]);
});

test("a chat that reopens during a send shows the message once it arrives", async (t) => {
  const answer = Promise.withResolvers();
  let messages = [];
  const desktop = await openChat(t, {
    load_session_history: ({ sessionId }) => ({
      ...history(sessionId, sessionId === "current" ? structuredClone(messages) : []), running: false,
    }),
    send_message: (args) => (args.waited ? answer.promise : desktop.accept(args)),
  });
  const { accept, end, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await open("other");
  await end();
  await open("current");
  assert.deepEqual(rows(), []);
  messages = [{ ...message("u2", "Two"), role: "user" }];
  answer.resolve(accept({ sessionId: "current", text: "Two" }));
  await settle();
  assert.deepEqual(rows(), [["Two", ""]]);
});

test("a refused message stays with the ones behind it", async (t) => {
  let refuse = false;
  const desktop = await openChat(t, {
    send_message(args) {
      if (refuse && args.waited) throw "The gateway refused it";
      return desktop.accept(args);
    },
  });
  const { end, gateway, get, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await send("Three");
  refuse = true;
  await end();
  assert.deepEqual(rows().slice(-2), [["Two", "Not sent"], ["Three", "Not sent"]]);
  assert.equal(get("chat-error").textContent, "The gateway refused it");
  assert.equal(get("chat-input").value, "");

  refuse = false;
  await send("Four");
  await send("Five");
  refuse = true;
  await open("other");
  await end();
  assert.deepEqual(gateway.sent, ["One", "Four"]);
  assert.deepEqual(unsent(desktop).map(([, text]) => text), ["Two", "Three", "Five"]);
});

test("a lost connection keeps a waiting message, and only the person sends it", async (t) => {
  const answer = Promise.withResolvers();
  let late = false;
  const desktop = await openChat(t, {
    send_message: (args) => (late ? answer.promise : desktop.accept(args)),
  });
  const { accept, button, emit, gateway, rows, send } = desktop;
  await send("One");
  await send("Two");
  emit(stream, { kind: "gateway_disconnected", reason: "closed" });
  assert.deepEqual(rows().at(-1), ["Two", "Not sent"]);
  assert.equal(button("Two", "Send message").disabled, true);
  assert.equal(button("Two", "Edit message").disabled, false);

  gateway.replies = null;
  emit(attached, outcome({ ...chats(), active_session: history("current", []) }));
  await settle();
  assert.deepEqual(gateway.sent, ["One"]);
  assert.deepEqual(rows(), [["Two", "Not sent"]]);
  assert.equal(button("Two", "Send message").disabled, false);
  button("Two", "Send message").click();
  await settle();
  assert.deepEqual(gateway.sent, ["One", "Two"]);

  // The answer that a message waits can come after the drop.
  late = true;
  await send("Three");
  emit(stream, { kind: "gateway_disconnected", reason: "closed" });
  answer.resolve(accept({ sessionId: "current", text: "Three" }));
  await settle();
  assert.deepEqual(rows().at(-1), ["Three", "Not sent"]);
});

test("a message waits for a model choice that is still being saved", async (t) => {
  const saving = Promise.withResolvers();
  const settings = {
    providers: [{ slug: "p", source: "auto", models: ["m", "n"] }], provider: "p", model: "m",
    session: { session_id: "current", override: { model: null, reasoning_effort: null }, supported_efforts: [] },
  };
  const { document, end, gateway, get, send, window } = await openChat(t, {
    session_settings: () => settings,
    update_session_settings: () => saving.promise,
  });
  await send("One");
  await send("Two");
  const model = get("chat-model");
  model.value = model.options[model.options.length - 1].value;
  model.focus();
  model.dispatchEvent(new window.Event("change", { bubbles: true }));
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
  saving.resolve({ session: settings.session, error: null });
  await settle();
  assert.deepEqual(gateway.sent, ["One", "Two"]);
  assert.equal(document.activeElement, model, "the list keeps the focus");
});

test("the focus stays on a waiting message's button, or goes to the message box", async (t) => {
  const { button, document, end, get, send } = await openChat(t);
  await send("One");
  await send("Two");
  button("Two", "Edit message").focus();
  await end({ status: "interrupted" });
  assert.equal(document.activeElement, button("Two", "Edit message"));

  await send("Three");
  await send("Four");
  button("Four", "Edit message").focus();
  await end();
  // It moved above the message that stayed, so its button is gone.
  assert.equal(document.activeElement, get("chat-input"));
});
