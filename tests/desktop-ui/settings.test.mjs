// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import assert from "node:assert/strict";
import test from "node:test";
import { connected, history, openDesktop, outcome, session, settings, settle } from "./shell.mjs";

const stream = "desktop://chat-stream";
const attached = "desktop://gateway-connected";
const catalogue = [
  { slug: "ollama", source: "configured", models: ["llama3:8b", "ollama:phi4"] },
  { slug: "openai", source: "env", models: [] },
];
const chat = (id, model = null, effort = null, levels = ["low", "high"]) => ({
  session_id: id,
  override: { model, reasoning_effort: effort },
  supported_efforts: levels,
});
const loaded = (session = null) =>
  settings({ providers: catalogue, provider: "openai", model: "gpt-5", session });
const applied = (session) => ({ session, error: null });
const options = (select) => Array.from(select.options, ({ value, textContent }) => [value, textContent]);

async function open(t, commands = {}, sessionId = "current") {
  const desktop = await openDesktop(t, {
    list_sessions: () => ({ sessions: [], next_offset: null }),
    session_settings: () => loaded(sessionId && chat(sessionId)),
    ...commands,
  });
  desktop.emit(attached, outcome({ active_session: sessionId && history(sessionId) }));
  await settle();
  const choose = (id, value) => {
    const select = desktop.get(id);
    select.value = value;
    assert.equal(select.value, value, "the list must offer the choice");
    select.dispatchEvent(new desktop.window.Event("change", { bubbles: true }));
  };
  return { ...desktop, choose, model: desktop.get("chat-model"), effort: desktop.get("chat-effort") };
}

test("a new chat offers every listed model with its provider and names the default", async (t) => {
  const { calls, effort, model } = await open(t, {}, null);
  assert.deepEqual(calls("session_settings"), [{ sessionId: null }]);
  assert.deepEqual(options(model), [
    ["", "Default (openai:gpt-5)"],
    ["ollama:llama3:8b", "ollama:llama3:8b"],
    ["ollama:phi4", "ollama:phi4"],
  ]);
  assert.deepEqual(options(effort).map(([, label]) => label), [
    "Automatic", "none", "minimal", "low", "medium", "high", "xhigh", "max",
  ]);
  assert.equal(model.value, "");
  assert.equal(effort.value, "");
  assert.equal(model.disabled, false);
  assert.equal(effort.disabled, false);
});

test("a window that opens on a connected gateway loads the settings", async (t) => {
  const { calls, get } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => ({ sessions: [], next_offset: null }),
  });
  assert.deepEqual(calls("session_settings"), [{ sessionId: null }]);
  assert.deepEqual(options(get("chat-model")), [["", "Default"]]);
  assert.equal(get("chat-model").disabled, false);
});

test("a chat shows its own unlisted choices and any markup in them as text", async (t) => {
  const markup = 'mylab:<img src="x">';
  const { effort, model } = await open(t, {
    session_settings: () => loaded(chat("current", markup, "max")),
  });
  assert.equal(model.value, markup);
  assert.equal(model.selectedOptions[0].textContent, markup);
  assert.equal(model.querySelector("img"), null);
  assert.deepEqual(options(effort).map(([value]) => value), ["", "low", "high", "max"]);
  assert.equal(effort.value, "max");
});

test("effort is off when the model reports no levels, unless one is set to clear", async (t) => {
  let effortSet = "high";
  const { effort, model, get, choose, calls } = await open(t, {
    session_settings: () => loaded(chat("current", null, effortSet, [])),
    update_session_settings() {
      effortSet = null;
      return applied(chat("current", null, null, []));
    },
  });
  assert.equal(effort.disabled, false);
  choose("chat-effort", "");
  await settle();
  assert.deepEqual(calls("update_session_settings"), [
    { sessionId: "current", setting: "reasoning_effort", value: null },
  ]);
  assert.deepEqual(options(effort), [["", "Automatic"]]);
  assert.equal(effort.disabled, true);
  assert.equal(model.disabled, false);
  assert.equal(get("chat-settings-error").hidden, true);
});

