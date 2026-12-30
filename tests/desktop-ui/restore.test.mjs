// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import {
  connected, history, message, openDesktop, outcome, session, settle, standby,
} from "./shell.mjs";

const attached = "desktop://gateway-connected";
const stream = "desktop://chat-stream";
const page = (sessions, next_offset = null) => ({ sessions, next_offset });
const asked = (id, content) => ({ ...message(id, content), role: "user" });
const last = (overrides = {}) => ({
  ...history("last", [asked("1", "Compare the budgets"), message("2", "They match.")]),
  ...overrides,
});
const chats = (from) => Array.from({ length: 50 }, (_, n) => session(`chat-${from + n}`));
const rows = (get) => Array.from(get("session-list").querySelectorAll("button"));
const names = (get) => rows(get).map((row) => row.querySelector(".session-item-title").textContent);
const current = (get) =>
  rows(get).filter((row) => row.getAttribute("aria-current") === "true")
    .map((row) => row.querySelector(".session-item-title").textContent);

test("a window that opens on a connected app shows the chat that the app restores", async (t) => {
  const { calls, get } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => page([session("newest"), session("last", "Budgets")]),
    restore_session: () => last(),
  });
  assert.equal(calls("restore_session").length, 1);
  // Loading the newest chat would also make it the one to restore next time.
  assert.deepEqual(calls("load_session_history"), []);
  assert.equal(get("workspace-heading").textContent, "Budgets");
  assert.match(get("chat-transcript").textContent, /They match/);
  assert.deepEqual(current(get), ["Budgets"]);
  assert.equal(get("sr-live").textContent, "Chat opened.");
});

test("a restored chat older than the listed ones keeps its name and its row", async (t) => {
  const { get } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: ({ offset }) =>
      offset < 100 ? page(chats(offset), offset + 50) : page([session("later"), session("last", "Budgets")]),
    restore_session: () => last(),
  });
  // Its place is after the newer chats, however many of them the list shows.
  for (const [button, count] of [
    [null, 51], ["sessions-refresh-btn", 51], ["sessions-load-more-btn", 101],
  ]) {
    if (button) get(button).click();
    await settle();
    assert.equal(get("workspace-heading").textContent, "Compare the budgets");
    assert.deepEqual(current(get), ["Compare the budgets"]);
    assert.equal(names(get).at(-1), "Compare the budgets");
    assert.equal(rows(get).length, count);
  }
  // Once the gateway lists it, it has its title and still only one row.
  get("sessions-load-more-btn").click();
  await settle();
  assert.deepEqual(names(get).slice(-3), ["chat-99", "later", "Budgets"]);
  assert.deepEqual(current(get), ["Budgets"]);
  assert.equal(get("workspace-heading").textContent, "Budgets");
});

test("a restored chat with no message is not listed by its id", async (t) => {
  const { get } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => page(chats(0), 50),
    restore_session: () => history("last"),
  });
  assert.equal(get("workspace-heading").textContent, "Chat");
  assert.equal(names(get).at(-1), "chat-49");
});

test("a restored chat that still answers goes on in place and is not sent again", async (t) => {
  // The gateway lists a new chat once its first reply ends.
  let listed = [];
  const { calls, emit, get } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => page(listed),
    restore_session: () => last({
      messages: [
        asked("1", "Compare the budgets"),
        { ...message("reply", "They "), status: "streaming" },
      ],
      running: true,
    }),
  });
  assert.equal(get("workspace-heading").textContent, "Compare the budgets");
  assert.equal(get("chat-stop-btn").disabled, false);
  emit(stream, { kind: "message_delta", session_id: "last", message_id: "reply", content: "They match." });
  listed = [session("last", "Budgets")];
  emit(stream, {
    kind: "message_complete", session_id: "last", message_id: "reply", content: "They match.",
    blocks: [], status: "complete",
  });
  await settle();
  const shown = get("chat-transcript").textContent;
  assert.equal(shown.split("Compare the budgets").length, 2);
  assert.equal(shown.split("They match.").length, 2);
  assert.equal(get("chat-stop-btn").disabled, true);
  assert.deepEqual(names(get), ["Budgets"]);
  assert.deepEqual(calls("send_message"), []);
});

