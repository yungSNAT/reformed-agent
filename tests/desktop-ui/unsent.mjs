// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// A profile with its unsent text, and the app opened on it, for the tests of what was not sent.

import assert from "node:assert/strict";
import { connected, history, openDesktop, session, settle } from "./shell.mjs";

export const stream = "desktop://chat-stream";
export const attached = "desktop://gateway-connected";
export const PAUSE = 300;
export const RETRY = 5000;
export const chats = () => ({ sessions: [session("current"), session("other")], next_offset: null });
export const NOTHING = { text: "", newChat: false, messages: [] };
export const below = (name, text) => [`Your message to ${name} was not sent.`, text];

// One profile: its file, what the app did with it, and a gateway that runs one reply at a time.
// `creating` ends when the gateway has made a new chat.
export function newProfile(file = null) {
  const messages = file?.messages.map((message, at) => ({ id: `kept-${at}`, ...message }));
  return {
    file: file && { ...NOTHING, ...file, messages },
    newest: 0, gone: new Set(), sent: [], replies: null, creating: null,
  };
}

// What the person finds when the app is killed now and opens again.
export const killed = (profile) => newProfile(structuredClone(profile.file));

function write(profile, { messages, ...rest }) {
  const left = messages.filter(({ id }) => !profile.gone.has(id));
  const kept = rest.text || left.length > 0 || rest.images > 0;
  profile.file = kept ? structuredClone({ ...rest, messages: left }) : null;
}

export const save = (profile) => ({ revision, ...unsent }) => {
  assert.ok(Number.isInteger(revision), "the app reads a whole number");
  if (revision <= profile.newest) return;
  write(profile, unsent);
  profile.newest = revision;
};

// The app takes a message out of the file in the same step that sends it, and sends it once.
export function leave(profile, id) {
  if (profile.gone.has(id)) throw "This message was already sent.";
  profile.gone.add(id);
  write(profile, profile.file ?? NOTHING);
}

export const saved = ({ file }) => file.messages.map(({ sessionId, text }) => ({ sessionId, text }));

// Opens the app on a profile, or loads its page again. `pause` lets the time between 2 saves pass.
export async function openApp(t, profile, commands = {}) {
  const timers = new Map();
  const desktop = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: chats,
    restore_session: () => history("current"),
    load_session_history: ({ sessionId }) => ({
      ...history(sessionId), running: profile.replies === sessionId,
    }),
    async send_message({ sessionId, text, messageId }) {
      if (sessionId === null) await profile.creating;
      const chat = sessionId ?? "made";
      const ack = { session_id: chat, submission_id: "sub", admission_id: null };
      if (profile.replies === chat) return { ...ack, status: "held" };
      if (profile.replies !== null) return { ...ack, status: "held_elsewhere" };
      leave(profile, messageId);
      profile.replies = chat;
      profile.sent.push(text);
      return { ...ack, admission_id: "r1", status: "started" };
    },
    load_unsent: () => ({ revision: profile.newest, ...structuredClone(profile.file ?? NOTHING) }),
    save_unsent: save(profile),
    ...commands,
  }, {
    before(window) {
      let last = 0;
      window.setTimeout = (run, delay) => {
        timers.set(++last, [run, delay]);
        return last;
      };
      window.clearTimeout = (id) => timers.delete(id);
    },
  });
  const { calls, document, emit, get, window } = desktop;
  const type = (text) => {
    get("chat-input").value = text;
    get("chat-input").dispatchEvent(new window.Event("input", { bubbles: true }));
  };
  return {
    ...desktop,
    type,
    saves: () => calls("save_unsent"),
    async pause(time = PAUSE) {
      for (const [id, [run, delay]] of [...timers]) {
        if (delay > time) continue;
        timers.delete(id);
        run();
      }
      await settle();
    },
    async send(text) {
      type(text);
      get("chat-send-btn").click();
      await settle();
    },
    async open(id) {
      [...document.querySelectorAll(".session-item")].find((row) => row.textContent.includes(id)).click();
      await settle();
    },
    async end(status) {
      const chat = profile.replies;
      profile.replies = null;
      emit(stream, {
        kind: "message_complete", session_id: chat, message_id: "r1", seq: null, content: "Reply",
        blocks: [], status, reply_saved: true, error: null, warning: null,
      });
      await settle();
    },
    rows: () => [...get("chat-transcript").children].map((article) => [
      article.querySelector(".prose").textContent,
      ...[...article.querySelectorAll(".chat-message-head span, .action-row button")]
        .slice(1).map(({ textContent }) => textContent),
    ]),
    list: () => [...get("unsent-messages").children].map((box) =>
      [...box.querySelectorAll("p")].map(({ textContent }) => textContent)),
    press(label, root) {
      [...get(root).querySelectorAll("button")].find(({ textContent }) => textContent === label).click();
    },
  };
}

export const notSent = (text) => [text, "Not sent", "Send message", "Edit message"];