test("settings change during a reply and a streamed piece leaves the lists alone", async (t) => {
  const { emit, model, choose, calls, get } = await open(t, {
    update_session_settings: ({ value }) => applied(chat("current", value)),
  });
  const piece = () => emit(stream, {
    kind: "message_delta", session_id: "current", message_id: "reply", delta: "text", blocks: [],
  });
  piece();
  assert.equal(get("chat-stream-badge").textContent, "Replying");
  assert.equal(model.disabled, false);
  const first = model.options[0];
  piece();
  assert.equal(model.options[0], first);
  choose("chat-model", "ollama:llama3:8b");
  await settle();
  assert.deepEqual(calls("update_session_settings"), [
    { sessionId: "current", setting: "model", value: "ollama:llama3:8b" },
  ]);
  assert.equal(model.value, "ollama:llama3:8b");
  assert.equal(get("chat-stream-badge").textContent, "Replying");
});

test("a choice in a new chat makes the chat that the first message then uses", async (t) => {
  const saving = Promise.withResolvers();
  const { effort, model, choose, calls, get, key } = await open(t, {
    update_session_settings: () => saving.promise,
    send_message: () => ({ session_id: "made", submission_id: "sub", admission_id: "reply" }),
  }, null);
  get("chat-input").value = "hello";
  choose("chat-model", "ollama:llama3:8b");
  assert.equal(effort.disabled, true);
  assert.equal(get("chat-send-btn").disabled, true);
  key("Enter", { ctrlKey: true }, get("chat-input"));
  assert.equal(get("chat-input").value, "hello");
  assert.equal(calls("send_message").length, 0);
  saving.resolve(applied(chat("made", "ollama:llama3:8b")));
  await settle();
  assert.equal(get("chat-send-btn").disabled, false);
  get("chat-form").requestSubmit();
  await settle();
  assert.deepEqual(calls("send_message"), [{ sessionId: "made", text: "hello" }]);
  assert.equal(calls("session_settings").length, 1);
  assert.equal(model.value, "ollama:llama3:8b");
});

test("a new chat's settings wait for its first message, then load for that chat", async (t) => {
  const sending = Promise.withResolvers();
  const { effort, model, calls, get } = await open(t, {
    send_message: () => sending.promise,
    session_settings: ({ sessionId }) => loaded(sessionId && chat(sessionId)),
  }, null);
  get("chat-input").value = "hello";
  get("chat-form").requestSubmit();
  assert.equal(model.disabled, true);
  assert.equal(effort.disabled, true);
  sending.resolve({ session_id: "made", submission_id: "sub", admission_id: "reply" });
  await settle();
  assert.deepEqual(calls("session_settings"), [{ sessionId: null }, { sessionId: "made" }]);
  assert.deepEqual(options(effort).map(([value]) => value), ["", "low", "high"]);
  assert.equal(model.disabled, false);
});

test("a refused model keeps the held settings and explains the way out", async (t) => {
  const held = chat("current", null, "high");
  const { effort, model, choose, get } = await open(t, {
    session_settings: () => loaded(held),
    update_session_settings: () => ({ session: held, error: "<b>not in the registry</b>" }),
  });
  choose("chat-model", "ollama:phi4");
  await settle();
  const error = get("chat-settings-error");
  assert.equal(
    error.textContent,
    "Could not change this setting: <b>not in the registry</b>. " +
      "Set Effort to Automatic, then choose the model again."
  );
  assert.equal(error.hidden, false);
  assert.equal(model.value, "");
  assert.equal(effort.value, "high");
  choose("chat-effort", "low");
  await settle();
  assert.equal(error.textContent, "Could not change this setting: <b>not in the registry</b>.");
});

test("after a failed change the lists show what the gateway holds", async (t) => {
  let held = null;
  let broken = false;
  let loads = 0;
  const { calls, document, effort, model, choose, get } = await open(t, {
    session_settings() {
      // A browser drops the focus of a list once it is disabled; jsdom does not.
      if (++loads > 1) model.blur();
      if (broken) throw "no catalogue";
      return loaded(chat("current", held));
    },
    update_session_settings({ value }) {
      held = value;
      throw "Gateway request timed out";
    },
  });
  const error = get("chat-settings-error");
  model.focus();
  choose("chat-model", "ollama:phi4");
  await settle();
  assert.equal(error.textContent, "Could not change this setting: Gateway request timed out.");
  assert.equal(calls("session_settings").length, 2);
  assert.equal(model.value, "ollama:phi4");
  assert.equal(model.disabled, false);
  assert.equal(document.activeElement, model);
  assert.equal(get("chat-send-btn").disabled, false);

  broken = true;
  choose("chat-model", "");
  await settle();
  assert.equal(
    error.textContent,
    "Could not change this setting: Gateway request timed out. " +
      "Could not load the model settings: no catalogue. " +
      "Open the chat again or choose New chat to retry."
  );
  assert.equal(model.disabled, true);
  assert.equal(effort.disabled, true);
});

