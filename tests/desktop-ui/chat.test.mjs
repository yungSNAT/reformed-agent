// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import { history, message, openDesktop, outcome, session, settle } from "./shell.mjs";

const stream = "desktop://chat-stream";
const attached = "desktop://gateway-connected";
const list = () => ({ sessions: [session("current")], next_offset: null });
const ack = { session_id: "current", submission_id: "sub", admission_id: "reply", status: "ok" };
const event = (kind, data = {}) => ({
  kind, session_id: "current", message_id: "reply", seq: null, ...data,
});
const completed = (data) => event("message_complete", {
  content: "Done", blocks: [], status: "complete", reply_saved: true,
  error: null, warning: null, ...data,
});

function attach(emit, messages = []) {
  emit(attached, outcome({ ...list(), active_session: history("current", messages) }));
}

test("a background completion refreshes recovery and the list without changing a new chat", async (t) => {
  let finished = false;
  const { calls, emit, get } = await openDesktop(t, {
    list_sessions: list,
    recovery_notice: () => ({ lines: [finished ? "Finished" : "Waiting"], dismissible: finished }),
  });
  attach(emit);
  await settle();
  const notice = get("recovery-notice").querySelector("p");
  assert.equal(notice.textContent, "Waiting");
  get("new-chat-btn").click();
  get("chat-input").value = "new draft";
  finished = true;
  emit(stream, event("message_delta", { content: "Do" }));
  assert.equal(calls("list_sessions").length, 0);
  emit(stream, completed());
  await settle();
  assert.equal(notice.textContent, "Finished");
  assert.equal(calls("list_sessions").length, 1);
  assert.equal(get("recovery-dismiss-btn").hidden, false);
  assert.equal(get("chat-transcript").hidden, true);
  assert.equal(get("chat-input").value, "new draft");
});

test("a running reply shows its notice only in other chats", async (t) => {
  let lines = [];
  const chats = { sessions: [session("current"), session("other")], next_offset: null };
  const { emit, get } = await openDesktop(t, {
    list_sessions: () => chats,
    load_session_history: ({ sessionId }) => ({
      ...history(sessionId), running: sessionId === "current",
    }),
    recovery_notice: () => ({ lines, dismissible: false }),
    send_message() {
      lines = ["A message that you send now waits until the previous reply finishes."];
      return { ...ack, status: "started" };
    },
  });
  emit(attached, outcome({ ...chats, active_session: history("current") }));
  await settle();
  const notice = get("recovery-notice");
  get("chat-input").value = "hello";
  get("chat-send-btn").click();
  await settle();
  assert.equal(get("chat-stream-badge").textContent, "Replying");
  assert.equal(notice.hidden, true);
  const open = async (id) => {
    [...get("session-list").querySelectorAll(".session-item")]
      .find((item) => item.textContent.includes(id)).click();
    await settle();
  };
  await open("other");
  assert.equal(notice.hidden, false);
  await open("current");
  assert.equal(notice.hidden, true);
  // An earlier reply's outcome is not on the badge, so it stays.
  lines = ["The previous reply was interrupted.", ...lines];
  await open("other");
  await open("current");
  assert.equal(notice.hidden, false);
  lines = [];
  emit(stream, completed());
  await settle();
  assert.equal(notice.hidden, true);
});

test("a late recovery read cannot restore a dismissed notice", async (t) => {
  const delayed = Promise.withResolvers();
  let stale = false;
  const { calls, document, emit, get } = await openDesktop(t, {
    list_sessions: list,
    recovery_notice: () => stale ? delayed.promise : { lines: ["Done"], dismissible: true },
    dismiss_recovery: () => ({ lines: [], dismissible: false }),
  });
  attach(emit);
  await settle();
  assert.equal(get("recovery-notice").hidden, false);
  const reads = calls("recovery_notice").length;
  stale = true;
  emit(stream, completed());
  assert.equal(calls("recovery_notice").length, reads + 1);
  get("recovery-dismiss-btn").focus();
  get("recovery-dismiss-btn").click();
  await settle();
  assert.equal(calls("dismiss_recovery").length, 1);
  assert.equal(get("recovery-notice").hidden, true);
  assert.equal(document.activeElement, get("main-content"));
  delayed.resolve({ lines: ["Done"], dismissible: true });
  await settle();
  assert.equal(get("recovery-notice").hidden, true);
});

