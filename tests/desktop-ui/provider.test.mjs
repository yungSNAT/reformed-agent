// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import { history, openDesktop, outcome, ready, settings, settle } from "./shell.mjs";

const attached = "desktop://gateway-connected";
const key = "test-key-4242";
const notice = { visible: true, blocking: false, reason: "no_model" };
const custom = { slug: "custom", source: "configured", models: [] };
const chat = (id, model = null) => ({
  session_id: id,
  override: { model, reasoning_effort: null },
  supported_efforts: [],
});

async function open(t, commands = {}) {
  const desktop = await openDesktop(t, {
    list_sessions: () => ({ sessions: [], next_offset: null }),
    save_provider_key: () => ({ valid: true, onboarding: ready }),
    session_settings: ({ sessionId }) =>
      settings({ providers: [custom], session: sessionId && chat(sessionId) }),
    ...commands,
  });
  const { document, emit, get, window } = desktop;
  emit(attached, outcome({ active_session: history("current"), onboarding: notice }));
  await settle();
  // jsdom, like a browser, gives no focus to a field in a hidden view.
  document.querySelector('[data-view="gateway"]').click();
  const result = get("provider-result");
  return {
    ...desktop,
    result,
    choose(provider) {
      const select = get("provider-select");
      select.value = provider;
      assert.equal(select.value, provider, "the list must offer the provider");
      select.dispatchEvent(new window.Event("change", { bubbles: true }));
    },
    submit(model = "", makeDefault = false) {
      get("provider-default").checked = makeDefault;
      if (!get("provider-key").disabled) get("provider-key").value = key;
      get("provider-model").value = model;
      get("provider-check-btn").focus();
      get("provider-form").requestSubmit();
    },
    assertNoKey() {
      const fields = Array.from(document.querySelectorAll("input, textarea, select"));
      const shown = [document.documentElement.outerHTML, ...fields.map(({ value }) => value)];
      assert.ok(!shown.some((text) => text.includes(key)), "the page must not hold the key");
    },
    assertResult(text, variant) {
      assert.equal(result.hidden, false);
      assert.equal(result.textContent, text);
      assert.equal(result.classList.contains("is-valid"), variant === "is-valid");
      assert.equal(result.classList.contains("is-invalid"), variant === "is-invalid");
    },
  };
}

for (const [name, answer, text, variant] of [
  ["accepted", () => ({ valid: true, onboarding: ready }), "Key checked and saved.", "is-valid"],
  [
    "refused",
    () => ({ valid: false, onboarding: notice }),
    "The provider refused this key. Nothing was saved.",
    "is-invalid",
  ],
  [
    "failed",
    () => { throw "Could not finish the check: <b>no route</b>"; },
    "Could not finish the check: <b>no route</b>",
    "is-invalid",
  ],
]) {
  test(`the page drops the key before and after a check that is ${name}`, async (t) => {
    const checking = Promise.withResolvers();
    const { assertNoKey, assertResult, calls, choose, document, get, result, scrolled, submit } =
      await open(t, { save_provider_key: () => checking.promise.then(answer) });
    choose("openai");
    submit();
    assert.equal(get("provider-key").value, "");
    assertNoKey();
    assertResult("Checking...");
    assert.equal(get("provider-select").disabled, true);
    assert.equal(get("provider-check-btn").disabled, true);
    // A browser drops the focus of a button once it is disabled; jsdom does not.
    get("provider-check-btn").blur();
    checking.resolve();
    await settle();
    assertNoKey();
    assertResult(text, variant);
    assert.deepEqual(scrolled, [
      ["provider-result", "Checking...", "nearest"],
      ["provider-result", text, "nearest"],
    ]);
    assert.equal(result.querySelector("b"), null);
    assert.equal(get("provider-select").disabled, false);
    assert.equal(document.activeElement, get("provider-check-btn"));
    assert.equal(get("onboarding-banner").hidden, name === "accepted");
    assert.deepEqual(calls("save_provider_key"), [{ provider: "openai", apiKey: key, model: null, makeDefault: false }]);
    assert.equal(calls("update_session_settings").length, 0);
  });
}

