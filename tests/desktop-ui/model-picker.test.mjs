// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import { newProfile, openApp } from "./unsent.mjs";
import { connected, history, openDesktop, outcome, settings, settle } from "./shell.mjs";

const keyName = "model-favourites:first";
const storedChoice = (model, custom = false) => JSON.stringify({ model, custom });
const providers = [
  { slug: "local", source: "configured", models: ["swift:8b", "local:swift:8b", "swift:2b"] },
  { slug: "cloud", source: "configured", models: ["swift:8b", "nest/<i>large</i>"] },
  { slug: "private", source: "env", models: [] },
];
const held = (model = null) => ({
  session_id: "work",
  override: { model, reasoning_effort: null },
  supported_efforts: ["low", "high"],
});

async function open(t, { catalogue = providers, model = null, before, change, scope = "first", ...extra } = {}) {
  const desktop = await openDesktop(t, {
    list_sessions: () => ({ sessions: [], next_offset: null }),
    send_message: () => ({ session_id: "work", submission_id: "sub", admission_id: "reply" }),
    session_settings: ({ sessionId }) => settings({
      providers: catalogue, provider: "local", model: "swift:2b", session: sessionId ? held(model) : null,
      picker_scope: scope,
    }),
    update_session_settings: change ?? (({ value }) => ({ session: held(value), error: null })),
    ...extra,
  }, { before });
  const { get, emit, window } = desktop;
  emit("desktop://gateway-connected", outcome({ active_session: history("work") }));
  await settle();
  const launch = get("find-model");
  const dialog = get("model-picker");
  const field = get("model-filter");
  const choices = () => Array.from(dialog.querySelectorAll(".model-choice"));
  const values = () => choices().map((button) => button.value);
  const show = () => {
    launch.focus();
    launch.click();
    assert.ok(dialog.open);
    assert.equal(desktop.document.activeElement, field);
  };
  const search = (query) => {
    field.value = query;
    field.dispatchEvent(new window.Event("input", { bubbles: true }));
  };
  return { ...desktop, launch, dialog, field, show, search, choices, values };
}

test("find a model by provider and tag, then use it without sending the draft", async (t) => {
  const { show, search, values, get, document, key, field, dialog, calls, launch } = await open(t);
  get("chat-input").value = "Keep this draft";
  show();
  assert.deepEqual(values(), ["", "local:swift:8b", "local:swift:2b", "cloud:swift:8b", "cloud:nest/<i>large</i>"]);
  assert.equal(dialog.querySelector("i"), null);
  search("  8B  swift ");
  assert.deepEqual(values(), ["local:swift:8b", "cloud:swift:8b"]);
  search("cloud 8b");
  assert.deepEqual(values(), ["cloud:swift:8b"]);
  key("Enter", { isComposing: true }, field);
  assert.equal(dialog.open, true);
  assert.equal(key("Enter", {}, field), false);
  await settle();
  assert.equal(dialog.open, false);
  assert.equal(document.activeElement, launch);
  assert.deepEqual(calls("update_session_settings"), [
    { sessionId: "work", setting: "model", value: "cloud:swift:8b" },
  ]);
  assert.equal(get("chat-model").value, "cloud:swift:8b");
  assert.equal(get("chat-input").value, "Keep this draft");
  assert.deepEqual(calls("send_message"), []);
});

test("filtering a scrolled list brings the Enter target back into view", async (t) => {
  const { get, show, search, values, key, field, calls } = await open(t);
  show();
  const results = get("model-results");
  results.scrollTop = 480;
  search("swift");
  assert.equal(results.scrollTop, 0);
  assert.equal(values()[0], "local:swift:8b");
  results.scrollTop = 240;
  search("swift 8b");
  assert.equal(results.scrollTop, 0);
  key("Enter", {}, field);
  await settle();
  assert.deepEqual(calls("update_session_settings"), [
    { sessionId: "work", setting: "model", value: "local:swift:8b" },
  ]);
  assert.deepEqual(calls("send_message"), []);
});

