import assert from "node:assert/strict";
import test from "node:test";
import { info, openDesktop, ready, settle } from "./shell.mjs";

test("preview leaves native commands inactive but supports local navigation", async (t) => {
  const { get, document, key, log } = await openDesktop(t, null);
  assert.equal(get("header-status").textContent, "Preview mode");
  assert.equal(get("runtime-banner").hidden, false);
  assert.match(get("runtime-banner").textContent, /inactive/);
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
  assert.deepEqual(log.slice(0, 3).map(([name]) => name), Array(3).fill("plugin:event|listen"));
  assert.deepEqual(calls("plugin:event|listen").map((args) => args.event), [
    "desktop://chat-stream", "desktop://gateway-status", "desktop://gateway-connected",
  ]);
  assert.deepEqual(log.at(-1), ["first_frame_ready", {}]);
  assert.equal(get("header-status").textContent, "Ready v1.2.3");
  assert.equal(get("gw-boundary").textContent, "Loopback only");
  assert.equal(get("gw-endpoint").textContent, "None configured");
  assert.equal(get("onboarding-banner").hidden, true);
  assert.equal(get("about-version").textContent, info.version);
  assert.equal(get("about-license").textContent, info.license);
  assert.equal(get("about-repo").textContent, info.repository);
});

test("command-only shells can load the page without event subscriptions", async (t) => {
  const { calls, get } = await openDesktop(t, {}, { events: false });
  assert.deepEqual(calls("plugin:event|listen"), []);
  assert.equal(get("header-status").textContent, "Ready v1.2.3");
  assert.deepEqual(calls("first_frame_ready"), [{}]);
});

test("IPC failure still signals readiness and exposes the error", async (t) => {
  const { get, calls } = await openDesktop(t, {
    gateway_status() { throw new Error("no status"); },
  });
  assert.equal(get("header-status").textContent, "IPC error");
  assert.ok(get("header-status").classList.contains("badge-error"));
  assert.equal(get("runtime-banner").hidden, false);
  assert.match(get("runtime-banner").textContent, /no status/);
  assert.deepEqual(calls("first_frame_ready"), [{}]);
});

test("an invalid saved theme falls back and changes cycle even on save failure", async (t) => {
  const { get, document, calls } = await openDesktop(t, {
    app_info: () => ({ ...info, theme: "unknown" }),
    set_theme({ theme }) {
      if (theme === "light") throw new Error("read only");
    },
  });
  const root = document.documentElement;
  assert.equal(root.dataset.theme, "system");
  for (const theme of ["light", "dark", "system"]) {
    get("theme-toggle").click();
    await settle();
    assert.equal(root.dataset.theme, theme);
  }
  assert.deepEqual(calls("set_theme"), [
    { theme: "light" }, { theme: "dark" }, { theme: "system" },
  ]);
  assert.match(get("sr-live").textContent, /Theme update failed: .*read only/);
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
  get("about-back-btn").click();
  assert.equal(get("view-workspace").hidden, false);
});

for (const [reason, copy] of [
  ["no_config", /No provider configuration/],
  ["no_key", /key is missing/],
  ["key_removed", /key was removed/],
  ["no_model", /default model/],
  ["unknown", /Complete provider setup/],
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
    assert.equal(get("view-about").hidden, false);
    key("Escape");
    assert.equal(get("view-workspace").hidden, false);
    assert.deepEqual(calls("dismiss_onboarding"), [{}]);
  });
}

test("failed dismissal hides the notice for this view and reports the failure", async (t) => {
  const { get, calls } = await openDesktop(t, {
    onboarding_status: () => ({ visible: true, reason: "no_key", blocking: true }),
    dismiss_onboarding() { throw new Error("busy"); },
  });
  get("onboarding-dismiss-btn").click();
  await settle();
  assert.equal(get("onboarding-banner").hidden, true);
  assert.match(get("sr-live").textContent, /Could not dismiss notice: .*busy/);
  get("onboarding-dismiss-btn").click();
  assert.deepEqual(calls("dismiss_onboarding"), [{}]);
});
