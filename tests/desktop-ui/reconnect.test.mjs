import assert from "node:assert/strict";
import test from "node:test";
import {
  connected, history, message, openDesktop, outcome, session, settings, settle, standby,
} from "./shell.mjs";

const attached = "desktop://gateway-connected";
const stream = "desktop://chat-stream";
const status = "desktop://gateway-status";
const newest = () => ({
  sessions: [session("newest")], active_session: history("newest", [message("n", "Newest")]),
});
const drop = (emit) => emit(stream, { kind: "gateway_disconnected", reason: "closed" });

// Opens the older chat of 2, as a person does.
async function openOlder(t, commands = {}) {
  const loads = [history("older", [message("a", "First answer")])];
  const desktop = await openDesktop(t, {
    load_session_history: () => {
      const next = loads.shift();
      if (next instanceof Error) throw next;
      return next;
    },
    ...commands,
  });
  desktop.emit(attached, outcome({
    ...newest(), sessions: [session("newest"), session("older", "Older chat")],
  }));
  desktop.get("session-list").querySelectorAll("button")[1].click();
  await settle();
  assert.equal(desktop.get("workspace-heading").textContent, "Older chat");
  return { ...desktop, loads };
}

for (const [how, lose] of [
  ["the connection drops", drop],
  ["the gateway restarts", (emit) => emit(status, { ...connected, state: "restarting" })],
]) {
  test(`after ${how} the same chat comes back with what it missed`, async (t) => {
    const { calls, emit, get, loads } = await openOlder(t);
    const input = get("chat-input");
    const transcript = get("chat-transcript");
    input.value = "half a thought";
    // The person has scrolled up to read.
    Object.defineProperties(transcript, {
      scrollHeight: { value: 900 }, clientHeight: { value: 100 },
    });
    transcript.scrollTop = 40;
    lose(emit);
    loads.push(history("older", [message("a", "First answer"), message("b", "Missed answer")]));
    emit(status, connected);
    emit(attached, outcome(newest()));
    assert.equal(get("chat-stream-badge").textContent, "Opening");
    await settle();
    assert.deepEqual(calls("load_session_history").at(-1), { sessionId: "older" });
    assert.match(transcript.textContent, /Missed answer/);
    assert.doesNotMatch(transcript.textContent, /Newest/);
    assert.equal(transcript.scrollTop, 40);
    // The chat is not among the newest ones, and its name stays.
    assert.equal(get("workspace-heading").textContent, "Older chat");
    assert.equal(input.value, "half a thought");
    assert.equal(get("chat-stream-badge").textContent, "Connected");

    // Connect without a lost connection still opens the newest chat.
    emit(attached, outcome(newest()));
    assert.equal(get("workspace-heading").textContent, "newest");
  });
}

test("a chat that cannot be loaded again stays, unless it was empty", async (t) => {
  const { emit, get, loads } = await openOlder(t);
  drop(emit);
  loads.push(new Error("not found"));
  emit(attached, outcome(newest()));
  await settle();
  assert.equal(get("workspace-heading").textContent, "Older chat");
  assert.match(get("chat-transcript").textContent, /First answer/);
  assert.match(get("chat-error").textContent, /not found/);

  loads.push(history("newest"), new Error("no answer"), new Error("session_not_found"));
  get("session-list").querySelector("button").click();
  await settle();
  get("chat-input").value = "draft";
  for (const [heading, problem] of [["newest", /no answer/], ["New chat", /^$/]]) {
    drop(emit);
    emit(attached, outcome(newest()));
    await settle();
    assert.equal(get("workspace-heading").textContent, heading);
    assert.equal(get("chat-input").value, "draft");
    assert.match(get("chat-error").textContent, problem);
  }
});