test("reopening a scrolled picker shows the Enter target", async (t) => {
  const { dialog, get, show, values } = await open(t);
  const results = get("model-results");
  // A hidden dialog has no layout box and ignores scroll requests.
  let offset = 0;
  Object.defineProperty(results, "scrollTop", {
    get: () => offset,
    set(value) { if (dialog.open) offset = value; },
  });
  show();
  results.scrollTop = 480;
  get("model-cancel").click();
  show();
  assert.equal(results.scrollTop, 0);
  assert.equal(values()[0], "");
});

test("a search keeps unchanged choices and refreshes the same count of different matches", async (t) => {
  const { get, show, search, choices, values, field, key } = await open(t);
  show();
  search("sw");
  const first = choices()[0];
  const results = get("model-results");
  results.scrollTop = 240;
  search("swift");
  assert.equal(results.scrollTop, 0);
  assert.equal(choices()[0], first);
  search("local");
  assert.deepEqual(values(), ["local:swift:8b", "local:swift:2b"]);
  search("cloud");
  assert.deepEqual(values(), ["cloud:swift:8b", "cloud:nest/<i>large</i>"]);
  key("Enter", { shiftKey: true }, field);
  assert.equal(choices()[0].nextElementSibling.getAttribute("aria-pressed"), "true");
});

test("starring moves only the qualified model and never changes the chat", async (t) => {
  const { get, calls, key, window, dialog, show, search, field, values, choices } = await open(t);
  show();
  search("cloud swift");
  key("Enter", { shiftKey: true }, field);
  assert.equal(dialog.open, true);
  assert.deepEqual(calls("update_session_settings"), []);
  search("");
  assert.equal(values()[0], "cloud:swift:8b");
  assert.equal(get("chat-model").value, "");
  assert.equal(get("chat-model").options[1].value, "cloud:swift:8b");
  const stored = window.localStorage.getItem(keyName);
  assert.deepEqual(JSON.parse(stored), ["cloud:swift:8b"]);
  choices()[0].dispatchEvent(new window.MouseEvent("click", { shiftKey: true, bubbles: true }));
  assert.equal(dialog.querySelector("[aria-pressed=true]"), null);
  assert.equal(values()[0], "");
  assert.deepEqual(calls("update_session_settings"), []);
  const before = ({ localStorage }) => localStorage.setItem(keyName, stored);
  const other = await open(t, { before, scope: "second" });
  other.show();
  assert.equal(other.values()[0], "");
  assert.equal(other.dialog.querySelector("[aria-pressed=true]"), null);
  const next = await open(t, { before });
  next.show();
  assert.equal(next.values()[0], "cloud:swift:8b");
  next.search("swift");
  assert.deepEqual(next.values(), ["local:swift:8b", "local:swift:2b", "cloud:swift:8b"]);
  const offline = await open(t, { before, catalogue: [providers[0]] });
  offline.show();
  assert.ok(offline.values().every((value) => !value.startsWith("cloud:")));
  assert.equal(offline.window.localStorage.getItem(keyName), stored);
});

test("arrows, cancellation and no matches leave the current override untouched", async (t) => {
  const { key, search, field, choices, calls, dialog, show, get, document, launch } = await open(t, {
    model: "cloud:swift:8b",
  });
  show();
  assert.equal(dialog.querySelector("[aria-current=true]").value, "cloud:swift:8b");
  key("ArrowDown", {}, field);
  assert.equal(document.activeElement, choices()[0]);
  key("ArrowDown", {}, document.activeElement);
  assert.equal(document.activeElement, choices()[1]);
  key("ArrowUp", {}, document.activeElement);
  key("ArrowUp", {}, document.activeElement);
  assert.equal(document.activeElement, field);
  search("absent");
  assert.equal(choices().length, 0);
  assert.match(get("model-count").textContent, /no model/i);
  key("Enter", {}, field);
  assert.ok(dialog.open);
  get("model-cancel").click();
  assert.equal(document.activeElement, launch);
  show();
  assert.equal(field.value, "");
  assert.deepEqual(calls("update_session_settings"), []);
  choices()[0].click();
  await settle();
  assert.deepEqual(calls("update_session_settings"), [
    { sessionId: "work", setting: "model", value: null },
  ]);
});

