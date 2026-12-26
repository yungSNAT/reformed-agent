// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import assert from "node:assert/strict";
import test from "node:test";
import { history, message, openDesktop, outcome, session, settle } from "./shell.mjs";

const stream = "desktop://chat-stream";
const list = () => ({ sessions: [session("current")], next_offset: null });
const event = (kind, data = {}) => ({
  kind, session_id: "current", message_id: "reply", seq: null, ...data,
});
const delta = (text) => event("message_delta", { delta: text, blocks: [] });
const completed = event("message_complete", {
  content: "Done", blocks: [], status: "complete", reply_saved: true, error: null, warning: null,
});
const start = (id, data = {}) => event("tool_call", {
  tool_id: id, name: "read_file", context: `/tmp/${id}`, state: "running", result: "", ...data,
});
const finish = (id, data = {}) => start(id, { context: "", state: "done", result: `${id} read`, ...data });

async function open(t, commands = {}, messages = []) {
  const desktop = await openDesktop(t, { list_sessions: list, ...commands });
  desktop.emit("desktop://gateway-connected", outcome({
    ...list(), active_session: history("current", messages),
  }));
  await settle();
  const transcript = desktop.get("chat-transcript");
  return {
    ...desktop,
    transcript,
    send: (...events) => events.forEach((item) => desktop.emit(stream, item)),
    summary: () => transcript.querySelector(".tool-calls summary")?.textContent,
    rows: () => Array.from(transcript.querySelectorAll(".tool-calls li"), (row) =>
      Array.from(row.children, (line) => line.textContent)),
  };
}

// jsdom has no layout, so the test sets the sizes a browser would report.
function layOut(transcript, clientHeight, scrollHeight) {
  Object.defineProperty(transcript, "clientHeight", { configurable: true, value: clientHeight });
  Object.defineProperty(transcript, "scrollHeight", { configurable: true, value: scrollHeight });
}

test("a reply lists its calls closed and quiet, and each runs until its own finish", async (t) => {
  const { rows, send, summary, transcript } = await open(t);
  send(event("message_start"));
  assert.equal(summary(), undefined);
  send(start("a"), start("b", { name: "terminal" }));
  const details = transcript.querySelector(".role-assistant > .tool-calls");
  assert.equal(details.open, false);
  assert.equal(details.getAttribute("aria-live"), "off");
  assert.equal(summary(), "Tool calls: 2");
  assert.deepEqual(rows(), [["read_file: Running", "/tmp/a"], ["terminal: Running", "/tmp/b"]]);
  send(finish("b"));
  const finished = ["terminal: Done", "/tmp/b", "Result: b read"];
  assert.deepEqual(rows(), [["read_file: Running", "/tmp/a"], finished]);
  send(start("b"), finish("a"), completed);
  assert.deepEqual(rows(), [["read_file: Done", "/tmp/a", "Result: a read"], finished]);
});

test("a failed call is counted and shows its reason as text", async (t) => {
  const { rows, send, summary, transcript } = await open(t);
  const markup = "<img src=x onerror=alert(1)>";
  const result = `{"error":"${markup}"}`;
  send(
    start("a", { name: markup, context: markup }),
    start("b"),
    finish("a", { name: markup, state: "failed", result })
  );
  assert.equal(summary(), "Tool calls: 2, 1 failed");
  assert.deepEqual(rows()[0], [`${markup}: Failed`, markup, `Result: ${result}`]);
  assert.equal(transcript.querySelector("img"), null);
});

for (const [name, ending] of [
  ["the reply ends", completed],
  ["the gateway disconnects", { kind: "gateway_disconnected" }],
]) {
  test(`a call without a finish has no result once ${name}`, async (t) => {
    const { rows, send } = await open(t);
    send(start("a"), start("b"), finish("b"), ending);
    assert.deepEqual(rows(), [["read_file: No result", "/tmp/a"], ["read_file: Done", "/tmp/b", "Result: b read"]]);
  });
}

test("a finish without its start adds neither a reply nor a call", async (t) => {
  const { rows, send, summary, transcript } = await open(t);
  send(finish("late"));
  assert.equal(transcript.querySelector(".role-assistant"), null);
  send(delta("text"), finish("late"));
  assert.equal(summary(), undefined);
  send(start("a"), finish("late"));
  assert.deepEqual(rows(), [["read_file: Running", "/tmp/a"]]);
});