test("Enter sends and repeated submissions wait for admission", async (t) => {
  const pending = Promise.withResolvers();
  const { emit, get, key, calls } = await openDesktop(t, {
    send_message: () => pending.promise,
    list_sessions: list,
  });
  emit(attached, outcome());
  const input = get("chat-input");
  input.value = " ";
  get("chat-form").requestSubmit();
  assert.equal(get("chat-error").hidden, false);
  assert.match(get("chat-error").textContent, /Enter a message/);
  input.value = "  send me  ";
  // A new line, a word being picked in an input method, and any other key.
  for (const options of [
    { shiftKey: true }, { altKey: true }, { isComposing: true }, { keyCode: 229 },
  ]) {
    assert.equal(key("Enter", options, input), true, JSON.stringify(options));
  }
  assert.equal(key("a", { ctrlKey: true }, input), true);
  // A key held down since the last message.
  assert.equal(key("Enter", { repeat: true }, input), false);
  assert.equal(calls("send_message").length, 0);
  assert.equal(key("Enter", {}, input), false);
  assert.equal(get("chat-error").hidden, true);
  assert.equal(get("chat-send-btn").disabled, true);
  assert.equal(input.value, "");
  assert.equal(get("chat-transcript").querySelector(".role-user p").textContent, "send me");
  input.value = "next";
  assert.equal(key("Enter", {}, input), false);
  assert.deepEqual(calls("send_message"), [{ sessionId: null, text: "send me" }]);
  pending.resolve(ack);
  await settle();
  assert.equal(input.value, "next");
  assert.equal(get("chat-send-btn").disabled, false);
  assert.equal(get("chat-stop-btn").disabled, false);
  assert.equal(get("chat-stream-badge").textContent, "Replying");
  assert.deepEqual(calls("list_sessions"), [{ limit: 50, offset: 0 }]);
});

test("new chat replays only its own early events and stays complete after admission", async (t) => {
  const pending = Promise.withResolvers();
  const { get, emit, calls } = await openDesktop(t, {
    send_message: () => pending.promise,
    list_sessions: list,
  });
  emit(attached, outcome());
  emit(stream, completed({ content: "unrelated" }));
  assert.equal(calls("list_sessions").length, 1);
  get("chat-input").value = "request";
  get("chat-send-btn").click();
  emit(stream, null);
  emit(stream, { kind: "unknown" });
  emit(stream, completed({ session_id: "other", content: "wrong chat" }));
  emit(stream, completed({ session_id: "", content: "unknown chat" }));
  emit(stream, event("message_start"));
  emit(stream, event("message_delta", { content: "partial", blocks: [] }));
  emit(stream, completed());
  const transcript = get("chat-transcript");
  assert.equal(transcript.querySelector(".role-assistant"), null);
  pending.resolve(ack);
  await settle();
  assert.equal(transcript.querySelectorAll(".role-assistant").length, 1);
  assert.equal(transcript.querySelector(".role-assistant p").textContent, "Done");
  assert.doesNotMatch(transcript.textContent, /unrelated|wrong|unknown|partial/);
  assert.equal(get("chat-stop-btn").disabled, true);
  assert.equal(get("chat-stream-badge").textContent, "Connected");
  assert.equal(calls("list_sessions").length, 2, "the sent message reads the list once");
});

test("other sessions cannot evict the first buffered reply at the session limit", async (t) => {
  const pending = Promise.withResolvers();
  const { get, emit } = await openDesktop(t, {
    send_message: () => pending.promise,
    list_sessions: list,
  });
  emit(attached, outcome());
  get("chat-input").value = "request";
  get("chat-send-btn").click();
  emit(stream, completed());
  for (let i = 0; i < 64; i++) {
    emit(stream, completed({ session_id: "other-" + i, content: "unrelated" }));
  }
  pending.resolve(ack);
  await settle();
  const transcript = get("chat-transcript");
  assert.equal(transcript.querySelector(".role-assistant p").textContent, "Done");
  assert.doesNotMatch(transcript.textContent, /unrelated/);
});

