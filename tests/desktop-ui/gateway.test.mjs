// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import { connected, info, openDesktop, outcome, settle, standby } from "./shell.mjs";

const status = "desktop://gateway-status";
const attached = "desktop://gateway-connected";

test("connection events take precedence over delayed startup state", async (t) => {
  const pending = Promise.withResolvers();
  const { emit, get, calls } = await openDesktop(t, {
    app_info: () => pending.promise,
    onboarding_status: () => ({ visible: true, reason: "no_model", blocking: true }),
  });
  assert.deepEqual(calls("first_frame_ready"), []);
  emit(attached, outcome());
  pending.resolve(info);
  await settle();
  assert.equal(get("onboarding-banner").hidden, true);
  assert.equal(get("gw-state").textContent, "Connected");
  assert.equal(get("header-status").textContent, "Connected");
  assert.equal(get("gateway-url-input").value, connected.endpoint);
  assert.deepEqual(calls("first_frame_ready"), [{}]);
});

test("a change of provider address asks for a restart only in the shared gateway", async (t) => {
  const { document, emit, get } = await openDesktop(t);
  const advice = () => {
    const steps = document.querySelector(".own-endpoint > p").cloneNode(true);
    for (const el of steps.querySelectorAll("[hidden]")) el.remove();
    return steps.textContent.replace(/\s+/g, " ").trim();
  };
  const start = "Run these commands in a terminal in this order. Replace ADDRESS with your provider\u2019s web address.";
  const end = "Then reopen the app, choose custom under Provider and check its key.";
  assert.equal(advice(), `${start} ${end}`);
  emit(status, { ...connected, mode: "attached" });
  assert.equal(
    advice(),
    `${start} This app uses the shared gateway, so also run reformed gateway restart and leave ` +
      `that terminal open. A restart can interrupt a reply. ${end}`
  );
  emit(status, { ...connected, mode: "owned" });
  assert.equal(advice(), `${start} ${end}`);
  assert.equal(get("endpoint-restart").querySelector("code").textContent, "reformed gateway restart");
});

test("status events update accessibility, connection state and badges", async (t) => {
  const { get, emit } = await openDesktop(t);
  for (const [state, label, variant, next = ""] of [
    ["starting", "Starting", "neutral"],
    ["connecting", "Connecting", "neutral"],
    ["connected", "Connected", "ok"],
    ["restarting", "Reconnecting", "external"],
    ["stopped", "Stopped", "error", ". To try again, close the app and open it again."],
    ["disconnected", "Disconnected", "error", ". To try again, choose Connect in Gateway."],
    ["standby", "Not connected", "neutral"],
  ]) {
    emit(status, { ...standby, state, detail: "Status: " + state });
    assert.equal(get("header-status").textContent, label);
    assert.ok(get("header-status").classList.contains("badge-" + variant));
    assert.equal(get("sr-live").textContent, "Status: " + state + next);
    assert.equal(get("gateway-notice").hidden, !next);
    assert.equal(get("gw-state").textContent, label);
  }
  emit(status, null);
  emit(attached, "malformed");
  assert.equal(get("header-status").textContent, "Not connected");
});

const stopped = { ...standby, mode: "owned", state: "stopped", detail: "<img src=x> (exit code 9)" };

test("a reason that already says to reopen the app is followed by no other step", async (t) => {
  const { emit, get } = await openDesktop(t);
  for (const [can_reattach, detail] of [
    [false, "Stop that gateway with `reformed gateway stop`, then close and reopen the app to try again."],
    [true, "Could not connect to the shared gateway after 7 attempts. Close and reopen the app to try again."],
  ]) {
    emit(status, { ...stopped, mode: "attached", can_reattach, detail });
    assert.equal(get("gateway-reason").textContent, detail);
    assert.equal(get("gateway-next-step").hidden, true);
    assert.equal(get("sr-live").textContent, detail);
  }

  emit(status, { ...stopped, mode: "attached", can_reattach: false });
  assert.equal(get("gateway-next-step").hidden, false);
  assert.match(get("sr-live").textContent, /To try again, close the app and open it again\.$/);
});