test("a reply lists only its first 100 calls and still finishes them", async (t) => {
  const { rows, send, summary } = await open(t);
  for (let i = 1; i <= 99; i++) send(start(`c${i}`));
  assert.equal(summary(), "Tool calls: 99");
  send(start("c100"), start("c101"), finish("c101"), finish("c100", { state: "failed" }));
  assert.equal(summary(), "Tool calls: first 100, 1 failed");
  assert.equal(rows().length, 100);
  assert.deepEqual(rows()[99], ["read_file: Failed", "/tmp/c100", "Result: c100 read"]);
});

test("calls that arrive before a new chat is admitted join its reply only", async (t) => {
  const pending = Promise.withResolvers();
  const { get, rows, send, transcript } = await open(t, { send_message: () => pending.promise });
  get("new-chat-btn").click();
  get("chat-input").value = "request";
  get("chat-send-btn").click();
  send(event("message_start"), start("a"), start("x", { session_id: "other" }), finish("a"));
  assert.equal(transcript.querySelector(".tool-calls"), null);
  pending.resolve({
    session_id: "current", submission_id: "sub", admission_id: "reply", status: "started",
  });
  await settle();
  assert.deepEqual(rows(), [["read_file: Done", "/tmp/a", "Result: a read"]]);
});

test("an open list stays open, focused and in place whilst the reply streams", async (t) => {
  const { document, send, transcript, window } = await open(t);
  send(start("a"), start("b", { message_id: "second" }));
  const [first, second] = transcript.querySelectorAll(".tool-calls");
  first.open = true;
  const summary = first.querySelector("summary");
  summary.focus();
  assert.equal(document.activeElement, summary);
  // Taking the list out of the page, even for a moment, would cancel a click on it.
  const removed = [];
  const observer = new window.MutationObserver((records) => {
    for (const { removedNodes } of records) removed.push(...removedNodes);
  });
  observer.observe(transcript, { childList: true, subtree: true });
  send(delta("more"), finish("a"));
  await settle();
  assert.ok(removed.length > 0);
  assert.equal(removed.some((node) => node.contains(summary)), false);
  assert.deepEqual(Array.from(transcript.querySelectorAll(".tool-calls")), [first, second]);
  assert.equal(first.open, true);
  assert.equal(second.open, false);
  assert.equal(document.activeElement, summary);
});

test("a piece of a reply changes only its own message, and a call only its own list", async (t) => {
  const { send, transcript, window } = await open(t, {}, [message("old", "old")]);
  send(start("a", { message_id: "first" }), finish("a", { message_id: "first" }));
  send({ ...completed, message_id: "first" }, start("b"), delta("one"));
  await settle();
  const touched = new Set();
  const observer = new window.MutationObserver((records) => {
    for (const { target } of records) touched.add(target.closest("article, div"));
  });
  observer.observe(transcript, {
    attributes: true, characterData: true, childList: true, subtree: true,
  });
  const reply = transcript.lastElementChild;
  send(delta("two"));
  await settle();
  assert.deepEqual(Array.from(touched), [reply]);
  touched.clear();
  send(finish("b"));
  await settle();
  assert.ok(touched.size > 0);
  assert.ok(Array.from(touched).every((el) => reply.contains(el)));
});

test("a call keeps its place in the page, and any selection in it, until it changes", async (t) => {
  const { send, transcript } = await open(t);
  send(start("a"), start("b"));
  const items = () => Array.from(transcript.querySelectorAll(".tool-calls li"));
  const [first, second] = items();
  send(delta("more"), finish("b"));
  assert.equal(items()[0], first);
  assert.notEqual(items()[1], second);
  assert.equal(items().length, 2);
});