test("a typed ID stays selected even when its provider lists other models", async (t) => {
  const { get, show, calls } = await open(t);
  show();
  get("model-provider").value = "cloud";
  get("model-id").value = "personal:13b";
  get("use-model-id").click();
  await settle();
  assert.equal(get("chat-model").value, "cloud:personal:13b");
  get("new-chat-btn").click();
  await settle();
  assert.equal(get("chat-model").value, "cloud:personal:13b");
  get("chat-input").value = "use the typed ID";
  get("chat-form").requestSubmit();
  await settle();
  assert.deepEqual(calls("update_session_settings"), [
    { sessionId: "work", setting: "model", value: "cloud:personal:13b" },
    { sessionId: null, setting: "model", value: "cloud:personal:13b" },
  ]);
  assert.equal(calls("send_message").length, 1);
});

test("a provider without a catalogue accepts an explicit model, preserving its tag", async (t) => {
  const { show, get, calls, window, dialog } = await open(t, { catalogue: [providers[2]] });
  show();
  assert.match(get("chat-settings-hint").textContent, /Find to enter a model ID/);
  const provider = get("model-provider");
  provider.value = "private";
  provider.dispatchEvent(new window.Event("change", { bubbles: true }));
  const custom = get("model-id");
  custom.value = " swift:4b ";
  custom.dispatchEvent(new window.Event("input", { bubbles: true }));
  get("use-model-id").click();
  await settle();
  assert.deepEqual(calls("update_session_settings"), [
    { sessionId: "work", setting: "model", value: "private:swift:4b" },
  ]);
  assert.equal(dialog.open, false);
  assert.equal(get("chat-model").value, "private:swift:4b");
});

test("suggestions are labelled and a starred custom ID follows its provider", async (t) => {
  const before = ({ localStorage }) =>
    localStorage.setItem(keyName, JSON.stringify(["private:mine:8b", null, 5, "bad", "gone:other"]));
  const { show, values, dialog, get, choices, calls, search, key, field } = await open(t, {
    catalogue: [{ ...providers[2], suggestions: ["new", "older"] }], before,
  });
  show();
  assert.equal(get("model-custom").open, false);
  assert.ok(get("chat-settings-hint").hidden);
  assert.deepEqual(values(), ["private:mine:8b", "", "private:new", "private:older"]);
  assert.deepEqual(Array.from(dialog.querySelectorAll("h3"), (h) => h.textContent),
    ["Favourites", "private suggestions"]);
  search("private new");
  key("Enter", { repeat: true }, field);
  assert.ok(dialog.open);
  choices()[0].click();
  await settle();
  assert.equal(get("chat-model").value, "private:new");
  assert.equal(calls("update_session_settings").length, 1);
});

test("bad stored data and a failed favourite write cannot change the model", async (t) => {
  const { show, dialog, calls, get } = await open(t, {
    model: "cloud:swift:8b",
    before({ localStorage, Storage }) {
      localStorage.setItem(keyName, "{");
      Storage.prototype.setItem = () => { throw new Error("full"); };
    },
  });
  show();
  assert.equal(get("model-provider").value, "cloud");
  dialog.querySelector("[aria-pressed=false]").click();
  assert.equal(get("model-storage-error").hidden, false);
  assert.match(get("model-storage-error").textContent, /could not save/i);
  assert.equal(get("chat-model").value, "cloud:swift:8b");
  assert.ok(dialog.open);
  assert.deepEqual(calls("update_session_settings"), []);
});

test("a disconnected picker cannot change settings, even with a stale click", async (t) => {
  const { emit, show, dialog, choices, get, calls, launch, window } = await open(t);
  show();
  get("model-id").value = "ready";
  const stale = choices()[1];
  emit("desktop://gateway-status", { ...connected, state: "stopped", detail: "It ended" });
  assert.ok(launch.disabled);
  assert.equal(dialog.open, false);
  stale.click();
  get("model-by-id").dispatchEvent(new window.Event("submit", { cancelable: true }));
  assert.deepEqual(calls("update_session_settings"), []);
});

