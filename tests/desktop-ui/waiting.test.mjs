// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// A message sent whilst its chat still replies waits in the window and goes when the reply ends.

import assert from "node:assert/strict";
import test from "node:test";
import { history, message, openDesktop, outcome, session, settle } from "./shell.mjs";

const stream = "desktop://chat-stream";
const attached = "desktop://gateway-connected";
const WAITS = "Waiting for its turn";
const chats = () => ({ sessions: [session("current"), session("other")], next_offset: null });
const event = (kind, data = {}) => ({
  kind, session_id: "current", message_id: "r1", seq: null, ...data,
});
const ended = (id, data = {}) => event("message_complete", {
  message_id: id, content: `Reply ${id}`, blocks: [], status: "complete", reply_saved: true,
  error: null, warning: null, ...data,
});

// A window whose gateway runs one reply at a time, as the app allows. `replies` names the chat
// that still replies.
async function openChat(t, commands = {}) {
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

const said = ({ get }) => get("sr-live").textContent;
const unsent = ({ get }) =>
  [...get("unsent-messages").children].map((box) => [...box.querySelectorAll("p")].map((p) => p.textContent));

test("messages sent during a reply wait, then go one by one, oldest first", async (t) => {
  const desktop = await openChat(t);
  const { calls, end, gateway, get, rows, send } = desktop;
  await send("One");
  await send("Two");
  assert.equal(said(desktop), "Your message is waiting for its turn.");
  assert.equal(get("chat-input").value, "");
  await send("Three");
  assert.deepEqual(rows(), [["One", ""], ["Two", WAITS], ["Three", WAITS]]);
  assert.deepEqual(gateway.sent, ["One"]);

  await end();
  assert.deepEqual(gateway.sent, ["One", "Two"]);
  assert.deepEqual(rows(), [["One", ""], ["Reply r1", ""], ["Two", ""], ["Three", WAITS]]);
  await end();
  await end();
  assert.deepEqual(gateway.sent, ["One", "Two", "Three"]);
  assert.deepEqual(rows(), [
    ["One", ""], ["Reply r1", ""], ["Two", ""], ["Reply r2", ""], ["Three", ""], ["Reply r3", ""],
  ]);
  // The chat on screen is the one that reopens, so no send says that it had waited.
  assert.deepEqual(
    calls("send_message").map(({ text, waited }) => [text, waited ?? false]),
    [["One", false], ["Two", false], ["Two", false], ["Three", false]],
  );
});

for (const [how, data] of [
  ["was stopped", { status: "interrupted" }],
  ["failed", { status: "failed", error: "It broke" }],
  ["reports an error", { error: "It broke" }],
  ["was not saved", { reply_saved: false }],
]) {
  test(`after a reply that ${how}, a waiting message stays until the person sends it`, async (t) => {
    const desktop = await openChat(t);
    const { button, document, end, gateway, get, rows, send } = desktop;
    await send("One");
    await send("Two");
    await send("Three");
    await end(data);
    assert.deepEqual(gateway.sent, ["One"]);
    assert.deepEqual(rows().slice(-2), [["Two", "Not sent"], ["Three", "Not sent"]]);
    assert.equal(said(desktop), "Your waiting message was not sent.");

    button("Two", "Send message").click();
    assert.equal(document.activeElement, get("chat-input"));
    await settle();
    assert.deepEqual(gateway.sent, ["One", "Two"]);
    assert.deepEqual(rows().slice(-2), [["Two", ""], ["Three", "Not sent"]]);
    // The one behind it was not asked for, so it does not follow by itself.
    await end();
    assert.deepEqual(gateway.sent, ["One", "Two"]);
    assert.deepEqual(rows().slice(-3), [["Two", ""], ["Reply r2", ""], ["Three", "Not sent"]]);
  });
}

test("nothing goes after Stop, even if the reply ends by itself first", async (t) => {
  const { button, end, gateway, get, rows, send } = await openChat(t);
  await send("One");
  await send("Two");
  get("chat-stop-btn").click();
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
  assert.deepEqual(rows().at(-1), ["Two", "Not sent"]);
  // Sent during a reply, it waits again.
  await send("Three");
  button("Two", "Send message").click();
  await settle();
  assert.deepEqual(rows().at(-1), ["Two", WAITS]);
  await end();
  assert.deepEqual(gateway.sent, ["One", "Three", "Two"]);
});

test("Stop also keeps a message that was on its way to wait", async (t) => {
  const answer = Promise.withResolvers();
  let held = false;
  const desktop = await openChat(t, {
    send_message: (args) => (held ? answer.promise : desktop.accept(args)),
  });
  const { accept, end, gateway, get, rows, send } = desktop;
  await send("One");
  held = true;
  await send("Two");
  get("chat-stop-btn").click();
  answer.resolve(accept({ sessionId: "current", text: "Two" }));
  await settle();
  assert.deepEqual(rows().at(-1), ["Two", "Not sent"]);
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
});

test("a waiting message can be taken back to edit, above what was typed since", async (t) => {
  const desktop = await openChat(t);
  const { button, document, end, gateway, get, rows, send } = desktop;
  await send("One");
  await send("Two");
  await send("Three");
  button("Two", "Edit message").click();
  assert.equal(get("chat-input").value, "Two");
  assert.equal(document.activeElement, get("chat-input"));
  assert.equal(said(desktop), "The message is back in the message box.");
  assert.deepEqual(rows(), [["One", ""], ["Three", WAITS]]);
  button("Three", "Edit message").click();
  assert.equal(get("chat-input").value, "Three\n\nTwo");
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
});

test("a message whose reply ended before its answer goes at once", async (t) => {
  const answer = Promise.withResolvers();
  let late = false;
  const desktop = await openChat(t, {
    send_message(args) {
      if (!late) return desktop.accept(args);
      late = false;
      return answer.promise;
    },
  });
  const { accept, end, gateway, rows, send } = desktop;
  await send("One");
  late = true;
  await send("Two");
  const held = accept({ sessionId: "current", text: "Two" });
  assert.equal(held.status, "held");
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
  answer.resolve(held);
  await settle();
  assert.deepEqual(gateway.sent, ["One", "Two"]);
  assert.deepEqual(rows(), [["One", ""], ["Reply r1", ""], ["Two", ""]]);
});

for (const status of ["complete", "failed", "interrupted"]) {
  test(`another program's reply that ends as ${status} neither sends nor stops a message`, async (t) => {
    const { calls, end, emit, gateway, rows, send } = await openChat(t);
    await send("One");
    await send("Two");
    emit(stream, ended("theirs", { content: "Theirs", status }));
    await settle();
    assert.equal(calls("send_message").length, 2, "nothing asks again");
    assert.deepEqual(rows().at(-1), ["Two", WAITS]);
    await end();
    assert.deepEqual(gateway.sent, ["One", "Two"]);
  });
}

test("a message goes back to the front when its chat still replies", async (t) => {
  let early = false;
  const desktop = await openChat(t, {
    send_message(args) {
      if (!early) return desktop.accept(args);
      early = false;
      return { session_id: "current", submission_id: "sub", admission_id: null, status: "held" };
    },
  });
  const { end, emit, gateway, rows, send } = desktop;
  await send("One");
  await send("Two");
  await send("Three");
  early = true;
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
  assert.deepEqual(rows().slice(-2), [["Two", WAITS], ["Three", WAITS]]);
  gateway.replies = null;
  emit(stream, ended("r1"));
  await settle();
  await end();
  assert.deepEqual(gateway.sent, ["One", "Two", "Three"]);
});

test("what the person sends after Stop goes when the stopped reply ends", async (t) => {
  const { end, gateway, get, rows, send } = await openChat(t);
  await send("One");
  await send("Two");
  get("chat-stop-btn").click();
  await send("Do this instead");
  await end({ status: "interrupted" });
  assert.deepEqual(gateway.sent, ["One", "Do this instead"]);
  assert.deepEqual(rows().at(-1), ["Two", "Not sent"]);
  // Only the stopped reply counts as over; the next one can still fail.
  await send("Three");
  await end({ status: "failed" });
  assert.deepEqual(gateway.sent, ["One", "Do this instead"]);
});

test("a Stop that did not arrive does not count", async (t) => {
  const { end, gateway, get, send } = await openChat(t, {
    cancel_turn() {
      throw "No answer";
    },
  });
  await send("One");
  get("chat-stop-btn").click();
  await settle();
  await send("Two");
  await end({ status: "failed" });
  assert.deepEqual(gateway.sent, ["One"]);
});

test("a message keeps its chat when the person opens another one", async (t) => {
  const desktop = await openChat(t);
  const { end, gateway, get, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await send("Three");
  await open("other");
  assert.deepEqual(rows(), []);
  assert.deepEqual(unsent(desktop), []);
  await end();
  assert.deepEqual(gateway.sent, ["One", "Two"]);
  assert.equal(gateway.replies, "current");
  assert.deepEqual(rows(), [], "the other chat shows nothing of it");
  assert.equal(get("chat-send-btn").disabled, false);

  await open("current");
  assert.deepEqual(rows(), [["Three", WAITS]]);
  await open("other");
  await end({ status: "interrupted" });
  assert.deepEqual(gateway.sent, ["One", "Two"]);
  assert.deepEqual(unsent(desktop), [
    ["Your message to \u2018current\u2019 was not sent.", "Three"],
  ]);
});

test("a message that stayed moves to the list below when another chat opens", async (t) => {
  const desktop = await openChat(t);
  const { end, get, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await end({ status: "interrupted" });
  await open("current");
  assert.deepEqual(rows(), [["Two", "Not sent"]], "the same chat keeps it");
  assert.deepEqual(unsent(desktop), []);
  get("new-chat-btn").click();
  await settle();
  assert.deepEqual(unsent(desktop).map(([, text]) => text), ["Two"]);
});

test("a chat that reopens during a send shows the message once it arrives", async (t) => {
  const answer = Promise.withResolvers();
  let messages = [];
  const desktop = await openChat(t, {
    load_session_history: ({ sessionId }) => ({
      ...history(sessionId, sessionId === "current" ? structuredClone(messages) : []), running: false,
    }),
    send_message: (args) => (args.waited ? answer.promise : desktop.accept(args)),
  });
  const { accept, end, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await open("other");
  await end();
  await open("current");
  assert.deepEqual(rows(), []);
  messages = [{ ...message("u2", "Two"), role: "user" }];
  answer.resolve(accept({ sessionId: "current", text: "Two" }));
  await settle();
  assert.deepEqual(rows(), [["Two", ""]]);
});

test("a refused message stays with the ones behind it", async (t) => {
  let refuse = false;
  const desktop = await openChat(t, {
    send_message(args) {
      if (refuse) throw "The gateway refused it";
      return desktop.accept(args);
    },
  });
  const { end, gateway, get, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await send("Three");
  refuse = true;
  await end();
  assert.deepEqual(rows().slice(-2), [["Two", "Not sent"], ["Three", "Not sent"]]);
  assert.equal(get("chat-error").textContent, "The gateway refused it");
  assert.equal(get("chat-input").value, "");

  refuse = false;
  await send("Four");
  await send("Five");
  refuse = true;
  await open("other");
  await end();
  assert.deepEqual(gateway.sent, ["One", "Four"]);
  assert.deepEqual(unsent(desktop).map(([, text]) => text), ["Two", "Three", "Five"]);
  assert.equal(
    unsent(desktop)[2][0],
    "Your message to \u2018current\u2019 was not sent. The gateway refused it.",
  );
});

test("a refused message that the person sent again keeps its buttons, and the draft stays", async (t) => {
  let refuse = false;
  const desktop = await openChat(t, {
    send_message(args) {
      if (refuse) throw "Wait for the other chat";
      return desktop.accept(args);
    },
  });
  const { button, end, get, rows, send } = desktop;
  await send("One");
  await send("Two");
  await end({ status: "interrupted" });
  refuse = true;
  get("chat-input").value = "A draft";
  button("Two", "Send message").click();
  await settle();
  assert.deepEqual(rows().at(-1), ["Two", "Not sent"]);
  assert.ok(button("Two", "Edit message"));
  assert.equal(get("chat-input").value, "A draft");
  assert.equal(get("chat-error").textContent, "Wait for the other chat");
});

for (const refused of [false, true]) {
  const what = refused ? "stays if that one is refused" : "goes after its reply";
  test(`a message sent before the last one is answered waits, then ${what}`, async (t) => {
    const answer = Promise.withResolvers();
    const desktop = await openChat(t, {
      send_message: (args) => (args.text === "One" ? answer.promise : desktop.accept(args)),
    });
    const { accept, calls, end, gateway, get, key, rows, send } = desktop;
    await send("One");
    assert.equal(get("chat-send-btn").disabled, false);
    get("chat-input").value = "Two";
    key("Enter", {}, get("chat-input"));
    await settle();
    assert.equal(get("chat-input").value, "");
    assert.deepEqual(rows(), [["One", ""], ["Two", WAITS]]);
    assert.equal(calls("send_message").length, 1);
    if (refused) {
      answer.reject("The gateway refused it");
      await settle();
      assert.equal(get("chat-input").value, "One");
      assert.deepEqual(rows(), [["Two", "Not sent"]]);
      return;
    }
    answer.resolve(accept({ sessionId: "current", text: "One" }));
    await settle();
    assert.deepEqual(rows(), [["One", ""], ["Two", WAITS]]);
    await end();
    assert.deepEqual(gateway.sent, ["One", "Two"]);
  });
}

// 'Two' goes by itself whilst another chat is on screen, and its answer comes late.
async function sendsLate(t, commands = {}) {
  const answer = Promise.withResolvers();
  const desktop = await openChat(t, {
    send_message: (args) => (args.text === "Two" && args.waited ? answer.promise : desktop.accept(args)),
    ...commands,
  });
  await desktop.send("One");
  await desktop.send("Two");
  await desktop.open("other");
  await desktop.end();
  const arrive = async () => {
    answer.resolve(desktop.accept({ sessionId: "current", text: "Two" }));
    await settle();
  };
  return { ...desktop, answer, arrive };
}

test("an answer to a message does not stop another chat from opening", async (t) => {
  let slow = null;
  const { arrive, get, open } = await sendsLate(t, {
    load_session_history: ({ sessionId }) =>
      (sessionId === "other" && slow?.promise) || history(sessionId),
  });
  await open("current");
  slow = Promise.withResolvers();
  await open("other");
  await arrive();
  slow.resolve(history("other", [message("a", "The other chat")]));
  await settle();
  assert.match(get("chat-transcript").textContent, /The other chat/);
});

test("a history that is older than a message loads again", async (t) => {
  const old = Promise.withResolvers();
  let loads = 0;
  const { arrive, open, rows } = await sendsLate(t, {
    load_session_history({ sessionId }) {
      if (sessionId !== "current") return history(sessionId);
      loads += 1;
      return loads === 1 ? old.promise : history("current", [{ ...message("u2", "Two"), role: "user" }]);
    },
  });
  await open("current");
  await arrive();
  old.resolve(history("current"));
  await settle();
  assert.equal(loads, 2);
  assert.deepEqual(rows(), [["Two", ""]]);
});

test("a message sent before the last one was answered waits behind it", async (t) => {
  const { calls, emit, gateway, open, rows, send, answer, accept } = await sendsLate(t);
  await open("current");
  await send("Three");
  assert.deepEqual(rows().at(-1), ["Three", WAITS]);
  assert.deepEqual(calls("send_message").map(({ text }) => text), ["One", "Two", "Two"]);
  // The reply can even end before the answer comes.
  const ack = accept({ sessionId: "current", text: "Two" });
  gateway.replies = null;
  emit(stream, ended("r2"));
  await settle();
  assert.deepEqual(gateway.sent, ["One", "Two"]);
  answer.resolve(ack);
  await settle();
  assert.deepEqual(gateway.sent, ["One", "Two", "Three"]);
});

test("a lost connection keeps a waiting message, and only the person sends it", async (t) => {
  const answer = Promise.withResolvers();
  let late = false;
  const desktop = await openChat(t, {
    send_message: (args) => (late ? answer.promise : desktop.accept(args)),
  });
  const { accept, button, emit, gateway, rows, send } = desktop;
  await send("One");
  await send("Two");
  emit(stream, { kind: "gateway_disconnected", reason: "closed" });
  assert.deepEqual(rows().at(-1), ["Two", "Not sent"]);
  assert.equal(button("Two", "Send message").disabled, true);
  assert.equal(button("Two", "Edit message").disabled, false);

  gateway.replies = null;
  emit(attached, outcome({ ...chats(), active_session: history("current", []) }));
  await settle();
  assert.deepEqual(gateway.sent, ["One"]);
  assert.deepEqual(rows(), [["Two", "Not sent"]]);
  assert.equal(button("Two", "Send message").disabled, false);
  button("Two", "Send message").click();
  await settle();
  assert.deepEqual(gateway.sent, ["One", "Two"]);

  // The answer that a message waits can come after the drop.
  late = true;
  await send("Three");
  emit(stream, { kind: "gateway_disconnected", reason: "closed" });
  answer.resolve(accept({ sessionId: "current", text: "Three" }));
  await settle();
  assert.deepEqual(rows().at(-1), ["Three", "Not sent"]);
});

test("a message waits for a model choice that is still being saved", async (t) => {
  const saving = Promise.withResolvers();
  const settings = {
    providers: [{ slug: "p", source: "auto", models: ["m", "n"] }], provider: "p", model: "m",
    session: { session_id: "current", override: { model: null, reasoning_effort: null }, supported_efforts: [] },
  };
  const { document, end, gateway, get, send, window } = await openChat(t, {
    session_settings: () => settings,
    update_session_settings: () => saving.promise,
  });
  await send("One");
  await send("Two");
  const model = get("chat-model");
  model.value = model.options[model.options.length - 1].value;
  model.focus();
  model.dispatchEvent(new window.Event("change", { bubbles: true }));
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
  saving.resolve({ session: settings.session, error: null });
  await settle();
  assert.deepEqual(gateway.sent, ["One", "Two"]);
  assert.equal(document.activeElement, model, "the list keeps the focus");
});

test("the focus stays on a waiting message's button, or goes to the message box", async (t) => {
  const { button, document, end, get, send } = await openChat(t);
  await send("One");
  await send("Two");
  button("Two", "Edit message").focus();
  await end({ status: "interrupted" });
  assert.equal(document.activeElement, button("Two", "Edit message"));

  await send("Three");
  await send("Four");
  button("Four", "Edit message").focus();
  await end();
  // It moved above the message that stayed, so its button is gone.
  assert.equal(document.activeElement, get("chat-input"));
});

for (const [how, data] of [
  ["ends", {}],
  ["was stopped", { status: "interrupted" }],
  ["failed", { status: "failed", error: "It broke" }],
]) {
  test(`a message waits for another chat's reply and goes when that ${how}`, async (t) => {
    const desktop = await openChat(t);
    const { calls, end, gateway, get, open, rows, send } = desktop;
    await send("One");
    await open("other");
    await send("Here");
    assert.deepEqual(rows(), [["Here", WAITS]]);
    assert.equal(said(desktop), "Your message is waiting for its turn.");
    assert.equal(get("chat-input").value, "");
    assert.equal(get("chat-error").hidden, true);
    assert.equal(calls("send_message").length, 2, "nothing asks again by itself");
    await end(data);
    assert.deepEqual(gateway.sent, ["One", "Here"]);
    assert.equal(gateway.replies, "other");
    assert.deepEqual(rows(), [["Here", ""]]);
    // The chat on screen is the one that reopens.
    assert.equal(calls("send_message").at(-1).waited, undefined);
    await end();
    assert.deepEqual(rows(), [["Here", ""], ["Reply r2", ""]]);
    assert.equal(calls("send_message").length, 3);
  });
}

test("waiting messages of 2 chats go oldest first, also out of sight", async (t) => {
  const { calls, end, gateway, open, rows, send } = await openChat(t);
  await send("One");
  await send("Two");
  await open("other");
  await send("Here");
  await open("current");
  await send("Three");
  for (const sent of [["One", "Two"], ["One", "Two", "Here"], ["One", "Two", "Here", "Three"]]) {
    await end();
    assert.deepEqual(gateway.sent, sent);
  }
  assert.equal(calls("send_message").find(({ text, waited }) => text === "Here" && waited).sessionId, "other");
  await end();
  await open("other");
  assert.deepEqual(rows(), []);
});

test("a failed reply stops only the messages of its own chat", async (t) => {
  const desktop = await openChat(t);
  const { end, gateway, open, rows, send } = desktop;
  await send("One");
  await send("Two");
  await open("other");
  await send("Here");
  await send("Here too");
  assert.deepEqual(rows(), [["Here", WAITS], ["Here too", WAITS]]);
  await end({ status: "failed" });
  assert.deepEqual(gateway.sent, ["One", "Here"]);
  assert.deepEqual(unsent(desktop).map(([, text]) => text), ["Two"]);
  assert.deepEqual(rows(), [["Here", ""], ["Here too", WAITS]]);
  await end({ status: "failed" });
  assert.deepEqual(gateway.sent, ["One", "Here"]);
  assert.deepEqual(rows().at(-1), ["Here too", "Not sent"]);
});

test("Stop in the other chat lets the message go", async (t) => {
  const { end, gateway, get, open, send } = await openChat(t);
  await send("One");
  await open("other");
  await send("Here");
  assert.equal(get("chat-stop-btn").disabled, true, "this chat has no reply to stop");
  await open("current");
  get("chat-stop-btn").click();
  await end({ status: "interrupted" });
  assert.deepEqual(gateway.sent, ["One", "Here"]);
});

test("the next message of a chat still goes when the first one is taken back", async (t) => {
  const { button, end, gateway, open, rows, send } = await openChat(t);
  await send("One");
  await open("other");
  await send("Here");
  await send("Here too");
  button("Here", "Edit message").click();
  await end();
  assert.deepEqual(gateway.sent, ["One", "Here too"]);
  assert.deepEqual(rows(), [["Here too", ""]]);
});

test("a new chat waits for another chat's reply, and stays in the list", async (t) => {
  const desktop = await openChat(t);
  const { calls, document, end, gateway, get, open, rows, send } = desktop;
  await send("One");
  get("new-chat-btn").click();
  await settle();
  await send("A new one");
  assert.deepEqual(rows(), [["A new one", WAITS]]);
  assert.equal(get("chat-send-btn").disabled, false);
  assert.match(get("session-list").querySelector("[aria-current]").textContent, /A new one/);
  assert.equal(calls("session_settings").at(-1).sessionId, "fresh");
  await open("current");
  await open("A new one");
  assert.deepEqual(rows(), [["A new one", WAITS]]);
  await send("And more");
  await end();
  assert.deepEqual(gateway.sent, ["One", "A new one"]);
  assert.equal(gateway.replies, "fresh");
  await end();
  assert.deepEqual(gateway.sent, ["One", "A new one", "And more"]);
});

test("a new chat that the person left before its answer still waits", async (t) => {
  const answer = Promise.withResolvers();
  let late = false;
  const desktop = await openChat(t, {
    send_message: (args) => (late && !args.sessionId ? answer.promise : desktop.accept(args)),
  });
  const { end, gateway, get, open, rows, send } = desktop;
  await send("One");
  late = true;
  get("new-chat-btn").click();
  await settle();
  await send("A new one");
  await open("other");
  answer.resolve(desktop.accept({ sessionId: null, text: "A new one" }));
  await settle();
  assert.deepEqual(rows(), [], "the chat on screen shows nothing of it");
  await send("Here");
  assert.equal(get("chat-error").hidden, true);
  assert.deepEqual(rows(), [["Here", WAITS]]);
  await end();
  assert.deepEqual(gateway.sent, ["One", "A new one"]);
  await end();
  assert.deepEqual(gateway.sent, ["One", "A new one", "Here"]);
});

test("a message goes at once when the other reply ended before its answer", async (t) => {
  const answer = Promise.withResolvers();
  let late = false;
  const desktop = await openChat(t, {
    send_message(args) {
      if (!late) return desktop.accept(args);
      late = false;
      return answer.promise;
    },
  });
  const { accept, end, gateway, open, rows, send } = desktop;
  await send("One");
  await open("other");
  late = true;
  await send("Here");
  const held = accept({ sessionId: "other", text: "Here" });
  assert.equal(held.status, "held_elsewhere");
  await end();
  assert.deepEqual(gateway.sent, ["One"]);
  answer.resolve(held);
  await settle();
  assert.deepEqual(gateway.sent, ["One", "Here"]);
  assert.deepEqual(rows(), [["Here", ""]]);
});

for (const [what, say, goes] of [
  ["is refused", null, false],
  ["ends well before its answer", {}, true],
  ["fails before its answer", { status: "failed" }, false],
  ["ends in a way that nothing told", undefined, false],
]) {
  test(`another chat's message goes when the one before it ${what}`, async (t) => {
    const late = Promise.withResolvers();
    const desktop = await openChat(t, {
      async send_message(args) {
        if (args.text !== "One") return desktop.accept(args);
        gateway.replies = "current";
        await late.promise;
        gateway.replies = null;
        if (say === null) throw "The gateway refused it";
        return { session_id: "current", submission_id: "sub", admission_id: null, status: "terminal" };
      },
    });
    const { emit, end, gateway, open, rows, send } = desktop;
    await send("One");
    await send("Two");
    if (say) emit(stream, ended("r9", say));
    await open("other");
    await send("Here");
    assert.deepEqual(rows(), [["Here", WAITS]]);
    late.resolve();
    await settle();
    // Only a normal end sends the next message of the same chat.
    const sent = goes ? ["Two", "Here"] : ["Here"];
    assert.deepEqual(gateway.sent, sent.slice(0, 1));
    await end();
    assert.deepEqual(gateway.sent, sent);
    assert.equal(unsent(desktop).some(([, text]) => text === "Two"), !goes);
  });
}

test("a message that asks again keeps its place among the chats", async (t) => {
  const { end, gateway, get, open, rows, send } = await openChat(t);
  await send("One");
  await send("Two");
  await send("Three");
  await open("other");
  await send("Here");
  get("new-chat-btn").click();
  await settle();
  await send("A new one");
  const order = ["One", "Two", "Three", "Here", "A new one"];
  for (let sent = 2; sent <= order.length; sent += 1) {
    await end();
    assert.deepEqual(gateway.sent, order.slice(0, sent));
  }
  assert.deepEqual(rows(), [["A new one", ""]]);
});

for (const [where, chat] of [["another chat", "other"], ["the same chat", "current"]]) {
  test(`2 quick messages keep their order whilst ${where} replies`, async (t) => {
    const answer = Promise.withResolvers();
    let late = false;
    const desktop = await openChat(t, {
      send_message(args) {
        if (!late) return desktop.accept(args);
        late = false;
        return answer.promise;
      },
    });
    const { accept, end, gateway, open, rows, send } = desktop;
    await send("One");
    await open(chat);
    late = true;
    await send("Two");
    await send("Three");
    answer.resolve(accept({ sessionId: chat, text: "Two" }));
    await settle();
    assert.deepEqual(rows().slice(-2), [["Two", WAITS], ["Three", WAITS]]);
    await end();
    await end();
    assert.deepEqual(gateway.sent, ["One", "Two", "Three"]);
  });
}

test("a message that goes whilst another chat opens does not choose the chat that reopens", async (t) => {
  const loading = Promise.withResolvers();
  const desktop = await openChat(t, {
    load_session_history: ({ sessionId }) =>
      (sessionId === "current" && gateway.sent.length ? loading.promise : history(sessionId, [])),
  });
  const { calls, end, gateway, open, send } = desktop;
  await send("One");
  await open("other");
  await send("Here");
  await open("current");
  await end();
  assert.deepEqual(gateway.sent, ["One", "Here"]);
  assert.equal(calls("send_message").at(-1).waited, true);
  loading.resolve(history("current", []));
  await settle();
});

for (const chat of ["current", null]) {
  test(`a message waits for the answer to ${chat ? "another chat's" : "a new chat's"} message, even after its reply`, async (t) => {
    const answer = Promise.withResolvers();
    const desktop = await openChat(t, {
      send_message: (args) => (args.text === "One" ? answer.promise : desktop.accept(args)),
    });
    const { accept, emit, gateway, get, open, rows, send } = desktop;
    if (!chat) get("new-chat-btn").click();
    await settle();
    await send("One");
    const first = accept({ sessionId: chat, text: "One" });
    emit(stream, ended(first.admission_id, { session_id: first.session_id }));
    await open("other");
    await send("Here");
    assert.deepEqual(rows(), [["Here", WAITS]]);
    gateway.replies = null;
    answer.resolve(first);
    await settle();
    assert.deepEqual(gateway.sent, ["One", "Here"]);
    assert.deepEqual(rows(), [["Here", ""]]);
  });
}

test("the answer to another chat's message does not make a waiting one ask again", async (t) => {
  const answer = Promise.withResolvers();
  const desktop = await openChat(t, {
    send_message: (args) => (args.text === "One" ? answer.promise : desktop.accept(args)),
  });
  const { accept, calls, end, gateway, open, send } = desktop;
  await send("One");
  const first = accept({ sessionId: "current", text: "One" });
  await open("other");
  await send("Here");
  answer.resolve(first);
  await settle();
  assert.equal(calls("send_message").length, 2);
  await end();
  assert.deepEqual(gateway.sent, ["One", "Here"]);
});

test("another program's reply does not free a message, and it asks only once", async (t) => {
  const { calls, emit, end, gateway, open, rows, send } = await openChat(t);
  await send("One");
  await open("other");
  await send("Here");
  emit(stream, ended("theirs", { session_id: "third" }));
  await settle();
  assert.equal(calls("send_message").length, 3);
  assert.deepEqual(rows(), [["Here", WAITS]]);
  await end();
  assert.deepEqual(gateway.sent, ["One", "Here"]);
});

test("a lost connection keeps a message that waits for another chat", async (t) => {
  const { emit, gateway, open, rows, send } = await openChat(t);
  await send("One");
  await open("other");
  await send("Here");
  emit(stream, { kind: "gateway_disconnected", reason: "closed" });
  await settle();
  assert.deepEqual(gateway.sent, ["One"]);
  assert.deepEqual(rows(), [["Here", "Not sent"]]);
});
