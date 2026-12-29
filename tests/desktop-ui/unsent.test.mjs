// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// What the person did not send comes back when the app opens again, and never goes by itself.

import assert from "node:assert/strict";
import test from "node:test";
import { connected, history, openDesktop, outcome, session, settle, standby } from "./shell.mjs";

const stream = "desktop://chat-stream";
const attached = "desktop://gateway-connected";
const PAUSE = 300;
const chats = () => ({ sessions: [session("current"), session("other")], next_offset: null });
const NOTHING = { text: "", messages: [] };
const below = (name, text) => [`Your message to ${name} waited for its turn and was not sent.`, text];

// One profile: its file, and a gateway that runs one reply at a time.
function newProfile(file = null) {
  return { file, sent: [], replies: null };
}

const save = (profile) => (unsent) => {
  profile.file = unsent.text || unsent.messages.length > 0 ? structuredClone(unsent) : null;
};

// Opens the app on a profile. `pause` lets the time between 2 saves pass.
async function openApp(t, profile, commands = {}) {
  const timers = [];
  const desktop = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: chats,
    restore_session: () => history("current"),
    load_session_history: ({ sessionId }) => ({
      ...history(sessionId), running: profile.replies === sessionId,
    }),
    send_message({ sessionId, text }) {
      const ack = { session_id: sessionId ?? "current", submission_id: "sub", admission_id: null };
      if (profile.replies === sessionId) return { ...ack, status: "held" };
      profile.replies = sessionId;
      profile.sent.push(text);
      return { ...ack, admission_id: "r1", status: "started" };
    },
    load_unsent: () => structuredClone(profile.file ?? NOTHING),
    save_unsent: save(profile),
    ...commands,
  }, {
    before(window) {
      window.setTimeout = (run, delay) => timers.push([run, delay]);
    },
  });
  const { calls, document, emit, get, window } = desktop;
  const type = (text) => {
    get("chat-input").value = text;
    get("chat-input").dispatchEvent(new window.Event("input", { bubbles: true }));
  };
  return {
    ...desktop,
    type,
    saves: () => calls("save_unsent"),
    timers: () => timers.filter(([, delay]) => delay === PAUSE).length,
    async pause() {
      for (const [run] of timers.splice(0)) run();
      await settle();
    },
    async send(text) {
      type(text);
      get("chat-send-btn").click();
      await settle();
    },
    async open(id) {
      [...document.querySelectorAll(".session-item")].find((row) => row.textContent.includes(id)).click();
      await settle();
    },
    async end(status) {
      const chat = profile.replies;
      profile.replies = null;
      emit(stream, {
        kind: "message_complete", session_id: chat, message_id: "r1", seq: null, content: "Reply",
        blocks: [], status, reply_saved: true, error: null, warning: null,
      });
      await settle();
    },
    rows: () => [...get("chat-transcript").children].map((article) => [
      article.querySelector(".prose").textContent,
      ...[...article.querySelectorAll(".chat-message-head span, .action-row button")]
        .slice(1).map(({ textContent }) => textContent),
    ]),
    list: () => [...get("unsent-messages").children].map((box) =>
      [...box.querySelectorAll("p")].map(({ textContent }) => textContent)),
    press(label, root) {
      [...get(root).querySelectorAll("button")].find(({ textContent }) => textContent === label).click();
    },
  };
}

const notSent = (text) => [text, "Not sent", "Send message", "Edit message"];

test("the text in the message box comes back, and the last chat still opens", async (t) => {
  const profile = newProfile();
  const first = await openApp(t, profile);
  assert.deepEqual(first.saves(), [], "an empty box needs no save");
  for (const text of ["D", "Dr", "Draft"]) first.type(text);
  assert.equal(first.timers(), 1);
  assert.deepEqual(first.saves(), [], "typing does not wait for a save");
  await first.pause();
  assert.deepEqual(first.saves(), [{ text: "Draft", messages: [] }]);

  const { get, pause, saves, type } = await openApp(t, profile);
  assert.equal(get("chat-input").value, "Draft");
  assert.equal(get("workspace-heading").textContent, "current");
  await pause();
  assert.deepEqual(saves(), [], "what came back is in the file already");
  type("");
  await pause();
  assert.equal(profile.file, null);
});

