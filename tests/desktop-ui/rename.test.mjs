// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import { connected, history, message, openDesktop, session, settle, standby } from "./shell.mjs";

const status = "desktop://gateway-status";
const chats = [session("1", "First"), { ...session("2", ""), preview: "Second words" }];
const names = (get) =>
  Array.from(get("session-list").querySelectorAll(".session-item-title"), (el) => el.textContent);

async function open(t, commands = {}) {
  const desktop = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => ({ sessions: structuredClone(chats), next_offset: null }),
    restore_session: () => history("1"),
    load_session_history: ({ sessionId }) => history(sessionId),
    ...commands,
  });
  const { document, get, window } = desktop;
  return {
    ...desktop,
    button: get("chat-rename-btn"),
    form: get("chat-rename-form"),
    input: get("chat-rename-input"),
    error: get("chat-rename-error"),
    row: (at) => document.querySelectorAll(".session-item")[at],
    async save(name) {
      get("chat-rename-input").value = name;
      get("chat-rename-form").dispatchEvent(
        new window.Event("submit", { bubbles: true, cancelable: true })
      );
      await settle();
    },
  };
}

test("a new name shows in the heading and the list, and the rows keep their places", async (t) => {
  const { button, calls, document, form, get, input, row, save } = await open(t, {
    chat_name: ({ title }) => title.replace(/\s+/g, " "),
  });
  assert.equal(form.hidden, true);
  button.click();
  assert.equal(form.hidden, false);
  assert.equal(button.hidden, true);
  assert.equal(document.activeElement, input);
  assert.equal(input.value, "First");
  await save("  BAS  notes ");
  assert.deepEqual(calls("chat_name"), [{ sessionId: "1", title: "BAS  notes" }]);
  assert.equal(get("workspace-heading").textContent, "BAS notes");
  assert.deepEqual(names(get), ["BAS notes", "Second words"]);
  assert.equal(form.hidden, true);
  assert.equal(document.activeElement, button);
  assert.equal(get("sr-live").textContent, "Chat renamed.");
  assert.equal(calls("list_sessions").length, 1);

  row(1).click();
  await settle();
  button.click();
  assert.equal(input.value, "", "the start of the first message is not a name");
});

test("cancel and Escape keep the old name", async (t) => {
  const { button, calls, document, form, get, input, key } = await open(t);
  for (const leave of [() => get("chat-rename-cancel-btn").click(), () => key("Escape", {}, input)]) {
    button.click();
    input.value = "Other";
    leave();
    assert.equal(form.hidden, true);
    assert.equal(document.activeElement, button);
  }
  button.click();
  assert.equal(input.value, "First");
  for (const typing of [{ isComposing: true }, { keyCode: 229 }]) {
    key("Escape", typing, input);
    assert.equal(form.hidden, false, "that key belongs to the input method");
  }
  assert.deepEqual(calls("chat_name"), []);
  assert.equal(get("workspace-heading").textContent, "First");
});

test("a name that is blank or refused stays in the form with the reason", async (t) => {
  const { button, calls, document, error, form, get, input, save } = await open(t, {
    chat_name() { throw "session not found"; },
  });
  button.click();
  await save("   ");
  assert.equal(error.textContent, "Type a name for this chat.");
  assert.equal(document.activeElement, input);
  assert.deepEqual(calls("chat_name"), []);
  await save("BAS notes");
  assert.equal(error.textContent, "Could not rename the chat: session not found.");
  assert.equal(error.hidden, false);
  assert.equal(form.hidden, false);
  assert.equal(input.value, "BAS notes");
  assert.equal(input.readOnly, false);
  assert.equal(get("workspace-heading").textContent, "First");
  get("chat-rename-cancel-btn").click();
  button.click();
  assert.equal(error.hidden, true);
});

test("a save that is under way cannot be cancelled or sent twice", async (t) => {
  const saving = Promise.withResolvers();
  const { button, calls, form, get, input, key, save } = await open(t, {
    chat_name: () => saving.promise,
  });
  button.click();
  await save("BAS notes");
  assert.equal(input.readOnly, true);
  assert.equal(get("chat-rename-hint").hidden, false, "it says that it is saving");
  await save("Twice");
  for (const leave of [() => get("chat-rename-cancel-btn").click(), () => key("Escape", {}, input)]) {
    get("sr-live").textContent = "";
    leave();
    assert.equal(form.hidden, false);
    assert.equal(get("sr-live").textContent, "Saving the name.");
  }
  saving.resolve("BAS notes");
  await settle();
  assert.equal(calls("chat_name").length, 1);
  assert.equal(form.hidden, true);
  assert.equal(get("workspace-heading").textContent, "BAS notes");
});