test("a finished reply before admission never reopens streaming on the current chat", async (t) => {
  const pending = Promise.withResolvers();
  const { get, emit, calls } = await openDesktop(t, {
    send_message: () => pending.promise,
    list_sessions: list,
  });
  attach(emit);
  get("chat-input").value = "question";
  get("chat-form").requestSubmit();
  assert.deepEqual(calls("send_message"), [{ sessionId: "current", text: "question" }]);
  emit(stream, event("message_start"));
  emit(stream, event("message_start"));
  assert.equal(get("chat-transcript").querySelectorAll(".role-assistant").length, 1);
  emit(stream, completed({ session_id: "elsewhere", content: "unrelated" }));
  assert.equal(get("chat-stream-badge").textContent, "Replying");
  emit(stream, completed());
  pending.resolve(ack);
  await settle();
  assert.equal(get("chat-stream-badge").textContent, "Connected");
  assert.equal(get("chat-stop-btn").disabled, true);
  assert.doesNotMatch(get("chat-transcript").textContent, /unrelated/);
});

test("choosing Send moves the keyboard to the message box", async (t) => {
  const pending = Promise.withResolvers();
  const { document, emit, get } = await openDesktop(t, { send_message: () => pending.promise });
  emit(attached, outcome());
  await settle();
  get("chat-input").value = "question";
  get("chat-send-btn").focus();
  get("chat-send-btn").click();
  assert.equal(get("chat-send-btn").disabled, true);
  assert.equal(document.activeElement.id, "chat-input");
});

test("a message whose turn has already ended leaves no reply running and an empty box", async (t) => {
  const { emit, get } = await openDesktop(t, {
    send_message: () => ({ ...ack, admission_id: null, status: "terminal" }),
    list_sessions: list,
  });
  attach(emit);
  get("chat-input").value = "question";
  get("chat-form").requestSubmit();
  await settle();
  assert.equal(get("chat-stream-badge").textContent, "Connected");
  assert.equal(get("chat-input").value, "");
  assert.match(get("chat-transcript").querySelector(".role-user").textContent, /question/);
});

test("pieces without a start show, and so does a persistence warning on completion", async (t) => {
  const { get, emit } = await openDesktop(t, { list_sessions: list });
  attach(emit);
  for (const content of ["first", "first second"]) {
    emit(stream, event("message_delta", { content, blocks: [] }));
  }
  assert.equal(get("chat-transcript").querySelector(".role-assistant p").textContent, "first second");
  const blocks = [{ kind: "paragraph", children: [{ kind: "code", text: "safe" }] }];
  emit(stream, completed({ blocks, reply_saved: false }));
  await settle();
  assert.equal(get("chat-transcript").querySelector("code").textContent, "safe");
  assert.match(get("chat-transcript").querySelector(".role-system").textContent, /This reply was not saved\. Copy it now if you want to keep it\./);
  assert.match(get("sr-live").textContent, /^This reply was not saved\./);
});

test("a screen reader is given a reply once, when it has ended", async (t) => {
  const { emit, get, window } = await openDesktop(t, { list_sessions: list });
  attach(emit);
  let badges = 0;
  new window.MutationObserver((changes) => { badges += changes.length; })
    .observe(get("chat-stream-badge"), { childList: true });
  const live = () => Array.from(
    get("chat-transcript").querySelector(".role-assistant").children, (el) => el.getAttribute("aria-live"),
  );
  for (const content of ["The", "The quick", "The quick fox"]) {
    emit(stream, event("message_delta", { content, blocks: [] }));
    await settle();
    assert.deepEqual(live(), ["off", "off"]);
  }
  assert.equal(get("chat-stream-badge").textContent, "Replying");
  assert.equal(badges, 1);
  emit(stream, completed({ content: "The quick fox" }));
  await settle();
  assert.deepEqual(live(), [null, null]);
});

