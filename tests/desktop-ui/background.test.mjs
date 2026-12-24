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
  assert.deepEqual(calls("save_background"), []);
  get("background-keep").click();
  assert.equal(get("background-stop").disabled, true);
  get("background-stop").click();
  await settle();
  assert.deepEqual(calls("save_background"), [{ keep: true }]);
  assert.equal(panel.parentElement.id, "view-gateway");
  assert.equal(get("background-saved").hidden, false);
  assert.match(get("background-saved").textContent, /Keep running/);
  get("background-stop").click();
  await settle();
  assert.equal(get("background-stop").getAttribute("aria-pressed"), "true");
  assert.match(get("background-saved").textContent, /Stop with the window/);
  assert.deepEqual(calls("connect_gateway"), []);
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
  assert.match(get("background-error").textContent, /No verified peer.*private engine/);
  get("background-stop").click();
  await settle();
  assert.match(get("background-result").textContent, /try again/);
  assert.equal(get("background-stop").disabled, false);
  assert.equal(get("background-saved").hidden, true);
  get("background-stop").click();
  await settle();
  assert.deepEqual(calls("save_background"), [{ keep: false }, { keep: false }]);
});