test("a late save changes its own chat, not the form of the next one", async (t) => {
  const saves = [];
  const { button, form, get, input, row, save } = await open(t, {
    chat_name: () => {
      saves.push(Promise.withResolvers());
      return saves.at(-1).promise;
    },
  });
  button.click();
  await save("BAS notes");
  row(1).click();
  await settle();
  assert.equal(form.hidden, true);
  button.click();
  assert.equal(input.readOnly, false);
  input.value = "Payroll";
  saves[0].resolve("BAS notes");
  await settle();
  assert.deepEqual(names(get), ["BAS notes", "Second words"]);
  assert.equal(get("workspace-heading").textContent, "Second words");
  assert.deepEqual([form.hidden, input.value], [false, "Payroll"]);

  await save("Payroll");
  row(0).click();
  await settle();
  saves[1].reject("no answer");
  await settle();
  assert.equal(get("chat-error").textContent, "Could not rename 'Second words': no answer.");
  assert.deepEqual([get("chat-error").hidden, form.hidden], [false, true]);
});

for (const [why, saved] of [
  ["The gateway did not answer in time.", true],
  ["The gateway did not answer in time.", false],
  ["The connection to the gateway closed.", false],
]) {
  test(`a save with no answer is not called a failure (${why} ${saved})`, async (t) => {
    const { button, error, form, get, input, save } = await open(t, {
      chat_name({ title }) {
        if (title) throw why;
        if (!saved) throw why;
        return "BAS notes";
      },
    });
    button.click();
    await save("BAS notes");
    assert.equal(error.textContent, `${why} The new name of the chat may have been saved.`);
    assert.deepEqual([form.hidden, input.readOnly, input.value], [false, false, "BAS notes"]);
    assert.equal(get("workspace-heading").textContent, saved ? "BAS notes" : "First");
  });
}

test("a late look at the old name does not replace a newer one", async (t) => {
  const looks = [];
  const { button, get, save } = await open(t, {
    chat_name({ title }) {
      if (title === "Payroll") throw "The gateway did not answer in time.";
      if (title) return title;
      looks.push(Promise.withResolvers());
      return looks.at(-1).promise;
    },
  });
  button.click();
  await save("Payroll");
  await save("BAS notes");
  assert.equal(get("workspace-heading").textContent, "BAS notes");
  looks[0].resolve("Payroll");
  await settle();
  assert.equal(get("workspace-heading").textContent, "BAS notes");
});

// An open chat that is older than the listed ones has a row that this window made.
const older = {
  list_sessions: ({ offset }) => ({
    sessions: Array.from({ length: 50 }, (_, at) => session(`chat-${offset + at}`)),
    next_offset: offset + 50,
  }),
  restore_session: () => history("old", [{ ...message("m", "First words"), role: "user" }]),
};

test("an older chat shows the name that it already has", async (t) => {
  const name = Promise.withResolvers();
  const { button, calls, get, input } = await open(t, { ...older, chat_name: () => name.promise });
  assert.equal(get("workspace-heading").textContent, "First words");
  assert.equal(button.hidden, true, "its name is not known yet");
  name.resolve("Smith BAS");
  await settle();
  assert.deepEqual(calls("chat_name"), [{ sessionId: "old" }]);
  assert.equal(get("workspace-heading").textContent, "Smith BAS");
  assert.equal(names(get).at(-1), "Smith BAS");
  button.click();
  assert.equal(input.value, "Smith BAS");
});

test("an older chat whose name does not load cannot be renamed over it", async (t) => {
  const { button, get } = await open(t, { ...older, chat_name() { throw "no answer"; } });
  assert.equal(get("workspace-heading").textContent, "First words");
  assert.equal(button.hidden, true);
});

test("a name that loads late does not replace the one in the list", async (t) => {
  const name = Promise.withResolvers();
  const { button, get } = await open(t, {
    ...older,
    list_sessions: ({ offset }) => offset
      ? { sessions: [session("old", "Payroll")], next_offset: null }
      : older.list_sessions({ offset }),
    chat_name: () => name.promise,
  });
  get("sessions-load-more-btn").click();
  await settle();
  assert.equal(button.hidden, false);
  name.resolve("Smith BAS");
  await settle();
  assert.equal(get("workspace-heading").textContent, "Payroll");
});

test("a list that was on its way does not bring the old name back", async (t) => {
  const late = Promise.withResolvers();
  let title = "First";
  let slow = false;
  const { button, calls, get, save } = await open(t, {
    list_sessions: () =>
      slow ? late.promise : { sessions: [session("1", title)], next_offset: null },
    chat_name: (args) => (title = args.title),
  });
  slow = true;
  get("sessions-refresh-btn").click();
  slow = false;
  button.click();
  await save("BAS notes");
  late.resolve({ sessions: [session("1", "First")], next_offset: null });
  await settle();
  assert.equal(calls("list_sessions").length, 3);
  assert.deepEqual(names(get), ["BAS notes"]);
});

test("only a listed chat on a connected gateway can be renamed", async (t) => {
  const { button, document, emit, form, get, input } = await open(t);
  button.click();
  get("new-chat-btn").click();
  assert.equal(form.hidden, true);
  assert.equal(button.hidden, true);
  assert.equal(document.activeElement, get("chat-input"));
  document.querySelector(".session-item").click();
  await settle();
  assert.equal(button.hidden, false);
  button.focus();
  emit(status, standby);
  await settle();
  assert.equal(button.hidden, true);
  assert.notEqual(document.activeElement, input);
});
