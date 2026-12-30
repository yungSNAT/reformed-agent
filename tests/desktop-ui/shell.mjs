// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { setImmediate } from "node:timers/promises";
import { Script } from "node:vm";
import { JSDOM, VirtualConsole } from "jsdom";

const ui = new URL("../../desktop/ui/", import.meta.url);
const html = readFileSync(new URL("index.html", ui), "utf8");
const scripts = new Map(["images.js", "app.js"].map((name) => {
  const source = new URL(name, ui);
  return [`https://desktop.test/${name}`, new Script(readFileSync(source, "utf8"), { filename: source.href })];
}));

export const standby = {
  state: "standby",
  mode: "local",
  endpoint: null,
  protocol: "ws",
  loopback_only: true,
};
export const ready = { visible: false, blocking: false, reason: "ready" };
export const connected = { ...standby, state: "connected", endpoint: "ws://localhost:8000" };
export const outcome = (overrides = {}) => ({
  status: connected,
  replay_epoch: "epoch",
  sessions: [],
  next_offset: null,
  active_session: null,
  onboarding: ready,
  ...overrides,
});
export const session = (id, caption = id) => ({
  id, title: caption, preview: "", started_at: 0, updated_at: 0, message_count: 1, source: "",
});
export const history = (id, messages = []) => ({
  session_id: id, messages, message_count: messages.length, running: false,
});
export const message = (id, content) => ({
  id, content, role: "assistant", status: "complete", blocks: [],
});
export const settings = (overrides = {}) => ({
  providers: [], provider: "", model: "", session: null, ...overrides,
});
export const info = {
  version: "1.2.3",
  license: "MIT",
  repository: "example/desktop",
  motto: "Test motto",
};

// Let UI handlers finish their chained IPC promises and queued frame callbacks.
export const settle = () => setImmediate();

function nativeHost(commands, calls, errors) {
  const callbacks = new Map();
  const listeners = new Map();
  const defaults = {
    app_info: () => info,
    onboarding_status: () => ready,
    gateway_status: () => standby,
    first_frame_ready: () => {},
    recovery_notice: () => ({ lines: [], dismissible: false }),
    restore_session: () => null,
    chat_name: () => "",
    session_settings: () => settings(),
    // Most tests need no file of unsent text, and a page that cannot read it never saves one.
    load_unsent() {
      throw "Not available";
    },
    "plugin:event|listen": ({ event, handler }) => {
      listeners.set(event, callbacks.get(handler));
      return handler;
    },
  };
  return {
    emit(event, payload) {
      assert.ok(listeners.has(event), event);
      listeners.get(event)({ payload });
    },
    ipc: {
      transformCallback(callback) {
        const id = callbacks.size + 1;
        callbacks.set(id, callback);
        return id;
      },
      async invoke(name, args) {
        // Each message has an ID of its own and the number of a save, which only the app compares.
        const { messageId, unsentRevision, ...told } = args;
        calls.push([name, structuredClone(told)]);
        const handle = commands[name] ?? defaults[name];
        if (!handle) {
          const err = new Error(`Unexpected desktop command: ${name}`);
          errors.push(err);
          throw err;
        }
        return handle(args);
      },
    },
  };
}

export async function openDesktop(t, commands = {}, { events = true, before = () => {} } = {}) {
  const errors = [];
  const log = [];
  const virtualConsole = new VirtualConsole();
  virtualConsole.on("jsdomError", (error) => errors.push(error));
  const dom = new JSDOM(html, {
    runScripts: "outside-only",
    url: "https://desktop.test/",
    virtualConsole,
  });
  const { window } = dom;
  t.after(() => {
    window.close();
    assert.deepEqual(errors, []);
  });
  const host = nativeHost(commands, log, errors);
  if (!events) delete host.ipc.transformCallback;
  if (commands !== null) window.__TAURI_INTERNALS__ = host.ipc;
  window.requestAnimationFrame = (callback) => queueMicrotask(callback);
  // jsdom has no layout, so a test says when the browser would report a new size.
  const resized = [];
  window.ResizeObserver = class {
    constructor(callback) {
      this.observe = (el) => resized.push([el, callback]);
    }
  };
  // Record what the page asks to bring into view.
  const scrolled = [];
  window.Element.prototype.scrollIntoView = function (options) {
    scrolled.push([this.id, this.textContent, options.block]);
  };
  const { document } = window;
  before(window);
  // jsdom has no modal windows, so copy how a browser shows one and returns focus after it.
  const opener = Symbol("opener");
  Object.assign(window.HTMLDialogElement.prototype, {
    showModal() {
      this[opener] = document.activeElement;
      this.open = true;
    },
    close() {
      this.open = false;
      document.activeElement.blur();
      if (this[opener].isConnected) this[opener].focus();
      this.dispatchEvent(new window.Event("close"));
    },
  });
  const tags = Array.from(document.scripts);
  assert.deepEqual(tags.map(({ src }) => src), [...scripts.keys()], "index.html must load each script in order");
  assert.ok(tags.every(({ type }) => type === "module"), "index.html must load each script as a module");
  for (const script of scripts.values()) script.runInContext(dom.getInternalVMContext());
  await settle();
  const get = (id) => {
    const el = document.getElementById(id);
    assert.ok(el, id);
    return el;
  };
  return {
    window,
    document,
    get,
    emit: host.emit,
    resize: (el) => resized.filter(([seen]) => seen === el).forEach(([, callback]) => callback()),
    log,
    scrolled,
    calls: (name) => log.filter(([cmd]) => cmd === name).map(([, args]) => args),
    key: (key, options = {}, target = document) =>
      target.dispatchEvent(new window.KeyboardEvent("keydown", {
        key, bubbles: true, cancelable: true, ...options,
      })),
  };
}