test("the transcript follows new text only from its end", async (t) => {
  const pending = Promise.withResolvers();
  const { get, send, transcript } = await open(t, {
    load_session_history: () => history("current", [message("old", "old")]),
    send_message: () => pending.promise,
  }, [message("old", "old")]);
  layOut(transcript, 400, 1000);
  transcript.scrollTop = 576;
  send(delta("near the end"));
  assert.equal(transcript.scrollTop, 1000);
  transcript.scrollTop = 575;
  send(delta("reading back"), start("a"), finish("a"));
  assert.equal(transcript.scrollTop, 575);
  get("chat-input").value = "request";
  get("chat-send-btn").click();
  assert.equal(transcript.scrollTop, 1000, "sending goes to the end");
  transcript.scrollTop = 100;
  get("session-list").querySelector("button").click();
  await settle();
  assert.equal(transcript.scrollTop, 1000, "opening a chat goes to the end");
  assert.equal(transcript.children.length, 1, "the earlier messages are gone");
});

test("only the person's own scrolling stops the transcript from following a reply", async (t) => {
  const { document, resize, send, transcript, window } = await open(t, {}, [message("old", "old")]);
  // A browser never scrolls past the end.
  let top = 0;
  Object.defineProperty(transcript, "scrollTop", {
    get: () => top,
    set: (value) => {
      top = Math.min(value, transcript.scrollHeight - transcript.clientHeight);
    },
  });
  layOut(transcript, 400, 1000);
  transcript.scrollTop = 600;
  send(delta("one"));
  // A notice appears, so the messages get less room before the next piece.
  layOut(transcript, 340, 1000);
  send(delta("two"));
  assert.equal(top, 660, "the next piece goes to the end");
  layOut(transcript, 300, 1000);
  resize(transcript);
  assert.equal(top, 700, "a smaller transcript goes to the end by itself");

  transcript.scrollTop = 500;
  layOut(transcript, 250, 1000);
  resize(transcript);
  send(delta("three"));
  assert.equal(top, 500, "someone who scrolled up stays there");
  const show = (view) => document.querySelector(`.nav-btn[data-view="${view}"]`).click();
  show("gateway");
  layOut(transcript, 0, 0);
  transcript.scrollTop = 0;
  resize(transcript);
  send(completed);
  layOut(transcript, 250, 1100);
  show("workspace");
  resize(transcript);
  assert.equal(top, 500, "also over another view and a finished reply");

  transcript.scrollTop = 1100;
  send(delta("four"), start("a"));
  layOut(transcript, 250, 1200);
  send(delta("five"));
  assert.equal(top, 950, "someone back at the end follows again");
  // Opening the list of tool calls makes the messages longer.
  layOut(transcript, 250, 1500);
  transcript.querySelector(".tool-calls").dispatchEvent(new window.Event("toggle"));
  send(delta("six"));
  assert.equal(top, 950, "someone who opened the list of tool calls can read it");
});

test("the browser holds the words in view only for someone who scrolled up", async (t) => {
  const { send, transcript, window } = await open(t, {}, [message("old", "old")]);
  const scroll = (top) => {
    transcript.scrollTop = top;
    transcript.dispatchEvent(new window.Event("scroll"));
  };
  layOut(transcript, 400, 1000);
  send(delta("one"));
  assert.equal(transcript.style.overflowAnchor, "none", "a followed reply stays at its end");
  scroll(100);
  assert.equal(transcript.style.overflowAnchor, "auto", "before the next piece or resize");
  scroll(600);
  assert.equal(transcript.style.overflowAnchor, "none", "back at the end");
});

test("another view keeps the place in the transcript", async (t) => {
  const { document, emit, send, transcript } = await open(t, {}, [message("old", "old")]);
  const show = (view) => document.querySelector(`.nav-btn[data-view="${view}"]`).click();
  // A hidden view has no layout: every size and position reads as 0.
  const leave = () => {
    show("gateway");
    transcript.scrollTop = 0;
    layOut(transcript, 0, 0);
  };
  for (const [place, expected] of [[600, 1200], [300, 300]]) {
    layOut(transcript, 400, 1000);
    transcript.scrollTop = place;
    leave();
    send(delta("more"));
    layOut(transcript, 400, 1200);
    show("workspace");
    assert.equal(transcript.scrollTop, expected);
  }
  leave();
  emit("desktop://gateway-connected", outcome({
    ...list(), active_session: history("current", [message("new", "new")]),
  }));
  layOut(transcript, 400, 1200);
  show("workspace");
  assert.equal(transcript.scrollTop, 1200, "a chat opened from another view starts at its end");
});
