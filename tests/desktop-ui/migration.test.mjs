// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import { connected, openDesktop, outcome, session, settle } from "./shell.mjs";

const plan = (overrides = {}) => ({
  from: "/home/me/.hermes", to: "/home/me/.reformed-agent", failed: false, plan_id: "p1",
  lines: ["skills/: to copy, 2 files", "auth.json: not migrated"], ...overrides,
});
const copied = { failed: false, lines: ["skills/: copied, 2 files"] };

async function open(t, commands = {}) {
  const desktop = await openDesktop(t, {
    plan_migration: () => plan(), apply_migration: () => copied,
    list_sessions: () => ({ sessions: [session("a", "Budgets")], next_offset: null }), ...commands,
  });
  const { document, emit, get, window } = desktop;
  emit("desktop://gateway-connected", outcome());
  await settle();
  document.querySelector('[data-view="gateway"]').click();
  const [apply, check, from, lines, result] =
    ["apply-btn", "check-btn", "from", "lines", "result"].map((id) => get(`migration-${id}`));
  const look = async (folder = "") => {
    from.value = folder;
    check.focus();
    get("migration-form").requestSubmit();
    await settle();
  };
  const edit = () => from.dispatchEvent(new window.Event("input", { bubbles: true }));
  return { ...desktop, apply, check, edit, from, lines, look, result };
}

test("the plan is shown before anything is copied, and Copy now runs that plan once", async (t) => {
  const { apply, calls, document, look, lines, result } = await open(t);
  assert.deepEqual([apply.hidden, lines.hidden, result.hidden], [true, true, true]);
  await look("  /old/home ");
  assert.deepEqual(calls("plan_migration"), [{ from: "/old/home" }]);
  assert.deepEqual(calls("apply_migration"), []);
  assert.equal(result.textContent, "Nothing has been copied yet. Read the list, then choose Copy now.");
  assert.equal(
    lines.textContent,
    "From: /home/me/.hermes\nTo: /home/me/.reformed-agent\n\nskills/: to copy, 2 files\nauth.json: not migrated",
  );
  assert.equal(apply.hidden, false);
  apply.focus();
  apply.click();
  apply.click();
  await settle();
  assert.deepEqual(calls("apply_migration"), [{ planId: "p1" }]);
  assert.match(result.textContent, /^Copied\. Hermes Agent was not changed\. To use the copied settings, close the app and open it again\./);
  assert.ok(result.classList.contains("is-valid"));
  assert.equal(lines.textContent, "skills/: copied, 2 files");
  assert.equal(apply.hidden, true);
  assert.equal(document.activeElement, lines);
  // The chats that came across are listed at once.
  assert.equal(calls("list_sessions").length, 1);
});

test("a copy says to restart a shared gateway, which outlives the app", async (t) => {
  const { apply, emit, look, result } = await open(t);
  emit("desktop://gateway-connected", outcome({ status: { ...connected, mode: "attached" } }));
  await look();
  apply.click();
  await settle();
  assert.match(result.textContent, /run reformed gateway restart in a terminal.*Then close the app and open it again\./);
});

for (const [what, reply, says] of [
  ["nothing to copy", plan({ plan_id: null }), "There is nothing to copy."],
  ["a plan with a fault", plan({ failed: true }), "Nothing can be copied until the fault in the list is fixed."],
]) {
  test(`${what} offers no copy`, async (t) => {
    const { apply, calls, look, result } = await open(t, { plan_migration: () => reply });
    await look();
    assert.deepEqual(calls("plan_migration"), [{ from: null }]);
    assert.equal(result.textContent, says);
    assert.equal(result.classList.contains("is-invalid"), reply.failed);
    assert.equal(apply.hidden, true);
  });
}

test("another folder drops the plan, even one that is still being made", async (t) => {
  const late = Promise.withResolvers();
  const replies = [plan(), late.promise];
  const { apply, check, edit, lines, look, result } = await open(t, { plan_migration: () => replies.shift() });
  await look("/one");
  edit();
  assert.deepEqual([apply.hidden, lines.hidden, result.hidden], [true, true, true]);
  await look("/two");
  assert.equal(result.textContent, "Looking. Nothing is copied yet.");
  assert.equal(check.disabled, true);
  edit();
  late.resolve(plan());
  await settle();
  assert.deepEqual([apply.hidden, lines.hidden, result.hidden, check.disabled], [true, true, true, false]);

  // Nor does a fault in the old folder show.
  const fault = Promise.withResolvers();
  replies.push(fault.promise);
  await look("/three");
  edit();
  fault.reject("No Hermes Agent home was found there.");
  await settle();
  assert.deepEqual([result.hidden, check.disabled], [true, false]);
});

test("a name that hides characters is written with codes", async (t) => {
  const { lines, look } = await open(t, { plan_migration: () => plan({ lines: ["skills/a\u202eb: to copy"] }) });
  await look();
  assert.match(lines.textContent, /skills\/a\\u\{202e\}b: to copy$/);
});

test("a folder without a Hermes Agent home says so, and the keyboard stays on the button", async (t) => {
  const { apply, check, document, lines, look, result } = await open(t, {
    plan_migration: () => Promise.reject("No Hermes Agent home was found there."),
  });
  await look();
  assert.equal(result.textContent, "No Hermes Agent home was found there.");
  assert.ok(result.classList.contains("is-invalid"));
  assert.deepEqual([apply.hidden, lines.hidden], [true, true]);
  assert.equal(document.activeElement, check);
});

for (const [what, reply, says] of [
  ["fails", () => ({ failed: true, lines: ["skills/: failed"] }), "The copy did not finish. The list says what happened."],
  ["is refused", () => Promise.reject("The Hermes Agent home has changed. Look again."), "The Hermes Agent home has changed. Look again."],
]) {
  test(`a copy that ${what} says so and needs a new plan`, async (t) => {
    const { apply, calls, check, document, from, lines, look, result, scrolled } =
      await open(t, { apply_migration: reply });
    await look();
    apply.focus();
    apply.click();
    assert.deepEqual([from.disabled, result.textContent], [true, "Copying. Keep the app open."]);
    await settle();
    assert.equal(result.textContent, says);
    assert.deepEqual(scrolled.at(-1), ["migration-result", says, "nearest"]);
    assert.ok(result.classList.contains("is-invalid"));
    assert.deepEqual([apply.hidden, from.disabled], [true, false]);
    assert.equal(document.activeElement, lines.hidden ? check : lines);
    assert.deepEqual(calls("list_sessions"), []);
  });
}