test("with no chat to restore the app shows a new chat", async (t) => {
  const { get } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => page([]),
    restore_session: () => null,
  });
  assert.equal(get("workspace-heading").textContent, "New chat");
  assert.equal(get("chat-error").hidden, true);
  assert.equal(get("chat-stream-badge").textContent, "Connected");
  // Nobody asked for a chat, so nothing says that one opened or started.
  assert.equal(get("sr-live").textContent, "");
});

test("a chat that cannot be restored says why and opens no other chat", async (t) => {
  const { calls, get } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => page([session("newest")]),
    restore_session() { throw "The gateway did not answer."; },
  });
  assert.equal(get("chat-error").textContent, "The gateway did not answer.");
  assert.equal(get("workspace-heading").textContent, "New chat");
  assert.deepEqual(names(get), ["newest"]);
  assert.deepEqual(calls("load_session_history"), []);
});

for (const [what, act, heading] of [
  ["typed text", (get) => { get("chat-input").value = "first thought"; }, "New chat"],
  ["New chat", (get) => get("new-chat-btn").click(), "New chat"],
  ["another chat", (get) => rows(get)[0].click(), "newest"],
]) {
  test(`a late restored chat does not replace ${what}`, async (t) => {
    const pending = Promise.withResolvers();
    const { get } = await openDesktop(t, {
      gateway_status: () => connected,
      list_sessions: () => page([session("newest"), session("last", "Budgets")]),
      load_session_history: ({ sessionId }) => history(sessionId),
      restore_session: () => pending.promise,
    });
    assert.equal(get("chat-stream-badge").textContent, "Opening");
    act(get);
    await settle();
    pending.resolve(last());
    await settle();
    assert.equal(get("workspace-heading").textContent, heading);
    assert.doesNotMatch(get("chat-transcript").textContent, /They match/);
    assert.equal(get("chat-stream-badge").textContent, "Connected");
  });
}

test("New chat pressed whilst the list loads restores nothing", async (t) => {
  const pending = Promise.withResolvers();
  const { calls, get } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => pending.promise,
  });
  get("new-chat-btn").click();
  pending.resolve(page([session("newest")]));
  await settle();
  assert.deepEqual(calls("restore_session"), []);
  assert.equal(get("workspace-heading").textContent, "New chat");
});

test("New chat pressed whilst the app connects stays through later connections", async (t) => {
  const pending = Promise.withResolvers();
  const { emit, get } = await openDesktop(t, {
    gateway_status: () => ({ ...standby, endpoint: connected.endpoint }),
    connect_gateway: () => pending.promise,
  });
  get("new-chat-btn").click();
  const restored = outcome({ sessions: [session("last", "Budgets")], active_session: last() });
  pending.resolve(restored);
  await settle();
  assert.equal(get("workspace-heading").textContent, "New chat");
  assert.equal(get("chat-stream-badge").textContent, "Connected");
  emit(stream, { kind: "gateway_disconnected", reason: "closed" });
  emit(attached, restored);
  assert.equal(get("workspace-heading").textContent, "New chat");
});

test("New chat counts only until another chat opens", async (t) => {
  const { emit, get } = await openDesktop(t, { load_session_history: () => last() });
  const restored = outcome({ sessions: [session("last", "Budgets")], active_session: last() });
  emit(attached, restored);
  get("new-chat-btn").click();
  rows(get)[0].click();
  await settle();
  assert.equal(get("workspace-heading").textContent, "Budgets");
  // Another gateway has no chat to show, and nobody asked for the empty one.
  emit(attached, outcome());
  assert.equal(get("workspace-heading").textContent, "New chat");
  emit(attached, restored);
  assert.equal(get("workspace-heading").textContent, "Budgets");
});

test("a first message on its way does not hold a new connection to the empty chat", async (t) => {
  const sending = Promise.withResolvers();
  const { emit, get } = await openDesktop(t, { send_message: () => sending.promise });
  emit(attached, outcome());
  get("new-chat-btn").click();
  get("chat-input").value = "Hello";
  get("chat-form").requestSubmit();
  emit(attached, outcome({ sessions: [session("last", "Budgets")], active_session: last() }));
  assert.equal(get("workspace-heading").textContent, "Budgets");
  sending.reject("The connection to the gateway closed.");
  await settle();
  assert.match(get("unsent-messages").textContent, /Hello/);
});

