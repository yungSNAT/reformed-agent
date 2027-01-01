// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import { setTimeout as pause } from "node:timers/promises";
import test from "node:test";
import { settle } from "./shell.mjs";
import { openChat, said, unsent } from "./waiting.mjs";

async function open(t, commands) {
  const desktop = await openChat(t, commands);
  const { document, get, window } = desktop;
  // jsdom draws nothing. The stand-in records what the page asks of it.
  const drawn = [];
  window.createImageBitmap = async ({ name }) => {
    if (name === "odd.png") throw new Error("cannot be decoded");
    const [width, height] = name === "small.png" ? [40, 20] : [4000, 2000];
    return { width, height, close: () => drawn.push(`${name} closed`) };
  };
  window.HTMLCanvasElement.prototype.getContext = () => ({
    drawImage: (_, ...place) => drawn.push(place),
  });
  window.HTMLCanvasElement.prototype.toDataURL = function () {
    return `data:image/png;${this.width}x${this.height}`;
  };
  const file = (name, { type = "image/png", size } = {}) => {
    const made = new window.File([name], name, { type });
    if (size) Object.defineProperty(made, "size", { value: size });
    return made;
  };
  const read = async () => {
    await settle();
    // jsdom reads a file with timers of its own.
    while (get("chat-send-btn").disabled) await pause(1);
    await settle();
  };
  const choose = async (...files) => {
    const input = get("chat-image-files");
    Object.defineProperty(input, "files", { value: files, configurable: true });
    input.dispatchEvent(new window.Event("change"));
    await read();
  };
  const paste = async (files, target = get("chat-input")) => {
    const event = new window.Event("paste", { bubbles: true, cancelable: true });
    event.clipboardData = { files };
    target.dispatchEvent(event);
    await read();
    assert.equal(event.defaultPrevented, false, "any text is pasted too");
  };
  const names = () => [...get("chat-images").querySelectorAll("span")].map((el) => el.textContent);
  const problem = () => (get("chat-error").hidden ? "" : get("chat-error").textContent);
  return { ...desktop, choose, document, drawn, file, names, paste, problem };
}

const base64 = (text) => Buffer.from(text).toString("base64");

test("chosen and pasted images go with the next message only", async (t) => {
  const { calls, choose, end, file, get, names, paste, rows, send } = await open(t);
  let opened = 0;
  get("chat-image-files").addEventListener("click", () => (opened += 1));
  get("chat-attach-btn").click();
  assert.equal(opened, 1);
  assert.equal(get("chat-images").hidden, true);

  await choose(file("a.png"), file("b.png"));
  assert.equal(said({ get }), "Attached a.png, b.png.");
  await paste([file("c.png")]);
  assert.deepEqual(names(), ["a.png", "b.png", "c.png"]);
  assert.equal(get("chat-images").hidden, false);
  assert.equal(get("chat-images-hint").hidden, false);

  get("chat-images").querySelectorAll("button")[1].click();
  assert.deepEqual(names(), ["a.png", "c.png"]);
  assert.equal(said({ get }), "Removed b.png.");

  await send("look");
  assert.deepEqual(calls("send_message")[0].images, [base64("a.png"), base64("c.png")]);
  assert.deepEqual(names(), []);
  assert.equal(get("chat-images-hint").hidden, true);
  assert.equal(rows()[0][0], "lookAttached: a.png, c.png");
  await end();
  await send("next");
  assert.equal("images" in calls("send_message")[1], false);
});

test("an image pasted outside the message box goes to it, except from another field", async (t) => {
  const { choose, document, file, get, names, paste } = await open(t);
  get("chat-attach-btn").focus();
  await paste([file("a.png")], document.body);
  assert.deepEqual(names(), ["a.png"]);
  assert.equal(document.activeElement, get("chat-input"));
  await paste([file("b.png")], get("sessions-search"));
  await paste([]);
  await choose();
  document.querySelector('[data-view="gateway"]').click();
  await paste([file("c.png")], document.body);
  assert.deepEqual(names(), ["a.png"]);
});

test("a preview is a small copy, and an image without one still goes", async (t) => {
  const { calls, choose, drawn, file, get, names, send } = await open(t);
  await choose(file("big.png"), file("small.png"), file("odd.png"));
  const previews = [...get("chat-images").querySelectorAll("img")].map(({ src }) => src);
  assert.deepEqual(previews, ["data:image/png;132x132", "data:image/png;40x20"]);
  // The middle of the picture, scaled to fill the square. A small one keeps its size.
  assert.deepEqual(drawn, [
    [-66, 0, 264, 132],
    "big.png closed",
    [0, 0, 40, 20],
    "small.png closed",
  ]);
  assert.deepEqual(names(), ["big.png", "small.png", "odd.png"]);
  await send("look");
  assert.deepEqual(
    calls("send_message")[0].images,
    ["big.png", "small.png", "odd.png"].map(base64)
  );
});

