// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// An image goes only to the chat it was added in, and it is not lost when its message does not go.

import assert from "node:assert/strict";
import test from "node:test";
import { connected, history, outcome, settle } from "./shell.mjs";
import { openImages, paste, PNG } from "./images.mjs";
import { attached, chats, killed, newProfile, notSent, stream } from "./unsent.mjs";

const STAY = "The images that you added stay in the chat where you added them.";
const REFUSED = "The gateway reported a problem: image 2 is damaged, so nothing was sent";
const pictures = ({ get }, root = "chat-transcript") =>
  [...get(root).querySelectorAll("img")].map(({ alt }) => alt);
const below = ({ get }) => [...get("unsent-messages").children].map((box) =>
  [...box.querySelectorAll("p, div:not(.action-row)")].map(({ textContent }) => textContent));

test("an image waits in the chat that it was added in", async (t) => {
  const app = await openImages(t, newProfile());
  await app.add("current.png");
  app.type("Hello");
  await app.open("other");
  assert.deepEqual(app.names(), []);
  assert.equal(app.note(), STAY);
  await app.send("Hello");
  assert.deepEqual(app.sent(), [["other", "Hello", undefined]]);
  await app.end("complete");

  await app.add("other.png");
  await app.open("current");
  assert.deepEqual(app.names(), ["current.png"]);
  await app.send("Look");
  assert.deepEqual(app.sent()[1], ["current", "Look", [PNG]]);
  await app.end("complete");
  await app.open("other");
  assert.deepEqual(app.names(), ["other.png"]);
  assert.equal(app.note(), "");
});

test("a slow or refused file does not show in the next chat", async (t) => {
  const app = await openImages(t, newProfile());
  const { FileReader } = app.window;
  let reader;
  app.window.FileReader = class {
    readAsDataURL() { reader = this; }
  };
  paste(app, [app.file("private.txt", "text/plain"), app.file("slow.png")]);
  await app.open("other");
  reader.result = `data:image/png;base64,${PNG}`;
  reader.onload();
  await settle();
  assert.deepEqual(app.names(), []);
  assert.equal(app.note(), STAY);
  app.window.FileReader = FileReader;
  await app.open("current");
  assert.deepEqual(app.names(), ["slow.png"]);
  assert.match(app.note(), /^\u2018private\.txt\u2019 was not added\./);
  app.remove("slow.png");
  await app.open("other");
  assert.equal(app.note(), "");
});

test("a waiting message keeps its own images and chat", async (t) => {
  const app = await openImages(t, newProfile());
  await app.send("First");
  await app.add("a.png");
  await app.send("Second");
  await app.add("b.png");
  assert.deepEqual(app.rows()[1].slice(0, 2), ["Second", "Waiting for its turn"]);
  await app.open("other");
  await app.add("c.png");
  await app.end("complete");
  // The app held it the first time, before it gave the gateway any image.
  assert.deepEqual(app.sent().slice(1), Array(2).fill(["current", "Second", [PNG]]));
  assert.deepEqual(app.names(), ["c.png"]);
  await app.open("current");
  assert.deepEqual(app.names(), ["b.png"]);
});

test("a message whose image is refused is back in the message box with every image", async (t) => {
  let refuse = true;
  const app = await openImages(t, newProfile(), {
    async send_message({ sessionId }) {
      if (refuse) throw REFUSED;
      return { session_id: sessionId, submission_id: "sub", admission_id: "r1", status: "started" };
    },
  });
  await app.add("a.png", "b.png");
  await app.send("Look");
  assert.equal(app.get("chat-error").textContent, REFUSED);
  assert.equal(app.get("chat-input").value, "Look");
  assert.deepEqual(app.names(), ["a.png", "b.png"]);
  assert.deepEqual(app.rows(), []);
  refuse = false;
  await app.send("Look");
  assert.deepEqual(app.sent(), Array(2).fill(["current", "Look", [PNG, PNG]]));
  assert.deepEqual(pictures(app), ["a.png", "b.png"]);
});

test("a refused message does not mix its images with those added since", async (t) => {
  const answer = Promise.withResolvers();
  const app = await openImages(t, newProfile(), { send_message: () => answer.promise });
  await app.add("a.png");
  await app.send("One");
  await app.add("b.png");
  answer.reject(REFUSED);
  await settle();
  assert.deepEqual(app.rows(), [notSent("One")]);
  assert.deepEqual(app.names(), ["b.png"]);
  app.type("Two");
  app.press("Edit message", "chat-transcript");
  assert.equal(app.get("chat-input").value, "One\n\nTwo");
  assert.deepEqual(app.names(), ["b.png", "a.png"]);
});

