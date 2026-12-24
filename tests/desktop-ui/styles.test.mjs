import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { openDesktop } from "./shell.mjs";

const css = readFileSync(new URL("../../desktop/ui/styles.css", import.meta.url), "utf8");

test("the stylesheet marks fields that are off, cut names and separate tool calls", async (t) => {
  const { document, get, window } = await openDesktop(t);
  const sheet = document.createElement("style");
  sheet.textContent = css;
  document.head.append(sheet);
  const style = (el) => window.getComputedStyle(el);

  const [off, on] = [get("provider-key"), get("provider-model")];
  assert.equal(off.disabled, true);
  assert.notEqual(style(off).backgroundColor, style(on).backgroundColor);
  assert.notEqual(style(off).color, style(on).color);

  assert.equal(style(get("chat-model")).textOverflow, "ellipsis");
  const share = (id) => Number(style(get(id).parentElement).flexGrow);
  assert.ok(share("chat-model") > share("chat-effort"));

  const calls = document.createElement("div");
  calls.className = "tool-calls";
  calls.innerHTML = "<ol><li></li><li></li></ol>";
  document.body.append(calls);
  const [first, second] = calls.querySelectorAll("li");
  assert.notEqual(style(first).marginTop, style(second).marginTop);
});