test("images dropped on the chat are attached, and no dropped file opens in the window", async (t) => {
  const { document, file, get, names, window } = await open(t);
  const drag = async (kind, { types = ["Files"], files = [], relatedTarget = null } = {}) => {
    const event = new window.Event(kind, { bubbles: true, cancelable: true });
    Object.assign(event, { dataTransfer: { types, files, dropEffect: "" }, relatedTarget });
    document.body.dispatchEvent(event);
    await settle();
    while (get("chat-send-btn").disabled) await pause(1);
    return [event.defaultPrevented, event.dataTransfer.dropEffect];
  };
  const marked = () => get("chat-form").classList.contains("drop-target");
  assert.deepEqual(await drag("dragover"), [true, "copy"]);
  assert.equal(marked(), true);
  await drag("dragleave", { relatedTarget: get("chat-form") });
  assert.equal(marked(), true, "still over the window");
  await drag("dragleave");
  assert.equal(marked(), false);
  await drag("dragover");
  assert.deepEqual(await drag("drop", { files: [file("a.png")] }), [true, ""]);
  assert.equal(marked(), false);
  assert.deepEqual(names(), ["a.png"]);

  // Text keeps the browser's own way to move it.
  assert.deepEqual(await drag("dragover", { types: ["text/plain"] }), [false, ""]);
  assert.deepEqual(await drag("drop", { types: ["text/plain"] }), [false, ""]);

  get("link-dialog").showModal();
  assert.deepEqual(await drag("dragover"), [true, "none"]);
  get("link-dialog").close();
  document.querySelector('[data-view="gateway"]').click();
  assert.deepEqual(await drag("dragover"), [true, "none"]);
  assert.equal(marked(), false);
  assert.deepEqual(await drag("drop", { files: [file("b.png")] }), [true, ""]);
  assert.deepEqual(names(), ["a.png"]);
});

test("a message that failed after the person left its chat names its images and brings them back", async (t) => {
  let refuse;
  const desktop = await open(t, {
    send_message: () => new Promise((_, reject) => (refuse = reject)),
  });
  const { button, choose, file, names, open: openSaved, send } = desktop;
  await choose(file("a.png"));
  await send("look");
  await openSaved("other");
  refuse("busy");
  await settle();
  assert.deepEqual(unsent(desktop)[0].slice(1), ["look", "Attached: a.png"]);
  await openSaved("current");
  button("lookAttached: a.png", "Edit message").click();
  assert.deepEqual(names(), ["a.png"]);
});

test("an image that the gateway would refuse is not attached", async (t) => {
  const { choose, file, names, problem } = await open(t);
  await choose(file("notes.txt", { type: "text/plain" }), file("a.png"));
  assert.equal(problem(), "\u2018notes.txt\u2019 is not a PNG, JPEG, GIF, WebP or BMP image.");
  const MB = 1024 * 1024;
  await choose(file("huge.png", { size: 25 * MB + 1 }));
  assert.equal(problem(), "\u2018huge.png\u2019 is larger than 25 MB.");
  await choose(file("b.png", { size: 25 * MB }), file("c.png", { size: 25 * MB }), file("d.png", { size: 14 * MB }));
  assert.equal(problem(), "A message takes up to 16 images and 64 MB in all.");
  assert.deepEqual(names(), ["a.png", "b.png", "c.png"]);
  await choose(...Array.from({ length: 14 }, (_, i) => file(`${i}.png`)));
  assert.equal(problem(), "A message takes up to 16 images and 64 MB in all.");
  assert.equal(names().length, 16);
});

test("Send waits for images that are being read, and one that cannot be is reported", async (t) => {
  const { calls, file, get, names, problem, window } = await open(t);
  const readers = [];
  window.FileReader = class extends window.EventTarget {
    readAsDataURL() {
      readers.push(this);
    }
  };
  const input = get("chat-image-files");
  Object.defineProperty(input, "files", { value: [file("a.png")], configurable: true });
  input.dispatchEvent(new window.Event("change"));
  await settle();
  // A second choice during the read waits for the first.
  Object.defineProperty(input, "files", { value: [file("b.png")], configurable: true });
  input.dispatchEvent(new window.Event("change"));
  await settle();
  assert.equal(readers.length, 1);
  assert.equal(get("chat-send-btn").disabled, true);
  get("chat-input").value = "look";
  get("chat-form").dispatchEvent(new window.Event("submit", { cancelable: true }));
  assert.equal(calls("send_message").length, 0);
  readers[0].dispatchEvent(new window.Event("error"));
  await settle();
  assert.equal(problem(), "\u2018a.png\u2019 could not be read. Attach it again.");
  assert.deepEqual(names(), []);
  assert.equal(readers.length, 2);
  assert.equal(get("chat-send-btn").disabled, true);
  readers[1].result = "data:image/png;base64,Yg==";
  readers[1].dispatchEvent(new window.Event("load"));
  await settle();
  assert.deepEqual(names(), ["b.png"]);
  assert.equal(get("chat-send-btn").disabled, false);
});

test("a message that did not go gives its text and images back", async (t) => {
  const { choose, file, get, names, problem, rows, send } = await open(t, {
    send_message() {
      throw "unsupported image";
    },
  });
  await choose(file("a.png"));
  await send("look");
  assert.equal(problem(), "unsupported image");
  assert.equal(get("chat-input").value, "look");
  assert.deepEqual(names(), ["a.png"]);
  assert.deepEqual(rows(), []);
});

test("a failed message keeps its images when another picture is already attached", async (t) => {
  let refuse;
  const { button, choose, file, names, send } = await open(t, {
    send_message: () => new Promise((_, reject) => (refuse = reject)),
  });
  await choose(file("a.png"));
  await send("look");
  await choose(file("b.png"));
  refuse("busy");
  await settle();
  assert.deepEqual(names(), ["b.png"]);
  button("lookAttached: a.png", "Edit message").click();
  assert.deepEqual(names(), ["a.png", "b.png"]);
});

test("a message that waits for a reply keeps its images until it goes", async (t) => {
  const { calls, choose, end, file, send } = await open(t);
  await send("first");
  await choose(file("a.png"));
  await send("second");
  await end();
  assert.deepEqual(calls("send_message").at(-1).images, [base64("a.png")]);
  assert.equal(calls("send_message").at(-1).text, "second");
});
