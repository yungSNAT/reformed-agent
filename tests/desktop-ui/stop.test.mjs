// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// Stop ends the reply and keeps what waited behind it, but not what the person sends after Stop.

import assert from "node:assert/strict";
import test from "node:test";
import { message, settle } from "./shell.mjs";
import { ended, openChat, said, saidNotSent, stream, WAITS } from "./waiting.mjs";

test("nothing goes after Stop, even if the reply ends by itself first", async (t) => {
  const desktop = await openChat(t);
  const { button, end, gateway, get, rows, send } = desktop;
  await send("One");
  await send("Two");
  get("chat-stop-btn").click();
  await settle();
  // Each in its own area, or the second would replace the first.
  assert.deepEqual([said(desktop), saidNotSent(desktop)], ["Stopping the reply.", "Your waiting message was not sent."]);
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

test("Stop keeps a message on its way in a chat that was opened again", async (t) => {
  const answer = Promise.withResolvers();
  let late = false;
  const desktop = await openChat(t, {
    send_message: (args) => (late ? answer.promise : desktop.accept(args)),
  });
  const { accept, end, gateway, get, open, send } = desktop;
  await send("One");
  late = true;
  await send("Two");
  const held = accept({ sessionId: "current", text: "Two" });
  await open("other");
  await open("current");
  get("chat-stop-btn").click();
  await end();
  late = false;
  answer.resolve(held);
  await settle();
  assert.deepEqual(gateway.sent, ["One"]);
  assert.deepEqual(desktop.rows().at(-1), ["Two", "Not sent"]);
});

test("what the person sends after Stop goes when the stopped reply ends", async (t) => {
  const { end, gateway, get, rows, send } = await openChat(t);
  await send("One");
  await send("Two");
  get("chat-stop-btn").click();
  await send("Do this instead");
  await end({ status: "interrupted" });
  assert.deepEqual(gateway.sent, ["One", "Do this instead"]);
  assert.deepEqual(rows().at(-1), ["Two", "Not sent"]);
  // Only the stopped reply counts as over; the next one can still fail.
  await send("Three");
  await end({ status: "failed" });
  assert.deepEqual(gateway.sent, ["One", "Do this instead"]);
});

test("a Stop that did not arrive does not count", async (t) => {
  const { end, gateway, get, send } = await openChat(t, {
    cancel_turn() {
      throw "No answer";
    },
  });
  await send("One");
  get("chat-stop-btn").click();
  await settle();
  await send("Two");
  await end({ status: "failed" });
  assert.deepEqual(gateway.sent, ["One"]);
});

test("a Stop that came after the reply ended says so, and what follows it goes", async (t) => {
  const { end, gateway, get, send } = await openChat(t, { cancel_turn: () => ({ cancelled: false }) });
  await send("One");
  get("chat-stop-btn").click();
  await settle();
  assert.equal(get("sr-live").textContent, "The reply had already ended.");
  // The page hears of the end after the answer to Stop.
  await send("Two");
  await end({ status: "failed" });
  assert.deepEqual(gateway.sent, ["One", "Two"]);
});

// A chat in which the gateway answers the second message late.
async function answersLate(t) {
  const answer = Promise.withResolvers();
  let count = 0;
  const desktop = await openChat(t, {
    send_message: (args) => (++count === 2 ? answer.promise : desktop.accept(args)),
  });
  await desktop.send("One");
  await desktop.send("Two");
  return { ...desktop, answer };
}

test("a message that the gateway takes only after Stop is stopped too", async (t) => {
  const { accept, answer, calls, emit, end, gateway, get, send } = await answersLate(t);
  get("chat-stop-btn").click();
  await send("Three");
  gateway.replies = null;
  emit(stream, ended("r1"));
  answer.resolve(accept({ sessionId: "current", text: "Two" }));
  await settle();
  assert.deepEqual(calls("cancel_turn"), [{ sessionId: "current" }, { sessionId: "current" }]);
  await end({ status: "interrupted" });
  assert.deepEqual(gateway.sent, ["One", "Two", "Three"]);
});

test("Stop does not count for the next reply when its message had already ended", async (t) => {
  const answer = Promise.withResolvers();
  let first = true;
  const desktop = await openChat(t, {
    send_message(args) {
      if (!first) return desktop.accept(args);
      first = false;
      return answer.promise;
    },
  });
  const { end, gateway, get, open, send } = desktop;
  await send("One");
  gateway.replies = "current";
  await open("other");
  await open("current");
  get("chat-stop-btn").click();
  gateway.replies = null;
  answer.resolve({ session_id: "current", submission_id: "sub", admission_id: null, status: "terminal" });
  await settle();
  await send("Two");
  await send("Three");
  await end({ status: "failed" });
  assert.deepEqual(gateway.sent, ["Two"]);
});

test("a late answer stops only what the person sent before Stop", async (t) => {
  const { accept, answer, calls, end, gateway, get, rows, send } = await answersLate(t);
  const held = accept({ sessionId: "current", text: "Two" });
  get("chat-stop-btn").click();
  await send("Three");
  answer.resolve(held);
  await settle();
  await end({ status: "interrupted" });
  assert.deepEqual(gateway.sent, ["One", "Three"]);
  assert.equal(calls("cancel_turn").length, 1);
  assert.ok(rows().some(([text, status]) => text === "Two" && status === "Not sent"));
});
