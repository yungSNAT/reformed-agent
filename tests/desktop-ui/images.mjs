// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import { setTimeout } from "node:timers/promises";
import { settle } from "./shell.mjs";
import { openApp } from "./unsent.mjs";

export const PNG = "iVBORw0KGgo=";

// A file loads in its own time.
export async function until(done) {
  for (let tries = 0; !done(); tries += 1) {
    assert.ok(tries < 500, `never: ${done}`);
    await setTimeout(2);
  }
  await settle();
}

export function paste({ get, window }, files, types = ["Files"]) {
  const event = new window.Event("paste", { bubbles: true, cancelable: true });
  event.clipboardData = { files, types };
  get("chat-input").dispatchEvent(event);
  return event;
}

// Without `files`, the drag holds text. Returns whether the page took it, and what the pointer shows.
export function drop({ window }, name, target, files, relatedTarget = null) {
  const event = new window.Event(name, { bubbles: true, cancelable: true });
  const types = files ? ["Files"] : ["text/plain"];
  Object.assign(event, { dataTransfer: { files: files ?? [], types }, relatedTarget });
  target.dispatchEvent(event);
  return [event.defaultPrevented, event.dataTransfer.dropEffect];
}

export async function openImages(t, profile, commands) {
  const app = await openApp(t, profile, commands);
  const { calls, get, window } = app;
  const file = (name, type = "image/png", size = 8) => {
    const made = new window.File([Uint8Array.from(Buffer.from(PNG, "base64"))], name, { type });
    // No test needs to hold the bytes of a large one.
    return Object.defineProperty(made, "size", { value: size });
  };
  const chips = () => [...get("chat-images").children];
  const loaded = () => until(() => chips().every((chip) => chip.querySelector("img").src));
  return {
    ...app,
    file,
    loaded,
    names: () => chips().map((chip) => chip.querySelector("span").textContent),
    note: () => get("chat-images-note").textContent,
    remove: (name) => chips().find((chip) => chip.textContent.startsWith(name)).querySelector("button").click(),
    sent: () => calls("send_message").map(({ sessionId, text, images }) => [sessionId, text, images]),
    async add(...names) {
      paste(app, names.map((name) => file(name)));
      await loaded();
    },
  };
}