test("a message that is refused after the person left says that it has images", async (t) => {
  const answers = [Promise.withResolvers(), Promise.withResolvers()];
  const app = await openImages(t, newProfile(), { send_message: () => answers.shift().promise });
  const [one, two] = answers;
  await app.add("secret.png");
  await app.send("One");
  await app.open("other");
  one.reject(REFUSED);
  await settle();
  const sentence = `Your message to \u2018current\u2019 was not sent. ${REFUSED}.`;
  assert.deepEqual(below(app), [[sentence, "One", "It has 1 image."]]);
  assert.ok(!app.document.body.textContent.includes("secret"), "its name stays in its own chat");
  await app.add("a.png", "b.png");
  await app.send("Two");
  await app.open("current");
  assert.deepEqual(pictures(app), ["secret.png"]);
  two.reject(REFUSED);
  await settle();
  assert.equal(below(app)[0][2], "It has 2 images.");
});

test("a message without an answer keeps its images and is not offered again", async (t) => {
  const texts = ["One\n\n[Image attached at: C:\\a.png]\n[Image attached at: C:\\b.png]"];
  const user = (content) => ({ id: "u1", role: "user", content, status: "complete", blocks: [] });
  let arrived = [];
  const app = await openImages(t, newProfile(), {
    send_message: ({ sessionId }) =>
      ({ session_id: sessionId, submission_id: "sub", admission_id: null, status: "unconfirmed" }),
    load_session_history: ({ sessionId }) => history(sessionId, arrived),
  });
  await app.add("a.png", "b.png");
  await app.send("One");
  assert.deepEqual(app.names(), []);
  assert.equal(app.get("chat-input").value, "");
  assert.deepEqual(pictures(app), ["a.png", "b.png"]);
  const labels = [...app.get("chat-transcript").querySelectorAll("button")].map(({ textContent }) => textContent);
  assert.deepEqual(labels, ["Copy message"]);
  // The gateway has it after all, with where it keeps each image.
  arrived = texts.map(user);
  await app.open("current");
  assert.deepEqual(app.rows().map(([text]) => text), texts);
});

test("no image goes in a chat that is still opening or being made", async (t) => {
  const profile = newProfile();
  const opening = Promise.withResolvers();
  const making = Promise.withResolvers();
  profile.creating = making.promise;
  const app = await openImages(t, profile, {
    load_session_history: ({ sessionId }) => opening.promise.then(() => history(sessionId)),
  });
  const wait = "Not added. Wait until the chat is open, then add the image again.";
  await app.open("other");
  paste(app, [app.file("a.png")]);
  assert.deepEqual([app.names(), app.note()], [[], wait]);
  opening.resolve();
  await settle();
  assert.equal(app.note(), "");

  app.get("new-chat-btn").click();
  await settle();
  await app.add("first.png");
  await app.send("Start");
  paste(app, [app.file("b.png")]);
  assert.deepEqual([app.names(), app.note()], [[], wait]);
  making.resolve();
  await settle();
  assert.deepEqual(app.sent(), [[null, "Start", [PNG]]]);
  await app.add("second.png");
  await app.send("More");
  await app.end("complete");
  assert.deepEqual(app.sent()[1], ["made", "More", [PNG]]);
});

test("an image in a new chat keeps that chat on screen, also after a restarted gateway", async (t) => {
  const app = await openImages(t, newProfile(), {
    gateway_status: () => ({ ...connected, state: "standby" }),
    connect_gateway() { throw "The connection to the gateway closed."; },
    load_session_history: () => { throw "session_not_found"; },
  });
  await app.add("a.png");
  app.emit(attached, outcome({ ...chats(), active_session: history("current") }));
  await settle();
  assert.deepEqual(app.names(), ["a.png"]);
  assert.equal(app.note(), "");
});

test("the images of an empty chat that the gateway forgot move to the new one", async (t) => {
  let gone = false;
  const app = await openImages(t, newProfile(), {
    load_session_history({ sessionId }) {
      if (gone) throw "session_not_found";
      return history(sessionId);
    },
  });
  await app.add("a.png");
  gone = true;
  app.emit(stream, { kind: "gateway_disconnected" });
  app.emit(attached, outcome({ ...chats(), replay_epoch: "next" }));
  await settle();
  assert.deepEqual(app.names(), ["a.png"]);
  await app.send("Hello");
  assert.deepEqual(app.sent(), [[null, "Hello", [PNG]]]);
});

