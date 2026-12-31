// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// What the person did not send comes back when the app opens again, and never goes by itself.

import assert from "node:assert/strict";
import test from "node:test";
import { history, outcome, session, settle, standby } from "./shell.mjs";
import {
  attached, below, chats, leave, newProfile, notSent, openApp, PAUSE, RETRY, save, saved, stream,
} from "./unsent.mjs";

test("the text in the message box comes back, and the last chat still opens", async (t) => {
  const profile = newProfile();
  const first = await openApp(t, profile);
  assert.deepEqual(first.saves(), [], "an empty box needs no save");
  for (const text of ["D", "Dr", "Draft"]) first.type(text);
  assert.deepEqual(first.saves().map(({ text }) => text), ["D"], "the first change is saved at once");
  await first.pause();
  assert.deepEqual(first.saves().map(({ text }) => text), ["D", "Draft"], "then one save in each pause");

  const { get, pause, saves, type } = await openApp(t, profile);
  assert.equal(get("chat-input").value, "Draft");
  assert.equal(get("workspace-heading").textContent, "current");
  await pause();
  assert.deepEqual(saves(), [], "what came back is in the file already");
  type("");
  await pause();
  assert.equal(profile.file, null);
});

test("a send names the first save that lists its message", async (t) => {
  const profile = newProfile();
  const [keep, states, going] = [save(profile), [], []];
  const { send } = await openApp(t, profile, {
    save_unsent(state) {
      states.push(state);
      return keep(state);
    },
    send_message(message) {
      going.push(message);
      leave(profile, message.messageId);
      return { session_id: "current", submission_id: "sub", admission_id: "r1", status: "started" };
    },
  });
  await send("One");
  const [{ messageId, unsentRevision }] = going;
  const first = states.find(({ messages }) => messages.some(({ id }) => id === messageId));
  assert.equal(first.revision, unsentRevision);
  assert.equal(first.text, "", "the message box is empty by then");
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
  assert.deepEqual(saved(profile), messages);
  assert.equal(profile.file.text, "");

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
  assert.equal(profile.file.text, "Three");
  assert.deepEqual(saved(profile), [{ sessionId: "other", text: "Five" }]);
});

test("a message on its way is no longer in the file, whatever the answer", async (t) => {
  const profile = newProfile();
  const files = [];
  let answer;
  const { end, get, open, pause, rows, send, type } = await openApp(t, profile, {
    send_message({ sessionId, messageId }) {
      const reply = answer(sessionId);
      if (reply.status !== "held") leave(profile, messageId);
      files.push(structuredClone(profile.file));
      return reply;
    },
  });
  const reply = (status) => (sessionId) => {
    if (status === "started") profile.replies = sessionId;
    return { session_id: sessionId, submission_id: "sub", admission_id: "r1", status };
  };
  type("One");
  assert.equal(profile.file.text, "One");
  answer = reply("started");
  await send("One");
  assert.deepEqual(files, [null]);

  answer = reply("held");
  await send("Two");
  assert.deepEqual(profile.file.messages.map(({ text }) => text), ["Two"], "kept without a pause");
  await send("Three");
  assert.deepEqual(profile.file.messages.map(({ text }) => text), ["Two", "Three"]);
  answer = reply("unconfirmed");
  await end("complete");
  assert.deepEqual(files.at(-1).messages.map(({ text }) => text), ["Three"]);
  await pause();
  assert.deepEqual(rows().at(-2).slice(0, 2), ["Two", "May not have been sent"]);
  assert.deepEqual(profile.file.messages.map(({ text }) => text), ["Three"]);
  await open("other");
  await pause();
  assert.match(get("unsent-messages").textContent, /may not have been sent.*Two/);
  assert.deepEqual(profile.file.messages.map(({ text }) => text), ["Three"], "Two may have arrived");
});