test("a key is masked, required and cleared with the result on a provider change", async (t) => {
  const { assertNoKey, calls, choose, get, result, submit } = await open(t);
  const field = get("provider-key");
  assert.equal(field.type, "password");
  assert.equal(field.getAttribute("autocomplete"), "off");
  choose("openai");
  get("provider-form").requestSubmit();
  assert.equal(calls("save_provider_key").length, 0);
  submit();
  await settle();
  assert.equal(result.hidden, false);
  field.value = key;
  choose("anthropic");
  assertNoKey();
  assert.equal(field.disabled, false);
  assert.equal(result.hidden, true);
  assert.equal(result.textContent, "");
});

test("Ollama takes no key and says how its check went", async (t) => {
  let valid = true;
  const { assertResult, calls, choose, get, submit } = await open(t, {
    save_provider_key: () => ({ valid, onboarding: ready }),
  });
  assert.equal(get("provider-select").value, "ollama");
  assert.equal(get("provider-key").disabled, true);
  const hint = () => get("provider-key-hint").textContent.trim();
  assert.equal(hint(), "Ollama on this computer needs no key.");
  submit();
  await settle();
  assertResult("Ollama answered. No key is needed.", "is-valid");
  assert.deepEqual(calls("save_provider_key"), [
    { provider: "ollama", apiKey: "", model: null, makeDefault: false },
  ]);
  valid = false;
  submit();
  await settle();
  assertResult("Ollama refused the check. Nothing was saved.", "is-invalid");
  choose("openai");
  assert.equal(get("provider-key").disabled, false);
  assert.match(hint(), /^Saved in this profile on this computer\./);
  choose("ollama");
  assert.equal(get("provider-key").disabled, true);
  assert.equal(hint(), "Ollama on this computer needs no key.");
});

test("configured providers join the list once and as text", async (t) => {
  const markup = '<img src="x">';
  const { choose, get } = await open(t, {
    session_settings: () => settings({
      providers: [
        custom,
        { slug: markup, source: "configured", models: [] },
        { slug: "openai", source: "configured", models: [] },
        { slug: "groq", source: "env", models: [] },
      ],
    }),
  });
  get("new-chat-btn").click();
  await settle();
  const select = get("provider-select");
  assert.deepEqual(Array.from(select.options, ({ value }) => value), [
    "ollama", "openai", "anthropic", "openrouter", "custom", markup,
  ]);
  assert.equal(select.options[5].textContent, markup);
  assert.equal(select.querySelector("img"), null);
  choose("custom");
  assert.equal(get("provider-key").disabled, false);
});

for (const typed of ["gpt-5", " openai:gpt-5 "]) {
  test(`the typed model '${typed}' is checked, then set for the chat`, async (t) => {
    const { assertResult, calls, choose, get, submit } = await open(t, {
      update_session_settings: ({ value }) => ({ session: chat("current", value), error: null }),
    });
    choose("openai");
    submit(typed);
    await settle();
    assert.equal(calls("save_provider_key")[0].model, "gpt-5");
    assert.deepEqual(calls("update_session_settings"), [
      { sessionId: "current", setting: "model", value: "openai:gpt-5" },
    ]);
    assert.equal(get("chat-model").value, "openai:gpt-5");
    assertResult("Key checked and saved. This chat now uses openai:gpt-5.", "is-valid");
  });
}

test("a refused model is reported beside the saved key", async (t) => {
  const { assertResult, choose, submit } = await open(t, {
    update_session_settings: () => ({ session: chat("current"), error: "not in the registry" }),
  });
  choose("openai");
  submit("gpt-5");
  await settle();
  assertResult(
    "Key checked and saved. The chat's model did not change. " +
      "Could not change this setting: not in the registry.",
    "is-invalid"
  );
});

test("a model waits for settings that did not load and never reaches another chat", async (t) => {
  let broken = true;
  let answer = { valid: true, onboarding: ready };
  const { assertResult, calls, choose, get, submit } = await open(t, {
    save_provider_key: () => answer,
    session_settings({ sessionId }) {
      if (broken) throw "no catalogue";
      return settings({ session: sessionId && chat(sessionId) });
    },
    update_session_settings: ({ value }) => ({ session: chat("current", value), error: null }),
  });
  choose("openai");
  submit("gpt-5");
  await settle();
  assertResult(
    "Key checked and saved. The chat's model did not change. " +
      "Could not load the model settings: no catalogue. " +
      "Open the chat again or choose New chat to retry.",
    "is-invalid"
  );
  assert.equal(calls("update_session_settings").length, 0);

  broken = false;
  submit("gpt-5");
  await settle();
  assertResult("Key checked and saved. This chat now uses openai:gpt-5.", "is-valid");
  assert.equal(calls("update_session_settings").length, 1);

  const checking = Promise.withResolvers();
  answer = checking.promise;
  submit("gpt-5-mini");
  get("new-chat-btn").click();
  await settle();
  checking.resolve({ valid: true, onboarding: ready });
  await settle();
  assertResult("Key checked and saved. The chat's model did not change.", "is-invalid");
  assert.equal(calls("update_session_settings").length, 1);
});

