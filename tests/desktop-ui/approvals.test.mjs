// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import { history, openDesktop, outcome, session, settle } from "./shell.mjs";

const attached = "desktop://gateway-connected";
const stream = "desktop://chat-stream";
const request = (overrides = {}) => ({
  kind: "approval_request",
  session_id: "a",
  request_id: "1",
  command: "rm -r build",
  folder: "/home/me/project",
  reasons: ["recursive delete"],
  settings: '{"timeout":5}',
  ...overrides,
});

// jsdom has no layout, so a test gives the height of the box and of what is in it.
async function open(t, answer = () => ({ status: "allowed" }), box = { clientHeight: 100, scrollHeight: 100 }) {
  const timers = [];
  const desktop = await openDesktop(t, {
    answer_approval: answer,
    list_sessions: () => ({ sessions: [session("a", "Budgets"), session("b", "Travel")], next_offset: null }),
    load_session_history: ({ sessionId }) => history(sessionId),
  }, {
    before(window) {
      window.setTimeout = (callback, delay) => timers.push([callback, delay]);
      for (const name of ["clientHeight", "scrollHeight"]) {
        Object.defineProperty(window.Element.prototype, name, {
          get() { return this.className === "approval-details" ? box[name] : 0; },
        });
      }
    },
  });
  desktop.emit(attached, outcome({
    sessions: [session("a", "Budgets"), session("b", "Travel")], active_session: history("a"),
  }));
  await settle();
  const cards = () => Array.from(desktop.get("approval-requests").children);
  const card = (at = 0) => {
    const [refuse, allow] = cards()[at].querySelectorAll("button");
    const part = (name) => cards()[at].querySelector(name);
    return {
      refuse, allow, details: part(".approval-details"), hint: part(".field-hint"), error: part(".field-error"),
    };
  };
  const rest = () => {
    for (const [callback, delay] of timers.splice(0)) {
      assert.equal(delay, 500);
      callback();
    }
    assert.deepEqual(timers, []);
  };
  // A browser reports the size of a request once it has drawn it.
  const ask = (more) => {
    desktop.emit(stream, request(more));
    desktop.resize(card(cards().length - 1).details);
  };
  return { ...desktop, ask, box, card, cards, rest };
}

test("a risky command is shown in full with Refuse first, and only Allow once runs it", async (t) => {
  const { ask, calls, card, cards, document, get, rest } = await open(t);
  get("chat-input").focus();
  ask();
  // A request sent again, after a reconnect say, is still one question.
  ask();
  assert.equal(cards().length, 1);
  assert.deepEqual(Array.from(card().details.querySelectorAll("dt, dd"), (el) => el.textContent), [
    "Chat", "Budgets", "Reason", "recursive delete", "Folder", "/home/me/project",
    "Command", "rm -r build", "Also sent with the call", '{"timeout":5}',
  ]);
  assert.equal(get("sr-live").textContent, "A command is waiting for your answer.");
  // Typing goes on in the message box, so it cannot answer.
  assert.equal(document.activeElement, get("chat-input"));
  assert.deepEqual([card().refuse, card().allow].map((button) => button.textContent), ["Refuse", "Allow once"]);
  assert.deepEqual(calls("answer_approval"), []);
  rest();
  const { allow } = card();
  allow.focus();
  allow.click();
  allow.click();
  await settle();
  assert.deepEqual(calls("answer_approval"), [{ sessionId: "a", requestId: "1", allow: true }]);
  assert.deepEqual(cards(), []);
  assert.equal(get("sr-live").textContent, "Command allowed once.");
  assert.equal(document.activeElement, get("chat-input"));
});

test("Refuse works at once and never allows", async (t) => {
  const { ask, calls, card, cards, get } = await open(t, () => ({ status: "refused" }));
  ask({ settings: null });
  assert.doesNotMatch(card().details.textContent, /Also sent/);
  card().refuse.click();
  await settle();
  assert.deepEqual(calls("answer_approval"), [{ sessionId: "a", requestId: "1", allow: false }]);
  assert.deepEqual(cards(), []);
  assert.equal(get("sr-live").textContent, "Command refused.");
});

test("a command cannot be allowed as it appears or before its end has been on screen", async (t) => {
  const { ask, box, calls, card, resize, rest } = await open(
    t, undefined, { clientHeight: 0, scrollHeight: 0 },
  );
  ask();
  rest();
  // Nothing has been seen in a window with no room for it.
  assert.equal(card().allow.disabled, true);
  Object.assign(box, { clientHeight: 100, scrollHeight: 300 });
  resize(card().details);
  rest();
  assert.equal(card().allow.disabled, true);
  assert.match(card().hint.textContent, /^Scroll to the end/);
  card().allow.click();
  const { details } = card();
  details.scrollTop = 200;
  details.dispatchEvent(new details.ownerDocument.defaultView.Event("scroll"));
  assert.equal(card().allow.disabled, false);
  assert.match(card().hint.textContent, /^Allow once runs this command one time/);
  // It has been read, so scrolling back up changes nothing.
  details.scrollTop = 0;
  details.dispatchEvent(new details.ownerDocument.defaultView.Event("scroll"));
  assert.equal(card().allow.disabled, false);
  Object.assign(box, { clientHeight: 100, scrollHeight: 100 });
  ask({ request_id: "2", session_id: "b" });
  // The second one has just appeared, perhaps under the pointer.
  assert.equal(card(1).allow.disabled, true);
  assert.deepEqual(calls("answer_approval"), []);
});