test("the text comes back before a gateway that is slow to start", async (t) => {
  const profile = newProfile({
    text: "Draft", messages: [{ sessionId: "current", text: "One" }, { sessionId: "other", text: "Two" }],
  });
  const { emit, get, list, rows } = await openApp(t, profile, { gateway_status: () => standby });
  assert.equal(get("chat-input").value, "Draft");
  assert.deepEqual(list(), [below("an earlier chat", "One"), below("an earlier chat", "Two")]);
  emit(attached, outcome({ ...chats(), active_session: history("current") }));
  await settle();
  assert.equal(get("workspace-heading").textContent, "current");
  assert.deepEqual(rows(), [notSent("One")]);
  assert.deepEqual(list(), [below("\u2018other\u2019", "Two")]);
  // A shorter list of chats does not take the name away.
  emit(attached, outcome({ sessions: [session("current")], active_session: history("current") }));
  await settle();
  assert.deepEqual(list(), [below("\u2018other\u2019", "Two")]);
});

test("messages that never left the window come back in their own chats and wait for the person", async (t) => {
  const profile = newProfile();
  const first = await openApp(t, profile);
  await first.send("One");
  await first.send("Two");
  await first.send("Three");
  await first.end("interrupted");
  await first.open("other");
  await first.send("Four");
  await first.send("Five");
  await first.pause();
  const messages = [
    { sessionId: "current", text: "Two" },
    { sessionId: "current", text: "Three" },
    { sessionId: "other", text: "Five" },
  ];
  assert.deepEqual(profile.file, { text: "", messages });

  profile.replies = null;
  const next = await openApp(t, profile);
  const { end, get, list, open, pause, press, rows } = next;
  assert.deepEqual(rows(), [notSent("Two"), notSent("Three")]);
  assert.deepEqual(list(), [below("\u2018other\u2019", "Five")]);
  await open("other");
  assert.deepEqual(rows(), [notSent("Five")]);
  assert.deepEqual(list().map(([, text]) => text), ["Two", "Three"]);
  await pause();
  assert.deepEqual(profile.file.messages.map(({ text }) => text), ["Two", "Three", "Five"]);
  await open("current");
  assert.deepEqual(rows(), [notSent("Two"), notSent("Three")]);
  profile.replies = "current";
  await end("complete");
  assert.deepEqual(profile.sent, ["One", "Four"], "nothing goes by itself");

  press("Send message", "chat-transcript");
  await settle();
  assert.deepEqual(profile.sent, ["One", "Four", "Two"]);
  press("Edit message", "chat-transcript");
  assert.equal(get("chat-input").value, "Three");
  await pause();
  assert.deepEqual(profile.file, { text: "Three", messages: [{ sessionId: "other", text: "Five" }] });
});

test("a message on its way is no longer in the file, whatever the answer", async (t) => {
  const profile = newProfile();
  const files = [];
  let answer;
  const { end, get, pause, rows, send, type } = await openApp(t, profile, {
    send_message({ sessionId }) {
      files.push(structuredClone(profile.file));
      return answer(sessionId);
    },
  });
  const reply = (status) => (sessionId) => {
    if (status === "started") profile.replies = sessionId;
    return { session_id: sessionId, submission_id: "sub", admission_id: "r1", status };
  };
  type("One");
  await pause();
  assert.equal(profile.file.text, "One");
  answer = reply("started");
  await send("One");
  assert.deepEqual(files, [null]);

  answer = reply("held");
  await send("Two");
  await send("Three");
  await pause();
  assert.deepEqual(profile.file.messages.map(({ text }) => text), ["Two", "Three"]);
  answer = reply("unconfirmed");
  await end("complete");
  assert.deepEqual(files.at(-1).messages.map(({ text }) => text), ["Three"]);
  await pause();
  assert.deepEqual(rows().at(-2).slice(0, 2), ["Two", "May not have been sent"]);
  assert.deepEqual(profile.file.messages.map(({ text }) => text), ["Three"]);

  // A refused message never arrived, so it is the person's text again.
  answer = () => {
    throw "Refused";
  };
  get("new-chat-btn").click();
  await send("Four");
  assert.equal(files.at(-1).text, "");
  await pause();
  assert.equal(profile.file.text, "Four");
});

test("a message waits for the save that takes it out of the file", async (t) => {
  const profile = newProfile();
  const waits = [];
  const { calls, get, pause, type } = await openApp(t, profile, {
    async save_unsent(unsent) {
      await new Promise((resolve) => waits.push(resolve));
      save(profile)(unsent);
    },
  });
  type("One");
  await pause();
  get("chat-send-btn").click();
  await settle();
  assert.equal(waits.length, 1, "one save at a time");
  waits[0]();
  await settle();
  assert.equal(profile.file.text, "One");
  assert.deepEqual(calls("send_message"), []);
  waits[1]();
  await settle();
  assert.equal(profile.file, null);
  assert.deepEqual(profile.sent, ["One"]);
});

