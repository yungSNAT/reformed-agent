import assert from "node:assert/strict";
import test from "node:test";
import { connected, history, message, openDesktop, outcome, session, settle } from "./shell.mjs";

const page = (sessions, next_offset = null) => ({ sessions, next_offset });
const attached = "desktop://gateway-connected";
const stream = "desktop://chat-stream";
const titles = (get) =>
  Array.from(get("session-list").querySelectorAll(".session-item-title"), (el) => el.textContent);

test("connected startup opens the first session and shows its transcript", async (t) => {
  const one = { ...session("1", "First"), source: "desktop" };
  const two = { ...session("2", ""), preview: "Preview", message_count: 4 };
  const { get, calls, document } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => page([one, two, session("3", "")]),
    load_session_history: ({ sessionId }) =>
      history(sessionId, [message("a", "<b>literal</b>")]),
  });
  assert.deepEqual(calls("list_sessions"), [{ limit: 50, offset: 0 }]);
  assert.deepEqual(calls("load_session_history"), [{ sessionId: "1" }]);
  assert.deepEqual(titles(get), ["First", "Preview", "3"]);
  const items = document.querySelectorAll(".session-item");
  assert.equal(items[0].getAttribute("aria-current"), "true");
  assert.match(items[0].textContent, /1 msg \| desktop/);
  assert.match(items[1].textContent, /4 msgs/);
  assert.equal(get("workspace-heading").textContent, "First");
  assert.equal(get("chat-transcript").querySelector("p").textContent, "<b>literal</b>");
  assert.equal(get("chat-transcript").querySelector("b"), null);
  items[1].click();
  await settle();
  assert.equal(get("workspace-heading").textContent, "2");
  assert.equal(get("sr-live").textContent, "Loaded session 2.");
  get("new-chat-btn").click();
  assert.equal(document.activeElement, get("chat-input"));
  assert.equal(get("chat-transcript").hidden, true);
  assert.equal(get("workspace-heading").textContent, "Conversation");
});

test("pagination deduplicates sessions and stops at a non-advancing offset", async (t) => {
  const pending = Promise.withResolvers();
  const { get, emit, calls } = await openDesktop(t, {
    list_sessions: () => pending.promise,
  });
  emit(attached, outcome(page([session("a")], 1)));
  const more = get("sessions-load-more-btn");
  assert.equal(get("sessions-count").textContent, "1+");
  more.click();
  more.click();
  assert.equal(more.disabled, true);
  assert.match(more.textContent, /Loading/);
  assert.deepEqual(calls("list_sessions"), [{ offset: 1, limit: 50 }]);
  pending.resolve(page([session("a", "Duplicate"), null, session("b")], 1));
  await settle();
  assert.deepEqual(titles(get), ["a", "b"]);
  assert.equal(get("sessions-count").textContent, "2");
  assert.equal(get("sessions-pagination").hidden, true);
  assert.equal(get("sr-live").textContent, "Loaded 2 session(s).");
  more.click();
  assert.equal(calls("list_sessions").length, 1);
});

test("refresh supersedes load more and follows only forward offsets", async (t) => {
  const pending = Promise.withResolvers();
  const { get, emit, calls } = await openDesktop(t, {
    list_sessions({ offset }) {
      if (offset === 10) return pending.promise;
      if (!offset) return page([session("first")], 1);
      return page([session("first"), session("second")], 0);
    },
  });
  emit(attached, outcome(page([session("old")], 10)));
  get("sessions-load-more-btn").click();
  get("sessions-refresh-btn").click();
  assert.equal(get("sessions-loading").hidden, false);
  await settle();
  pending.resolve(page([session("stale")]));
  await settle();
  assert.deepEqual(calls("list_sessions").map((args) => args.offset), [10, 0, 1]);
  assert.deepEqual(titles(get), ["first", "second"]);
  assert.equal(get("sessions-loading").hidden, true);
  assert.equal(get("sessions-pagination").hidden, true);
});

test("failed page and refresh keep the current list and a retry clears the error", async (t) => {
  let failures = 2;
  const { get, emit } = await openDesktop(t, {
    list_sessions() {
      if (failures-- > 0) throw new Error("offline");
      return page([]);
    },
  });
  emit(attached, outcome(page([session("old")], 3)));
  for (const id of ["sessions-load-more-btn", "sessions-refresh-btn"]) {
    get(id).click();
    await settle();
    assert.match(get("sessions-error").textContent, /offline/);
    assert.equal(get("sessions-error").hidden, false);
    assert.equal(get("sessions-load-more-btn").disabled, false);
    assert.deepEqual(titles(get), ["old"]);
  }
  get("sessions-refresh-btn").click();
  await settle();
  assert.equal(get("sessions-error").hidden, true);
  assert.equal(get("sessions-empty").hidden, false);
  assert.deepEqual(titles(get), []);
});

test("disconnect discards an in-flight initial list and never loads stale history", async (t) => {
  const pending = Promise.withResolvers();
  const { get, emit, calls } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => pending.promise,
  });
  emit(stream, { kind: "gateway_disconnected", reason: "closed" });
  pending.resolve(page([session("old")]));
  await settle();
  assert.equal(get("sessions-loading").hidden, true);
  assert.deepEqual(titles(get), []);
  assert.equal(get("header-status").textContent, "Disconnected");
  get("sessions-refresh-btn").click();
  assert.equal(calls("list_sessions").length, 1);
  assert.deepEqual(calls("load_session_history"), []);
});

for (const fail of [false, true]) {
  test(`a newer selection supersedes a late history ${fail ? "error" : "result"}`, async (t) => {
    const pending = Promise.withResolvers();
    const { get, emit } = await openDesktop(t, {
      load_session_history: ({ sessionId }) =>
        sessionId === "old" ? pending.promise : history("new", [message("b", "newer")]),
    });
    emit(attached, outcome(page([session("old"), session("new")])));
    const items = get("session-list").querySelectorAll("button");
    items[0].click();
    items[1].click();
    await settle();
    if (fail) pending.reject(new Error("old selection"));
    else pending.resolve(history("old"));
    await settle();
    assert.equal(get("workspace-heading").textContent, "new");
    assert.match(get("chat-transcript").textContent, /newer/);
    assert.equal(get("chat-error").hidden, true);
  });
}

test("history failure leaves the selected session visible", async (t) => {
  const { get, emit } = await openDesktop(t, {
    load_session_history() { throw new Error("session unavailable"); },
  });
  emit(attached, outcome({
    ...page([session("other")]),
    active_session: history("present", [message("a", "keep")]),
  }));
  get("session-list").querySelector("button").click();
  await settle();
  assert.equal(get("chat-error").hidden, false);
  assert.match(get("chat-error").textContent, /session unavailable/);
  assert.match(get("chat-transcript").textContent, /keep/);
});
