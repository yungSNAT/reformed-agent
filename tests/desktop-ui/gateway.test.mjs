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
  assert.equal(get("gw-state").textContent, "connected");
  assert.equal(get("header-status").textContent, "Connected");
  assert.equal(get("gateway-url-input").value, connected.endpoint);
  assert.deepEqual(calls("first_frame_ready"), [{}]);
});

test("status events update accessibility, connection state and badges", async (t) => {
  const { get, emit } = await openDesktop(t);
  for (const [state, label, variant] of [
    ["starting", "Starting engine", "neutral"],
    ["connecting", "Connecting", "neutral"],
    ["connected", "Connected", "ok"],
    ["restarting", "Restarting", "external"],
    ["stopped", "Stopped", "error"],
    ["disconnected", "Disconnected", "error"],
    ["standby", "Standby", "neutral"],
  ]) {
    emit(status, { ...standby, state, detail: "Status: " + state });
    assert.equal(get("header-status").textContent, label);
    assert.ok(get("header-status").classList.contains("badge-" + variant));
    assert.equal(get("sr-live").textContent, "Status: " + state);
    assert.equal(get("gw-state").textContent, state);
  }
  emit(status, null);
  emit(attached, "malformed");
  assert.equal(get("header-status").textContent, "Standby");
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
  assert.match(result.textContent, /Enter a loopback/);
  assert.deepEqual(calls("validate_gateway_url"), []);
  input.value = "https://example.test/";
  validate();
  await settle();
  assert.ok(result.classList.contains("is-invalid"));
  assert.match(result.textContent, /Rejected: .*loopback/);
  input.value = connected.endpoint;
  validate();
  await settle();
  assert.match(result.textContent, /Valid loopback.*port 8000/);
  assert.ok(!result.classList.contains("is-invalid"));
  assert.deepEqual(calls("connect_gateway"), []);
  get("gateway-connect-btn").click();
  assert.equal(get("gateway-connect-btn").disabled, true);
  await settle();
  assert.equal(get("gateway-connect-btn").disabled, false);
  assert.deepEqual(calls("connect_gateway"), [{ url: connected.endpoint }]);
  assert.match(result.textContent, /Connected to .*0 session/);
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
  assert.match(result.textContent, /Rejected: .*loopback/);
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
  assert.match(get("gateway-url-result").textContent, /Missing gateway connection result/);
  assert.equal(calls("gateway_status").length, 2);
  assert.equal(get("header-status").textContent, "Standby");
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
    assert.match(get("gateway-url-result").textContent, /Connection failed: .*unreachable/);
    assert.equal(get("header-status").textContent,
      live === connected ? "Connected" : live ? "Standby" : "Disconnected");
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
    assert.equal(get("gw-state").textContent, "connected");
    assert.equal(get("gateway-connect-btn").disabled, false);
  });
}

test("connecting in preview returns an actionable error and re-enables the control", async (t) => {
  const { get } = await openDesktop(t, null);
  get("gateway-connect-btn").click();
  await settle();
  assert.match(get("gateway-url-result").textContent, /IPC is unavailable/);
  assert.equal(get("gateway-connect-btn").disabled, false);
  assert.equal(get("header-status").textContent, "Preview mode");
});
