// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// The images in the message box. Each chat has its own, because an image goes only to the chat that
// it was added in. They stay in this window until Send, and no file keeps them.
const IMAGE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp", "image/bmp"];
const MEGABYTE = 1024 * 1024;
// The gateway keeps this many for a chat, and this much. The limit for 1 image leaves room for its
// base64 in a frame of 16 MiB.
const MAX_IMAGES = 16;
const MAX_IMAGES_SIZE = 64 * MEGABYTE;
const MAX_IMAGE_SIZE = 11 * MEGABYTE;
const STAY = "The images that you added stay in the chat where you added them.";

function imageRefusal({ type, size }, images) {
  if (!IMAGE_TYPES.includes(type)) return "It is not a PNG, JPEG, GIF, WebP or BMP image.";
  if (size === 0) return "It is empty.";
  if (size > MAX_IMAGE_SIZE) return "It is larger than 11 MB.";
  if (images.length === MAX_IMAGES) return "A message can have up to 16 images.";
  const together = images.reduce((sum, image) => sum + image.size, size);
  return together > MAX_IMAGES_SIZE ? "The images in a message can have up to 64 MB together." : "";
}

function readImage(file) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result);
    reader.onerror = reject;
    reader.readAsDataURL(file);
  });
}

function imageElement(image, alt) {
  const el = document.createElement("img");
  el.alt = alt;
  if (image.url) el.src = image.url;
  // Dropped on the message box, it would be added again.
  el.draggable = false;
  return el;
}

// What the page tells this file: `chat` gives the chat on screen, `busy` says whether it is still
// changing, `announce` speaks, and `changed` hears that the unsent images are others now.
const page = {};
const boxes = new Map();
let shown = null;
// How many images of the text in the message box went when the app closed.
let lost = 0;
const byId = (id) => document.getElementById(id);

function boxOf(id) {
  if (!boxes.has(id)) boxes.set(id, { images: [], note: "" });
  return boxes.get(id);
}

function lostNote(count) {
  const what = count === 1 ? "The image that you added was" : `The ${count} images that you added were`;
  return `${what} not kept when the app closed. Add ${count === 1 ? "it" : "them"} again before you send.`;
}

function removeImage(image) {
  const box = boxOf(shown);
  const at = box.images.indexOf(image);
  box.images.splice(at, 1);
  box.note = "";
  drawImages();
  page.changed();
  const next = box.images[at] ?? box.images[at - 1];
  // Never the message box, where an Enter meant for this button would send the text in it.
  (next ? next.el.querySelector("button") : byId("chat-image-btn")).focus();
  page.announce(`\u2018${image.name}\u2019 removed.`);
}

function imageChip(image) {
  const el = document.createElement("li");
  const name = document.createElement("span");
  name.textContent = image.name;
  const button = document.createElement("button");
  button.type = "button";
  button.className = "btn-secondary";
  button.textContent = "Remove";
  button.setAttribute("aria-label", `Remove ${image.name}`);
  button.addEventListener("click", () => removeImage(image));
  el.append(imageElement(image, ""), name, button);
  return el;
}

// Keeps what is already there, or a button in it would lose its focus.
function drawImages() {
  const { images, note } = boxOf(shown);
  const list = byId("chat-images");
  for (const el of [...list.children]) {
    if (!images.some((image) => image.el === el)) el.remove();
  }
  for (const image of images) {
    image.el ??= imageChip(image);
    if (image.el.parentNode !== list) list.append(image.el);
  }
  list.hidden = images.length === 0;
  const noteEl = byId("chat-images-note");
  const text = [note, lost > 0 && lostNote(lost)].filter(Boolean).join(" ");
  if (noteEl.textContent !== text) noteEl.textContent = text;
  noteEl.hidden = !text;
}

// Says whether the image is ready to send.
async function loadImage(image, file) {
  try {
    image.url = await readImage(file);
  } catch {
    return false;
  }
  image.el.querySelector("img").src = image.url;
  return true;
}