test("empty lists and a missing profile never write a device-wide preference", async (t) => {
  const { show, get, dialog, key, field, search, calls, window, values } = await open(t, {
    catalogue: [], model: "former:mine", scope: null,
  });
  show();
  assert.ok(get("model-custom").hidden);
  assert.deepEqual(values(), ["", "former:mine"]);
  assert.equal(dialog.querySelector("[aria-pressed]"), null);
  search("former");
  key("Enter", { shiftKey: true }, field);
  assert.equal(window.localStorage.length, 0);
  assert.deepEqual(calls("update_session_settings"), []);
});

test("choosing a model keeps focus and blocks a second picker until the save settles", async (t) => {
  const { promise, resolve } = Promise.withResolvers();
  const { show, launch, dialog, choices, document, calls, get } = await open(t, { change: () => promise });
  show();
  choices()[1].click();
  assert.equal(document.activeElement, launch);
  assert.equal(launch.getAttribute("aria-disabled"), "true");
  launch.click();
  assert.equal(dialog.open, false);
  assert.equal(calls("update_session_settings").length, 1);
  resolve({ session: held("local:swift:8b"), error: null });
  await settle();
  assert.equal(launch.getAttribute("aria-disabled"), "false");
  assert.equal(get("chat-model").value, "local:swift:8b");
  assert.equal(document.activeElement, launch);
});

test("the last model applies on first send, without starting an empty chat or changing a saved one", async (t) => {
  const first = await open(t);
  first.show();
  first.search("cloud 8b");
  first.choices()[0].click();
  await settle();
  const saved = first.window.localStorage.getItem("model-choice:first");
  assert.equal(saved, storedChoice("cloud:swift:8b"));
  const before = ({ localStorage }) => localStorage.setItem("model-choice:first", saved);
  const { get, calls, show, choices, window } = await open(t, { before, model: "local:swift:2b" });
  assert.equal(get("chat-model").value, "local:swift:2b");
  get("new-chat-btn").click();
  await settle();
  assert.equal(get("chat-model").value, "cloud:swift:8b");
  assert.deepEqual(calls("update_session_settings"), []);
  get("chat-input").value = "send on cloud";
  get("chat-form").requestSubmit();
  await settle();
  assert.deepEqual(calls("update_session_settings"), [
    { sessionId: null, setting: "model", value: "cloud:swift:8b" },
  ]);
  assert.equal(calls("send_message").length, 1);
  assert.equal(calls("send_message")[0].sessionId, "work");
  assert.equal(calls("send_message")[0].text, "send on cloud");
  show();
  choices().find(({ value }) => !value).click();
  await settle();
  assert.equal(window.localStorage.getItem("model-choice:first"), null);
  get("new-chat-btn").click();
  await settle();
  assert.equal(get("chat-model").value, "");
});

test("a removed provider, another profile or an invalid saved ID falls back to Default", async (t) => {
  for (const [scope, value] of [["other", "local:swift:8b"], ["first", "gone:model"],
    ["first", "cloud:bad id"], ["first", "local:"], ["first", "local:removed"]]) {
    const before = ({ localStorage }) => localStorage.setItem("model-choice:first", storedChoice(value));
    const { get, calls } = await open(t, { before, scope });
    get("new-chat-btn").click();
    await settle();
    assert.equal(get("chat-model").value, "");
    assert.deepEqual(calls("update_session_settings"), []);
  }
});

test("invalid choices and a removed provider cannot restore a custom ID", async (t) => {
  for (const data of ["{", storedChoice("gone:mine", true), storedChoice("cloud:removed", "true")]) {
    const before = ({ localStorage }) => localStorage.setItem("model-choice:first", data);
    const { get, calls } = await open(t, { before });
    get("new-chat-btn").click();
    await settle();
    assert.equal(get("chat-model").value, "");
    assert.deepEqual(calls("update_session_settings"), []);
  }
});

