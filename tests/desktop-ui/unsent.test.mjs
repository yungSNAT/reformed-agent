// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// What the person did not send comes back when the app opens again, and never goes by itself.

import assert from "node:assert/strict";
import test from "node:test";
import { connected, history, openDesktop, outcome, session, settle, standby } from "./shell.mjs";

const stream = "desktop://chat-stream";
const attached = "desktop://gateway-connected";
const PAUSE = 300;
const RETRY = 5000;
const chats = () => ({ sessions: [session("current"), session("other")], next_offset: null });
const NOTHING = { text: "", newChat: false, messages: [] };
const below = (name, text) => [`Your message to ${name} was not sent.`, text];

// One profile: its file, what the app did with it, and a gateway that runs one reply at a time.
// `creating` ends when the gateway has made a new chat.
function newProfile(file = null) {
  const messages = file?.messages.map((message, at) => ({ id: `kept-${at}`, ...message }));
  return {
    file: file && { ...NOTHING, ...file, messages },
    newest: 0, gone: new Set(), sent: [], replies: null, creating: null,
  };
}

// What the person finds when the app is killed now and opens again.
const killed = (profile) => newProfile(structuredClone(profile.file));

function write(profile, { text, newChat, messages }) {
  const left = messages.filter(({ id }) => !profile.gone.has(id));
  profile.file = text || left.length > 0 ? structuredClone({ text, newChat, messages: left }) : null;
}

const save = (profile) => ({ revision, ...unsent }) => {
  assert.ok(Number.isInteger(revision), "the app reads a whole number");
  if (revision <= profile.newest) return;
  write(profile, unsent);
  profile.newest = revision;
};

// The app takes a message out of the file in the same step that sends it, and sends it once.
function leave(profile, id) {
  if (profile.gone.has(id)) throw "This message was already sent.";
  profile.gone.add(id);
  write(profile, profile.file ?? NOTHING);
}

const saved = ({ file }) => file.messages.map(({ sessionId, text }) => ({ sessionId, text }));