test("the file of unsent text holds no image, and the next window says that they are gone", async (t) => {
  const profile = newProfile();
  const app = await openImages(t, profile);
  await app.send("First");
  await app.add("private.png", "b.png");
  await app.send("Second");
  await app.add("c.png");
  app.type("Draft");
  await app.pause();
  assert.deepEqual(profile.file.messages.map(({ text, images }) => [text, images]), [["Second", 2]]);
  assert.deepEqual([profile.file.text, profile.file.images], ["Draft", 1]);
  for (const kept of ["private", PNG]) assert.ok(!JSON.stringify(profile.file).includes(kept));

  const next = await openImages(t, killed(profile));
  const both = "The 2 images that you added were not kept when the app closed. Add them again before you send.";
  const one = "The image that you added was not kept when the app closed. Add it again before you send.";
  assert.equal(next.rows()[0][0], `Second${both}`);
  assert.equal(next.note(), one);
  assert.equal(next.get("chat-images-note").hidden, false);
  // It says so again until the person does something about it.
  next.type("Draft 2");
  await next.pause();
  await next.open("other");
  assert.deepEqual(below(next), [["Your message to \u2018current\u2019 was not sent.", "Second", both]]);
  assert.equal(next.note(), one);
  next.type("");
  assert.equal(next.note(), "");
  await next.open("current");
  next.press("Edit message", "chat-transcript");
  assert.equal(next.note(), both);
  await next.add("again.png");
  assert.equal(next.note(), "");
  await next.send("Second");
  assert.deepEqual(next.sent(), [["current", "Second", [PNG]]]);
});

test("a draft for a new chat that comes back below another one says that its image is gone", async (t) => {
  const loading = Promise.withResolvers();
  const app = await openImages(t, newProfile(), { load_unsent: () => loading.promise });
  loading.resolve({ revision: 0, text: "Draft", newChat: true, messages: [], images: 1 });
  await settle();
  assert.equal(app.note(), "");
  assert.match(below(app)[0][2], /^The image that you added was not kept/);
});

async function openRefused(t) {
  const answer = Promise.withResolvers();
  let first = true;
  const app = await openImages(t, newProfile(), {
    send_message: () => first
      ? (first = false, answer.promise)
      : Promise.resolve({ session_id: "current", status: "streaming", admission_id: "adm-2" }),
  });
  return { app, answer };
}

test("editing a kept message over 16 images keeps all of them and blocks sending until trimmed", async (t) => {
  const { app, answer } = await openRefused(t);
  await app.add(...Array.from({ length: 16 }, (_, i) => `p${i}.png`));
  await app.send("First");
  await app.add("extra.png");
  answer.reject(REFUSED);
  await settle();
  app.press("Edit message", "chat-transcript");
  await settle();
  const limit = "A message can have up to 16 images.";
  assert.equal(app.names().length, 17);
  assert.equal(app.note(), limit);
  paste(app, [app.file("too-many.png")]);
  await settle();
  assert.equal(app.names().length, 17);
  assert.match(app.note(), /was not added\. A message can have up to 16 images\./);
  await app.send("First");
  assert.equal(app.get("chat-error").textContent, limit);
  assert.equal(app.sent().length, 1);
  app.remove("extra.png");
  assert.equal(app.note(), "");
  await app.send("First");
  assert.equal(app.sent().length, 2);
  assert.equal(app.sent()[1][2].length, 16);
});

test("editing a kept message over 64 MB keeps all images and blocks sending until trimmed", async (t) => {
  const { app, answer } = await openRefused(t);
  const mb11 = 11 * 1024 * 1024;
  paste(app, Array.from({ length: 5 }, (_, i) => app.file(`big${i}.png`, "image/png", mb11)));
  await app.loaded();
  await app.send("First");
  paste(app, [app.file("big5.png", "image/png", mb11)]);
  await app.loaded();
  answer.reject(REFUSED);
  await settle();
  app.press("Edit message", "chat-transcript");
  await settle();
  const limit = "The images in a message can have up to 64 MB together.";
  assert.equal(app.names().length, 6);
  assert.equal(app.note(), limit);
  await app.send("First");
  assert.equal(app.get("chat-error").textContent, limit);
  assert.equal(app.sent().length, 1);
  app.remove("big5.png");
  assert.equal(app.note(), "");
  await app.send("First");
  assert.equal(app.sent().length, 2);
  assert.equal(app.sent()[1][2].length, 5);
});