// The gateway forgets an empty chat when it restarts, and with it the person's choices.
async function loseChosenChat(t, update) {
  const chosen = {
    session_id: "chosen", supported_efforts: ["high"],
    override: { model: "ollama:llama", reasoning_effort: "high" },
  };
  const loaded = (own) => settings({
    providers: [{ slug: "ollama", source: "configured", models: ["llama"] }],
    provider: "openai", model: "gpt", session: own,
  });
  const desktop = await openDesktop(t, {
    list_sessions: () => ({ sessions: [], next_offset: null }),
    load_session_history() { throw "session_not_found"; },
    send_message: () => ({ session_id: "made", submission_id: "sub", admission_id: "reply" }),
    session_settings: ({ sessionId }) => loaded(sessionId === "chosen" ? chosen : null),
    update_session_settings: update,
  });
  desktop.emit(attached, outcome({ active_session: history("chosen") }));
  await settle();
  assert.equal(desktop.get("chat-model").value, "ollama:llama");
  desktop.get("chat-input").value = "private";
  drop(desktop.emit);
  desktop.emit(attached, outcome(newest()));
  await settle();
  return desktop;
}

test("an empty chat that a restart lost keeps its model and effort", async (t) => {
  const saves = [];
  const { calls, get, key } = await loseChosenChat(t, () => {
    saves.push(Promise.withResolvers());
    return saves.at(-1).promise;
  });
  const held = { model: "ollama:llama", reasoning_effort: null };
  for (const effort of [null, "high"]) {
    // Until both are back, the message would go to another model.
    key("Enter", {}, get("chat-input"));
    assert.equal(calls("send_message").length, 0);
    assert.equal(get("chat-send-btn").disabled, true);
    held.reasoning_effort = effort;
    saves.at(-1).resolve({
      session: { session_id: "made", supported_efforts: ["high"], override: { ...held } }, error: null,
    });
    await settle();
  }
  assert.deepEqual(calls("update_session_settings"), [
    { sessionId: null, setting: "model", value: "ollama:llama" },
    { sessionId: "made", setting: "reasoning_effort", value: "high" },
  ]);
  assert.equal(get("chat-model").value, "ollama:llama");
  assert.equal(get("chat-effort").value, "high");
  assert.equal(get("chat-settings-error").hidden, true);
  key("Enter", {}, get("chat-input"));
  assert.deepEqual(calls("send_message"), [{ sessionId: "made", text: "private" }]);
});

test("a choice that cannot be made again after a restart is named", async (t) => {
  const { calls, get } = await loseChosenChat(t, () => { throw "no such model"; });
  assert.equal(calls("update_session_settings").length, 1);
  assert.equal(get("chat-model").value, "");
  assert.equal(
    get("chat-settings-error").textContent,
    "Could not change this setting: no such model."
  );
  assert.equal(get("chat-input").value, "private");
});

test("a message waits until the chat has opened, so a missed answer still shows", async (t) => {
  const { calls, emit, get, key, loads } = await openOlder(t, {
    send_message: () => new Promise(() => {}),
  });
  drop(emit);
  const reload = Promise.withResolvers();
  loads.push(reload.promise);
  emit(attached, outcome(newest()));
  get("chat-input").value = "typed early";
  assert.equal(get("chat-send-btn").disabled, true);
  key("Enter", {}, get("chat-input"));
  assert.equal(get("chat-input").value, "typed early");
  assert.equal(calls("send_message").length, 0);
  reload.resolve(history("older", [message("b", "Missed answer")]));
  await settle();
  assert.match(get("chat-transcript").textContent, /Missed answer/);
  assert.equal(get("chat-send-btn").disabled, false);
  key("Enter", {}, get("chat-input"));
  assert.deepEqual(calls("send_message"), [{ sessionId: "older", text: "typed early" }]);
});

test("a new chat that was not sent stays a new chat", async (t) => {
  const { calls, emit, get } = await openOlder(t);
  get("new-chat-btn").click();
  get("chat-input").value = "draft";
  drop(emit);
  const loads = calls("session_settings").length;
  emit(attached, outcome(newest()));
  await settle();
  assert.equal(get("workspace-heading").textContent, "New chat");
  assert.equal(get("chat-input").value, "draft");
  assert.equal(get("chat-stream-badge").textContent, "Connected");
  assert.equal(get("session-list").querySelectorAll("button").length, 1);
  assert.equal(calls("session_settings").length, loads + 1);
});

