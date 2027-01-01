// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import { history, openDesktop, outcome, settings, settle } from "./shell.mjs";

const savedModel = (model, custom = false) => JSON.stringify({ model, custom });
const catalogue = [
  { slug: "local", source: "configured", models: ["swift:8b", "local:swift:8b", "swift:2b"] },
  { slug: "cloud", source: "configured", models: ["swift:8b", "nest/<i>large</i>"] },
  { slug: "private", source: "env", models: [] },
];
const sessionState = (model = null) => ({
  session_id: "work",
  override: { model, reasoning_effort: null },
  supported_efforts: ["low", "high"],
});

async function openPrefs(t, { before, change, scope = "first" } = {}) {
  const desktop = await openDesktop(t, {
    list_sessions: () => ({ sessions: [], next_offset: null }),
    send_message: () => ({ session_id: "work", submission_id: "sub", admission_id: "reply" }),
    session_settings: ({ sessionId }) => settings({
      providers: catalogue,
      provider: "local",
      model: "swift:2b",
      session: sessionId ? sessionState(null) : null,
      picker_scope: scope,
    }),
    update_session_settings: change ?? (({ value }) => ({ session: sessionState(value), error: null })),
  }, { before });
  desktop.emit("desktop://gateway-connected", outcome({ active_session: history("work") }));
  await settle();
  const dialog = desktop.get("model-picker");
  const show = () => desktop.get("find-model").click();
  const choices = () => Array.from(dialog.querySelectorAll(".model-choice"));
  return { ...desktop, dialog, show, choices };
}

test("a removed provider, another profile or an invalid saved ID falls back to Default", async (t) => {
  for (const [scope, value] of [["other", "local:swift:8b"], ["first", "gone:model"],
    ["first", "cloud:bad id"], ["first", "local:"], ["first", "local:removed"]]) {
    const before = ({ localStorage }) => localStorage.setItem("model-choice:first", savedModel(value));
    const { get, calls } = await openPrefs(t, { before, scope });
    get("new-chat-btn").click();
    await settle();
    assert.equal(get("chat-model").value, "");
    assert.deepEqual(calls("update_session_settings"), []);
  }
});

test("invalid choices and a removed provider cannot restore a custom ID", async (t) => {
  for (const data of ["{", savedModel("gone:mine", true), savedModel("cloud:removed", "true")]) {
    const before = ({ localStorage }) => localStorage.setItem("model-choice:first", data);
    const { get, calls } = await openPrefs(t, { before });
    get("new-chat-btn").click();
    await settle();
    assert.equal(get("chat-model").value, "");
    assert.deepEqual(calls("update_session_settings"), []);
  }
});

test("a refused choice never replaces the saved model or sends a draft to another route", async (t) => {
  const before = ({ localStorage }) => localStorage.setItem("model-choice:first", savedModel("cloud:swift:8b"));
  const change = () => ({ session: sessionState(), error: "model unavailable" });
  const { get, calls, show, choices, window } = await openPrefs(t, { before, change });
  show();
  choices()[1].click();
  await settle();
  assert.equal(window.localStorage.getItem("model-choice:first"), savedModel("cloud:swift:8b"));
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
  const before = ({ localStorage }) => localStorage.setItem("model-choice:first", savedModel("private:mine:4b", true));
  const { promise, resolve } = Promise.withResolvers();
  const { get, calls } = await openPrefs(t, { before, change: () => promise });
  get("new-chat-btn").click();
  await settle();
  assert.equal(get("chat-model").value, "private:mine:4b");
  get("chat-input").value = "first";
  get("chat-form").requestSubmit();
  get("chat-form").requestSubmit();
  get("chat-input").value = "first and second";
  resolve({ session: sessionState("private:mine:4b"), error: null });
  await settle();
  assert.deepEqual(calls("update_session_settings"), [
    { sessionId: null, setting: "model", value: "private:mine:4b" },
  ]);
  assert.equal(get("chat-input").value, "first and second");
  assert.deepEqual(calls("send_message"), []);
});

test("a star follows the same row navigation and Shift+Enter never submits it", async (t) => {
  const { get, show, choices, dialog, key, document, calls } = await openPrefs(t);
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
    const before = ({ localStorage }) => localStorage.setItem("model-choice:first", savedModel("cloud:swift:8b"));
    const change = ({ setting }) => ({
      session: sessionState(failed ? null : "cloud:swift:8b"),
      error: failed && setting === "model" ? "unavailable" : null,
    });
    const { get, calls, window } = await openPrefs(t, { before, change });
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

test("blocked device storage keeps the chat usable and reports an unsaved choice", async (t) => {
  const before = (window) => Object.defineProperty(window, "localStorage", {
    get() { throw new Error("storage disabled"); },
  });
  const { get, show, choices, calls } = await openPrefs(t, { before });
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
  const before = ({ localStorage }) => localStorage.setItem("model-choice:first", savedModel("cloud:swift:8b"));
  const change = () => ({ session: sessionState("local:swift:8b"), error: null });
  const { get, calls } = await openPrefs(t, { before, change });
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
