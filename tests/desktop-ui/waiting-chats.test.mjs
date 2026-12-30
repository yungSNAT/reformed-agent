// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// A message also waits for the reply of another chat, and the oldest one goes first.

import assert from "node:assert/strict";
import test from "node:test";
import { history, message, settle } from "./shell.mjs";
import { BEHIND, chats, ended, openChat, said, saidNotSent, stream, unsent, WAITS } from "./waiting.mjs";

test("waiting messages of 2 chats go oldest first, also out of sight", async (t) => {
  const { calls, end, gateway, open, rows, send } = await openChat(t);
  await send("One");
  await send("Two");
  await open("other");
  await send("Here");
  await open("current");
  await send("Three");
  for (const sent of [["One", "Two"], ["One", "Two", "Here"], ["One", "Two", "Here", "Three"]]) {
    await end();
    assert.deepEqual(gateway.sent, sent);
  }
  assert.equal(calls("send_message").find(({ text, waited }) => text === "Here" && waited).sessionId, "other");
  await end();
  await open("other");
  assert.deepEqual(rows(), []);
});

test("a failed reply stops only the messages of its own chat", async (t) => {
  const desktop = await openChat(t);
  const { end, gateway, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await open("other");
  await send("Here");
  await send("Here too");
  assert.deepEqual(rows(), [["Here", BEHIND], ["Here too", BEHIND]]);
  await end({ status: "failed" });
  assert.deepEqual(gateway.sent, ["One", "Here"]);
  assert.deepEqual(unsent(desktop).map(([, text]) => text), ["Two"]);
  assert.deepEqual(rows(), [["Here", ""], ["Here too", WAITS]]);
  await end({ status: "failed" });
  assert.deepEqual(gateway.sent, ["One", "Here"]);
  assert.deepEqual(rows().at(-1), ["Here too", "Not sent"]);
});

test("Stop in the other chat lets the message go", async (t) => {
  const { end, gateway, get, open, send } = await openChat(t);
  await send("One");
  await open("other");
  await send("Here");
  assert.equal(get("chat-stop-btn").disabled, true, "this chat has no reply to stop");
  await open("current");
  get("chat-stop-btn").click();
  await end({ status: "interrupted" });
  assert.deepEqual(gateway.sent, ["One", "Here"]);
});

test("the next message of a chat still goes when the first one is taken back", async (t) => {
  const { button, end, gateway, open, rows, send } = await openChat(t);
  await send("One");
  await open("other");
  await send("Here");
  await send("Here too");
  button("Here", "Edit message").click();
  await end();
  assert.deepEqual(gateway.sent, ["One", "Here too"]);
  assert.deepEqual(rows(), [["Here too", ""]]);
});

test("a new chat waits for another chat's reply, and stays in the list", async (t) => {
  const desktop = await openChat(t);
  const { calls, document, end, gateway, get, open, rows, send } = desktop;
  await send("One");
  get("new-chat-btn").click();
  await settle();
  await send("A new one");
  assert.deepEqual(rows(), [["A new one", BEHIND]]);
  assert.equal(get("chat-send-btn").disabled, false);
  assert.match(get("session-list").querySelector("[aria-current]").textContent, /A new one/);
  assert.equal(calls("session_settings").at(-1).sessionId, "fresh");
  await open("current");
  await open("A new one");
  assert.deepEqual(rows(), [["A new one", BEHIND]]);
  await send("And more");
  await end();
  assert.deepEqual(gateway.sent, ["One", "A new one"]);
  assert.equal(gateway.replies, "fresh");
  await end();
  assert.deepEqual(gateway.sent, ["One", "A new one", "And more"]);
});

test("a new chat that the person left before its answer still waits", async (t) => {
  const answer = Promise.withResolvers();
  let late = false;
  const desktop = await openChat(t, {
    send_message: (args) => (late && !args.sessionId ? answer.promise : desktop.accept(args)),
  });
  const { end, gateway, get, open, rows, send } = desktop;
  await send("One");
  late = true;
  get("new-chat-btn").click();
  await settle();
  await send("A new one");
  await open("other");
  answer.resolve(desktop.accept({ sessionId: null, text: "A new one" }));
  await settle();
  assert.deepEqual(rows(), [], "the chat on screen shows nothing of it");
  await send("Here");
  assert.equal(get("chat-error").hidden, true);
  assert.deepEqual(rows(), [["Here", BEHIND]]);
  await end();
  assert.deepEqual(gateway.sent, ["One", "A new one"]);
  await end();
  assert.deepEqual(gateway.sent, ["One", "A new one", "Here"]);
});

test("a message goes at once when the other reply ended before its answer", async (t) => {
  const answer = Promise.withResolvers();
  let late = false;
  const desktop = await openChat(t, {
    send_message(args) {
      if (!late) return desktop.accept(args);
      late = false;
      return answer.promise;
    },
  });
  const { accept, end, gateway, open, rows, send } = desktop;
  await send("One");
  await open("other");
  late = true;
  await send("Here");
  const held = accept({ sessionId: "other", text: "Here" });
  assert.equal(held.status, "held_elsewhere");
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
  answer.resolve(held);
  await settle();
  assert.deepEqual(gateway.sent, ["One", "Here"]);
  assert.deepEqual(rows(), [["Here", ""]]);
});

for (const [what, say, goes] of [
  ["is refused", null, false],
  ["ends well before its answer", {}, true],
  ["fails before its answer", { status: "failed" }, false],
  ["ends in a way that nothing told", undefined, false],
]) {
  test(`another chat's message goes when the one before it ${what}`, async (t) => {
    const late = Promise.withResolvers();
    const desktop = await openChat(t, {
      async send_message(args) {
        if (args.text !== "One") return desktop.accept(args);
        gateway.replies = "current";
        await late.promise;
        gateway.replies = null;
        if (say === null) throw "The gateway refused it";
        return { session_id: "current", submission_id: "sub", admission_id: null, status: "terminal" };
      },
    });
    const { emit, end, gateway, open, rows, send } = desktop;
    await send("One");
    await send("Two");
    if (say) emit(stream, ended("r9", say));
    await open("other");
    await send("Here");
    assert.deepEqual(rows(), [["Here", BEHIND]]);
    late.resolve();
    await settle();
    // Only a normal end sends the next message of the same chat.
    const sent = goes ? ["Two", "Here"] : ["Here"];
    assert.deepEqual(gateway.sent, sent.slice(0, 1));
    await end();
    assert.deepEqual(gateway.sent, sent);
    assert.equal(unsent(desktop).some(([, text]) => text === "Two"), !goes);
  });
}

test("a message that asks again keeps its place among the chats", async (t) => {
  const { end, gateway, get, open, rows, send } = await openChat(t);
  await send("One");
  await send("Two");
  await send("Three");
  await open("other");
  await send("Here");
  get("new-chat-btn").click();
  await settle();
  await send("A new one");
  const order = ["One", "Two", "Three", "Here", "A new one"];
  for (let sent = 2; sent <= order.length; sent += 1) {
    await end();
    assert.deepEqual(gateway.sent, order.slice(0, sent));
  }
  assert.deepEqual(rows(), [["A new one", ""]]);
});

for (const [where, chat, waits] of [["another chat", "other", BEHIND], ["the same chat", "current", WAITS]]) {
  test(`2 quick messages keep their order whilst ${where} replies`, async (t) => {
    const answer = Promise.withResolvers();
    let late = false;
    const desktop = await openChat(t, {
      send_message(args) {
        if (!late) return desktop.accept(args);
        late = false;
        return answer.promise;
      },
    });
    const { accept, end, gateway, open, rows, send } = desktop;
    await send("One");
    await open(chat);
    late = true;
    await send("Two");
    await send("Three");
    answer.resolve(accept({ sessionId: chat, text: "Two" }));
    await settle();
    assert.deepEqual(rows().slice(-2), [["Two", waits], ["Three", waits]]);
    await end();
    await end();
    assert.deepEqual(gateway.sent, ["One", "Two", "Three"]);
  });
}

test("a message that goes whilst another chat opens does not choose the chat that reopens", async (t) => {
  const loading = Promise.withResolvers();
  const desktop = await openChat(t, {
    load_session_history: ({ sessionId }) =>
      (sessionId === "current" && gateway.sent.length ? loading.promise : history(sessionId, [])),
  });
  const { calls, end, gateway, open, send } = desktop;
  await send("One");
  await open("other");
  await send("Here");
  await open("current");
  await end();
  assert.deepEqual(gateway.sent, ["One", "Here"]);
  assert.equal(calls("send_message").at(-1).waited, true);
  loading.resolve(history("current", []));
  await settle();
});

for (const chat of ["current", null]) {
  test(`a message waits for the answer to ${chat ? "another chat's" : "a new chat's"} message, even after its reply`, async (t) => {
    const answer = Promise.withResolvers();
    const desktop = await openChat(t, {
      send_message: (args) => (args.text === "One" ? answer.promise : desktop.accept(args)),
    });
    const { accept, emit, gateway, get, open, rows, send } = desktop;
    if (!chat) get("new-chat-btn").click();
    await settle();
    await send("One");
    const first = accept({ sessionId: chat, text: "One" });
    emit(stream, ended(first.admission_id, { session_id: first.session_id }));
    await open("other");
    await send("Here");
    assert.deepEqual(rows(), [["Here", BEHIND]]);
    gateway.replies = null;
    answer.resolve(first);
    await settle();
    assert.deepEqual(gateway.sent, ["One", "Here"]);
    assert.deepEqual(rows(), [["Here", ""]]);
  });
}

test("the answer to another chat's message does not make a waiting one ask again", async (t) => {
  const answer = Promise.withResolvers();
  const desktop = await openChat(t, {
    send_message: (args) => (args.text === "One" ? answer.promise : desktop.accept(args)),
  });
  const { accept, calls, end, gateway, open, send } = desktop;
  await send("One");
  const first = accept({ sessionId: "current", text: "One" });
  await open("other");
  await send("Here");
  answer.resolve(first);
  await settle();
  assert.equal(calls("send_message").length, 2);
  assert.equal(said(desktop), "Your message is waiting for its turn.", "the person saw the first one go");
  await end();
  assert.deepEqual(gateway.sent, ["One", "Here"]);
});

test("another program's reply does not free a message, and it asks only once", async (t) => {
  const { calls, emit, end, gateway, open, rows, send } = await openChat(t);
  await send("One");
  await open("other");
  await send("Here");
  emit(stream, ended("theirs", { session_id: "third" }));
  await settle();
  assert.equal(calls("send_message").length, 3);
  assert.deepEqual(rows(), [["Here", BEHIND]]);
  await end();
  assert.deepEqual(gateway.sent, ["One", "Here"]);
});

test("a lost connection keeps a message that waits for another chat", async (t) => {
  const desktop = await openChat(t);
  const { emit, gateway, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await send("Three");
  await open("other");
  await send("Here");
  emit(stream, { kind: "gateway_disconnected", reason: "closed" });
  await settle();
  assert.deepEqual(gateway.sent, ["One"]);
  assert.deepEqual(rows(), [["Here", "Not sent"]]);
  // Both chats at once, and each only once.
  assert.equal(
    saidNotSent(desktop),
    "Your message to \u2018current\u2019 was not sent. Your waiting message was not sent.",
  );
});

test("a new chat's message on its way keeps its place before a later one", async (t) => {
  const answer = Promise.withResolvers();
  let late = false;
  const desktop = await openChat(t, {
    send_message(args) {
      if (!late) return desktop.accept(args);
      late = false;
      return answer.promise;
    },
  });
  const { accept, end, gateway, get, open, send } = desktop;
  await send("One");
  get("new-chat-btn").click();
  await settle();
  late = true;
  await send("A new one");
  const held = accept({ sessionId: null, text: "A new one" });
  await open("other");
  await send("Here");
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
  answer.resolve(held);
  await settle();
  assert.deepEqual(gateway.sent, ["One", "A new one"]);
  await end();
  assert.deepEqual(gateway.sent, ["One", "A new one", "Here"]);
});

test("a failed reply stops its own messages before another chat's message is answered", async (t) => {
  const answer = Promise.withResolvers();
  const desktop = await openChat(t, {
    send_message: (args) => (args.text === "Here" ? answer.promise : desktop.accept(args)),
  });
  const { accept, end, gateway, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await open("other");
  await send("Here");
  const held = accept({ sessionId: "other", text: "Here" });
  await end({ status: "failed" });
  assert.deepEqual(unsent(desktop).map(([, text]) => text), ["Two"]);
  await open("current");
  await send("Three");
  assert.deepEqual(gateway.sent, ["One", "Three"]);
  answer.resolve(held);
  await settle();
  assert.deepEqual(rows(), [["Three", ""], ["Two", "Not sent"]]);
});

// 'Two' was not sent, and 'Three' waits below it for the reply in the other chat. A test can set a
// `late.answer` for the next message.
async function waitsBelowUnsent(t) {
  const late = { answer: null };
  const desktop = await openChat(t, {
    send_message: (args) => late.answer?.promise ?? desktop.accept(args),
  });
  const { end, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await end({ status: "failed" });
  await open("other");
  await send("Here");
  await open("current");
  await send("Three");
  assert.deepEqual(rows(), [["Two", "Not sent"], ["Three", BEHIND]]);
  return { ...desktop, late };
}

test("a message that asks again keeps its place and the focus until it goes", async (t) => {
  const { button, calls, document, emit, end, get, rows } = await waitsBelowUnsent(t);
  button("Three", "Edit message").focus();
  const asked = calls("send_message").length;
  emit(stream, ended("theirs", { session_id: "third" }));
  await settle();
  assert.equal(calls("send_message").length, asked + 1);
  assert.deepEqual(rows(), [["Two", "Not sent"], ["Three", BEHIND]]);
  assert.equal(document.activeElement, button("Three", "Edit message"));
  await end();
  assert.deepEqual(rows(), [["Three", ""], ["Two", "Not sent"]]);
  assert.equal(document.activeElement, get("chat-input"));
});

test("a message that waited goes above a reply that came before its answer", async (t) => {
  const { accept, emit, end, late, rows } = await waitsBelowUnsent(t);
  late.answer = Promise.withResolvers();
  await end();
  const ack = accept({ sessionId: "current", text: "Three" });
  emit(stream, ended(ack.admission_id));
  late.answer.resolve(ack);
  await settle();
  assert.deepEqual(rows(), [["Three", ""], [`Reply ${ack.admission_id}`, ""], ["Two", "Not sent"]]);
});

test("a screen reader hears what happens in chats that are not on screen", async (t) => {
  const desktop = await openChat(t);
  const { end, gateway, get, open, send } = desktop;
  await send("One");
  await open("other");
  await send("Here");
  get("new-chat-btn").click();
  await settle();
  // Both come at once, so the second sentence must not replace the first.
  await end();
  assert.equal(
    said(desktop),
    "The reply in \u2018current\u2019 has ended. Your message to \u2018other\u2019 was sent.",
  );
  await end();
  assert.equal(said(desktop), "The reply in \u2018other\u2019 has ended.");
  await open("current");
  await send("Two");
  await send("Three");
  await end();
  assert.deepEqual(gateway.sent, ["One", "Here", "Two", "Three"]);
  assert.equal(said(desktop), "Your message is waiting for its turn.", "the chat on screen shows the rest");
});

test("a chat that left the list has no name to say", async (t) => {
  let listed = chats();
  const desktop = await openChat(t, { list_sessions: () => listed });
  const { emit, end, open, send } = desktop;
  await send("One");
  await open("other");
  await send("Here");
  await open("current");
  listed = { ...listed, sessions: listed.sessions.slice(0, 1) };
  // The list loads again after any reply in a chat that is not on screen.
  emit(stream, ended("theirs", { session_id: "third" }));
  await settle();
  for (const what of ["its message goes", "its reply ends"]) {
    await end();
    assert.equal(said(desktop), "Your message to an earlier chat was sent.", what);
  }
});
