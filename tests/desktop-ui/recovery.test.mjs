// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import { openDesktop, outcome, settle } from "./shell.mjs";

const blocked = { lines: ["Could not check", "This file exists"], dismissible: false, movable: true };
const moved = { lines: ["The old file is now here"], dismissible: true, movable: false };

async function connect(t, commands) {
  const desktop = await openDesktop(t, commands);
  desktop.emit("desktop://gateway-connected", outcome());
  await settle();
  return desktop;
}

test("a file that blocks sending is moved only after a warning", async (t) => {
  const { calls, document, get, window } = await connect(t, {
    recovery_notice: () => blocked,
    move_recovery_file: () => moved,
  });
  const button = get("recovery-move-btn");
  const dialog = get("recovery-dialog");
  const confirm = get("recovery-move-confirm-btn");
  assert.equal(button.hidden, false);
  assert.equal(get("recovery-dismiss-btn").hidden, true);

  button.focus();
  button.click();
  assert.equal(dialog.open, true);
  assert.match(get("recovery-dialog-text").textContent, /its tools may run\s+twice/);
  assert.equal(document.activeElement, get("recovery-dialog-text"));
  get("recovery-move-cancel-btn").click();
  assert.equal(dialog.open, false);
  assert.equal(document.activeElement, button);

  button.click();
  // The second click of a double-click on the first button.
  confirm.dispatchEvent(new window.MouseEvent("click", { bubbles: true, detail: 2 }));
  assert.equal(dialog.open, true);
  assert.deepEqual(calls("move_recovery_file"), []);

  confirm.click();
  assert.equal(dialog.open, false);
  await settle();
  assert.deepEqual(calls("move_recovery_file"), [{}]);
  assert.equal(get("recovery-notice").querySelector("p").textContent, moved.lines[0]);
  assert.equal(button.hidden, true);
  assert.equal(get("recovery-dismiss-btn").hidden, false);
  assert.equal(document.activeElement, get("main-content"));
});

test("the warning closes when the file no longer blocks sending", async (t) => {
  let view = blocked;
  const { document, emit, get } = await connect(t, { recovery_notice: () => view });
  get("recovery-move-btn").focus();
  get("recovery-move-btn").click();
  emit("desktop://gateway-connected", outcome());
  await settle();
  assert.equal(get("recovery-dialog").open, true);
  view = moved;
  emit("desktop://gateway-connected", outcome());
  await settle();
  assert.equal(get("recovery-dialog").open, false);
  assert.equal(document.activeElement, get("main-content"));
});

test("a notice that Dismiss can clear offers no move", async (t) => {
  const { get } = await connect(t, { recovery_notice: () => moved });
  assert.equal(get("recovery-notice").hidden, false);
  assert.equal(get("recovery-move-btn").hidden, true);
});