test("a refused choice never replaces the saved model or sends a draft to another route", async (t) => {
  const before = ({ localStorage }) => localStorage.setItem("model-choice:first", storedChoice("cloud:swift:8b"));
  const change = () => ({ session: held(), error: "model unavailable" });
  const { get, calls, show, choices, window } = await open(t, { before, change });
  show();
  choices()[1].click();
  await settle();
  assert.equal(window.localStorage.getItem("model-choice:first"), storedChoice("cloud:swift:8b"));
  get("new-chat-btn").click();
  await settle();
  get("chat-input").value = "keep this";
  get("chat-form").requestSubmit();
  await settle();
  assert.equal(get("chat-input").value, "keep this");
  assert.equal(calls("update_session_settings").length, 2);
  assert.match(get("chat-settings-error").textContent, /model unavailable/);
  assert.deepEqual(calls("send_message"), []);
});

test("edits made whilst restoring the model keep the draft in the box", async (t) => {
  const before = ({ localStorage }) => localStorage.setItem("model-choice:first", storedChoice("private:mine:4b", true));
  const { promise, resolve } = Promise.withResolvers();
  const { get, calls } = await open(t, { before, change: () => promise });
  get("new-chat-btn").click();
  await settle();
  assert.equal(get("chat-model").value, "private:mine:4b");
  get("chat-input").value = "first";
  get("chat-form").requestSubmit();
  get("chat-form").requestSubmit();
  get("chat-input").value = "first and second";
  resolve({ session: held("private:mine:4b"), error: null });
  await settle();
  assert.deepEqual(calls("update_session_settings"), [
    { sessionId: null, setting: "model", value: "private:mine:4b" },
  ]);
  assert.equal(get("chat-input").value, "first and second");
  assert.deepEqual(calls("send_message"), []);
});

test("a star follows the same row navigation and Shift+Enter never submits it", async (t) => {
  const { get, show, choices, dialog, key, document, calls } = await open(t);
  show();
  dialog.querySelector("h3").click();
  const star = dialog.querySelector("[aria-pressed=false]");
  star.focus();
  key("ArrowDown", {}, star);
  assert.equal(document.activeElement, choices()[2]);
  assert.equal(key("Enter", {}, choices()[2]), true);
  key("Enter", { shiftKey: true }, choices()[2]);
  assert.equal(dialog.querySelector("[aria-pressed=true]").value, "local:swift:2b");
  assert.ok(dialog.open);
  get("model-provider").value = "private";
  for (const bad of ["  ", "a b", "private:", ":tag"]) {
    const field = get("model-id");
    field.value = bad;
    field.dispatchEvent(new field.ownerDocument.defaultView.Event("input"));
    assert.equal(key("ArrowUp", {}, field), true);
    get("use-model-id").click();
    assert.equal(field.validity.valid, false, bad);
    assert.ok(dialog.open);
  }
  assert.deepEqual(calls("update_session_settings"), []);
});

test("effort follows the saved model, including when restoring it fails", async (t) => {
  for (const failed of [false, true]) {
    const before = ({ localStorage }) => localStorage.setItem("model-choice:first", storedChoice("cloud:swift:8b"));
    const change = ({ setting }) => ({
      session: held(failed ? null : "cloud:swift:8b"),
      error: failed && setting === "model" ? "unavailable" : null,
    });
    const { get, calls, window } = await open(t, { before, change });
    get("new-chat-btn").click();
    assert.equal(get("chat-send-btn").disabled, true);
    await settle();
    const effort = get("chat-effort");
    effort.value = "high";
    effort.dispatchEvent(new window.Event("change", { bubbles: true }));
    await settle();
    const expected = [{ sessionId: null, setting: "model", value: "cloud:swift:8b" }];
    if (!failed) expected.push({ sessionId: "work", setting: "reasoning_effort", value: "high" });
    assert.deepEqual(calls("update_session_settings"), expected);
    assert.equal(get("chat-settings-error").hidden, !failed);
  }
});

