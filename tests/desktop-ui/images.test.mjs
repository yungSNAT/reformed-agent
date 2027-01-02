// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// Images in the message box: how they get there, and what a person can do with them.

import assert from "node:assert/strict";
import test from "node:test";
import { drop, openImages, paste, PNG, until } from "./images.mjs";
import { newProfile } from "./unsent.mjs";

const MB = 1024 * 1024;

test("a pasted image shows in the message box and goes with the message", async (t) => {
  const profile = newProfile();
  const app = await openImages(t, profile);
  const event = paste(app, [app.file("shot.png")]);
  assert.equal(event.defaultPrevented, true);
  await until(() => app.get("sr-live").textContent === "1 image added.");
  assert.deepEqual(app.names(), ["shot.png"]);
  const [picture] = app.get("chat-images").querySelectorAll("img");
  assert.equal(picture.src, `data:image/png;base64,${PNG}`);
  assert.equal(picture.alt, "", "the name is beside it");
  assert.equal(picture.draggable, false);

  await app.send("Look");
  assert.deepEqual(app.sent(), [["current", "Look", [PNG]]]);
  assert.deepEqual(app.names(), []);
  assert.equal(app.get("chat-images").hidden, true);
  const [shown] = app.get("chat-transcript").querySelectorAll("img");
  assert.deepEqual([shown.src, shown.alt], [picture.src, "shot.png"]);
  await app.end("complete");
  await app.send("Next");
  assert.deepEqual(app.sent()[1], ["current", "Next", undefined]);
});

test("a paste with text pastes the text, also when it has a picture of it", async (t) => {
  const app = await openImages(t, newProfile());
  for (const files of [[], [app.file("cells.png")]]) {
    const event = paste(app, files, ["text/plain", "text/html"]);
    assert.equal(event.defaultPrevented, false, "the browser pastes the text");
  }
  const copied = paste(app, [], ["text/html"]);
  assert.equal(copied.defaultPrevented, false);
  assert.deepEqual(app.names(), []);
  paste(app, [app.file("photo.png")], ["text/html", "Files"]);
  assert.deepEqual(app.names(), ["photo.png"], "a picture that was copied from a page has no text");
});

test("a dropped image goes in the message box, and one dropped elsewhere opens nothing", async (t) => {
  const app = await openImages(t, newProfile());
  const { document, get } = app;
  const form = get("chat-form");
  const files = [app.file("a.png")];
  const marked = () => form.classList.contains("drop-target");

  assert.deepEqual(drop(app, "dragover", document.body, files), [true, "none"]);
  assert.equal(marked(), false);
  assert.deepEqual(drop(app, "drop", document.body, files), [true, undefined]);
  assert.deepEqual(app.names(), []);

  assert.deepEqual(drop(app, "dragover", get("chat-input"), files), [true, "copy"]);
  assert.equal(marked(), true);
  drop(app, "dragleave", form, files, form);
  assert.equal(marked(), true, "it is still over the message box");
  drop(app, "dragleave", form, files);
  assert.equal(marked(), false);
  drop(app, "dragover", form, files);
  assert.deepEqual(drop(app, "drop", get("chat-input"), files), [true, undefined]);
  assert.equal(marked(), false);
  assert.deepEqual(app.names(), ["a.png"]);

  // Text that is dragged into the message box still lands there.
  for (const name of ["dragover", "drop"]) assert.equal(drop(app, name, get("chat-input"), null)[0], false);
});

test("the button opens the file list, and the same file can be chosen again", async (t) => {
  const app = await openImages(t, newProfile());
  const { get, window } = app;
  const picker = get("chat-image-input");
  assert.equal(picker.accept, "image/png,image/jpeg,image/gif,image/webp,image/bmp");
  assert.equal(picker.multiple, true);
  let opened = 0;
  picker.click = () => { opened += 1; };
  get("chat-image-btn").click();
  assert.equal(opened, 1);
  let cleared = 0;
  Object.defineProperty(picker, "files", { value: [app.file("a.png"), app.file("b.gif", "image/gif")] });
  Object.defineProperty(picker, "value", { set: () => { cleared += 1; } });
  picker.dispatchEvent(new window.Event("change"));
  assert.equal(cleared, 1);
  assert.deepEqual(app.names(), ["a.png", "b.gif"]);
  await until(() => get("sr-live").textContent === "2 images added.");
});