// The page may hear of the failed load before it hears that the connection closed.
for (const failsFirst of [false, true]) {
  const order = failsFirst ? "before" : "after";
  test(`a load that fails ${order} the connection drops does not stop the restore`, async (t) => {
    const pending = Promise.withResolvers();
    const { emit, get } = await openDesktop(t, {
      gateway_status: () => connected,
      list_sessions: () => page([session("newest")]),
      restore_session: () => pending.promise,
    });
    const fail = async () => {
      pending.reject("The connection to the gateway closed.");
      await settle();
    };
    if (failsFirst) await fail();
    emit(stream, { kind: "gateway_disconnected", reason: "closed" });
    if (!failsFirst) await fail();
    emit(attached, outcome({
      sessions: [session("newest"), session("last", "Budgets")], active_session: last(),
    }));
    assert.equal(get("workspace-heading").textContent, "Budgets");
    assert.match(get("chat-transcript").textContent, /They match/);
    assert.equal(get("chat-error").hidden, true);
  });
}

test("a first message that was lost stays when the connection comes back", async (t) => {
  const { emit, get } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => page([]),
    send_message: () => new Promise(() => {}),
  });
  get("new-chat-btn").click();
  get("chat-input").value = "Hello";
  get("chat-form").requestSubmit();
  emit(stream, { kind: "gateway_disconnected", reason: "closed" });
  emit(attached, outcome({ sessions: [session("last", "Budgets")], active_session: last() }));
  await settle();
  assert.match(get("chat-transcript").textContent, /Hello/);
  assert.doesNotMatch(get("chat-transcript").textContent, /They match/);
});

const replied = (get) => Array.from(
  get("chat-transcript").querySelectorAll(".role-assistant p"), (row) => row.textContent,
);
const piece = (content, message_id = "reply") =>
  ({ kind: "message_delta", session_id: "last", message_id, content, blocks: [] });
const running = (...said) => last({
  messages: [asked("1", "Go on"), ...said.map((text) => ({ ...message("reply", text), status: "streaming" }))],
  running: true,
});

test("a piece that arrives whilst its chat opens shows once, unless the chat has it", async (t) => {
  let answer;
  const { emit, get } = await openDesktop(t, {
    list_sessions: () => page([session("last"), session("other")]),
    load_session_history: ({ sessionId }) =>
      sessionId === "other" ? history("other") : (answer = Promise.withResolvers()).promise,
  });
  emit(attached, outcome({ ...page([session("last"), session("other")]), active_session: history("other") }));
  for (const [early, known, shown] of [
    ["One two three", ["One two"], "One two three"],
    ["One", ["One two"], "One two"],
    ["One", [], "One"],
    // The app can send a piece before it knows the start.
    ["three four", ["One two"], "One two"],
  ]) {
    rows(get)[0].click();
    emit(stream, piece(early));
    answer.resolve(running(...known));
    await settle();
    assert.deepEqual(replied(get), [shown]);
    assert.equal(get("chat-stream-badge").textContent, "Replying");
    rows(get)[1].click();
    await settle();
  }
  // The gateway's answer has all that came before the app asked, so an older piece is of no use.
  emit(stream, piece("Before", "earlier"));
  rows(get)[0].click();
  answer.resolve(running());
  await settle();
  assert.deepEqual(replied(get), []);
  // This reply ends, and the next one has said nothing yet when the chat opens.
  rows(get)[0].click();
  emit(stream, piece("One two"));
  emit(stream, { ...piece("One two"), kind: "message_complete", status: "complete" });
  answer.resolve(running());
  await settle();
  answer.resolve(running());
  await settle();
  assert.deepEqual(replied(get), []);
});

for (const [where, lost, shown] of [
  ["on the new connection is kept", false, "One two three"],
  ["on one that was lost is not", true, "One two"],
]) {
  test(`a piece that arrives before the app says it is connected, ${where}`, async (t) => {
    const connects = (...said) =>
      outcome({ ...page([session("last")]), active_session: running(...said) });
    const { emit, get } = await openDesktop(t, {
      list_sessions: () => page([session("last")]), connect_gateway: () => connects(),
    });
    emit(stream, piece("One two three"));
    if (lost) emit(stream, { kind: "gateway_disconnected" });
    emit(attached, connects("One two"));
    assert.deepEqual(replied(get), [shown]);
    // The app does not say how a reply ended if that was before Connect took effect.
    emit(stream, piece("One two three four"));
    get("gateway-connect-btn").click();
    await settle();
    assert.deepEqual(replied(get), []);
  });
}