test("completion keeps a specific warning and a failed reply visible", async (t) => {
  const { get, emit } = await openDesktop(t, { list_sessions: list });
  attach(emit);
  emit(stream, completed({ status: "failed", error: "turn failed", warning: "retry later" }));
  await settle();
  const transcript = get("chat-transcript");
  assert.match(transcript.querySelector(".role-error.status-failed").textContent, /turn failed/);
  assert.match(transcript.querySelector(".role-system").textContent, /retry later/);
  assert.equal(get("sr-live").textContent, "retry later");
  assert.equal(get("chat-stop-btn").disabled, true);
});

for (const newText of ["", "next message"]) {
  test(`send failure preserves the ${newText ? "new" : "original"} draft`, async (t) => {
    const pending = Promise.withResolvers();
    const { get, emit } = await openDesktop(t, { send_message: () => pending.promise });
    attach(emit);
    const input = get("chat-input");
    input.value = "original";
    get("chat-send-btn").click();
    input.value = newText;
    pending.reject(new Error("could not send"));
    await settle();
    assert.equal(input.value, newText || "original");
    assert.equal(get("chat-error").hidden, false);
    assert.match(get("chat-error").textContent, /could not send/);
    assert.equal(get("chat-send-btn").disabled, false);
    const [refused] = get("chat-transcript").children;
    if (newText) assert.match(refused.textContent, /^YouNot sent.*original/);
    else assert.equal(refused, undefined);
  });
}

test("new chat discards an outstanding acknowledgement without losing the new draft", async (t) => {
  const pending = Promise.withResolvers();
  const { emit, get } = await openDesktop(t, {
    send_message: () => pending.promise,
    list_sessions: list,
  });
  attach(emit, [message("previous", "old chat")]);
  get("chat-input").value = "send";
  get("chat-send-btn").click();
  get("new-chat-btn").click();
  get("chat-input").value = "keep this";
  pending.resolve(ack);
  await settle();
  assert.equal(get("workspace-heading").textContent, "New chat");
  assert.equal(get("chat-transcript").hidden, true);
  assert.equal(get("chat-input").value, "keep this");
  assert.equal(get("chat-stop-btn").disabled, true);
});

for (const [when, target, leave] of [
  ["a new chat is open", "\u2018current\u2019", ({ get }) => get("new-chat-btn").click()],
  ["another chat is open", "\u2018current\u2019", async ({ choose, opening }) => {
    choose("other");
    opening.resolve(history("other", [message("b", "Other answer")]));
    await settle();
  }],
  ["another chat is still opening", "\u2018current\u2019", ({ choose }) => choose("other")],
  ["a saved chat replaced the new one", "a new chat", async ({ choose, opening }) => {
    choose("other");
    opening.resolve(history("other", [message("b", "Other answer")]));
    await settle();
  }],
]) {
  test(`a message that fails when ${when} is kept apart from that chat`, async (t) => {
    const [sending, opening] = [Promise.withResolvers(), Promise.withResolvers()];
    const copied = [];
    const desktop = await openDesktop(t, {
      send_message: () => sending.promise,
      load_session_history: () => opening.promise,
    }, {
      before: ({ navigator }) => Object.defineProperty(navigator, "clipboard", {
        value: { writeText: async (text) => copied.push(text) },
      }),
    });
    const { document, emit, get } = desktop;
    emit(attached, outcome({
      sessions: [session("current"), session("other")],
      active_session: target === "a new chat" ? null : history("current"),
    }));
    const text = "Compare\nthe budgets";
    get("chat-input").value = text;
    get("chat-send-btn").click();
    const choose = (id) => document.querySelector(`[data-session-id="${id}"]`).click();
    await leave({ choose, get, opening });
    sending.reject("The gateway refused it");
    await settle();
    opening.resolve(history("other", [message("b", "Other answer")]));
    await settle();

    assert.equal(get("chat-input").value, "", "the text is not put in the other chat's box");
    assert.doesNotMatch(get("chat-transcript").textContent, /budgets/);
    assert.match(document.body.textContent, /the budgets/, "the text is still on the page");
    const [notice, ...more] = get("unsent-messages").children;
    assert.equal(more.length, 0);
    const said = `Your message to ${target} was not sent. The gateway refused it.`;
    // News of the other chat does not replace it.
    assert.equal(get("sr-live-unsent").textContent, said);
    const [reason, unsent] = notice.querySelectorAll("p");
    assert.equal(reason.textContent, said);
    assert.equal(unsent.textContent, text);

    // It outlasts the next message and the next chat, until the person deletes it. One for a new
    // chat goes back there.
    if (target !== "a new chat") get("new-chat-btn").click();
    get("chat-form").requestSubmit();
    const [copy, dismiss] = notice.querySelectorAll("button");
    assert.equal(dismiss.textContent, "Delete message");
    copy.click();
    await settle();
    assert.deepEqual(copied, [text]);
    dismiss.focus();
    dismiss.click();
    assert.equal(get("unsent-messages").children.length, 0);
    assert.equal(document.activeElement, get("chat-input"));
  });
}

