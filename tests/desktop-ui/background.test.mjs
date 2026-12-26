// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import assert from "node:assert/strict";
import test from "node:test";
import { info, openDesktop, settle, standby } from "./shell.mjs";

test("an unanswered profile discloses side effects and saves only an explicit next-launch choice", async (t) => {
  const { get, calls } = await openDesktop(t, {
    app_info: () => ({ ...info, background: "ask" }),
    save_background: () => {},
  });
  const panel = get("background-choice");
  assert.equal(panel.hidden, false);
  assert.equal(panel.parentElement.id, "main-content");
  assert.match(panel.textContent, /messaging platforms/);
  assert.match(panel.textContent, /reformed gateway stop/);
  assert.match(
    panel.textContent.replace(/\s+/g, " "),
    /shared gateway is already running, the app joins it whichever choice you make, and leaves it running when it closes\./
  );
  assert.doesNotMatch(panel.textContent, /starts\s+or joins/);
  assert.deepEqual(calls("save_background"), []);
  get("background-keep").click();
  assert.equal(get("background-stop").disabled, true);
  get("background-stop").click();
  await settle();
  assert.deepEqual(calls("save_background"), [{ keep: true }]);
  assert.equal(panel.parentElement.id, "view-gateway");
  assert.equal(get("background-saved").hidden, false);
  assert.equal(
    get("background-saved").textContent,
    "Keep running applies the next time you open the app. You can change this in Gateway. Nothing changes in this window."
  );
  get("background-stop").click();
  await settle();
  assert.equal(get("background-stop").getAttribute("aria-pressed"), "true");
  assert.equal(
    get("background-saved").textContent,
    "Stop with the window applies the next time you open the app, unless this profile\u2019s shared gateway is already running then. You can change this in Gateway. Nothing changes in this window."
  );
  assert.deepEqual(calls("connect_gateway"), []);
});

test("the keyboard stays near the choice after it is saved or fails", async (t) => {
  let fail = false;
  const { document, get } = await openDesktop(t, {
    app_info: () => ({ ...info, background: "ask" }),
    save_background() {
      // A browser takes the focus off a button that is turned off. jsdom does not.
      document.activeElement.blur();
      if (fail) throw new Error("private detail");
    },
  });
  const press = async (id) => {
    get(id).focus();
    get(id).click();
    await settle();
    return document.activeElement.id;
  };
  fail = true;
  assert.equal(await press("background-keep"), "background-keep", "to try again");
  fail = false;
  assert.equal(await press("background-keep"), "main-content", "the question left this page");
  document.querySelector('.nav-btn[data-view="gateway"]').click();
  assert.equal(await press("background-stop"), "background-stop", "still in Gateway");

  // Someone who moved on during the save stays where they are.
  get("background-keep").click();
  get("theme-toggle").focus();
  await settle();
  assert.equal(document.activeElement.id, "theme-toggle");
});

test("explicit launch modes never prompt and saved choices stay in Gateway", async (t) => {
  for (const background of [null, "stop", "keep"]) {
    const { get, calls } = await openDesktop(t, { app_info: () => ({ ...info, background }) });
    assert.equal(get("background-choice").hidden, background === null);
    if (background) {
      assert.equal(get("background-choice").parentElement.id, "view-gateway");
      assert.equal(get("background-" + background).getAttribute("aria-pressed"), "true");
    }
    assert.deepEqual(calls("save_background"), []);
  }
});

test("save failures leave refusal available and fallback is visible outside Gateway", async (t) => {
  let first = true;
  const { get, calls } = await openDesktop(t, {
    app_info: () => ({ ...info, background: "ask" }),
    gateway_status: () => ({ ...standby, background_error: "No verified peer." }),
    save_background() {
      if (first) {
        first = false;
        throw new Error("private detail");
      }
    },
  });
  assert.equal(
    get("background-error").textContent,
    "No verified peer. The app tried a private gateway instead. The shared gateway may still be running."
  );
  get("background-stop").click();
  await settle();
  assert.equal(
    get("background-result").textContent,
    "Could not save this choice. Check that you can write to the profile folder, then try again."
  );
  assert.equal(get("background-stop").disabled, false);
  assert.equal(get("background-saved").hidden, true);
  get("background-stop").click();
  await settle();
  assert.deepEqual(calls("save_background"), [{ keep: false }, { keep: false }]);
});
