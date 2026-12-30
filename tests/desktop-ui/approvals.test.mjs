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
async function open(t, answer = ({ allow }) => ({ status: allow ? "allowed" : "refused" }), box = { clientHeight: 100, scrollHeight: 100 }) {
  const timers = [];
  let now = 1000;
  const desktop = await openDesktop(t, {
    answer_approval: answer,
    list_sessions: () => ({ sessions: [session("a", "Budgets"), session("b", "Travel")], next_offset: null }),
    load_session_history: ({ sessionId }) => history(sessionId),
  }, {
    before(window) {
      window.setTimeout = (callback, delay) => timers.push([callback, delay]);
      window.performance.now = () => now;
      Object.defineProperty(window.Event.prototype, "timeStamp", { get() { return this.madeAt ?? now; } });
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
      assert.equal(delay, 1000);
      now += delay;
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
  assert.equal(document.activeElement, get("main-content"));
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
  details.scrollTop = 198;
  details.dispatchEvent(new details.ownerDocument.defaultView.Event("scroll"));
  assert.equal(card().allow.disabled, true);
  details.scrollTop = 199;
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

test("a request rests from when it can be seen, not from when it came", async (t) => {
  const { ask, box, calls, card, get, resize, rest } = await open(t);
  // One that waits behind another has no height.
  box.clientHeight = 0;
  ask();
  rest();
  box.clientHeight = 100;
  resize(card().details);
  assert.equal(card().allow.disabled, true);
  rest();
  assert.equal(card().allow.disabled, false);

  // Each window covers the page, and a screen reader hears nothing from behind it.
  for (const [index, name] of ["link-dialog", "recovery-dialog"].entries()) {
    card().refuse.click();
    await settle();
    const dialog = get(name);
    dialog.showModal();
    ask({ request_id: `behind ${name}` });
    rest();
    get("sr-live").textContent = "";
    dialog.close();
    assert.equal(get("sr-live").textContent, "A command is waiting for your answer.");
    assert.equal(card().allow.disabled, true);
    rest();
    assert.equal(card().allow.disabled, false);
    assert.equal(calls("answer_approval").length, index + 1);
  }
});

for (const kind of ["pointerdown", "keydown", null]) {
  test(`Allow once counts a press from when it was made (${kind ?? "no key or pointer"})`, async (t) => {
    for (const [after, answers] of [[999, 0], [1000, 1]]) {
      const { ask, calls, card, rest } = await open(t);
      ask();
      const { allow } = card();
      const { Event, MouseEvent, performance } = allow.ownerDocument.defaultView;
      const made = { madeAt: performance.now() + after };
      // The window stood still, so the button is on before it gets to the press.
      rest();
      if (kind) allow.dispatchEvent(Object.assign(new Event(kind), made));
      const click = new MouseEvent("click", { detail: kind === "pointerdown" ? 1 : 0 });
      allow.dispatchEvent(Object.assign(click, kind ? {} : made));
      await settle();
      assert.equal(calls("answer_approval").length, answers);
    }
  });
}

test("a mouse button that went down before Allow once was on does not allow", async (t) => {
  const { ask, calls, card, rest } = await open(t);
  ask();
  rest();
  const { allow } = card();
  // A button that is off reports no press, only the click when the mouse button comes up.
  allow.dispatchEvent(new (allow.ownerDocument.defaultView.MouseEvent)("click", { detail: 1 }));
  assert.deepEqual(calls("answer_approval"), []);
});

test("a run of clicks on one request does not allow the next, which looks different", async (t) => {
  const { ask, calls, card, cards, rest } = await open(t);
  ask();
  ask({ request_id: "2" });
  rest();
  const heading = () => cards()[0].querySelector("h2").textContent;
  assert.equal(heading(), "Allow this command to run once?");
  const { Event, MouseEvent, performance } = card().allow.ownerDocument.defaultView;
  const began = performance.now();
  const press = async (after) => {
    // A press on a button that is off goes to what is behind it.
    const { allow } = card();
    const target = allow.disabled ? allow.parentElement : allow;
    target.dispatchEvent(Object.assign(new Event("pointerdown"), { madeAt: began + after }));
    // Some browsers start the count again when the request under the mouse changes.
    target.dispatchEvent(new MouseEvent("click", { detail: 1 }));
    await settle();
  };
  const answered = () => calls("answer_approval").map(({ requestId }) => requestId);
  await press(0);
  assert.deepEqual(answered(), ["1"]);
  assert.equal(heading(), "Another command is waiting. Allow it to run once?");
  await press(400);
  await press(800);
  rest();
  assert.equal(card().allow.disabled, false);
  await press(1200);
  await press(1699);
  assert.deepEqual(answered(), ["1"]);
  await press(2199);
  assert.deepEqual(answered(), ["1", "2"]);
});

test("an early press does not spoil a later click that has none", async (t) => {
  const { ask, calls, card, rest } = await open(t);
  ask();
  const { allow } = card();
  const { Event, performance } = allow.ownerDocument.defaultView;
  const early = Object.assign(new Event("keydown"), { madeAt: performance.now() });
  rest();
  allow.dispatchEvent(early);
  allow.click();
  assert.deepEqual(calls("answer_approval"), []);
  // A screen reader can click without a key or pointer.
  allow.click();
  await settle();
  assert.equal(calls("answer_approval").length, 1);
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
  assert.equal(cards()[0].querySelector("h2").textContent, "Allow this command to run once?");
  // It ends the request it names and no other, and says nothing about one it does not know.
  get("sr-live").textContent = "";
  close("9");
  assert.equal(get("sr-live").textContent, "");
  card().details.focus();
  close("1");
  assert.equal(document.activeElement, card().details);
  assert.deepEqual(commands(), ["rm 3", "rm 4"]);
});

test("the page keeps a focused control clear of a waiting command", async (t) => {
  const { get, resize, window } = await open(t);
  const requests = get("approval-requests");
  const room = () => window.document.documentElement.style.scrollPaddingTop;
  for (const height of [389, 0]) {
    Object.defineProperty(requests, "offsetHeight", { configurable: true, value: height });
    resize(requests);
    assert.equal(room(), `${height + 16}px`);
  }
});

test("a request stays on every page and goes when the connection does", async (t) => {
  const { ask, card, cards, document, emit } = await open(t);
  document.querySelector('.nav-btn[data-view="about"]').click();
  ask({ session_id: "new" });
  assert.match(card().details.textContent, /A chat that is not in the list/);
  assert.equal(cards()[0].closest("[hidden]"), null);
  card().refuse.focus();
  emit(stream, { kind: "gateway_disconnected", reason: "closed" });
  assert.deepEqual(cards(), []);
  // Not in the message box, where an Enter meant for the request would send a draft.
  assert.equal(document.activeElement.id, "main-content");
});

test("a new connection keeps its own requests and none of the one before", async (t) => {
  const { ask, card, cards, emit, get } = await open(t, () => ({ status: "ended" }));
  ask({ replay_epoch: "old" });
  // It can ask before the page hears that it is connected.
  ask({ replay_epoch: "new", command: "rm -r other" });
  ask({ replay_epoch: "new", command: "rm -r other" });
  assert.equal(cards().length, 2);
  emit(attached, outcome({ replay_epoch: "new" }));
  assert.equal(cards().length, 1);
  assert.match(card().details.textContent, /rm -r other/);
  // Without an epoch nothing says whose requests they are.
  ask({ replay_epoch: "" });
  emit(attached, outcome({ replay_epoch: "" }));
  assert.deepEqual(cards(), []);
  get("sr-live").textContent = "";
  get("link-dialog").showModal();
  get("link-dialog").close();
  assert.equal(get("sr-live").textContent, "");
});

test("an answer that came too late says that it was not used", async (t) => {
  const { ask, card, cards, document, emit, rest } = await open(t, () => ({ status: "ended" }));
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
});

for (const [answer, status, says] of [
  ["refuse", "ended", "This request had already ended, so your answer was not used."],
  ["refuse", "allowed", "This command had already been allowed, so it may have run."],
  ["allow", "refused", "This command had already been refused, so it did not run."],
]) {
  test(`an answer to ${answer} stays on screen when the request was ${status}`, async (t) => {
    const { ask, card, cards, get, rest } = await open(t, () => ({ status }));
    ask();
    rest();
    card()[answer].click();
    await settle();
    assert.deepEqual([card().error.hidden, card().error.textContent], [false, says]);
    // It has its answer, so nothing waits when the window about a link closes.
    get("sr-live").textContent = "";
    get("link-dialog").showModal();
    get("link-dialog").close();
    assert.equal(get("sr-live").textContent, "");
    card().refuse.click();
    assert.deepEqual(cards(), []);
  });
}

test("text that shows nothing or moves other text is written as codes", async (t) => {
  const { ask, card } = await open(t);
  ask({ command: "echo\u202e a\u00a0b\t\u{1f600}\nls  -l" });
  const values = () => Array.from(card().details.querySelectorAll("dd"));
  assert.equal(values()[3].textContent, "echo\\u{202e} a\\u{a0}b\\u{9}\u{1f600}\nls  -l");
  card().refuse.click();
  await settle();
  // Letters that show nothing are not control characters. A mark tells a code from the same text.
  const text = "a\u3164\u115f\uffa0\u2800\u034f\ufe0f\u{e0100}\\u{202e}";
  ask({ request_id: "2", command: text, folder: text, reasons: [text], settings: text });
  const codes = ["3164", "115f", "ffa0", "2800", "34f", "fe0f", "e0100"].map((code) => `\\u{${code}}`);
  for (const value of values().slice(1)) {
    assert.equal(value.textContent, `a${codes.join("")}\\u{202e}`);
    assert.deepEqual(Array.from(value.querySelectorAll("mark"), (mark) => mark.textContent), codes);
  }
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