test("an Enter meant for Stop does not send the text in the message box", async (t) => {
  const { document, emit, get } = await openDesktop(t, { list_sessions: list });
  attach(emit);
  emit(stream, event("message_start"));
  get("chat-input").value = "A draft";
  get("chat-stop-btn").focus();
  emit(stream, event("message_delta", { content: "one", blocks: [] }));
  assert.equal(document.activeElement.id, "chat-stop-btn", "Stop keeps the focus during a reply");
  emit(stream, completed({ status: "interrupted" }));
  assert.equal(get("chat-stop-btn").disabled, true);
  // Enter sends only from the message box, and the chat's name takes no keys.
  assert.equal(document.activeElement.id, "workspace-heading");

  get("new-chat-btn").focus();
  emit(stream, event("message_start"));
  emit(stream, completed());
  assert.equal(document.activeElement.id, "new-chat-btn", "no other button loses the focus");
});

test("requesting a stop names the active chat and surfaces cancellation errors", async (t) => {
  let stopped = false;
  const { emit, get, calls } = await openDesktop(t, {
    list_sessions: () => ({ sessions: [], next_offset: null }),
    cancel_turn() {
      if (stopped) throw new Error("already stopping");
      stopped = true;
      return { session_id: "current", cancelled: true };
    },
  });
  attach(emit);
  emit(stream, event("message_start"));
  get("chat-stop-btn").click();
  await settle();
  assert.deepEqual(calls("cancel_turn"), [{ sessionId: "current" }]);
  assert.equal(get("sr-live").textContent, "Stopping the reply.");
  assert.equal(get("chat-stream-badge").textContent, "Stopping");
  get("chat-stop-btn").click();
  await settle();
  assert.equal(get("chat-stream-badge").textContent, "Replying", "a Stop that failed stops nothing");
  assert.equal(get("chat-error").hidden, false);
  assert.match(get("chat-error").textContent, /already stopping/);
  // The problem is over once the reply is.
  emit(stream, event("message_complete"));
  assert.deepEqual([get("chat-error").hidden, get("chat-error").textContent], [true, ""]);
  emit(stream, event("message_start"));
  emit(stream, { kind: "gateway_disconnected" });
  assert.equal(get("chat-stop-btn").disabled, true);
  assert.equal(get("chat-stream-badge").textContent, "Not connected");
  assert.equal(get("chat-send-btn").disabled, true);
});

test("Ctrl+Enter and Command+Enter still send, and the hint names the keys", async (t) => {
  const { calls, emit, get, key } = await openDesktop(t, {
    send_message: () => ack, list_sessions: list,
  });
  attach(emit);
  for (const options of [{ ctrlKey: true }, { metaKey: true }]) {
    get("chat-input").value = "hello";
    assert.equal(key("Enter", options, get("chat-input")), false);
    await settle();
  }
  assert.equal(calls("send_message").length, 2);
  assert.equal(
    get("chat-hint").textContent.replace(/\s+/g, " ").trim(),
    "To send, choose Send or press Enter. Shift+Enter starts a new line."
  );
});

const articles = (get) =>
  [...get("chat-transcript").children].map((article) => {
    const [, status] = article.querySelectorAll(".chat-message-head > span");
    return [article.querySelector(".prose").textContent, status?.textContent ?? ""];
  });