test("text typed before the first connection is not moved to another chat", async (t) => {
  const { emit, get } = await openDesktop(t);
  get("chat-input").value = "early draft";
  emit(attached, outcome(newest()));
  assert.equal(get("workspace-heading").textContent, "New chat");
  assert.equal(get("chat-input").value, "early draft");
});

for (const [arrived, failsFirst] of [[false, false], [false, true], [true, false], [true, true]]) {
  const what = arrived ? "is shown once" : "stays in the chat";
  const order = failsFirst ? "before" : "after";
  test(`a message that ${arrived ? "arrived" : "was lost"} and failed ${order} the drop ${what}`, async (t) => {
    const sending = Promise.withResolvers();
    const { emit, get, loads } = await openOlder(t, {
      list_sessions: () => ({ sessions: [session("older")], next_offset: null }),
      send_message: () => sending.promise,
    });
    const typed = (id, text) => ({ ...message(id, text), role: "user" });
    loads.push(history("older", [typed("o", "Old question"), message("a", "First answer")]));
    get("session-list").querySelectorAll("button")[1].click();
    await settle();
    // The gateway decides about every other message, also about a reply that failed.
    emit(stream, {
      kind: "message_complete", session_id: "older", message_id: "f", content: "Half", status: "failed",
    });
    await settle();
    get("chat-input").value = "on its way";
    get("chat-send-btn").click();
    if (!failsFirst) drop(emit);
    sending.reject("The connection to the gateway closed.");
    await settle();
    assert.equal(get("chat-input").value, "");
    if (failsFirst) drop(emit);
    loads.push(history("older", [message("a", "First answer"), ...(arrived ? [typed("u", "on its way")] : [])]));
    emit(attached, outcome(newest()));
    await settle();
    // The gateway may have it, so it does not go back to the box.
    assert.equal(get("chat-input").value, "");
    const shown = Array.from(get("chat-transcript").children, (el) => el.querySelector("p").textContent);
    assert.deepEqual(shown, ["First answer", "on its way"]);
    const label = /May not have been sent/.test(get("chat-transcript").textContent);
    assert.equal(label, !arrived);
  });
}

for (const arrived of [false, true]) {
  test(`a second message with the same text that ${arrived ? "arrived" : "was lost"} is told apart`, async (t) => {
    const sending = Promise.withResolvers();
    const { emit, get, loads } = await openOlder(t, {
      list_sessions: () => ({ sessions: [session("older")], next_offset: null }),
      send_message: () => sending.promise,
    });
    const yes = (id) => ({ ...message(id, "yes"), role: "user" });
    // The page adds to the list it is given, so each load needs its own.
    const before = () => [yes("u1"), message("a", "First answer")];
    loads.push(history("older", before()));
    get("session-list").querySelectorAll("button")[1].click();
    await settle();
    get("chat-input").value = "yes";
    get("chat-send-btn").click();
    drop(emit);
    sending.reject("The connection to the gateway closed.");
    loads.push(history("older", arrived ? [...before(), yes("u2")] : before()));
    emit(attached, outcome(newest()));
    await settle();
    const shown = Array.from(get("chat-transcript").children, (el) => el.querySelector("p").textContent);
    assert.deepEqual(shown, ["yes", "First answer", "yes"]);
    const label = /May not have been sent/.test(get("chat-transcript").lastElementChild.textContent);
    assert.equal(label, !arrived);
  });
}

test("a failed Connect does not lose the chat either", async (t) => {
  let read = () => standby;
  const { emit, get, loads } = await openOlder(t, {
    connect_gateway() { throw new Error("offline"); },
    gateway_status: () => read(),
  });
  for (const answer of [() => standby, () => { throw new Error("no status"); }]) {
    emit(status, connected);
    read = answer;
    get("gateway-connect-btn").click();
    await settle();
    loads.push(history("older", [message("a", "First answer")]));
    emit(attached, outcome(newest()));
    await settle();
    assert.equal(get("workspace-heading").textContent, "Older chat");
  }
});