test("a file that does not fit is named with its reason, and the others stay", async (t) => {
  const app = await openImages(t, newProfile());
  const add = async (...files) => {
    paste(app, files);
    await app.loaded();
  };
  await add(
    app.file("notes.pdf", "application/pdf"), app.file("empty.png", "image/png", 0),
    app.file("huge.png", "image/png", 11 * MB + 1), app.file("full.bmp", "image/bmp", 11 * MB),
  );
  assert.deepEqual(app.names(), ["full.bmp"]);
  assert.equal(app.note(), [
    "\u2018notes.pdf\u2019 was not added. It is not a PNG, JPEG, GIF, WebP or BMP image.",
    "\u2018empty.png\u2019 was not added. It is empty.",
    "\u2018huge.png\u2019 was not added. It is larger than 11 MB.",
  ].join(" "));

  const big = (name, size = 11 * MB) => app.file(name, "image/jpeg", size);
  await add(big("2"), big("3"), big("4"), big("5"), big("over", 9 * MB + 1), big("fits", 9 * MB));
  assert.deepEqual(app.names(), ["full.bmp", "2", "3", "4", "5", "fits"]);
  assert.equal(app.note(), "\u2018over\u2019 was not added. The images in a message can have up to 64 MB together.");
  for (const name of app.names()) app.remove(name);
  assert.equal(app.note(), "");

  await add(...Array.from({ length: 17 }, (_, at) => app.file(`${at}.png`)));
  assert.equal(app.names().length, 16);
  assert.equal(app.note(), "\u201816.png\u2019 was not added. A message can have up to 16 images.");
});

test("a file that cannot be read does not stay, and Send waits for one that still loads", async (t) => {
  const app = await openImages(t, newProfile());
  const readers = [];
  app.window.FileReader = class {
    readAsDataURL() { readers.push(this); }
  };
  paste(app, [app.file("slow.png"), app.file("gone.png")]);
  await app.send("Look");
  assert.deepEqual(app.sent(), []);
  assert.equal(app.get("chat-error").textContent, "The images are still loading. Send again in a moment.");
  assert.equal(app.get("chat-input").value, "Look");
  readers[0].result = "data:image/png;base64,AAAA";
  readers[0].onload();
  readers[1].onerror(new Error("private"));
  await until(() => app.note());
  assert.equal(app.note(), "\u2018gone.png\u2019 was not added. The app could not read it.");
  await app.send("Look");
  assert.deepEqual(app.sent(), [["current", "Look", ["AAAA"]]]);
});

test("images need a text to go with them", async (t) => {
  const app = await openImages(t, newProfile());
  await app.add("a.png");
  await app.send("");
  assert.deepEqual(app.sent(), []);
  assert.equal(app.get("chat-error").textContent, "Write a message to go with the images.");
  assert.deepEqual(app.names(), ["a.png"]);
});

test("each image can be removed by keyboard, and the focus never lands in the message box", async (t) => {
  const app = await openImages(t, newProfile());
  const { document, get } = app;
  assert.equal(get("chat-images").getAttribute("aria-label"), "Images to send");
  assert.equal(get(get("chat-image-btn").getAttribute("aria-describedby")).textContent,
    "You can also paste or drop images in the message box.");
  await app.add("a.png", "b.png", "c.png");
  const focused = () => document.activeElement.getAttribute("aria-label") ?? document.activeElement.id;
  const removed = (name) => {
    app.remove(name);
    assert.equal(get("sr-live").textContent, `\u2018${name}\u2019 removed.`);
    return focused();
  };
  // Another image that arrives does not take the focus.
  document.querySelector('[aria-label="Remove b.png"]').focus();
  await app.add("d.png");
  assert.equal(focused(), "Remove b.png");
  assert.equal(removed("b.png"), "Remove c.png");
  assert.equal(removed("d.png"), "Remove c.png");
  assert.equal(removed("a.png"), "Remove c.png");
  assert.equal(removed("c.png"), "chat-image-btn");
  assert.equal(get("chat-images").hidden, true);
  await app.send("Text");
  assert.deepEqual(app.sent(), [["current", "Text", undefined]]);
});
