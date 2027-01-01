// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const read = (path) =>
  JSON.parse(readFileSync(new URL(`../../desktop/${path}`, import.meta.url), "utf8"));

test("the zoom keys are on, and only macOS and Linux need a permission for them", () => {
  const { windows, security } = read("tauri.conf.json").app;
  assert.equal(windows[0].zoomHotkeysEnabled, true);
  assert.deepEqual(security.capabilities, ["default", "zoom"]);
  const { permissions, platforms, windows: named } = read("capabilities/zoom.json");
  assert.deepEqual(permissions, ["core:webview:allow-set-webview-zoom"]);
  assert.deepEqual(platforms, ["macOS", "linux"]);
  assert.deepEqual(named, [windows[0].label]);
  assert.deepEqual(read("capabilities/default.json").permissions, ["core:default"]);
});

test("the page, not Tauri, gets the files that a person drops", () => {
  // On Windows, Tauri's own handler keeps the page's drop events from firing.
  assert.equal(read("tauri.conf.json").app.windows[0].dragDropEnabled, false);
});

test("the page can reach the app's own commands and no other address", () => {
  const { csp } = read("tauri.conf.json").app.security;
  // Without these 2, each start logs errors and every command takes the slower fallback.
  assert.match(csp, /; connect-src ipc: http:\/\/ipc\.localhost;/);
  assert.match(csp, /^default-src 'self'; script-src 'self';/);
});