test("a stopped gateway says why, as plain text and once, until it is back", async (t) => {
  const { document, emit, get } = await openDesktop(t, { gateway_status: () => stopped });
  const notice = get("gateway-notice");
  const live = get("sr-live");
  const next = "To try again, close the app and open it again.";
  assert.equal(notice.hidden, false);
  assert.equal(
    document.getElementById(notice.getAttribute("aria-labelledby")).textContent,
    "The app is not connected to a gateway"
  );
  assert.equal(get("gateway-reason").textContent, "<img src=x> (exit code 9).");
  assert.equal(get("gateway-next-step").textContent, next);
  assert.equal(notice.querySelector("img"), null);
  // The arrow keys scroll a long reason only when it can take the focus.
  assert.equal(get("gateway-reason").tabIndex, 0);
  assert.equal(notice.closest("[aria-live], [role=status], [role=alert]"), null);
  assert.equal(notice.querySelector("[aria-live], [role=status], [role=alert]"), null);
  assert.equal(live.textContent, `<img src=x> (exit code 9). ${next}`);

  live.textContent = "";
  emit(status, stopped);
  assert.equal(live.textContent, "");
  // The app also connects by itself when the gateway program is missing, but Connect cannot help.
  emit(status, { ...stopped, mode: "attached", can_reattach: false });
  assert.equal(get("gateway-next-step").textContent, next);
  emit(status, { ...stopped, mode: "attached", can_reattach: true });
  assert.match(live.textContent, /To try again, choose Connect in Gateway\.$/);

  emit(attached, outcome());
  assert.equal(notice.hidden, true);
  assert.equal(notice.querySelector("p").textContent, "");
  assert.equal(live.textContent, "Connected to the gateway.");
  emit(status, stopped);
  assert.equal(notice.hidden, false);
  assert.match(live.textContent, /exit code 9/);
  assert.equal(document.querySelectorAll("#gateway-notice").length, 1);
});

test("the notice sits by the message being typed, or first on every view", async (t) => {
  const { document, emit, get } = await openDesktop(t);
  const main = get("main-content");
  emit(status, stopped);
  assert.equal(main.firstElementChild, get("gateway-notice"));
  emit(status, standby);

  get("chat-input").focus();
  emit(status, stopped);
  assert.equal(get("chat-form").previousElementSibling, get("gateway-notice"));
  assert.equal(document.activeElement, get("chat-input"));
  // Another reason does not move the notice.
  get("new-chat-btn").focus();
  emit(status, { ...stopped, detail: "Another reason" });
  assert.equal(get("chat-form").previousElementSibling, get("gateway-notice"));
  document.querySelector('[data-view="gateway"]').click();
  assert.equal(main.firstElementChild, get("gateway-notice"));
  assert.equal(get("gateway-notice").hidden, false);
});

test("the notice keeps the text being typed on screen and never scrolls back to it", async (t) => {
  const { emit, get, scrolled, window } = await openDesktop(t);
  const input = get("chat-input");
  input.focus();
  for (const [top, bottom, moves] of [
    [-100, 0, 0], [window.innerHeight, window.innerHeight + 90, 0], [-50, 40, 1], [700, 790, 1],
  ]) {
    scrolled.length = 0;
    input.getBoundingClientRect = () => ({ top, bottom });
    emit(status, stopped);
    assert.deepEqual(scrolled, Array(moves).fill(["chat-input", "", "nearest"]));
    emit(status, standby);
  }
  scrolled.length = 0;
  get("sessions-refresh-btn").focus();
  get("sessions-refresh-btn").getBoundingClientRect = () => ({ top: 700, bottom: 744 });
  emit(status, stopped);
  assert.deepEqual(scrolled, []);
});

test("a failed Connect keeps the reason for a lost connection", async (t) => {
  const lost = { ...standby, state: "disconnected", detail: "It was closed" };
  let first = true;
  const { emit, get } = await openDesktop(t, {
    gateway_status() {
      if (!first) return lost;
      first = false;
      return standby;
    },
    connect_gateway() { throw new Error("offline"); },
  });
  emit(status, lost);
  get("gateway-connect-btn").click();
  await settle();
  assert.equal(get("gateway-reason").textContent, "It was closed.");
  assert.equal(get("gateway-notice").hidden, false);
});

test("a lost connection that the app restores by itself asks for nothing", async (t) => {
  let line = "Wait for the reply";
  const { emit, get } = await openDesktop(t, {
    recovery_notice: () => ({ lines: [line], dismissible: false }),
  });
  emit(attached, outcome());
  await settle();
  line = "The app will check";
  emit("desktop://chat-stream", { kind: "gateway_disconnected" });
  assert.equal(get("gateway-notice").hidden, true);
  emit(status, { ...standby, state: "restarting", detail: "The connection closed." });
  assert.equal(get("gateway-notice").hidden, true);
  assert.equal(get("header-status").textContent, "Reconnecting");
  assert.equal(get("sr-live").textContent, "The connection closed.");
  await settle();
  assert.equal(get("recovery-notice").querySelector("p").textContent, "The app will check");
});