test("quick choices in one list save the first and the newest, in one new chat", async (t) => {
  const saves = [];
  const { calls, choose, document, effort, get, model } = await open(t, {
    update_session_settings() {
      saves.push(Promise.withResolvers());
      return saves.at(-1).promise;
    },
  }, null);
  model.focus();
  choose("chat-model", "ollama:llama3:8b");
  choose("chat-model", "");
  choose("chat-model", "ollama:phi4");
  assert.equal(saves.length, 1);
  assert.equal(model.disabled, false);
  assert.equal(effort.disabled, true);
  const [option] = model.options;
  saves[0].resolve(applied(chat("made", "ollama:llama3:8b")));
  await settle();
  assert.equal(model.value, "ollama:phi4");
  assert.equal(model.options[0], option, "the options must not change under the person");
  assert.equal(get("chat-send-btn").disabled, true);
  saves[1].resolve(applied(chat("made", "ollama:phi4")));
  await settle();
  assert.deepEqual(calls("update_session_settings"), [
    { sessionId: null, setting: "model", value: "ollama:llama3:8b" },
    { sessionId: "made", setting: "model", value: "ollama:phi4" },
  ]);
  assert.equal(model.value, "ollama:phi4");
  assert.equal(effort.disabled, false);
  assert.equal(get("chat-send-btn").disabled, false);
  assert.equal(document.activeElement, model);
});

test("the Effort list stays on during its own save and saves the newest choice", async (t) => {
  const saves = [];
  const { calls, choose, effort, model } = await open(t, {
    update_session_settings() {
      saves.push(Promise.withResolvers());
      return saves.at(-1).promise;
    },
  });
  choose("chat-effort", "low");
  assert.equal(effort.disabled, false);
  assert.equal(model.disabled, true);
  choose("chat-effort", "high");
  saves[0].resolve(applied(chat("current", null, "low")));
  await settle();
  saves[1].resolve(applied(chat("current", null, "high")));
  await settle();
  assert.deepEqual(calls("update_session_settings").map(({ value }) => value), ["low", "high"]);
  assert.equal(effort.value, "high");
  assert.equal(model.disabled, false);
});

for (const [name, slow] of [["list", "list_sessions"], ["history", "load_session_history"]]) {
  test(`a choice made whilst the saved chat's ${name} loads keeps its new chat`, async (t) => {
    const waiting = Promise.withResolvers();
    const saving = Promise.withResolvers();
    const answers = {
      list_sessions: { sessions: [session("old")], next_offset: null },
      load_session_history: history("old"),
    };
    const { calls, get, window } = await openDesktop(t, {
      gateway_status: () => connected,
      list_sessions: () => answers.list_sessions,
      load_session_history: () => answers.load_session_history,
      session_settings: () => loaded(),
      update_session_settings: () => saving.promise,
      send_message: () => ({ session_id: "made", submission_id: "sub", admission_id: "reply" }),
      [slow]: () => waiting.promise,
    });
    get("chat-model").value = "ollama:phi4";
    get("chat-model").dispatchEvent(new window.Event("change", { bubbles: true }));
    assert.equal(get("chat-stream-badge").textContent, "Connected");
    waiting.resolve(answers[slow]);
    await settle();
    saving.resolve(applied(chat("made", "ollama:phi4")));
    await settle();
    assert.equal(get("chat-model").value, "ollama:phi4");
    get("chat-input").value = "hello";
    get("chat-form").requestSubmit();
    await settle();
    assert.deepEqual(calls("send_message"), [{ sessionId: "made", text: "hello" }]);
  });
}

test("the lists wait until the gateway accepts a message, then work during the reply", async (t) => {
  const sending = Promise.withResolvers();
  const { effort, get, model } = await open(t, { send_message: () => sending.promise });
  get("chat-input").value = "hello";
  get("chat-form").requestSubmit();
  assert.equal(model.disabled, true);
  assert.equal(effort.disabled, true);
  sending.resolve({ session_id: "current", submission_id: "sub", admission_id: "reply" });
  await settle();
  assert.equal(get("chat-stream-badge").textContent, "Replying");
  assert.equal(model.disabled, false);
  assert.equal(effort.disabled, false);
});