for (const [what, end] of [
  ["the gateway ends it", (emit) => emit(stream, { kind: "approval_closed", session_id: "a", request_id: "1" })],
  ["its reply ends", (emit) => emit(stream, {
    kind: "message_complete", session_id: "a", message_id: "m", content: "Done", blocks: [], status: "complete",
  })],
]) {
  test(`a request goes when ${what}, and one from another chat stays`, async (t) => {
    const { ask, card, cards, document, emit, get } = await open(t);
    ask();
    ask({ session_id: "b" });
    card().refuse.focus();
    end(emit);
    await settle();
    // Another request can share the number or the chat, never both.
    assert.equal(cards().length, 1);
    assert.match(card().details.textContent, /Travel/);
    // Not to a button of the next one, so a held Enter key cannot answer it.
    assert.equal(document.activeElement, card().details);
    assert.equal(get("sr-live").textContent, "A command is no longer waiting for your answer.");
  });
}

test("the oldest request goes first, and one that ends leaves the keyboard where it is", async (t) => {
  const { ask, card, cards, document, emit, get } = await open(t);
  const commands = () => cards().map((one) => one.querySelectorAll("dd")[3].textContent);
  const close = (id) => emit(stream, { kind: "approval_closed", session_id: "a", request_id: id });
  for (const id of ["1", "2", "3", "4"]) ask({ request_id: id, command: `rm ${id}` });
  get("sessions-search").focus();
  close("2");
  assert.equal(document.activeElement, get("sessions-search"));
  assert.deepEqual(commands(), ["rm 1", "rm 3", "rm 4"]);
  // It ends the request it names and no other, and says nothing about one it does not know.
  get("sr-live").textContent = "";
  close("9");
  assert.equal(get("sr-live").textContent, "");
  card().details.focus();
  close("1");
  assert.equal(document.activeElement, card().details);
  assert.deepEqual(commands(), ["rm 3", "rm 4"]);
});

test("a request stays on every page and goes when the connection does", async (t) => {
  const { ask, card, cards, document, emit } = await open(t);
  const about = document.querySelector('.nav-btn[data-view="about"]');
  about.click();
  ask({ session_id: "new" });
  assert.match(card().details.textContent, /A chat that is not in the list/);
  assert.equal(cards()[0].closest("[hidden]"), null);
  card().refuse.focus();
  emit(stream, { kind: "gateway_disconnected", reason: "closed" });
  assert.deepEqual(cards(), []);
  assert.equal(document.activeElement, about);
});

test("a new connection does not keep the requests of the one before", async (t) => {
  const { ask, cards, emit } = await open(t);
  ask();
  emit(attached, outcome());
  assert.deepEqual(cards(), []);
});

test("an answer that came too late says that it was not used", async (t) => {
  const { ask, card, cards, document, emit, get, rest } = await open(t, () => ({ status: "ended" }));
  ask();
  rest();
  card().allow.focus();
  card().allow.click();
  await settle();
  assert.equal(card().error.textContent, "This request had already ended, so your answer was not used.");
  const [dismiss, ...others] = cards()[0].querySelectorAll("button");
  assert.deepEqual([dismiss.textContent, others.length], ["Dismiss", 0]);
  // Not on Dismiss, so a held Enter key cannot close the message before it is read.
  assert.equal(document.activeElement, card().details);
  emit(stream, { kind: "approval_closed", session_id: "a", request_id: "1" });
  assert.equal(cards().length, 1);
  dismiss.click();
  assert.deepEqual(cards(), []);

  // A refusal that came too late changed nothing either way.
  ask({ request_id: "2" });
  card().refuse.click();
  await settle();
  assert.deepEqual(cards(), []);
  assert.equal(get("sr-live").textContent, "This request had already ended.");
});

test("text that shows nothing or moves other text is written as codes", async (t) => {
  const { ask, card } = await open(t);
  ask({ command: "echo\u202e a\u00a0b\t\u{1f600}\nls  -l" });
  assert.equal(
    card().details.querySelectorAll("dd")[3].textContent, "echo\\u{202e} a\\u{a0}b\\u{9}\u{1f600}\nls  -l",
  );
});

for (const [name, says] of [
  ["allow", /may have run\. The connection to the gateway closed\.$/],
  ["refuse", /refused after 5 minutes\. The connection to the gateway closed\.$/],
]) {
  test(`an answer to ${name} that the gateway did not confirm says so and is not sent again`, async (t) => {
    const reply = Promise.withResolvers();
    const { ask, calls, card, cards, emit, resize, rest } = await open(t, () => reply.promise);
    ask();
    rest();
    card()[name].click();
    assert.equal(card().hint.textContent, "Sending your answer.");
    // Neither a scroll nor another click can answer again before the reply.
    resize(card().details);
    card().allow.click();
    card().refuse.click();
    assert.deepEqual([cards().length, card().allow.disabled], [1, true]);
    emit(stream, { kind: "gateway_disconnected", reason: "closed" });
    reply.reject("The connection to the gateway closed.");
    await settle();
    assert.match(card().error.textContent, says);
    assert.equal(card().hint.hidden, true);
    emit(attached, outcome());
    assert.equal(cards().length, 1);
    card().refuse.click();
    await settle();
    assert.deepEqual(cards(), []);
    assert.equal(calls("answer_approval").length, 1);
  });
}