test("a key check during another setting's save leaves the model alone and gives no old reason", async (t) => {
  const { assertResult, calls, choose, document, get, submit, window } = await open(t, {
    session_settings: () => settings({
      providers: [custom], session: { ...chat("current"), supported_efforts: ["low", "high"] },
    }),
    update_session_settings: ({ value }) =>
      value === "low" ? { session: chat("current"), error: "refused" } : new Promise(() => {}),
  });
  const effort = get("chat-effort");
  const pick = (value) => {
    effort.value = value;
    effort.dispatchEvent(new window.Event("change", { bubbles: true }));
  };
  pick("low");
  await settle();
  assert.match(get("chat-settings-error").textContent, /refused/);
  pick("high");
  document.querySelector('[data-view="gateway"]').click();
  choose("openai");
  submit("gpt-5");
  await settle();
  assertResult("Key checked and saved. The chat's model did not change.", "is-invalid");
  assert.equal(calls("update_session_settings").length, 2);
});

test("a key check that ends during a model save leaves that choice alone", async (t) => {
  const saving = Promise.withResolvers();
  const { assertResult, calls, choose, get, submit, window } = await open(t, {
    session_settings: () => settings({
      providers: [{ ...custom, models: ["one"] }], session: chat("current"),
    }),
    update_session_settings: () => saving.promise,
  });
  get("chat-model").value = "custom:one";
  get("chat-model").dispatchEvent(new window.Event("change", { bubbles: true }));
  choose("openai");
  submit("gpt-5");
  await settle();
  assertResult("Key checked and saved. The chat's model did not change.", "is-invalid");
  saving.resolve({ session: chat("current", "custom:one"), error: null });
  await settle();
  assert.deepEqual(calls("update_session_settings").map(({ value }) => value), ["custom:one"]);
  assert.equal(get("chat-model").value, "custom:one");
});

for (const [name, answer] of [
  ["succeeds", (pending) => pending.resolve({ session: chat("current", "openai:gpt-5"), error: null })],
  ["fails", (pending) => pending.reject("late")],
]) {
  test(`a model save that ${name} after the chat changed claims nothing about either`, async (t) => {
    const saving = Promise.withResolvers();
    const { assertResult, choose, get, submit } = await open(t, {
      update_session_settings: () => saving.promise,
    });
    choose("openai");
    submit("gpt-5");
    await settle();
    get("new-chat-btn").click();
    await settle();
    answer(saving);
    await settle();
    assertResult("Key checked and saved.", "is-valid");
  });
}

test("a saved key still points to the default model whilst none is set", async (t) => {
  const { assertResult, choose, get, submit } = await open(t, {
    save_provider_key: () => ({ valid: true, onboarding: notice }),
    update_session_settings: ({ value }) => ({ session: chat("current", value), error: null }),
  });
  const advice = " To set the default model, name it, tick ‘Use as the default model’ and check again.";
  choose("openai");
  submit();
  await settle();
  assertResult("Key checked and saved." + advice, "is-valid");
  submit("gpt-5");
  await settle();
  assertResult("Key checked and saved. This chat now uses openai:gpt-5." + advice, "is-valid");
  assert.equal(get("onboarding-banner").hidden, false);
});

test("the first model named becomes the default, which an open chat follows", async (t) => {
  let model = "";
  const { assertResult, calls, choose, get, result, window } = await open(t, {
    save_provider_key: () => {
      model = "gpt-5";
      return { valid: true, default_error: null, onboarding: ready };
    },
    session_settings: ({ sessionId }) =>
      settings({ provider: model && "openai", model, session: sessionId && chat(sessionId) }),
  });
  const box = get("provider-default");
  assert.equal(box.checked, true, "ticked whilst there is no default");
  assert.equal(box.labels[0].textContent.trim(), "Use as the default model");
  choose("openai");
  get("provider-key").value = key;
  get("provider-model").value = "gpt-5";
  get("provider-form").dispatchEvent(new window.Event("submit", { cancelable: true }));
  await settle();
  assert.equal(calls("save_provider_key")[0].makeDefault, true);
  assertResult("Key checked and saved. The default model is now openai:gpt-5.", "is-valid");
  assert.equal(result.hidden, false);
  assert.equal(calls("update_session_settings").length, 0);
  assert.equal(get("chat-model").options[0].textContent, "Default (openai:gpt-5)");
  assert.equal(box.checked, false, "the next model is for its chat alone");
  assert.equal(get("onboarding-banner").hidden, true);
});