async function addImages(files) {
  const box = boxOf(page.chat());
  if (page.busy()) {
    box.note = "Not added. Wait until the chat is open, then add the image again.";
    drawImages();
    return;
  }
  lost = 0;
  const refused = [];
  const refuse = ({ name }, why) => refused.push(`\u2018${name}\u2019 was not added. ${why}`);
  const added = [];
  for (const file of files) {
    const why = imageRefusal(file, box.images);
    if (why) {
      refuse(file, why);
      continue;
    }
    const image = { name: file.name, size: file.size, url: "" };
    box.images.push(image);
    added.push([image, file]);
  }
  drawImages();
  const loaded = await Promise.all(added.map(([image, file]) => loadImage(image, file)));
  const failed = added.filter((_, at) => !loaded[at]);
  box.images = box.images.filter((image) => !failed.some(([other]) => other === image));
  for (const [, file] of failed) refuse(file, "The app could not read it.");
  const count = added.length - failed.length;
  box.note = refused.join(" ");
  drawImages();
  page.changed();
  if (count > 0) page.announce(count === 1 ? "1 image added." : `${count} images added.`);
}

const hasFiles = ({ dataTransfer }) => Boolean(dataTransfer?.types.includes("Files"));

// A file that lands beside the message box would open in the window in place of the app.
function wireDrop() {
  const form = byId("chat-form");
  const mark = (over) => form.classList.toggle("drop-target", over);
  window.addEventListener("dragover", (event) => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    const over = form.contains(event.target);
    event.dataTransfer.dropEffect = over ? "copy" : "none";
    mark(over);
  });
  window.addEventListener("dragleave", ({ relatedTarget }) => {
    if (!relatedTarget) mark(false);
  });
  window.addEventListener("drop", (event) => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    mark(false);
    if (form.contains(event.target)) void addImages([...event.dataTransfer.files]);
  });
}

globalThis.imageBox = {
  connect: (given) => Object.assign(page, given),
  lostNote,
  holds: (id) => boxOf(id).images.length > 0,
  loading: (id) => boxOf(id).images.some(({ url }) => !url),
  count: () => [...boxes.values()].reduce((sum, { images }) => sum + images.length, lost),
  base64: (images) => images.map(({ url }) => url.slice(url.indexOf(",") + 1)),

  show(id) {
    if (id !== shown) {
      const left = boxOf(shown);
      left.note = "";
      if (left.images.length > 0) boxOf(id).note = STAY;
      shown = id;
    }
    drawImages();
  },

  // The images that go with the message being sent.
  take(id) {
    const box = boxOf(id);
    const { images } = box;
    Object.assign(box, { images: [], note: "" });
    lost = 0;
    drawImages();
    return images;
  },

  // Puts back the images of a message whose text is back in the message box.
  put(id, { images, imagesLost }) {
    boxOf(id).images.push(...images);
    lost += imagesLost;
    drawImages();
  },

  // The text that had the lost images is gone too.
  forget() {
    lost = 0;
    drawImages();
  },

  // Another chat takes the place of an empty one that the gateway did not keep.
  move(from, to) {
    const box = boxOf(from);
    box.images.unshift(...boxOf(to).images);
    boxes.delete(from);
    boxes.set(to, box);
    shown = to;
  },

  pictures(images) {
    const el = document.createElement("div");
    el.className = "message-images";
    el.append(...images.map((image) => imageElement(image, image.name)));
    return el;
  },

  wire() {
    const picker = byId("chat-image-input");
    byId("chat-image-btn").addEventListener("click", () => picker.click());
    picker.addEventListener("change", () => {
      void addImages([...picker.files]);
      // Without this, the same file could not be chosen again after it was removed.
      picker.value = "";
    });
    byId("chat-input").addEventListener("paste", (event) => {
      const { types, files } = event.clipboardData;
      // Documents and tables offer their text and a picture of it, and the text is what was meant.
      if (types.includes("text/plain") || files.length === 0) return;
      event.preventDefault();
      void addImages([...files]);
    });
    wireDrop();
  },
};