for (const [name, leave, where] of [
  ["whose box is empty", () => {}, (file) => file.text],
  ["with new text in the box", ({ type }) => type("Next"), (file) => file.messages[0].text],
  ["that is no longer on screen", ({ open }) => open("other"), (file) => file.messages[0].text],
]) {
  test(`a refused message in a chat ${name} is kept`, async (t) => {
    const sending = Promise.withResolvers();
    const profile = newProfile();
    const desktop = await openApp(t, profile, { send_message: () => sending.promise });
    await desktop.send("One");
    await leave(desktop);
    sending.reject("Refused");
    await settle();
    assert.equal(where(profile.file), "One");
  });
}

test("a message that the closed connection took is not offered again", async (t) => {
  const sending = Promise.withResolvers();
  const profile = newProfile();
  const { get, open, pause, send } = await openApp(t, profile, {
    send_message({ messageId }) {
      leave(profile, messageId);
      return sending.promise;
    },
  });
  await send("One");
  await open("other");
  sending.resolve({ session_id: "current", submission_id: "sub", admission_id: null, status: "unconfirmed" });
  await settle();
  await pause();
  assert.match(get("unsent-messages").textContent, /may not have been sent.*One/);
  assert.equal(profile.file, null);
});

test("a slow save holds back no message, and Stop still stops the next one", async (t) => {
  const profile = newProfile();
  const { end, get, saves, send, type } = await openApp(t, profile, {
    cancel_turn: ({ sessionId }) => ({ session_id: sessionId, cancelled: true }),
    save_unsent: () => new Promise(() => {}),
  });
  type("One");
  await send("One");
  assert.deepEqual(profile.sent, ["One"]);
  await send("Two");
  get("chat-stop-btn").click();
  await settle();
  await end("interrupted");
  assert.deepEqual(profile.sent, ["One"]);
  const revisions = saves().map(({ revision }) => revision);
  assert.deepEqual(revisions, revisions.map((_, at) => at + 1), "the app can tell the newest one");
});

test("a save that fails never stops the page, and it goes on trying", async (t) => {
  const profile = newProfile({ text: "", messages: [{ sessionId: "other", text: "Kept" }] });
  let full = true;
  const { get, pause, press, saves, send, type } = await openApp(t, profile, {
    save_unsent(unsent) {
      if (full) throw "The disk is full";
      save(profile)(unsent);
    },
  });
  type("Draft");
  await settle();
  for (const [time, tries] of [[PAUSE, 2], [PAUSE, 2], [RETRY, 3], [RETRY, 4]]) {
    await pause(time);
    assert.equal(saves().length, tries, "again after the pause, and then every 5 seconds");
  }
  assert.equal(profile.file.messages[0].text, "Kept", "a failed save leaves the earlier file");
  assert.equal(get("chat-error").hidden, true);
  full = false;
  await pause(RETRY);
  assert.equal(profile.file.text, "Draft", "nobody had to change the text");
  await pause(RETRY);
  assert.equal(saves().length, 5);
  full = true;
  type("Drafts");
  await settle();
  full = false;
  await pause();
  assert.equal(profile.file.text, "Drafts", "the next failure starts with the pause again");
  await send("One");
  assert.deepEqual(profile.sent, ["One"]);
  assert.equal(profile.file.text, "");
  press("Delete message", "unsent-messages");
  await pause();
  assert.equal(profile.file, null);
});

test("text that Edit takes back is never missing from the file", async (t) => {
  const profile = newProfile({ text: "", messages: [{ sessionId: "current", text: "One" }] });
  const { pause, press, saves } = await openApp(t, profile);
  await pause();
  press("Edit message", "chat-transcript");
  await settle();
  assert.deepEqual(saves().map(({ text }) => text), ["One"]);
});

test("Send waits for the last chat when the text in the box came back", async (t) => {
  const listing = Promise.withResolvers();
  const profile = newProfile({ text: "Draft", messages: [] });
  const { get } = await openApp(t, profile, { list_sessions: () => listing.promise });
  assert.equal(get("chat-send-btn").disabled, true);
  get("chat-form").requestSubmit();
  await settle();
  assert.deepEqual(profile.sent, []);
  listing.resolve(chats());
  await settle();
  assert.equal(get("workspace-heading").textContent, "current");
  assert.equal(get("chat-send-btn").disabled, false);
});