test("a chat with a model of its own also takes the new default", async (t) => {
  const { assertResult, calls, choose, submit } = await open(t, {
    session_settings: () => settings({ session: chat("current", "openai:old") }),
    update_session_settings: ({ value }) => ({ session: chat("current", value), error: null }),
  });
  choose("openai");
  submit("gpt-5", true);
  await settle();
  assertResult(
    "Key checked and saved. The default model is now openai:gpt-5. This chat now uses openai:gpt-5.",
    "is-valid"
  );
  assert.equal(calls("update_session_settings")[0].value, "openai:gpt-5");
});

test("a default model that did not save is reported and changes no chat", async (t) => {
  const { assertResult, calls, choose, get, submit } = await open(t, {
    save_provider_key: () => ({ valid: true, default_error: "it is managed", onboarding: notice }),
  });
  choose("openai");
  submit("gpt-5", true);
  await settle();
  assertResult(
    "Key checked and saved. The default model did not change: it is managed.",
    "is-invalid"
  );
  assert.equal(calls("update_session_settings").length, 0);
  assert.equal(get("provider-default").checked, true, "ready for another try");
});

test("a ticked box without a model says what is missing", async (t) => {
  const { assertResult, choose, submit } = await open(t);
  choose("openai");
  submit("", true);
  await settle();
  assertResult(
    "Key checked and saved. To set the default model, name it, tick ‘Use as the default model’ and check again.",
    "is-valid"
  );
});

test("the setup notice chooses the provider that the default model needs", async (t) => {
  let provider = "openai";
  const { choose, document, get } = await open(t, {
    session_settings: () => settings({ provider, model: "some-model" }),
  });
  get("onboarding-gateway-btn").click();
  assert.equal(get("provider-select").value, "openai");
  assert.equal(get("provider-key").disabled, false);
  assert.equal(document.activeElement, get("provider-select"));
  get("provider-key").value = key;
  get("onboarding-gateway-btn").click();
  assert.equal(get("provider-key").value, key, "a key typed for that provider stays");
  provider = "unlisted";
  get("new-chat-btn").click();
  await settle();
  choose("anthropic");
  get("onboarding-gateway-btn").click();
  assert.equal(get("provider-select").value, "anthropic");
});

test("the Gateway view, its form and the endpoint help have names of their own", async (t) => {
  const { document, get } = await open(t);
  assert.equal(get("view-gateway").getAttribute("aria-label"), "Gateway");
  assert.equal(get("view-gateway").hasAttribute("aria-labelledby"), false);
  assert.equal(get(get("provider-form").getAttribute("aria-labelledby")).textContent, "Model provider");
  assert.equal(get("provider-select").hasAttribute("aria-describedby"), false);
  const help = document.querySelector(".own-endpoint");
  assert.equal(help.open, false);
  assert.equal(help.querySelector("summary").textContent, "Use your own provider");
  assert.deepEqual(Array.from(help.querySelectorAll("pre"), (line) => line.textContent), [
    "reformed config set llm_providers.custom.base_url ADDRESS",
    "reformed config set llm_providers.custom.api_key_env CUSTOM_API_KEY",
  ]);
  const { DOCUMENT_POSITION_FOLLOWING } = document;
  assert.ok(get("provider-result").compareDocumentPosition(help) & DOCUMENT_POSITION_FOLLOWING);
});

test("the setup notice opens the provider card at its first field", async (t) => {
  const { document, get } = await open(t);
  assert.equal(
    get("onboarding-reason").textContent,
    "No default model is set. Under Model provider in Gateway, name a model and tick " +
      "‘Use as the default model’."
  );
  assert.match(get("onboarding-gateway-btn").textContent, /Set up provider/);
  get("onboarding-gateway-btn").click();
  assert.equal(get("view-gateway").hidden, false);
  assert.equal(document.activeElement, get("provider-select"));
});
