// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// A chat for the tests of messages that wait for a reply.

import { history, openDesktop, outcome, session, settle } from "./shell.mjs";

export const stream = "desktop://chat-stream";
export const attached = "desktop://gateway-connected";
export const WAITS = "Waiting for its turn";
export const BEHIND = "Waiting for another chat\u2019s reply";
export const chats = () => ({ sessions: [session("current"), session("other")], next_offset: null });
const event = (kind, data = {}) => ({
  kind, session_id: "current", message_id: "r1", seq: null, ...data,
});
export const ended = (id, data = {}) => event("message_complete", {
  message_id: id, content: `Reply ${id}`, blocks: [], status: "complete", reply_saved: true,
  error: null, warning: null, ...data,
});

// A window whose gateway runs one reply at a time, as the app allows. `replies` names the chat
// that still replies.
export async function openChat(t, commands = {}) {
  const gateway = { replies: null, sent: [], next: 0 };
  const accept = ({ sessionId: chat, text }) => {
    const sessionId = chat ?? "fresh";
    if (gateway.replies) {
      const status = gateway.replies === sessionId ? "held" : "held_elsewhere";
      return { session_id: sessionId, submission_id: "sub", admission_id: null, status };
    }
    gateway.replies = sessionId;
    gateway.sent.push(text);
    gateway.next += 1;
    return {
      session_id: sessionId, submission_id: "sub", admission_id: `r${gateway.next}`, status: "started",
    };
  };
  const desktop = await openDesktop(t, {
    list_sessions: chats,
    load_session_history: ({ sessionId }) => ({
      ...history(sessionId), running: gateway.replies === sessionId,
    }),
    send_message: accept,
    cancel_turn: () => ({ cancelled: true }),
    ...commands,
  });
  const { document, emit, get } = desktop;
  emit(attached, outcome({ ...chats(), active_session: history("current", []) }));
  await settle();
  const end = async (data = {}) => {
    const chat = gateway.replies;
    gateway.replies = null;
    emit(stream, ended(`r${gateway.next}`, { session_id: chat, ...data }));
    await settle();
  };
  const send = async (text) => {
    get("chat-input").value = text;
    get("chat-send-btn").click();
    await settle();
  };
  const open = async (id) => {
    for (const item of document.querySelectorAll(".session-item")) {
      if (item.textContent.includes(id)) item.click();
    }
    await settle();
  };
  const rows = () => [...get("chat-transcript").children].map((article) => {
    const [, status] = article.querySelectorAll(".chat-message-head > span");
    return [article.querySelector(".prose").textContent, status?.textContent ?? ""];
  });
  const button = (text, label) => {
    const row = [...get("chat-transcript").children].find(
      (article) => article.querySelector(".prose").textContent === text,
    );
    return [...row.querySelectorAll("button")].find(({ textContent }) => textContent === label);
  };
  return { ...desktop, accept, button, end, gateway, open, rows, send };
}

export const said = ({ get }) => get("sr-live").textContent;
export const saidNotSent = ({ get }) => get("sr-live-unsent").textContent;
export const unsent = ({ get }) =>
  [...get("unsent-messages").children].map((box) => [...box.querySelectorAll("p")].map((p) => p.textContent));