test("a message sent during another program's reply waits, then its reply goes below it", async (t) => {
  const { emit, get } = await openDesktop(t, {
    list_sessions: list,
    send_message: () => ({ ...ack, status: "queued" }),
  });
  attach(emit);
  emit(stream, event("message_delta", { message_id: "other", content: "Theirs", blocks: [] }));
  get("chat-input").value = "Mine";
  get("chat-send-btn").click();
  await settle();
  assert.deepEqual(articles(get), [["Theirs", "Replying"], ["Mine", "Waiting for its turn"]]);
  assert.equal(get("sr-live").textContent, "Your message is waiting for its turn.");

  // What the first reply still reports stays above the waiting message.
  emit(stream, completed({
    message_id: "other", content: "Theirs", status: "failed", error: "It broke", warning: "Not saved",
  }));
  await settle();
  assert.deepEqual(
    articles(get).map(([text]) => text),
    ["Theirs", "It broke", "Not saved", "Mine"],
  );
  assert.equal(articles(get).at(-1)[1], "Waiting for its turn");

  const mine = get("chat-transcript").lastElementChild;
  emit(stream, event("message_start"));
  assert.deepEqual(articles(get).slice(-2), [["Mine", ""], ["", "Replying"]]);
  assert.equal(get("chat-transcript").children[3], mine, "the message keeps its place");
  for (const part of mine.children) assert.equal(part.getAttribute("aria-live"), "off");
});

test("a reopened chat starts its waiting messages one by one, in order", async (t) => {
  const { emit, get } = await openDesktop(t, { list_sessions: list });
  const waits = (id, content) => ({
    id: `user-${id}`, role: "user", content, blocks: [], status: "queued", admission_id: id,
  });
  const messages = [{ ...message("user-0", "Now"), role: "user" }, waits("a1", "Next"), waits("a2", "Last")];
  emit(attached, outcome({
    ...list(), active_session: { ...history("current", messages), running: true },
  }));
  const waiting = "Waiting for its turn";
  assert.deepEqual(articles(get), [["Now", ""], ["Next", waiting], ["Last", waiting]]);
  emit(stream, event("message_delta", { message_id: "a0", content: "One", blocks: [] }));
  emit(stream, completed({ message_id: "a0", content: "One" }));
  // A turn that fails before it starts sends only its end.
  emit(stream, completed({ message_id: "a1", content: "", status: "failed", error: "It broke" }));
  await settle();
  assert.deepEqual(articles(get), [
    ["Now", ""], ["One", ""], ["Next", ""], ["", "Failed"], ["It broke", ""], ["Last", waiting],
  ]);
  emit(stream, event("message_start", { message_id: "a2" }));
  assert.deepEqual(articles(get).slice(-2), [["Last", ""], ["", "Replying"]]);
});

test("a message whose reply began before the answer to sending does not wait", async (t) => {
  const sending = Promise.withResolvers();
  const { emit, get } = await openDesktop(t, {
    list_sessions: list, send_message: () => sending.promise,
  });
  attach(emit);
  get("chat-input").value = "Mine";
  get("chat-send-btn").click();
  emit(stream, event("message_start"));
  sending.resolve({ ...ack, status: "queued" });
  await settle();
  assert.deepEqual(articles(get), [["Mine", ""], ["", "Replying"]]);
});

for (const held of [true, false]) {
  test(`after a lost connection a waiting message is ${held ? "shown once" : "kept as unsent"}`, async (t) => {
    const row = { ...message("user-sub", "Mine"), role: "user", status: "queued", admission_id: "reply" };
    const { emit, get } = await openDesktop(t, {
      list_sessions: list,
      load_session_history: ({ sessionId }) => history(sessionId, held ? [row] : []),
      send_message: () => ({ ...ack, status: "queued" }),
    });
    attach(emit);
    get("chat-input").value = "Mine";
    get("chat-send-btn").click();
    await settle();
    emit(stream, { kind: "gateway_disconnected" });
    assert.deepEqual(articles(get), [["Mine", "May not have been sent"]]);
    emit(attached, outcome(list()));
    await settle();
    const status = held ? "Waiting for its turn" : "May not have been sent";
    assert.deepEqual(articles(get), [["Mine", status]]);
  });
}