test("the hint shows only to explain a list with no other model or a model with no levels", async (t) => {
  const other = "To use another model in this chat, name it under Model provider in Gateway.";
  let answer = loaded(chat("current"));
  const { get } = await open(t, { session_settings: () => answer });
  const shown = () => {
    const el = get("chat-settings-hint");
    assert.equal(el.hidden, el.textContent === "");
    return el.textContent;
  };
  const hint = async (next) => {
    answer = next;
    get("new-chat-btn").click();
    await settle();
    return shown();
  };
  assert.equal(shown(), "");
  assert.equal(await hint(settings()), other);
  assert.equal(
    await hint(loaded(chat("current", null, null, []))),
    "This model reports no effort levels."
  );
  // With no model at all, there is no model to report levels.
  assert.equal(await hint(settings({ session: chat("current", null, null, []) })), other);
  // Every chat has the same rule, so only a screen reader reads it out with each list.
  const note = get("chat-settings-note");
  assert.equal(note.textContent, "Changes apply from your next message.");
  assert.equal(note.className, "sr-only");
  for (const id of ["chat-model", "chat-effort"]) {
    assert.equal(
      get(id).getAttribute("aria-describedby"),
      "chat-settings-note chat-settings-hint chat-settings-error"
    );
  }
});

test("the lists name their defaults at once and drop the last chat's choices", async (t) => {
  const first = await openDesktop(t);
  assert.deepEqual(options(first.get("chat-model")), [["", "Default"]]);
  assert.deepEqual(options(first.get("chat-effort")), [["", "Automatic"]]);
  const { get, model } = await open(t, {
    session_settings: ({ sessionId }) =>
      sessionId ? loaded(chat("current", "ollama:phi4")) : new Promise(() => {}),
  });
  assert.equal(model.value, "ollama:phi4");
  assert.equal(model.title, "ollama:phi4");
  get("new-chat-btn").click();
  assert.deepEqual(options(model), [["", "Default"]]);
  assert.equal(model.title, "Default");
  assert.equal(model.disabled, true);
});

test("a load failure shows its reason and the next load clears it", async (t) => {
  let broken = true;
  const { effort, model, get } = await open(t, {
    session_settings() {
      if (broken) throw "no catalogue";
      return loaded();
    },
  });
  const error = get("chat-settings-error");
  assert.equal(
    error.textContent,
    "Could not load the model settings: no catalogue. " +
      "Open the chat again or choose New chat to retry."
  );
  assert.equal(error.hidden, false);
  assert.equal(model.disabled, true);
  assert.equal(effort.disabled, true);
  assert.equal(get("chat-send-btn").disabled, false);
  broken = false;
  get("new-chat-btn").click();
  await settle();
  assert.equal(error.hidden, true);
  assert.equal(model.disabled, false);
});

for (const fails of [false, true]) {
  test(`late answers ${fails ? "that fail " : ""}for another chat are dropped`, async (t) => {
    const load = Promise.withResolvers();
    const save = Promise.withResolvers();
    const answer = (pending, value) => fails ? pending.reject("late") : pending.resolve(value);
    const { emit, model, choose, get } = await open(t, {
      session_settings: ({ sessionId }) =>
        sessionId === "slow" ? load.promise : loaded(sessionId && chat(sessionId)),
      update_session_settings: () => save.promise,
    });
    choose("chat-model", "ollama:phi4");
    emit(attached, outcome({ active_session: history("slow") }));
    assert.equal(model.disabled, true);
    assert.equal(get("chat-send-btn").disabled, false);
    get("new-chat-btn").click();
    await settle();
    answer(save, applied(chat("current", "ollama:phi4")));
    answer(load, loaded(chat("slow", "ollama:llama3:8b")));
    await settle();
    assert.equal(model.value, "");
    assert.equal(model.disabled, false);
    assert.equal(get("chat-settings-error").hidden, true);
    assert.equal(get("workspace-heading").textContent, "New chat");
  });
}

test("a disconnect turns the lists off and a new chat then asks for nothing", async (t) => {
  const { emit, effort, model, get, calls } = await open(t);
  assert.equal(model.disabled, false);
  emit(stream, { kind: "gateway_disconnected" });
  assert.equal(model.disabled, true);
  assert.equal(effort.disabled, true);
  get("new-chat-btn").click();
  await settle();
  assert.equal(model.disabled, true);
  assert.equal(get("chat-settings-error").hidden, true);
  assert.equal(calls("session_settings").length, 1);
});
