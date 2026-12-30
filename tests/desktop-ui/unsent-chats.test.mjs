// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// What was not sent comes back in the chat it was written for, also when that chat is new or gone.

import assert from "node:assert/strict";
import test from "node:test";
import { connected, history, outcome, settle, standby } from "./shell.mjs";
import {
  attached, below, chats, killed, leave, newProfile, NOTHING, notSent, openApp, saved, stream,
} from "./unsent.mjs";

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