test("a save that fails never stops a message, and never leaves it in the file", async (t) => {
  const profile = newProfile({ text: "", messages: [{ sessionId: "other", text: "Kept" }] });
  let full = true;
  const { pause, press, saves, send, type } = await openApp(t, profile, {
    save_unsent(unsent) {
      if (full && (unsent.text || unsent.messages.length > 0)) throw "The disk is full";
      save(profile)(unsent);
    },
  });
  type("Draft");
  await pause();
  assert.equal(saves().length, 1);
  assert.equal(profile.file.messages[0].text, "Kept", "a failed save leaves the earlier file");
  type("Drafts");
  await pause();
  assert.equal(saves().length, 2, "the next change tries again");

  await send("One");
  assert.deepEqual(profile.sent, ["One"]);
  assert.equal(profile.file, null, "no file is better than one that offers a sent message");
  full = false;
  await pause();
  assert.equal(profile.file.messages[0].text, "Kept");
  press("Dismiss", "unsent-messages");
  await pause();
  assert.equal(profile.file, null);
});

test("a message goes even when no save works", async (t) => {
  const profile = newProfile();
  const { pause, send, type } = await openApp(t, profile, {
    save_unsent() {
      throw "The profile folder is read-only";
    },
  });
  type("One");
  await pause();
  await send("One");
  assert.deepEqual(profile.sent, ["One"]);
});

test("a file that the app cannot read stays as it is", async (t) => {
  const profile = newProfile({ text: "Earlier", messages: [] });
  const { get, pause, saves, send, type } = await openApp(t, profile, {
    load_unsent() {
      throw "Not available";
    },
  });
  assert.equal(get("chat-input").value, "");
  assert.equal(get("workspace-heading").textContent, "current");
  type("New");
  await pause();
  await send("One");
  assert.deepEqual(profile.sent, ["One"]);
  assert.deepEqual(saves(), []);
});

for (const [name, typed, expected] of [
  ["goes above what the person typed first", "Mine", "Draft\n\nMine"],
  ["is not doubled when the page still has it", "Draft", "Draft"],
]) {
  test(`text that comes back late ${name}`, async (t) => {
    const loading = Promise.withResolvers();
    const profile = newProfile();
    const desktop = await openApp(t, profile, {
      gateway_status: () => standby, load_unsent: () => loading.promise,
    });
    const { emit, get, list, pause, rows, saves, type } = desktop;
    type(typed);
    await pause();
    assert.deepEqual(saves(), [], "nothing replaces a file that is not read yet");
    loading.resolve({ text: "Draft", messages: [{ sessionId: "current", text: "One" }] });
    await settle();
    assert.equal(get("chat-input").value, expected);
    emit(attached, outcome({ ...chats(), active_session: history("current") }));
    await settle();
    // Text that the person wrote keeps the new chat. Text that only came back does not.
    const mine = typed === "Mine";
    assert.equal(get("workspace-heading").textContent, mine ? "New chat" : "current");
    assert.deepEqual(mine ? list() : rows(), mine ? [below("\u2018current\u2019", "One")] : [notSent("One")]);
    await pause();
    assert.equal(mine ? profile.file.text : saves().length, mine ? expected : 0);
  });
}

test("a message that comes back after its chat opened goes into that chat", async (t) => {
  const loading = Promise.withResolvers();
  const { list, rows } = await openApp(t, newProfile(), { load_unsent: () => loading.promise });
  loading.resolve({ text: "", messages: [{ sessionId: "current", text: "One" }] });
  await settle();
  assert.deepEqual(rows(), [notSent("One")]);
  assert.deepEqual(list(), []);
});

test("the text for a chat that no longer exists stays in the list until it is dismissed", async (t) => {
  const profile = newProfile({ text: "", messages: [{ sessionId: "gone", text: "One" }] });
  const { get, list, open, pause, press } = await openApp(t, profile, {
    load_session_history() {
      throw "session_not_found";
    },
  });
  assert.deepEqual(list(), [below("an earlier chat", "One")]);
  await open("other");
  assert.deepEqual(list(), [below("an earlier chat", "One")]);
  await pause();
  assert.equal(profile.file.messages[0].text, "One");
  press("Dismiss", "unsent-messages");
  assert.equal(get("unsent-messages").children.length, 0);
  await pause();
  assert.equal(profile.file, null);
});

test("a message that goes back to its chat never hands the focus to the message box", async (t) => {
  const profile = newProfile({ text: "Draft", messages: [{ sessionId: "current", text: "One" }] });
  const { document, emit, get, rows } = await openApp(t, profile, { gateway_status: () => standby });
  get("unsent-messages").querySelector("button").focus();
  emit(attached, outcome({ ...chats(), active_session: history("current") }));
  await settle();
  assert.deepEqual(rows(), [notSent("One")]);
  assert.equal(document.activeElement, get("main-content"));
});