const theirs = (kind, data) => event(kind, { message_id: "other", ...data });
const send = (get, text) => {
  get("chat-input").value = text;
  get("chat-send-btn").click();
};

test("a queued message that has no reply to wait for says nothing and keeps its place", async (t) => {
  const { emit, get } = await openDesktop(t, {
    list_sessions: list,
    send_message: () => ({ ...ack, admission_id: null, status: "queued" }),
  });
  attach(emit);
  emit(stream, theirs("message_delta", { content: "Theirs", blocks: [] }));
  send(get, "Mine");
  await settle();
  emit(stream, completed({ message_id: "other", content: "Theirs" }));
  emit(stream, completed({ message_id: "later", content: "My reply" }));
  await settle();
  assert.deepEqual(articles(get), [["Theirs", ""], ["Mine", ""], ["My reply", ""]]);
});

test("a message goes below another program's reply that shows up whilst it is sent", async (t) => {
  let sending;
  const { emit, get } = await openDesktop(t, {
    list_sessions: list,
    send_message: () => (sending = Promise.withResolvers()).promise,
  });
  attach(emit);
  send(get, "Mine");
  emit(stream, theirs("message_start"));
  emit(stream, completed({ message_id: "other", content: "Theirs", status: "failed", error: "It broke" }));
  sending.resolve({ ...ack, status: "queued" });
  await settle();
  const before = [["Theirs", "Failed"], ["It broke", ""]];
  assert.deepEqual(articles(get), [...before, ["Mine", "Waiting for its turn"]]);
  assert.equal(get("chat-stop-btn").hidden || get("chat-stop-btn").disabled, false);
  emit(stream, completed({ content: "My reply" }));
  await settle();
  assert.deepEqual(articles(get), [...before, ["Mine", ""], ["My reply", ""]]);

  // Its own reply can start before the answer to sending, too.
  send(get, "Again");
  emit(stream, theirs("message_start", { message_id: "other2" }));
  emit(stream, completed({ message_id: "other2", content: "Theirs too" }));
  emit(stream, event("message_start", { message_id: "reply2" }));
  sending.resolve({ ...ack, submission_id: "sub2", admission_id: "reply2", status: "queued" });
  await settle();
  assert.deepEqual(articles(get).slice(-3), [["Theirs too", ""], ["Again", ""], ["", "Replying"]]);
});

test("a reply goes directly below its message, above a later one that was not sent", async (t) => {
  let sending;
  const { emit, get } = await openDesktop(t, {
    list_sessions: list,
    send_message: () => (sending = Promise.withResolvers()).promise,
  });
  attach(emit);
  emit(stream, theirs("message_delta", { content: "Theirs", blocks: [] }));
  send(get, "Mine");
  sending.resolve({ ...ack, status: "queued" });
  await settle();
  send(get, "Second");
  get("chat-input").value = "typing on";
  sending.reject("The gateway refused it");
  await settle();
  emit(stream, event("message_start"));
  const order = articles(get).map(([text]) => text);
  assert.deepEqual(order, ["Theirs", "Mine", "", "Second"]);
});

test("the focus stays on a waiting message's button when its reply starts", async (t) => {
  const { document, emit, get } = await openDesktop(t, {
    list_sessions: list,
    send_message: () => ({ ...ack, status: "queued" }),
  });
  attach(emit);
  emit(stream, theirs("message_delta", { content: "Theirs", blocks: [] }));
  send(get, "Mine");
  await settle();
  const button = () => get("chat-transcript").children[1].querySelector("button");
  button().focus();
  emit(stream, event("message_start"));
  assert.equal(articles(get)[1][1], "");
  assert.equal(document.activeElement, button());
});

test("a message that the gateway accepted is not offered for sending again", async (t) => {
  const { emit, get } = await openDesktop(t, {
    list_sessions: list,
    send_message: () => ({ ...ack, status: "queued" }),
  });
  attach(emit);
  emit(stream, theirs("message_delta", { content: "Theirs", blocks: [] }));
  send(get, "Mine");
  await settle();
  emit(stream, { kind: "gateway_disconnected" });
  get("new-chat-btn").click();
  assert.equal(get("unsent-messages").children.length, 0);
});