test("a given address that does not answer says why on every view", async (t) => {
  const answers = [Promise.withResolvers(), Promise.withResolvers()];
  let tries = 0;
  const { document, get } = await openDesktop(t, {
    gateway_status: () => ({ ...standby, endpoint: connected.endpoint }),
    connect_gateway: () => answers[tries++].promise,
  });
  assert.equal(get("header-status").textContent, "Connecting");
  answers[0].reject("Connection refused");
  await settle();
  assert.equal(get("header-status").textContent, "Not connected");
  assert.equal(get("main-content").firstElementChild, get("gateway-notice"));
  assert.equal(get("gateway-notice").hidden, false);
  assert.equal(get("gateway-reason").textContent, "Connection refused.");
  assert.equal(get("gateway-next-step").textContent, "To try again, choose Connect in Gateway.");
  document.querySelector('[data-view="gateway"]').click();
  get("gateway-connect-btn").click();
  answers[1].reject("No answer");
  await settle();
  assert.equal(get("gateway-reason").textContent, "No answer.");
});

test("an explicit standby endpoint connects on startup and shows recovery", async (t) => {
  const { get, calls } = await openDesktop(t, {
    gateway_status: () => ({ ...standby, endpoint: connected.endpoint }),
    connect_gateway: () => outcome(),
    recovery_notice: () => ({ lines: ["Saved draft", "Retry"], dismissible: true }),
    dismiss_recovery: () => ({ lines: [], dismissible: false }),
  });
  assert.deepEqual(calls("connect_gateway"), [{ url: connected.endpoint }]);
  assert.equal(get("gateway-url-result").hidden, true);
  assert.equal(get("header-status").textContent, "Connected");
  const notice = get("recovery-notice");
  assert.equal(notice.hidden, false);
  assert.equal(notice.querySelector("p").textContent, "Saved draft");
  assert.equal(get("recovery-dismiss-btn").hidden, false);
  get("recovery-dismiss-btn").click();
  await settle();
  assert.deepEqual(calls("dismiss_recovery"), [{}]);
  assert.equal(notice.hidden, true);
  assert.equal(notice.querySelector("p").textContent, "");
  assert.equal(get("recovery-dismiss-btn").hidden, true);
});

test("failed recovery and first frame notifications keep the gateway usable", async (t) => {
  const { get, calls, emit } = await openDesktop(t, {
    first_frame_ready() { throw new Error("notification unavailable"); },
    recovery_notice() { throw new Error("notice unavailable"); },
  });
  emit(attached, outcome());
  await settle();
  assert.deepEqual(calls("first_frame_ready"), [{}]);
  assert.deepEqual(calls("recovery_notice"), [{}]);
  assert.equal(get("recovery-notice").hidden, true);
  assert.equal(get("header-status").textContent, "Connected");
  assert.equal(get("gateway-connect-btn").disabled, false);
});

test("validation distinguishes empty, rejected and valid endpoints from connecting", async (t) => {
  const { get, calls } = await openDesktop(t, {
    validate_gateway_url({ url }) {
      if (url !== connected.endpoint) throw new Error("loopback required");
      return { normalized_url: url, host: "localhost", port: 8000 };
    },
    connect_gateway: () => outcome(),
  });
  const input = get("gateway-url-input");
  const result = get("gateway-url-result");
  const validate = () => get("gateway-form").requestSubmit();
  validate();
  assert.match(result.textContent, /^Enter a gateway address to check\.$/);
  assert.deepEqual(calls("validate_gateway_url"), []);
  input.value = "https://example.test/";
  validate();
  await settle();
  assert.ok(result.classList.contains("is-invalid"));
  assert.match(result.textContent, /^Error: loopback required$/);
  input.value = connected.endpoint;
  validate();
  await settle();
  assert.equal(
    result.textContent,
    `This address is on this computer: ${connected.endpoint}. Choose Connect to try it.`
  );
  assert.ok(!result.classList.contains("is-invalid"));
  assert.deepEqual(calls("connect_gateway"), []);
  get("gateway-connect-btn").click();
  assert.equal(get("gateway-connect-btn").disabled, true);
  assert.equal(result.textContent, "Connecting...");
  assert.equal(result.className, "validation-result");
  await settle();
  assert.equal(get("gateway-connect-btn").disabled, false);
  assert.deepEqual(calls("connect_gateway"), [{ url: connected.endpoint }]);
  assert.equal(result.textContent, `Connected to ${connected.endpoint}. Loaded 0 chats.`);
  assert.equal(get("sr-live").textContent, "Connected to the gateway.");
});

test("Connect takes the focus back, unless the person has moved it", async (t) => {
  for (const moved of [false, true]) {
    const { document, get } = await openDesktop(t, {
      connect_gateway() {
        // A browser takes the focus from a button that is turned off.
        document.activeElement.blur();
        if (moved) get("gateway-url-input").focus();
        throw new Error("offline");
      },
    });
    document.querySelector('[data-view="gateway"]').click();
    get("gateway-connect-btn").focus();
    get("gateway-connect-btn").click();
    await settle();
    assert.equal(document.activeElement.id, moved ? "gateway-url-input" : "gateway-connect-btn");
  }
});