// Opens the app on a profile, or loads its page again. `pause` lets the time between 2 saves pass.
async function openApp(t, profile, commands = {}) {
  const timers = new Map();
  const desktop = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: chats,
    restore_session: () => history("current"),
    load_session_history: ({ sessionId }) => ({
      ...history(sessionId), running: profile.replies === sessionId,
    }),
    async send_message({ sessionId, text, messageId }) {
      if (sessionId === null) await profile.creating;
      const chat = sessionId ?? "made";
      const ack = { session_id: chat, submission_id: "sub", admission_id: null };
      if (profile.replies === chat) return { ...ack, status: "held" };
      if (profile.replies !== null) return { ...ack, status: "held_elsewhere" };
      leave(profile, messageId);
      profile.replies = chat;
      profile.sent.push(text);
      return { ...ack, admission_id: "r1", status: "started" };
    },
    load_unsent: () => ({ revision: profile.newest, ...structuredClone(profile.file ?? NOTHING) }),
    save_unsent: save(profile),
    ...commands,
  }, {
    before(window) {
      let last = 0;
      window.setTimeout = (run, delay) => {
        timers.set(++last, [run, delay]);
        return last;
      };
      window.clearTimeout = (id) => timers.delete(id);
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
    async pause(time = PAUSE) {
      for (const [id, [run, delay]] of [...timers]) {
        if (delay > time) continue;
        timers.delete(id);
        run();
      }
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

test("a message that comes back after its chat opened goes into that chat", async (t) => {
  const loading = Promise.withResolvers();
  const { list, rows } = await openApp(t, newProfile(), { load_unsent: () => loading.promise });
  loading.resolve({ revision: 0, ...NOTHING, messages: [{ id: "a", sessionId: "current", text: "One" }] });
  await settle();
  assert.deepEqual(rows(), [notSent("One")]);
  assert.deepEqual(list(), []);
});

test("the text for a chat that no longer exists stays in the list until it is deleted", async (t) => {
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
  press("Delete message", "unsent-messages");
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

test("the first message of a new chat is kept until the gateway has made its chat", async (t) => {
  const creating = Promise.withResolvers();
  const profile = { ...newProfile(), creating: creating.promise };
  const { get, pause, send, type } = await openApp(t, profile);
  get("new-chat-btn").click();
  await send("One");
  const one = [{ sessionId: null, text: "One" }];
  assert.deepEqual(saved(profile), one, "it is saved at once");
  type("Next");
  await pause();
  assert.deepEqual(saved(profile), one);

  const next = await openApp(t, killed(profile));
  assert.equal(next.get("workspace-heading").textContent, "New chat");
  assert.equal(next.get("chat-input").value, "Next");
  assert.deepEqual(next.rows(), [notSent("One")]);

  creating.resolve();
  await settle();
  assert.deepEqual(profile.sent, ["One"]);
  assert.deepEqual(saved(profile), [], "it has gone, so it is not offered again");
});

test("a first message behind another chat's reply is kept in the chat made for it", async (t) => {
  const profile = { ...newProfile(), replies: "other" };
  const { get, rows, send } = await openApp(t, profile);
  get("new-chat-btn").click();
  await send("One");
  assert.deepEqual(saved(profile), [{ sessionId: "made", text: "One" }]);
  assert.deepEqual(rows(), [["One", "Waiting for another chat\u2019s reply", "Edit message"]]);
  assert.deepEqual(profile.sent, []);

  const next = await openApp(t, killed(profile), { restore_session: () => history("made") });
  assert.deepEqual(next.rows(), [notSent("One")]);
  assert.deepEqual(profile.sent, [], "it waits for the person");
});

for (const [name, chat] of [["an open chat", "current"], ["a new chat", null]]) {
  for (const leaves of [false, true]) {
    const then = leaves ? " whilst another chat opens" : "";
    test(`a page that loads again cannot send a message in ${name} twice${then}`, async (t) => {
      const [going, answer] = [Promise.withResolvers(), Promise.withResolvers()];
      const profile = newProfile();
      const commands = {
        restore_session: () => chat && history(chat),
        async send_message({ text, messageId }) {
          await going.promise;
          if (profile.gone.has(messageId)) await answer.promise;
          leave(profile, messageId);
          profile.sent.push(text);
          return { session_id: chat ?? "made", submission_id: "sub", admission_id: "r1", status: "started" };
        },
      };
      const first = await openApp(t, profile, commands);
      await first.send("One");
      const { get, list, open, pause, press, rows } = await openApp(t, profile, commands);
      assert.deepEqual(rows(), [notSent("One")], "it did not go yet");
      press("Send message", "chat-transcript");
      going.resolve();
      await settle();
      if (leaves) await open("other");
      answer.resolve();
      await settle();
      assert.deepEqual(profile.sent, ["One"]);
      assert.deepEqual([rows(), list()], [[], []]);
      assert.equal(get("chat-input").value, "");
      if (!leaves) assert.equal(get("chat-error").textContent, "This message was already sent.");
      await pause();
      assert.equal(profile.file, null);
    });
  }
}

for (const [order, dropFirst] of [["before", true], ["after", false]]) {
  for (const next of ["", "Next"]) {
    const box = next ? "with new text in the box" : "with an empty box";
    test(`a first message that never left ${box} is kept when the page hears of the drop ${order} its answer`, async (t) => {
      const creating = Promise.withResolvers();
      const profile = { ...newProfile(), creating: creating.promise };
      const { emit, get, rows, send, type } = await openApp(t, profile);
      get("new-chat-btn").click();
      await send("One");
      type(next);
      if (dropFirst) emit(stream, { kind: "gateway_disconnected" });
      creating.reject("The connection to the gateway closed.");
      await settle();
      if (!dropFirst) emit(stream, { kind: "gateway_disconnected" });
      assert.deepEqual(rows(), next ? [notSent("One")] : []);
      assert.equal(get("chat-input").value, next || "One");
      assert.match(get("chat-error").textContent, /connection to the gateway closed/);
      assert.equal(profile.file.text, next || "One");
      assert.equal(profile.file.newChat, true);
      assert.deepEqual(saved(profile), next ? [{ sessionId: null, text: "One" }] : []);
    });
  }
}

test("a message whose chat is left after the drop says what its answer says", async (t) => {
  const creating = Promise.withResolvers();
  const profile = { ...newProfile(), creating: creating.promise };
  const { emit, get, list, open, send } = await openApp(t, profile, {
    restore_session: () => null,
  });
  await send("One");
  emit(stream, { kind: "gateway_disconnected" });
  await open("other");
  assert.equal(get("workspace-heading").textContent, "other");
  assert.deepEqual(list(), [], "nobody knows yet whether it left");
  assert.equal(profile.file.messages[0].text, "One");
  creating.reject("The connection to the gateway closed.");
  await settle();
  assert.deepEqual(list(), [
    ["Your message to a new chat was not sent. The connection to the gateway closed.", "One"],
  ]);
  assert.equal(profile.file.messages[0].text, "One");
});

test("text typed in a new chat comes back in a new chat, and goes there", async (t) => {
  const profile = newProfile();
  const first = await openApp(t, profile);
  first.get("new-chat-btn").click();
  first.type("Private");
  await first.pause();
  const { calls, get, pause, saves } = await openApp(t, killed(profile));
  assert.equal(get("workspace-heading").textContent, "New chat");
  assert.equal(get("chat-input").value, "Private");
  await pause();
  assert.deepEqual(saves(), [], "it is still text for a new chat");
  get("chat-send-btn").click();
  await settle();
  assert.deepEqual(calls("send_message"), [{ sessionId: null, text: "Private" }]);
});

test("a refused first message comes back in a new chat", async (t) => {
  const profile = newProfile();
  const first = await openApp(t, profile, {
    send_message() {
      throw "Refused";
    },
  });
  first.get("new-chat-btn").click();
  await first.send("One");
  const { get } = await openApp(t, killed(profile));
  assert.equal(get("workspace-heading").textContent, "New chat");
  assert.equal(get("chat-input").value, "One");
});

test("text for a new chat that comes back after a saved chat opened stays out of that chat", async (t) => {
  const loading = Promise.withResolvers();
  const { get, list } = await openApp(t, newProfile(), { load_unsent: () => loading.promise });
  loading.resolve({ revision: 0, ...NOTHING, text: "Private", newChat: true });
  await settle();
  assert.equal(get("workspace-heading").textContent, "current");
  assert.equal(get("chat-input").value, "");
  assert.deepEqual(list(), [below("a new chat", "Private")]);
});

test("text in a new chat counts as new, also when it holds the text that came back", async (t) => {
  const profile = newProfile({ text: "Draft", messages: [] });
  const { get, pause, type } = await openApp(t, profile);
  assert.equal(get("workspace-heading").textContent, "current");
  get("new-chat-btn").click();
  type("Draft 2");
  await pause();
  assert.equal(profile.file.newChat, true);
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

test("a message for a new chat can be sent again after New chat, which stays open", async (t) => {
  const profile = newProfile({ text: "", messages: [{ sessionId: null, text: "One" }] });
  const { document, get, list, press, rows } = await openApp(t, profile);
  assert.equal(get("workspace-heading").textContent, "current");
  assert.deepEqual(list(), [below("a new chat", "One")]);
  get("new-chat-btn").click();
  assert.deepEqual([list(), rows()], [[], [notSent("One")]]);
  assert.equal(document.activeElement, get("chat-input"));
  press("Send message", "chat-transcript");
  await settle();
  assert.deepEqual(profile.sent, ["One"]);

  const waiting = newProfile({ text: "", messages: [{ sessionId: null, text: "One" }] });
  const next = await openApp(t, waiting, { gateway_status: () => standby });
  next.get("new-chat-btn").click();
  next.emit(attached, outcome({ ...chats(), active_session: history("current") }));
  await settle();
  assert.equal(next.get("workspace-heading").textContent, "New chat");
  assert.deepEqual(next.rows(), [notSent("One")]);
});

const BACK = "What you had not sent is back. The app has not sent it.";
for (const [what, file, said] of [
  ["text", { text: "Draft", messages: [] }, BACK],
  ["messages", { text: "", messages: [{ sessionId: "other", text: "One" }, { sessionId: "gone", text: "Two" }] }, BACK],
  ["nothing", null, ""],
]) {
  test(`a screen reader hears once that ${what} came back`, async (t) => {
    const { get } = await openApp(t, newProfile(file), { gateway_status: () => standby });
    assert.equal(get("sr-live-unsent").textContent, said);
    assert.equal(get("unsent-messages").querySelector("[role=alert]"), null);
  });
}

test("Enter without a gateway says why the text that came back stays", async (t) => {
  const profile = newProfile({ text: "Draft", messages: [] });
  const { emit, get, key } = await openApp(t, profile, { gateway_status: () => standby });
  key("Enter", {}, get("chat-input"));
  assert.equal(get("chat-error").hidden, false);
  assert.equal(get("chat-error").textContent, "Not sent. The app is not connected to a gateway.");
  assert.equal(get("chat-input").value, "Draft");
  assert.deepEqual(profile.sent, []);
  emit(attached, outcome({ ...chats(), active_session: history("current") }));
  await settle();
  assert.equal(get("chat-error").hidden, true);
});
