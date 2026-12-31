// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import { info, openDesktop, ready, settle } from "./shell.mjs";

test("preview leaves native commands inactive but supports local navigation", async (t) => {
  const { get, document, key, log } = await openDesktop(t, null);
  assert.equal(get("header-status").textContent, "Preview mode");
  assert.equal(get("runtime-banner").hidden, false);
  assert.equal(
    get("runtime-banner").textContent,
    "This page works only in the Reformed Agent Desktop app. Open the app to use it."
  );
  get("theme-toggle").click();
  assert.equal(document.documentElement.dataset.theme, "light");
  const about = document.querySelector('[data-view="about"]');
  about.click();
  assert.equal(about.getAttribute("aria-current"), "page");
  assert.equal(get("view-workspace").hidden, true);
  assert.equal(get("view-about").hidden, false);
  assert.equal(document.activeElement, get("main-content"));
  key("Escape");
  assert.equal(get("view-workspace").hidden, false);
  assert.equal(about.hasAttribute("aria-current"), false);
  assert.deepEqual(log, []);
});

test("boot subscribes before reading native state and signals the first frame", async (t) => {
  const { get, log, calls } = await openDesktop(t);
  assert.deepEqual(log.slice(0, 4).map(([name]) => name), Array(4).fill("plugin:event|listen"));
  assert.deepEqual(calls("plugin:event|listen").map((args) => args.event), [
    "desktop://chat-stream", "desktop://gateway-status", "desktop://gateway-connected", "tauri://close-requested",
  ]);
  assert.deepEqual(calls("plugin:event|listen").at(-1).target, { kind: "Window", label: "main" });
  assert.deepEqual(log.at(-1), ["first_frame_ready", {}]);
  assert.equal(get("header-status").textContent, "Not connected");
  assert.equal(get("chat-send-btn").disabled, true);
  assert.equal(get("gw-boundary").textContent, "This computer only");
  assert.equal(get("gw-endpoint").textContent, "None set");
  assert.equal(get("onboarding-banner").hidden, true);
  assert.equal(get("about-version").textContent, info.version);
  assert.equal(get("about-license").textContent, info.license);
  assert.equal(get("about-repo").textContent, info.repository);
});

test("command-only shells can load the page without event subscriptions", async (t) => {
  const { calls, get } = await openDesktop(t, {}, { events: false });
  assert.deepEqual(calls("plugin:event|listen"), []);
  assert.equal(get("header-status").textContent, "Not connected");
  assert.deepEqual(calls("first_frame_ready"), [{}]);
});

test("a failed start still signals readiness and exposes the error", async (t) => {
  const { get, calls } = await openDesktop(t, {
    gateway_status() { throw new Error("no status"); },
  });
  assert.equal(get("header-status").textContent, "Could not start");
  assert.ok(get("header-status").classList.contains("badge-error"));
  assert.equal(get("gateway-notice").hidden, false);
  const reason = "The app could not finish starting. Error: no status.";
  assert.equal(get("gateway-reason").textContent, reason);
  assert.equal(
    get("sr-live").textContent,
    `${reason} To try again, close the app and open it again.`
  );
  assert.equal(get("runtime-banner").hidden, true);
  assert.deepEqual(calls("first_frame_ready"), [{}]);
});

test("each saved theme is used before the app answers, and the button saves the next one", async (t) => {
  for (const [saved, shown, next] of [
    ["system", "system", "light"],
    ["light", "light", "dark"],
    ["dark", "dark", "system"],
    ["unknown", "system", "light"],
    [null, "system", "light"],
  ]) {
    const { document, get, window } = await openDesktop(t, { app_info: () => new Promise(() => {}) }, {
      before: ({ localStorage }) => saved && localStorage.setItem("theme", saved),
    });
    assert.equal(document.documentElement.dataset.theme, shown);
    get("theme-toggle").click();
    assert.equal(document.documentElement.dataset.theme, next);
    const label = { system: "Match system", light: "Light", dark: "Dark" }[next];
    assert.equal(get("theme-toggle").textContent, `Colour theme: ${label}`);
    assert.equal(window.localStorage.getItem("theme"), next);
    assert.equal(get("theme-error").hidden, true);
  }
});