test("late validation cannot replace a newer rejection", async (t) => {
  const pending = Promise.withResolvers();
  const { get } = await openDesktop(t, {
    validate_gateway_url({ url }) {
      if (url === connected.endpoint) return pending.promise;
      throw new Error("loopback required");
    },
  });
  const input = get("gateway-url-input");
  input.value = connected.endpoint;
  get("gateway-form").requestSubmit();
  input.value = "https://example.test/";
  get("gateway-form").requestSubmit();
  await settle();
  pending.resolve({ normalized_url: connected.endpoint, host: "localhost", port: 8000 });
  await settle();
  const result = get("gateway-url-result");
  assert.match(result.textContent, /^Error: loopback required$/);
  assert.ok(!result.classList.contains("is-valid"));
});

test("editing a URL invalidates a pending rejection and the previous result", async (t) => {
  const pending = Promise.withResolvers();
  const { get, window } = await openDesktop(t, {
    validate_gateway_url: () => pending.promise,
  });
  const input = get("gateway-url-input");
  get("gateway-form").requestSubmit();
  assert.equal(get("gateway-url-result").hidden, false);
  input.value = "https://example.test/";
  input.dispatchEvent(new window.Event("input"));
  assert.equal(get("gateway-url-result").hidden, true);
  get("gateway-form").requestSubmit();
  input.value = connected.endpoint;
  input.dispatchEvent(new window.Event("input"));
  pending.reject(new Error("old rejection"));
  await settle();
  assert.equal(get("gateway-url-result").hidden, true);
  assert.doesNotMatch(get("gateway-url-result").textContent, /old rejection/);
});

test("an old validation cannot overwrite a new connection", async (t) => {
  const pending = Promise.withResolvers();
  const { get } = await openDesktop(t, {
    validate_gateway_url: () => pending.promise,
    connect_gateway: () => outcome(),
  });
  get("gateway-url-input").value = connected.endpoint;
  get("gateway-form").requestSubmit();
  get("gateway-connect-btn").click();
  await settle();
  pending.reject(new Error("late validation error"));
  await settle();
  assert.match(get("gateway-url-result").textContent, /Connected to/);
  assert.ok(!get("gateway-url-result").classList.contains("is-invalid"));
});

test("an empty connection response reconciles instead of reporting success", async (t) => {
  const { get, calls } = await openDesktop(t, { connect_gateway: () => null });
  get("gateway-connect-btn").click();
  await settle();
  assert.match(get("gateway-url-result").textContent, /The gateway did not confirm the connection\. Try again\./);
  assert.equal(calls("gateway_status").length, 2);
  assert.equal(get("header-status").textContent, "Not connected");
});

for (const live of [connected, standby, null]) {
  test(`failed connect reconciles ${live?.state ?? "unavailable"} status`, async (t) => {
    let first = true;
    const { get, calls } = await openDesktop(t, {
      gateway_status() {
        if (first) {
          first = false;
          return standby;
        }
        if (!live) throw new Error("status unavailable");
        return live;
      },
      connect_gateway() { throw new Error("unreachable"); },
    });
    get("gateway-connect-btn").click();
    await settle();
    assert.deepEqual(calls("connect_gateway"), [{ url: null }]);
    assert.equal(get("gateway-connect-btn").disabled, false);
    assert.match(get("gateway-url-result").textContent, /^Error: unreachable$/);
    assert.equal(get("header-status").textContent,
      live === connected ? "Connected" : live ? "Not connected" : "Disconnected");
  });
}

for (const failure of [false, true]) {
  test(`a later connection wins over a pending status ${failure ? "error" : "reply"}`, async (t) => {
    const pending = Promise.withResolvers();
    let first = true;
    const { get, emit } = await openDesktop(t, {
      gateway_status() {
        if (!first) return pending.promise;
        first = false;
        return standby;
      },
      connect_gateway() { throw new Error("offline"); },
    });
    get("gateway-connect-btn").click();
    await settle();
    emit(attached, outcome());
    if (failure) pending.reject(new Error("late"));
    else pending.resolve(standby);
    await settle();
    assert.equal(get("header-status").textContent, "Connected");
    assert.equal(get("gw-state").textContent, "Connected");
    assert.equal(get("gateway-connect-btn").disabled, false);
  });
}

test("connecting in preview returns an actionable error and re-enables the control", async (t) => {
  const { get } = await openDesktop(t, null);
  get("gateway-connect-btn").click();
  await settle();
  assert.match(get("gateway-url-result").textContent, /This works only in the Reformed Agent Desktop app\./);
  assert.equal(get("gateway-connect-btn").disabled, false);
  assert.equal(get("header-status").textContent, "Preview mode");
});
