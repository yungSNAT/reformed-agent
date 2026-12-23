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

test("a background completion refreshes recovery without changing a new chat", async (t) => {
  let finished = false;
  const { emit, get } = await openDesktop(t, {
    recovery_notice: () => ({ lines: [finished ? "Finished" : "Waiting"], dismissible: finished }),
  });
  attach(emit);
  await settle();
  const notice = get("recovery-notice").querySelector("p");
  assert.equal(notice.textContent, "Waiting");
  get("new-chat-btn").click();
  get("chat-input").value = "new draft";
  finished = true;
  emit(stream, completed());
  await settle();
  assert.equal(notice.textContent, "Finished");
  assert.equal(get("recovery-dismiss-btn").hidden, false);
  assert.equal(get("chat-transcript").hidden, true);
  assert.equal(get("chat-input").value, "new draft");
});

test("a late recovery read cannot restore a dismissed notice", async (t) => {
  const delayed = Promise.withResolvers();
  let stale = false;
  const { calls, emit, get } = await openDesktop(t, {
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
  get("recovery-dismiss-btn").click();
  await settle();
  assert.equal(calls("dismiss_recovery").length, 1);
  assert.equal(get("recovery-notice").hidden, true);
  delayed.resolve({ lines: ["Done"], dismissible: true });
  await settle();
  assert.equal(get("recovery-notice").hidden, true);
});

test("only a modified Enter sends and repeated submissions wait for admission", async (t) => {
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
  assert.equal(key("Enter", {}, input), true);
  assert.equal(calls("send_message").length, 0);
  assert.equal(key("Enter", { ctrlKey: true }, input), false);
  assert.equal(get("chat-error").hidden, true);
  assert.equal(get("chat-send-btn").disabled, true);
  assert.equal(input.value, "");
  assert.equal(get("chat-transcript").querySelector(".role-user p").textContent, "send me");
  input.value = "next";
  assert.equal(key("Enter", { metaKey: true }, input), false);
  assert.deepEqual(calls("send_message"), [{ sessionId: null, text: "send me" }]);
  pending.resolve(ack);
  await settle();
  assert.equal(input.value, "next");
  assert.equal(get("chat-send-btn").disabled, false);
  assert.equal(get("chat-stop-btn").disabled, false);
  assert.equal(get("chat-stream-badge").textContent, "Streaming");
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
  get("chat-input").value = "request";
  get("chat-send-btn").click();
  emit(stream, null);
  emit(stream, { kind: "unknown" });
  emit(stream, completed({ session_id: "other", content: "wrong chat" }));
  emit(stream, completed({ session_id: "", content: "unknown chat" }));
  emit(stream, event("message_start"));
  emit(stream, event("message_delta", { delta: "partial", blocks: [] }));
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
  assert.equal(calls("list_sessions").length, 1);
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
  assert.equal(get("chat-stream-badge").textContent, "Streaming");
  emit(stream, completed());
  pending.resolve(ack);
  await settle();
  assert.equal(get("chat-stream-badge").textContent, "Connected");
  assert.equal(get("chat-stop-btn").disabled, true);
  assert.doesNotMatch(get("chat-transcript").textContent, /unrelated/);
});

test("deltas without a start accumulate and show a persistence warning on completion", async (t) => {
  const { get, emit } = await openDesktop(t, { list_sessions: list });
  attach(emit);
  for (const delta of ["first", " second"]) {
    emit(stream, event("message_delta", { delta, blocks: [] }));
  }
  assert.equal(get("chat-transcript").querySelector(".role-assistant p").textContent, "first second");
  const blocks = [{ kind: "paragraph", children: [{ kind: "code", text: "safe" }] }];
  emit(stream, completed({ blocks, reply_saved: false }));
  await settle();
  assert.equal(get("chat-transcript").querySelector("code").textContent, "safe");
  assert.match(get("chat-transcript").querySelector(".role-system").textContent, /not be saved/);
  assert.match(get("sr-live").textContent, /not be saved/);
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
    const failed = get("chat-transcript").querySelector(".role-user.status-failed");
    if (newText) assert.match(failed.textContent, /original/);
    else assert.equal(failed, null);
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
  assert.equal(get("workspace-heading").textContent, "Conversation");
  assert.equal(get("chat-transcript").hidden, true);
  assert.equal(get("chat-input").value, "keep this");
  assert.equal(get("chat-stop-btn").disabled, true);
});

test("requesting a stop names the active chat and surfaces cancellation errors", async (t) => {
  let stopped = false;
  const { emit, get, calls } = await openDesktop(t, {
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
  assert.equal(get("sr-live").textContent, "Requested turn stop.");
  get("chat-stop-btn").click();
  await settle();
  assert.equal(get("chat-error").hidden, false);
  assert.match(get("chat-error").textContent, /already stopping/);
  emit(stream, { kind: "gateway_disconnected", reason: "shutdown" });
  assert.equal(get("chat-stop-btn").disabled, true);
  assert.equal(get("gw-state").textContent, "disconnected");
  assert.equal(get("chat-stream-badge").textContent, "Idle");
  assert.match(get("sr-live").textContent, /shutdown/);
});