for (const [name, texts, chat] of [
  ["with more text after it", ["Draft and more"], "current"],
  ["once it is corrected", ["Daft"], "current"],
  ["until it is deleted", ["", "Another"], "New chat"],
]) {
  test(`text that came back is for the last chat ${name}`, async (t) => {
    const profile = newProfile({ text: "Draft", messages: [] });
    const { emit, get, type } = await openApp(t, profile, { gateway_status: () => standby });
    texts.forEach(type);
    emit(attached, outcome({ ...chats(), active_session: history("current") }));
    await settle();
    assert.equal(get("workspace-heading").textContent, chat);
    assert.equal(get("chat-input").value, texts.at(-1));
    assert.equal(get("chat-send-btn").disabled, false);
  });
}

test("a refused message moves to the new chat when the gateway lost its empty one", async (t) => {
  let gone = false;
  const profile = newProfile();
  const desktop = await openApp(t, profile, {
    load_session_history: ({ sessionId }) => {
      if (gone) throw "session_not_found";
      return history(sessionId);
    },
    send_message() {
      throw "Refused";
    },
  });
  const { emit, get, rows, send, type } = desktop;
  await send("One");
  type("Next");
  get("chat-input").value = "One";
  get("chat-form").requestSubmit();
  type("Next");
  await settle();
  assert.deepEqual(rows(), [notSent("One")]);
  gone = true;
  emit(stream, { kind: "gateway_disconnected" });
  emit(attached, outcome({ ...chats(), active_session: history("current") }));
  await settle();
  assert.equal(get("workspace-heading").textContent, "New chat");
  assert.deepEqual(rows(), [notSent("One")]);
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
    loading.resolve({
      revision: 0, text: "Draft", newChat: false, messages: [{ id: "a", sessionId: "current", text: "One" }],
    });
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

const closeRequest = "tauri://close-requested";

for (const last of ["Draft with the final edit", ""]) {
  test(`closing before the next save keeps ${last ? "the last edit" : "a deletion"} and the queue`, async (t) => {
    const profile = newProfile();
    const writing = Promise.withResolvers();
    const app = await openApp(t, profile, {
      async save_unsent(unsent) {
        if (unsent.text === last && unsent.messages.length) await writing.promise;
        save(profile)(unsent);
      },
      finish_close() {},
    });
    await app.send("One");
    await app.send("Two");
    await app.pause();
    app.type("Draft");
    app.type(last);
    assert.equal(profile.file.text, "Draft");
    app.emit(closeRequest, null);
    app.emit(closeRequest, null);
    await settle();
    assert.equal(app.saves().at(-1).text, last, "the close does not wait for the timer");
    assert.deepEqual(app.calls("finish_close"), [], "the window waits for the write");
    writing.resolve();
    await settle();
    assert.deepEqual(app.calls("finish_close"), [{}]);
    const next = await openApp(t, profile);
    assert.equal(next.get("chat-input").value, last);
    assert.deepEqual(saved(profile), [{ sessionId: "current", text: "Two" }]);
    assert.deepEqual(profile.sent, ["One"]);
  });
}

test("a close waits for a save already in progress and includes edits made during it", async (t) => {
  const writing = Promise.withResolvers();
  const profile = newProfile();
  const app = await openApp(t, profile, {
    async save_unsent(unsent) {
      await writing.promise;
      save(profile)(unsent);
    },
    finish_close() {},
  });
  app.type("One");
  app.emit(closeRequest, null);
  await settle();
  assert.deepEqual(app.calls("finish_close"), []);
  app.type("Two");
  writing.resolve();
  await settle();
  assert.equal(profile.file.text, "Two");
  assert.deepEqual(app.saves().map(({ text }) => text), ["One", "Two"]);
  assert.deepEqual(app.calls("finish_close"), [{}]);
});

test("a close with no changes does not write the file", async (t) => {
  const app = await openApp(t, newProfile(), { finish_close() {} });
  app.emit(closeRequest, null);
  await settle();
  assert.deepEqual(app.saves(), []);
  assert.deepEqual(app.calls("finish_close"), [{}]);
});

test("a failed save keeps the window open and the person can try again", async (t) => {
  const profile = newProfile();
  let full = true;
  const app = await openApp(t, profile, {
    save_unsent(unsent) {
      if (full) throw "The disk is full";
      save(profile)(unsent);
    },
    finish_close() {},
  });
  app.type("Mine");
  await settle();
  app.emit(closeRequest, null);
  await settle();
  assert.deepEqual(app.calls("finish_close"), []);
  assert.equal(app.get("close-dialog").open, true);
  assert.equal(app.document.activeElement, app.get("close-cancel-btn"));
  app.emit(closeRequest, null);
  await settle();
  assert.deepEqual(app.calls("finish_close"), []);
  app.get("close-cancel-btn").click();
  assert.equal(app.get("close-dialog").open, false);
  assert.equal(app.get("chat-input").value, "Mine");
  full = false;
  app.emit(closeRequest, null);
  await settle();
  assert.equal(profile.file.text, "Mine");
  assert.deepEqual(app.calls("finish_close"), [{}]);
});

test("closing waits for the file and never overwrites one the app cannot read", async (t) => {
  const loading = Promise.withResolvers();
  const profile = newProfile({ text: "Earlier", messages: [] });
  const app = await openApp(t, profile, {
    load_unsent: () => loading.promise, finish_close() {},
  });
  app.type("New");
  app.emit(closeRequest, null);
  await settle();
  assert.deepEqual(app.calls("finish_close"), []);
  loading.reject("Not available");
  await settle();
  assert.equal(app.get("close-dialog").open, true);
  assert.deepEqual(app.calls("finish_close"), []);
  app.get("close-discard-btn").click();
  await settle();
  assert.deepEqual(app.calls("finish_close"), [{}]);
  assert.deepEqual(app.saves(), []);
  assert.equal(profile.file.text, "Earlier");
});

test("the app can close after a failed read if there is nothing to save", async (t) => {
  const app = await openApp(t, newProfile(), {
    load_unsent() { throw "Not available"; },
    finish_close() {},
  });
  app.emit(closeRequest, null);
  await settle();
  assert.deepEqual(app.calls("finish_close"), [{}]);
  assert.deepEqual(app.saves(), []);
});

test("a native close error is visible and another close can succeed", async (t) => {
  let fail = true;
  const app = await openApp(t, newProfile(), {
    finish_close() { if (fail) throw "Not available"; },
  });
  app.emit(closeRequest, null);
  await settle();
  assert.equal(app.get("runtime-banner").hidden, false);
  assert.match(app.get("runtime-banner").textContent, /close/i);
  fail = false;
  app.emit(closeRequest, null);
  await settle();
  assert.equal(app.calls("finish_close").length, 2);
});

test("a message that waits, and the text when the window closes, are saved at once", async (t) => {
  const profile = newProfile();
  const { send, type, window } = await openApp(t, profile);
  await send("One");
  type("T");
  await send("Two");
  assert.deepEqual(saved(profile), [{ sessionId: "current", text: "Two" }]);
  assert.equal(profile.file.text, "");
  type("Draft");
  window.dispatchEvent(new window.Event("pagehide"));
  assert.equal(profile.file.text, "Draft");
});

test("an older save that fails late is not tried again", async (t) => {
  const profile = newProfile();
  const older = Promise.withResolvers();
  const { pause, saves, type } = await openApp(t, profile, {
    save_unsent: (unsent) => (unsent.text === "D" ? older.promise : save(profile)(unsent)),
  });
  type("D");
  type("Draft");
  await pause();
  older.reject("The disk is full");
  await settle();
  await pause(RETRY);
  assert.equal(saves().length, 2);
  assert.equal(profile.file.text, "Draft");
});

test("a page that loads again after the clock went back still saves", async (t) => {
  const profile = { ...newProfile(), newest: Date.now() + 1e9 };
  const { type } = await openApp(t, profile);
  type("Draft");
  assert.equal(profile.file.text, "Draft");
});