test("choosing the active model updates the device without a redundant gateway call", async (t) => {
  const { show, search, choices, calls, window } = await open(t, { model: "local:swift:2b" });
  show();
  search("local 2b");
  choices()[0].click();
  assert.equal(window.localStorage.getItem("model-choice:first"), storedChoice("local:swift:2b"));
  assert.deepEqual(calls("update_session_settings"), []);
});

test("blocked device storage keeps the chat usable and reports an unsaved choice", async (t) => {
  const before = (window) => Object.defineProperty(window, "localStorage", {
    get() { throw new Error("storage disabled"); },
  });
  const { get, show, choices, calls } = await open(t, { before });
  get("new-chat-btn").click();
  await settle();
  assert.equal(get("chat-model").value, "");
  assert.equal(get("chat-send-btn").disabled, false);
  show();
  choices()[1].click();
  await settle();
  assert.equal(calls("update_session_settings").length, 1);
  assert.equal(get("chat-model").value, "local:swift:8b");
  assert.match(get("chat-settings-error").textContent, /could not save/);
});

test("a different model in the save response cannot receive the draft", async (t) => {
  const before = ({ localStorage }) => localStorage.setItem("model-choice:first", storedChoice("cloud:swift:8b"));
  const change = () => ({ session: held("local:swift:8b"), error: null });
  const { get, calls } = await open(t, { before, change });
  get("new-chat-btn").click();
  await settle();
  get("chat-input").value = "Only for the intended model";
  get("chat-form").requestSubmit();
  await settle();
  assert.deepEqual(calls("send_message"), []);
  assert.equal(get("chat-input").value, "Only for the intended model");
  assert.match(get("chat-settings-error").textContent, /did not select/);
  assert.equal(get("chat-model").value, "cloud:swift:8b");
  get("chat-form").requestSubmit();
  await settle();
  assert.deepEqual(calls("send_message"), []);
  assert.equal(get("chat-input").value, "Only for the intended model");
  assert.equal(calls("update_session_settings").length, 2);
});

for (const action of ["send", "refuse", "edit"]) {
  test(`retry after restoring the last model: ${action}`, async (t) => {
    const profile = newProfile({ text: "", messages: [{ sessionId: null, text: "Retry me" }] });
    const change = Promise.withResolvers();
    const { get, press, calls, window } = await openApp(t, profile, {
      session_settings: ({ sessionId }) => settings({
        picker_scope: "first", providers, session: sessionId ? held() : null,
      }),
      update_session_settings: () => change.promise,
    });
    window.localStorage.setItem("model-choice:first", storedChoice("local:swift:8b"));
    get("new-chat-btn").click();
    press("Send message", "chat-transcript");
    assert.deepEqual(calls("send_message"), []);
    await settle();
    press("Send message", "chat-transcript");
    assert.deepEqual(calls("update_session_settings"), [
      { sessionId: null, setting: "model", value: "local:swift:8b" },
    ]);
    assert.deepEqual(calls("send_message"), []);
    if (action === "edit") press("Edit message", "chat-transcript");
    change.resolve(action === "refuse"
      ? { session: held(), error: "Unavailable" }
      : { session: held("local:swift:8b"), error: null });
    await settle();
    assert.deepEqual(profile.sent, action === "send" ? ["Retry me"] : []);
    if (action === "edit") assert.equal(get("chat-input").value, "Retry me");
    if (action === "refuse") assert.match(get("chat-transcript").textContent, /Retry me/);
  });
}

test("connecting manually to another gateway URL ignores local profile preferences", async (t) => {
  const { get, window } = await open(t, {
    connect_gateway: ({ url }) => outcome({
      status: { ...connected, endpoint: url },
    }),
  });
  window.localStorage.setItem("model-choice:first", storedChoice("local:swift:8b"));
  window.localStorage.setItem("model-favourites:first", JSON.stringify(["local:swift:8b"]));
  get("gateway-url-input").value = "ws://127.0.0.1:19999/api/ws";
  get("gateway-connect-btn").click();
  await settle();
  get("new-chat-btn").click();
  await settle();
  assert.equal(get("chat-model").value, "");
  get("find-model").click();
  assert.equal(get("model-results").querySelector("button[aria-pressed]"), null);
});