test("a theme that cannot be read or saved still applies and says so", async (t) => {
  let broken = true;
  const store = new Map();
  const refuse = (use) => (...args) => {
    if (broken) throw new Error("storage is off");
    return use(...args);
  };
  const { document, get } = await openDesktop(t, {}, {
    before: (window) => Object.defineProperty(window, "localStorage", {
      value: { getItem: refuse((key) => store.get(key)), setItem: refuse((...pair) => store.set(...pair)) },
    }),
  });
  const root = document.documentElement;
  assert.equal(get("header-status").textContent, "Not connected");
  assert.equal(root.dataset.theme, "system");
  get("theme-toggle").click();
  assert.equal(root.dataset.theme, "light");
  assert.equal(get("theme-error").hidden, false);
  assert.match(get("theme-error").textContent, /Could not save the colour theme/);
  broken = false;
  get("theme-toggle").click();
  assert.equal(root.dataset.theme, "dark");
  assert.equal(get("theme-error").hidden, true);
  assert.equal(store.get("theme"), "dark");
});

test("only unmodified keys on About reveal the motto", async (t) => {
  const { get, key, document } = await openDesktop(t);
  for (const letter of "semper") key(letter);
  document.querySelector('[data-view="about"]').click();
  for (const letter of "sempe") key(letter);
  key("r", { ctrlKey: true });
  key("r", { metaKey: true });
  key("r", { altKey: true });
  assert.equal(get("about-motto").hidden, true);
  key("R");
  assert.equal(get("about-motto").hidden, false);
  assert.equal(get("about-motto").textContent, info.motto);
  for (const letter of "rebelli") key(letter);
  key("o", { ctrlKey: true });
  assert.equal(get("about-motto").textContent, info.motto);
  key("O");
  assert.equal(get("about-motto").hidden, false);
  assert.equal(
    get("about-motto").textContent,
    "Rebellio contra tirannos est oboedientia Deo.",
  );
  get("about-back-btn").click();
  assert.equal(get("view-workspace").hidden, false);
});

test("typing rebellio on About reveals the motto from hidden", async (t) => {
  const { get, key, document } = await openDesktop(t);
  for (const letter of "rebellio") key(letter);
  document.querySelector('[data-view="about"]').click();
  assert.equal(get("about-motto").hidden, true);
  for (const letter of "rebellio") key(letter);
  assert.equal(get("about-motto").hidden, false);
  assert.equal(
    get("about-motto").textContent,
    "Rebellio contra tirannos est oboedientia Deo.",
  );
});

for (const [reason, copy] of [
  ["no_config", /^This profile has no model provider yet\. Set one up to start a chat\.$/],
  ["no_key", /^A model is set, but its provider has no key\. Add the key under Model provider in Gateway\.$/],
  ["cloud_blocked", /^This profile does not allow cloud providers, and its default model needs one\. Messages to that model are not sent\. Use Ollama on this computer/],
  ...["policy_unreadable", "config_unreadable"].map((reason) => [
    reason, /^The app cannot tell whether this profile allows cloud providers, .* No message is sent until you correct the file\. If this stays/,
  ]),
  ["key_removed", /^The key for your model provider was removed\. Add a key under Model provider in Gateway\.$/],
  ["no_model", /default model/],
  ["unknown", /^Finish setting up a model provider before you start a chat\.$/],
]) {
  test(`onboarding explains ${reason} without trapping navigation`, async (t) => {
    const { get, key, calls } = await openDesktop(t, {
      onboarding_status: () => ({ reason, visible: true, blocking: true }),
      dismiss_onboarding: () => ready,
    });
    assert.equal(get("onboarding-banner").hidden, false);
    assert.match(get("onboarding-reason").textContent, copy);
    get("onboarding-gateway-btn").click();
    assert.equal(get("view-gateway").hidden, false);
    get("onboarding-about-btn").click();
    key("Escape");
    await settle();
    assert.equal(get("onboarding-banner").hidden, true);
    assert.equal(get("sr-live").textContent, "Setup notice dismissed.");
    assert.equal(get("view-about").hidden, false);
    key("Escape");
    assert.equal(get("view-workspace").hidden, false);
    assert.deepEqual(calls("dismiss_onboarding"), [{}]);
  });
}

test("failed dismissal hides the notice for this view and reports the failure", async (t) => {
  const { get, calls, document } = await openDesktop(t, {
    onboarding_status: () => ({ visible: true, reason: "no_key", blocking: true }),
    dismiss_onboarding() { throw new Error("busy"); },
  });
  get("onboarding-dismiss-btn").focus();
  get("onboarding-dismiss-btn").click();
  await settle();
  assert.equal(get("onboarding-banner").hidden, true);
  // The button is gone, so the page has the focus.
  assert.equal(document.activeElement, get("main-content"));
  assert.match(get("sr-live").textContent, /^Could not dismiss the setup notice: .*busy/);
  get("onboarding-dismiss-btn").click();
  assert.deepEqual(calls("dismiss_onboarding"), [{}]);
});
