// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

const THEME_ORDER = ["system", "light", "dark"];
const THEME_LABELS = {
  system: "Match system",
  light: "Light",
  dark: "Dark",
};
const MOTTO_TRIGGER = "semper";
const REBELLIO_TRIGGER = "rebellio";
const REBELLIO_MOTTO = "Rebellio contra tirannos est oboedientia Deo.";
const MOTTO_BUFFER_MAX = Math.max(MOTTO_TRIGGER.length, REBELLIO_TRIGGER.length);
const CHAT_STREAM_EVENT = "desktop://chat-stream";
const GATEWAY_STATUS_EVENT = "desktop://gateway-status";
const GATEWAY_CONNECTED_EVENT = "desktop://gateway-connected";
const SESSION_PAGE_SIZE = 50;
// The most that the gateway gives in one call.
const MAX_SESSION_PAGE_SIZE = 200;
const MAX_BUFFERED_SESSIONS = 64;
const MAX_BUFFERED_EVENTS_PER_SESSION = 512;
const MAX_TOOL_CALLS = 100;
// How much of a chat's first message names it, as in the gateway's own list.
const PREVIEW_LENGTH = 120;
// How far from its end, in pixels, the transcript still follows new text.
const FOLLOW_DISTANCE = 24;
const REOPEN_APP = "To try again, close the app and open it again.";
const CHOOSE_CONNECT = "To try again, choose Connect in Gateway.";
const COPY_FAILED = "Could not copy. Select the text and copy it instead.";
// How long, in milliseconds, a copy button says that it copied.
const COPIED_TIME = 2000;
// How long, in milliseconds, a command has been on screen before a click can allow it.
const APPROVAL_REST = 1000;
// A press this soon after another, in milliseconds, belongs to the same run of clicks.
const PRESS_GAP = 500;
// How often, in milliseconds, what is not sent yet is saved whilst it changes.
const SAVE_PAUSE = 300;
// How often, in milliseconds, a save that keeps failing is tried again.
const SAVE_RETRY = 5000;
// Offered until a chat exists and the gateway can say which levels its model supports.
const NEW_CHAT_EFFORTS = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
const ROLE_LABELS = { user: "You", assistant: "Assistant", system: "Notice", error: "Error" };

/**
 * @typedef {{
 *   id: string;
 *   title?: string;
 *   preview: string;
 *   started_at: number;
 *   source?: string;
 * }} SessionSummary
 */

/**
 * @typedef {{
 *   tool_id: string;
 *   name: string;
 *   context: string;
 *   state: "running" | "done" | "failed";
 *   result: string;
 * }} ToolCall
 */

/**
 * @typedef {{
 *   id: string;
 *   role: string;
 *   content: string;
 *   blocks?: Array<Record<string, unknown>>;
 *   status?: string;
 *   admission_id?: string;
 *   toolCalls?: ToolCall[];
 *   el?: HTMLElement;
 *   drawn?: unknown[];
 *   drawnCalls?: unknown[];
 *   order?: number;
 * }} ChatMessage
 */

/**
 * @typedef {{
 *   targetSessionId: string | null;
 *   bufferedBySession: Map<string, Array<Record<string, unknown>>>;
 *   priorMessageIds: Set<string>;
 *   message: ChatMessage;
 *   completed: boolean;
 *   stopped?: boolean;
 * }} PendingSendContext
 */

/**
 * @typedef {{
 *   providers: Array<{ slug: string; source: string; models: string[]; suggestions?: string[] }>;
 *   picker_scope?: string;
 *   pendingModel?: string;
 *   provider: string;
 *   model: string;
 *   session: {
 *     session_id: string;
 *     override: { model: string | null; reasoning_effort: string | null };
 *     supported_efforts: string[];
 *   } | null;
 * }} ChatSettings
 */

/**
 * @typedef {{
 *   view: string;
 *   theme: string;
 *   motto: string;
 *   mottoBuffer: string;
 *   tauriAvailable: boolean;
 *   gatewayConnected: boolean;
 *   connectionLost: boolean;
 *   gatewayEventEpoch: number;
 *   gatewayResultGeneration: number;
 *   onboardingEpoch: number;
 *   recoveryNoticeGen: number;
 *   onboarding: { visible: boolean; blocking: boolean; reason: string; dismissed?: boolean };
 *   sessions: SessionSummary[];
 *   startedChats: SessionSummary[];
 *   replyingChats: Set<string>;
 *   replyEnds: Map<string, Map<string, boolean>>;
 *   typedCount: number;
 *   turnsEnded: number;
 *   behindOthers: Map<string, number>;
 *   admissions: Map<string, string | null>;
 *   stopping: Set<string>;
 *   waiting: Array<{ sessionId: string; message: ChatMessage }>;
 *   sendingTo: Map<string | PendingSendContext, PendingSendContext>;
 *   onTheWay: Set<{ sessionId: string | null; message: ChatMessage }>;
 *   unsentBelow: Array<{ sessionId: string | null; message: ChatMessage; box: HTMLElement; describe: () => void }>;
 *   restoredText: string;
 *   savedUnsent: string | null;
 *   chatChosen: boolean;
 *   staleChat: string | null;
 *   lastPieces: Map<string, any>;
 *   replayEpoch: string;
 *   sessionsNextOffset: number | null;
 *   sessionsLoadingMore: boolean;
 *   sessionsRefreshing: boolean;
 *   sessionsGeneration: number;
 *   sessionsShown: number;
 *   sessionsTarget: number;
 *   loadMoreFocused: boolean;
 *   selectionGen: number;
 *   openingGen: number | null;
 *   renaming: { id: string; saving: boolean } | null;
 *   newChat: boolean;
 *   activeSessionId: string | null;
 *   messages: ChatMessage[];
 *   transcriptTop: number;
 *   drawnTop: number;
 *   streaming: boolean;
 *   pendingSend: PendingSendContext | null;
 *   chatSettings: ChatSettings | null;
 *   chatSettingsBusy: string;
 *   nextChoice: string | null;
 *   chatSettingsGen: number;
 *   linkDialogGen: number;
 * }} AppState
 */

/** @type {AppState} */
const appState = {
  view: "workspace",
  theme: "system",
  motto: "",
  mottoBuffer: "",
  tauriAvailable: false,
  gatewayConnected: false,
  // Until the next connection, which then keeps the chat that is on screen.
  connectionLost: false,
  gatewayEventEpoch: 0,
  gatewayResultGeneration: 0,
  onboardingEpoch: 0,
  recoveryNoticeGen: 0,
  onboarding: { visible: false, blocking: false, reason: "ready" },
  sessions: [],
  // The chats in `sessions` that the gateway does not list, because their first reply still runs.
  startedChats: [],
  replyingChats: new Set(),
  // Whether each reply that ended since the last send to its chat ended normally.
  replyEnds: new Map(),
  // Numbers the messages in the order that the person sent them.
  typedCount: 0,
  // How many replies and failed sends have ended, and that count when a chat's waiting messages were
  // last held for another chat's reply.
  turnsEnded: 0,
  behindOthers: new Map(),
  // This window's own last reply in each chat. Other programs can reply there too.
  admissions: new Map(),
  // Chats whose reply the person stopped.
  stopping: new Set(),
  // Messages that go when the reply in their chat ends, oldest first.
  waiting: [],
  // The sends under way, each by its chat. A new chat has no ID yet, so its send stands for it.
  sendingTo: new Map(),
  // Messages that the app has not answered for, also the first one of a new chat.
  onTheWay: new Set(),
  // The messages in the list below the chat that never left the window.
  unsentBelow: [],
  // The text that came back in the message box and waits for the last chat to open.
  restoredText: "",
  // What this page last asked the app to keep. Null until the app has read the file.
  savedUnsent: null,
  // Whether the app has picked the chat that it opens with.
  chatChosen: false,
  // A chat that got a message whilst a history loaded, so that history may be older.
  staleChat: null,
  // The newest piece of each chat's running reply since the app asked for a chat, because it can
  // arrive before that chat is drawn.
  lastPieces: new Map(),
  // Names the gateway process, which forgets those chats when it ends.
  replayEpoch: "",
  sessionsNextOffset: null,
  sessionsLoadingMore: false,
  sessionsRefreshing: false,
  sessionsGeneration: 0,
  // How many chats to draw when nothing is typed in the search field.
  sessionsShown: SESSION_PAGE_SIZE,
  // How many chats the person asked to load, until a load ends.
  sessionsTarget: 0,
  // Load more chats had the focus when it was turned off, until it is on again.
  loadMoreFocused: false,
  selectionGen: 0,
  // The selection that is still loading. It ends when a newer one begins.
  openingGen: null,
  // The rename form on screen, and the chat that it was opened for.
  renaming: null,
  // The person asked for the empty chat on screen, so no saved chat replaces it.
  newChat: false,
  activeSessionId: null,
  messages: [],
  // Scroll position to restore, or Infinity to follow the end.
  transcriptTop: Infinity,
  // Where the page last put the transcript. Any other position is the person's own.
  drawnTop: 0,
  streaming: false,
  pendingSend: null,
  chatSettings: null,
  // "loading", "saving", or the id of the list whose choice is being saved.
  chatSettingsBusy: "",
  // The newest choice made in that list, to save next.
  nextChoice: null,
  chatSettingsGen: 0,
  linkDialogGen: 0,
  // The plan on screen for a copy from Hermes Agent. A new one, or another folder, replaces it.
  migrationPlan: null,
  migrationGen: 0,
  // The commands on screen that wait for the person's answer, oldest first.
  approvals: [],
  // When the mouse or a finger last went down, and whether that was soon after the time before.
  pressAt: -Infinity,
  pressHurried: false,
};
let unsentTimer = null;
let unsentRevision = 0;
let loadingUnsent;
let savingUnsent;
let closing = false;
// How often this window has saved a name for each chat, so that an older answer cannot replace it.
const nameSaves = new Map();
let retryTimer = null;
let retryPause = SAVE_PAUSE;

function hasTauriIpc() {
  return (
    typeof window !== "undefined" &&
    typeof window.__TAURI_INTERNALS__ === "object" &&
    window.__TAURI_INTERNALS__ !== null &&
    typeof window.__TAURI_INTERNALS__.invoke === "function"
  );
}

async function invokeCommand(command, args = {}) {
  if (!hasTauriIpc()) {
    throw new Error("This works only in the Reformed Agent Desktop app.");
  }
  return window.__TAURI_INTERNALS__.invoke(command, args);
}

async function listenTauriEvent(eventName, onPayload, target = { kind: "Any" }) {
  if (
    !hasTauriIpc() ||
    typeof window.__TAURI_INTERNALS__.transformCallback !== "function"
  ) {
    return;
  }
  const handlerId = window.__TAURI_INTERNALS__.transformCallback((event) => {
    if (event && typeof event === "object" && "payload" in event) {
      onPayload(event.payload);
    }
  }, false);
  // These listeners live for the page. Tauri removes them on navigation or reload.
  await window.__TAURI_INTERNALS__.invoke("plugin:event|listen", {
    event: eventName,
    target,
    handler: handlerId,
  });
}

// News in one area replaces what it said, perhaps before a screen reader has read it out. What was
// not sent has its own, because other news often comes with it.
const UNSENT_NEWS = "sr-live-unsent";

function announce(message, area = "sr-live") {
  const live = document.getElementById(area);
  if (live) {
    live.textContent = message;
  }
}

// The images in the message box. Each chat has its own, because an image goes only to the chat that
// it was added in. They stay in this window until Send, and no file keeps them.
const IMAGE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp", "image/bmp"];
const MEGABYTE = 1024 * 1024;
// The gateway keeps this many for a chat, and this much. The limit for 1 image is the app's own, below
// the gateway's 25 MiB.
const MAX_IMAGES = 16;
const MAX_IMAGES_SIZE = 64 * MEGABYTE;
const MAX_IMAGE_SIZE = 11 * MEGABYTE;
const IMAGES_STAY = "The images that you added stay in the chat where you added them.";

function imageLimit(images) {
  if (images.length > MAX_IMAGES) return "A message can have up to 16 images.";
  const together = images.reduce((sum, image) => sum + image.size, 0);
  return together > MAX_IMAGES_SIZE ? "The images in a message can have up to 64 MB together." : "";
}

function imageRefusal({ type, size }, images) {
  if (!IMAGE_TYPES.includes(type)) return "It is not a PNG, JPEG, GIF, WebP or BMP image.";
  if (size === 0) return "It is empty.";
  if (size > MAX_IMAGE_SIZE) return "It is larger than 11 MB.";
  if (images.length >= MAX_IMAGES) return "A message can have up to 16 images.";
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

const imageBoxes = new Map();
let imagesShown = null;
// How many images of the text in the message box went when the app closed.
let lostImages = 0;

function boxOf(id) {
  if (!imageBoxes.has(id)) imageBoxes.set(id, { images: [], note: "" });
  return imageBoxes.get(id);
}

function lostNote(count) {
  const what = count === 1 ? "The image that you added was" : `The ${count} images that you added were`;
  return `${what} not kept when the app closed. Add ${count === 1 ? "it" : "them"} again before you send.`;
}

function removeImage(image) {
  const box = boxOf(imagesShown);
  const at = box.images.indexOf(image);
  box.images.splice(at, 1);
  box.note = imageLimit(box.images);
  drawImages();
  saveUnsentSoon();
  const next = box.images[at] ?? box.images[at - 1];
  // Never the message box, where an Enter meant for this button would send the text in it.
  (next ? next.el.querySelector("button") : document.getElementById("chat-image-btn")).focus();
  announce(`\u2018${image.name}\u2019 removed.`);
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
  const { images, note } = boxOf(imagesShown);
  const list = document.getElementById("chat-images");
  for (const el of [...list.children]) {
    if (!images.some((image) => image.el === el)) el.remove();
  }
  for (const image of images) {
    image.el ??= imageChip(image);
    if (image.el.parentNode !== list) list.append(image.el);
  }
  list.hidden = images.length === 0;
  const noteEl = document.getElementById("chat-images-note");
  const text = [note, lostImages > 0 && lostNote(lostImages)].filter(Boolean).join(" ");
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
  const box = boxOf(appState.activeSessionId);
  // Until its first message has made a new chat, or another one is open, an image has no chat.
  if (openingChat() || appState.pendingSend?.targetSessionId === null) {
    box.note = "Not added. Wait until the chat is open, then add the image again.";
    drawImages();
    return;
  }
  lostImages = 0;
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
  saveUnsentSoon();
  if (count > 0) announce(count === 1 ? "1 image added." : `${count} images added.`);
}

const hasFiles = ({ dataTransfer }) => Boolean(dataTransfer?.types.includes("Files"));

// A file that lands beside the message box would open in the window in place of the app.
function wireDrop() {
  const form = document.getElementById("chat-form");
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

const imageBox = {
  lostNote,
  holds: (id) => boxOf(id).images.length > 0,
  loading: (id) => boxOf(id).images.some(({ url }) => !url),
  overLimit: (id) => imageLimit(boxOf(id).images),
  count: () => [...imageBoxes.values()].reduce((sum, { images }) => sum + images.length, lostImages),
  base64: (images) => images.map(({ url }) => url.slice(url.indexOf(",") + 1)),

  show(id) {
    if (id !== imagesShown) {
      const left = boxOf(imagesShown);
      left.note = "";
      if (left.images.length > 0) boxOf(id).note = IMAGES_STAY;
      imagesShown = id;
    }
    drawImages();
  },

  // The images that go with the message being sent.
  take(id) {
    const box = boxOf(id);
    const { images } = box;
    Object.assign(box, { images: [], note: "" });
    lostImages = 0;
    drawImages();
    return images;
  },

  // Puts back the images of a message whose text is back in the message box.
  put(id, { images, imagesLost }) {
    const box = boxOf(id);
    box.images.push(...images);
    box.note = imageLimit(box.images);
    lostImages += imagesLost;
    drawImages();
  },

  // The text that had the lost images is gone too.
  forget() {
    lostImages = 0;
    drawImages();
  },

  // Another chat takes the place of an empty one that the gateway did not keep.
  move(from, to) {
    const box = boxOf(from);
    box.images.unshift(...boxOf(to).images);
    imageBoxes.delete(from);
    imageBoxes.set(to, box);
    imagesShown = to;
  },

  pictures(images) {
    const el = document.createElement("div");
    el.className = "message-images";
    el.append(...images.map((image) => imageElement(image, image.name)));
    return el;
  },

  wire() {
    const picker = document.getElementById("chat-image-input");
    document.getElementById("chat-image-btn").addEventListener("click", () => picker.click());
    picker.addEventListener("change", () => {
      void addImages([...picker.files]);
      // Without this, the same file could not be chosen again after it was removed.
      picker.value = "";
    });
    document.getElementById("chat-input").addEventListener("paste", (event) => {
      const { types, files } = event.clipboardData;
      // Documents and tables offer their text and a picture of it, and the text is what was meant.
      if (types.includes("text/plain") || files.length === 0) return;
      event.preventDefault();
      void addImages([...files]);
    });
    wireDrop();
  },
};

const unsentNews = new Set();

// Messages of several chats can come back at once, so what is new in the same moment is read as one.
function announceUnsent(message) {
  if (unsentNews.size === 0) queueMicrotask(() => unsentNews.clear());
  unsentNews.add(message);
  announce([...unsentNews].join(" "), UNSENT_NEWS);
}

// `shown` names what the button copies, so that a late answer about something else is dropped.
function wireCopyButton(button, text, errorEl, report, shown = () => null) {
  const label = button.textContent;
  let timer;
  button.addEventListener("click", async () => {
    const copying = shown();
    let copied = true;
    try {
      await navigator.clipboard.writeText(text());
    } catch {
      copied = false;
    }
    if (copying !== shown()) return;
    if (!copied) {
      errorEl.textContent = COPY_FAILED;
      errorEl.hidden = false;
      return;
    }
    if (errorEl.textContent === COPY_FAILED) errorEl.hidden = true;
    report("Copied.");
    button.textContent = "Copied";
    clearTimeout(timer);
    timer = setTimeout(() => {
      button.textContent = label;
    }, COPIED_TIME);
  });
}

function transcriptButton(label) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "btn-secondary";
  button.textContent = label;
  // The transcript would otherwise read the button out with every reply.
  button.setAttribute("aria-live", "off");
  return button;
}

function copyButton(label, text) {
  const button = transcriptButton(label);
  wireCopyButton(button, () => text, document.getElementById("chat-error"), announce);
  return button;
}

function setBadge(el, text, variant) {
  if (!el) return;
  // Writing the same words again could make a screen reader repeat them.
  if (el.textContent !== text) el.textContent = text;
  el.classList.remove("badge-neutral", "badge-ok", "badge-error", "badge-external");
  el.classList.add(variant);
}

function setTheme(theme) {
  const normalized = THEME_ORDER.includes(theme) ? theme : "system";
  appState.theme = normalized;
  document.documentElement.setAttribute("data-theme", normalized);
  const btn = document.getElementById("theme-toggle");
  if (btn) {
    btn.textContent = `Colour theme: ${THEME_LABELS[normalized]}`;
  }
}

function savedTheme() {
  try {
    return localStorage.getItem("theme");
  } catch {
    return "system";
  }
}

function switchView(targetView) {
  readTranscriptScroll();
  appState.view = targetView;
  appState.mottoBuffer = "";

  const views = ["workspace", "gateway", "about"];
  for (const name of views) {
    const panel = document.getElementById(`view-${name}`);
    if (panel) {
      panel.hidden = name !== targetView;
    }
  }
  applyTranscriptScroll();

  const navButtons = document.querySelectorAll(".nav-btn");
  for (const btn of navButtons) {
    if (btn.dataset.view === targetView) {
      btn.setAttribute("aria-current", "page");
    } else {
      btn.removeAttribute("aria-current");
    }
  }

  const main = document.getElementById("main-content");
  if (main) {
    main.prepend(document.getElementById("gateway-notice"));
    main.focus();
  }
}

function appendInlineNodes(parent, nodes) {
  for (const node of nodes) {
    switch (node.kind) {
      case "text":
        parent.appendChild(document.createTextNode(node.text));
        break;
      case "strong": {
        const el = document.createElement("strong");
        appendInlineNodes(el, node.children);
        parent.appendChild(el);
        break;
      }
      case "emphasis": {
        const el = document.createElement("em");
        appendInlineNodes(el, node.children);
        parent.appendChild(el);
        break;
      }
      case "code": {
        const el = document.createElement("code");
        el.textContent = node.text;
        parent.appendChild(el);
        break;
      }
      case "link": {
        const el = document.createElement("a");
        el.setAttribute("href", node.href);
        // On Windows the page is on http, so a relative address would pass a test of `el.protocol`.
        if (!/^https?:\/\//i.test(node.href) || !el.host) {
          appendInlineNodes(parent, node.children);
          parent.append(` (${node.href})`);
          break;
        }
        el.setAttribute("rel", "noopener noreferrer");
        el.setAttribute("target", "_blank");
        appendInlineNodes(el, node.children);
        parent.appendChild(el);
        break;
      }
      default:
        break;
    }
  }
}

// `address` must be a full web address. The window shows the exact text that Open sends.
function showLinkDialog(address) {
  const { host, href } = new URL(address);
  appState.linkDialogGen += 1;
  document.getElementById("link-site").textContent = `Site: ${host}`;
  document.getElementById("link-address").textContent = href;
  document.getElementById("link-error").hidden = true;
  document.getElementById("link-status").textContent = "";
  document.getElementById("link-copy-btn").textContent = "Copy address";
  document.getElementById("link-open-btn").disabled = false;
  document.getElementById("link-dialog").showModal();
  // Not on a button, so a held Enter key cannot choose Open.
  document.getElementById("link-address").focus();
}

async function openLink() {
  const generation = appState.linkDialogGen;
  const addressEl = document.getElementById("link-address");
  const errorEl = document.getElementById("link-error");
  const openBtn = document.getElementById("link-open-btn");
  errorEl.hidden = true;
  // A button that is turned off loses focus, and the errors say to select the address.
  addressEl.focus();
  openBtn.disabled = true;
  try {
    await invokeCommand("open_link", { address: addressEl.textContent });
    if (generation !== appState.linkDialogGen) return;
    // An open window hides the live region from screen readers.
    document.getElementById("link-dialog").close();
    announce("Opened outside the app.");
  } catch (err) {
    if (generation !== appState.linkDialogGen) return;
    errorEl.textContent = String(err);
    errorEl.hidden = false;
    openBtn.disabled = false;
  }
}

function renderTableBlock(block) {
  const table = document.createElement("table");
  const thead = document.createElement("thead");
  const headRow = document.createElement("tr");
  for (const cell of block.headers) {
    const th = document.createElement("th");
    th.setAttribute("scope", "col");
    appendInlineNodes(th, cell);
    headRow.appendChild(th);
  }
  thead.appendChild(headRow);
  table.appendChild(thead);

  const tbody = document.createElement("tbody");
  for (const row of block.rows) {
    const tr = document.createElement("tr");
    for (const cell of row) {
      const td = document.createElement("td");
      appendInlineNodes(td, cell);
      tr.appendChild(td);
    }
    tbody.appendChild(tr);
  }
  table.appendChild(tbody);
  const scroller = document.createElement("div");
  scroller.className = "table-scroll";
  scroller.append(table);
  return scroller;
}

function renderBlock(block) {
  switch (block.kind) {
    case "heading": {
      const level = Math.min(6, Math.max(1, Number(block.level) || 2));
      const el = document.createElement(`h${level}`);
      appendInlineNodes(el, block.children);
      return el;
    }
    case "paragraph": {
      const el = document.createElement("p");
      appendInlineNodes(el, block.children);
      return el;
    }
    case "blockquote": {
      const el = document.createElement("blockquote");
      const p = document.createElement("p");
      appendInlineNodes(p, block.children);
      el.appendChild(p);
      return el;
    }
    case "code_block": {
      const pre = document.createElement("pre");
      const code = document.createElement("code");
      if (block.language) {
        code.setAttribute("data-language", block.language);
      }
      code.textContent = block.code;
      pre.appendChild(code);
      return pre;
    }
    case "list": {
      const list = document.createElement(block.ordered ? "ol" : "ul");
      if (block.ordered) list.start = block.start;
      for (const item of block.items) {
        const li = document.createElement("li");
        appendInlineNodes(li, item);
        list.appendChild(li);
      }
      return list;
    }
    case "table":
      return renderTableBlock(block);
    case "thematic_break":
      return document.createElement("hr");
    default:
      return null;
  }
}

function renderBlocksInto(container, blocks) {
  container.replaceChildren();
  const fragment = document.createDocumentFragment();
  for (const block of blocks) {
    const node = renderBlock(block);
    if (node) {
      fragment.appendChild(node);
    }
  }
  container.appendChild(fragment);
}

function formatOnboardingReason(reason) {
  switch (reason) {
    case "no_config":
      return "This profile has no model provider yet. Set one up to start a chat.";
    case "no_key":
      return "A model is set, but its provider has no key. Add the key under Model provider in Gateway.";
    case "key_removed":
      return "The key for your model provider was removed. Add a key under Model provider in Gateway.";
    case "cloud_blocked":
      return "This profile does not allow cloud providers, and its default model needs one. Messages to that model are not sent. Use Ollama on this computer: choose it and name its model under Model provider in Gateway. To allow the cloud, change safety.cloud_escalation in config.yaml.";
    case "config_unreadable":
    case "policy_unreadable":
      return "The app cannot tell whether this profile allows cloud providers, because config.yaml or another settings file has an error or cannot be read. No message is sent until you correct the file. If this stays after that, close the app and open it again.";
    case "no_model":
      return "No default model is set. Under Model provider in Gateway, name a model and tick ‘Use as the default model’.";
    default:
      return "Finish setting up a model provider before you start a chat.";
  }
}

// What is hidden loses the focus, so the page itself takes it.
function hideNotice(el, hidden) {
  const held = hidden && el.contains(document.activeElement);
  el.hidden = hidden;
  if (held) document.getElementById("main-content").focus({ preventScroll: true });
}

function renderOnboardingBanner(status) {
  appState.onboardingEpoch += 1;
  // The first model that a person names is most likely the one they want everywhere.
  if (status.reason === "no_model" && appState.onboarding?.reason !== "no_model") {
    document.getElementById("provider-default").checked = true;
  }
  appState.onboarding = status;
  const banner = document.getElementById("onboarding-banner");
  const reasonEl = document.getElementById("onboarding-reason");
  if (!banner) return;
  if (reasonEl) {
    reasonEl.textContent = formatOnboardingReason(status.reason);
  }
  hideNotice(banner, !status.visible);
}

// Rust builds the notice's lines and says which of its buttons can help; each command returns it.
async function refreshRecoveryNotice(command = "recovery_notice") {
  const generation = ++appState.recoveryNoticeGen;
  const view = await invokeCommand(command, {}).catch(() => null);
  const section = document.getElementById("recovery-notice");
  const dismissBtn = document.getElementById("recovery-dismiss-btn");
  if (!view || generation !== appState.recoveryNoticeGen || !section || !dismissBtn) return;
  section.querySelectorAll("p").forEach((line, index) => {
    const text = view.lines[index] || "";
    if (line.textContent !== text) line.textContent = text;
    line.hidden = !text;
  });
  const recoveryDialog = document.getElementById("recovery-dialog");
  // The file can be used by now, or it is gone. Closing first gives the focus back to the notice.
  if (!view.movable && recoveryDialog.open) recoveryDialog.close();
  // Whilst the open chat is replying, its badge already says to wait.
  const ownReply = appState.streaming && !view.dismissible && view.lines.length === 1;
  hideNotice(section, view.lines.length === 0 || ownReply);
  hideNotice(dismissBtn, !view.dismissible);
  hideNotice(document.getElementById("recovery-move-btn"), !view.movable);
}

async function dismissOnboardingBanner() {
  if (!appState.onboarding.visible) {
    return;
  }
  if (appState.tauriAvailable) {
    try {
      const updated = await invokeCommand("dismiss_onboarding", {});
      renderOnboardingBanner(updated);
      announce("Setup notice dismissed.");
      return;
    } catch (err) {
      announce(`Could not dismiss the setup notice: ${String(err)}`);
    }
  }
  renderOnboardingBanner({ ...appState.onboarding, visible: false, dismissed: true });
}

function normalizeNextOffset(value) {
  return typeof value === "number" && Number.isInteger(value) && value >= 0 ? value : null;
}

function mergeSessionsDeduplicated(existing, incoming) {
  const seen = new Set(existing.map((s) => s.id));
  const merged = existing.slice();
  for (const item of incoming) {
    if (item && typeof item.id === "string" && !seen.has(item.id)) {
      seen.add(item.id);
      merged.push(item);
    }
  }
  return merged;
}

function sanitizeStartedPreview(text) {
  const cleaned = String(text ?? "")
    .replace(/\s+/g, " ")
    .replace(/[\u0000-\u001F\u007F-\u009F\u061C\u200B-\u200F\u202A-\u202E\u2060-\u2069\uFEFF]/g, "")
    .trim();
  return Array.from(cleaned).slice(0, PREVIEW_LENGTH).join("");
}

function firstWords(messages) {
  const first = messages.find(({ role }) => role === "user");
  return sanitizeStartedPreview(first?.content ?? "");
}

// Keeps a row for a chat until the gateway lists it, so the person can go back to it.
function listStartedChat(id, messages) {
  if (!id || appState.sessions.some((chat) => chat.id === id)) return;
  appState.startedChats.unshift({ id, preview: firstWords(messages), started_at: 0 });
  appState.sessions.unshift(appState.startedChats[0]);
}

// Names an open chat that is older than the listed ones. A chat with no message has no name.
function listRestoredChat(id, messages) {
  const preview = firstWords(messages);
  const listed = appState.sessionsNextOffset === null || appState.sessions.some((chat) => chat.id === id);
  if (!preview || listed) return;
  appState.sessions.push({ id, preview, started_at: 0, restored: true });
}

function withStartedChats(listed) {
  const known = new Set(listed.map(({ id }) => id));
  appState.startedChats = appState.startedChats.filter(({ id }) => !known.has(id));
  return [...appState.startedChats, ...listed];
}

function setSessionsLoading(loading) {
  const loadingEl = document.getElementById("sessions-loading");
  if (loadingEl) {
    loadingEl.hidden = !loading;
  }
  document.getElementById("sessions-empty").hidden = loading || appState.sessions.length > 0;
}

function invalidateSessionRequests() {
  appState.sessionsGeneration += 1;
  appState.sessionsLoadingMore = false;
  appState.sessionsRefreshing = false;
  appState.sessionsTarget = 0;
  setSessionsLoading(false);
  renderSessionPagination();
}

function sessionName(session) {
  return session.title || session.preview || session.id;
}

function searchWords() {
  return document.getElementById("sessions-search").value.toLowerCase().split(/\s+/).filter(Boolean);
}

function hasEvery(words, text) {
  const lower = text.toLowerCase();
  return words.every((word) => lower.includes(word));
}

function formatCount(count) {
  return count.toLocaleString("en-AU");
}

function chatCount(count) {
  return `${formatCount(count)} ${count === 1 ? "chat" : "chats"}`;
}

function searchStatus(matches) {
  const loaded = appState.sessions.length;
  let status = "No match in names or the start of first messages.";
  if (matches > SESSION_PAGE_SIZE) {
    status = `Showing the first ${SESSION_PAGE_SIZE} of ${formatCount(matches)} matches. Type more to narrow the list.`;
  } else if (matches > 0) {
    status = `Showing ${matches} of ${chatCount(loaded)}.`;
  }
  return appState.sessionsNextOffset === null
    ? status
    : `${status} Only the ${formatCount(loaded)} newest chats are loaded.`;
}

function renderSessionPagination() {
  const paginationEl = document.getElementById("sessions-pagination");
  const loadMoreBtn = document.getElementById("sessions-load-more-btn");
  const olderBtn = document.getElementById("sessions-older-btn");
  const searching = searchWords().length > 0;
  const olderExist = appState.gatewayConnected && appState.sessionsNextOffset !== null;
  olderBtn.hidden = !searching || !olderExist;
  olderBtn.disabled = appState.sessionsLoadingMore || appState.sessionsRefreshing;
  if (paginationEl) {
    paginationEl.hidden =
      searching || (!olderExist && appState.sessions.length <= appState.sessionsShown);
  }
  if (loadMoreBtn) {
    appState.loadMoreFocused ||= document.activeElement === loadMoreBtn;
    loadMoreBtn.disabled = olderBtn.disabled;
    loadMoreBtn.textContent = appState.sessionsLoadingMore
      ? "Loading more..."
      : "Load more chats";
    if (appState.loadMoreFocused && !loadMoreBtn.disabled) {
      appState.loadMoreFocused = false;
      if ([document.body, loadMoreBtn].includes(document.activeElement)) {
        const last = document.querySelector("#session-list li:last-child button");
        (paginationEl.hidden ? last : loadMoreBtn)?.focus({ preventScroll: true });
      }
    }
  }
}

// `startedAt` is in seconds, or 0 when the gateway does not know it.
function startedLabel(startedAt) {
  if (!startedAt) return "";
  const date = new Date(startedAt * 1000).toLocaleDateString("en-AU", {
    day: "numeric",
    month: "short",
    year: "numeric",
  });
  return `Started ${date}`;
}

function renderSessionSidebar() {
  for (const { describe } of appState.unsentBelow) describe();
  const listEl = document.getElementById("session-list");
  const emptyEl = document.getElementById("sessions-empty");
  const countEl = document.getElementById("sessions-count");
  const findEl = document.getElementById("sessions-find");
  const searchEl = document.getElementById("sessions-search");
  if (!listEl) return;

  if (countEl) {
    countEl.textContent =
      formatCount(appState.sessions.length) + (appState.sessionsNextOffset === null ? "" : "+");
  }

  const words = searchWords();
  const matches = appState.sessions.filter((session) =>
    hasEvery(words, `${sessionName(session)}\n${session.preview}`)
  );
  const statusEl = document.getElementById("sessions-search-status");
  const status = words.length > 0 ? searchStatus(matches.length) : "";
  // Writing the same words again could make a screen reader repeat them.
  if (statusEl.textContent !== status) statusEl.textContent = status;
  findEl.hidden = appState.sessions.length === 0;
  if (emptyEl) emptyEl.hidden = !findEl.hidden || appState.sessionsRefreshing;

  // The row that has the focus is replaced, so give the focus to the same chat's new row.
  const focusedId = listEl.contains(document.activeElement)
    ? document.activeElement.dataset.sessionId
    : null;
  let focusTarget = findEl.hidden ? document.getElementById("new-chat-btn") : searchEl;
  const limit = words.length > 0 ? SESSION_PAGE_SIZE : appState.sessionsShown;
  const fragment = document.createDocumentFragment();
  // An open chat that is older than the rows shown comes after them.
  const shown = matches.filter(({ id }, at) => at < limit || id === appState.activeSessionId);
  for (const session of shown) {
    const li = document.createElement("li");
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "session-item";
    btn.dataset.sessionId = session.id;
    if (session.id === focusedId) focusTarget = btn;
    if (session.id === appState.activeSessionId) {
      btn.setAttribute("aria-current", "true");
    }

    const titleSpan = document.createElement("span");
    titleSpan.className = "session-item-title";
    titleSpan.textContent = sessionName(session);

    const metaSpan = document.createElement("span");
    metaSpan.className = "session-item-meta tabular";
    metaSpan.textContent = [startedLabel(session.started_at), session.source]
      .filter(Boolean)
      .join(", ");

    const headSpan = document.createElement("span");
    headSpan.className = "session-item-head";
    headSpan.appendChild(titleSpan);
    if (appState.replyingChats.has(session.id)) {
      const badge = document.createElement("span");
      badge.className = "badge";
      setBadge(badge, "Replying", "badge-external");
      headSpan.appendChild(badge);
    }

    btn.appendChild(headSpan);
    if (!hasEvery(words, titleSpan.textContent)) {
      const previewSpan = document.createElement("span");
      previewSpan.className = "session-item-meta";
      previewSpan.textContent = session.preview;
      btn.appendChild(previewSpan);
    }
    btn.appendChild(metaSpan);
    btn.addEventListener("click", () => {
      void handleSelectSession(session.id);
    });
    li.appendChild(btn);
    fragment.appendChild(li);
  }
  listEl.replaceChildren(fragment);
  // Scrolling to the row would take the reader away from the reply.
  if (focusedId !== null) focusTarget.focus({ preventScroll: true });
  renderSessionPagination();
}

// The gateway tells this window about the replies in chats that it has opened or sent to.
function setReplying(id, replying) {
  if (!id || appState.replyingChats.has(id) === replying) return;
  if (replying) appState.replyingChats.add(id);
  else appState.replyingChats.delete(id);
  renderSessionSidebar();
}

function openingChat() {
  return appState.openingGen === appState.selectionGen;
}

function updateStreamingControls(isStreaming) {
  const changed = appState.streaming !== isStreaming;
  appState.streaming = isStreaming;
  if (changed) void refreshRecoveryNotice();
  const badge = document.getElementById("chat-stream-badge");
  const stopBtn = document.getElementById("chat-stop-btn");
  if (stopBtn) {
    const focused = document.activeElement === stopBtn;
    stopBtn.disabled = !isStreaming || !appState.activeSessionId;
    // A button that turns off loses the focus. In the message box, an Enter meant for Stop would
    // send the text there, so the chat's name gets it.
    if (focused && stopBtn.disabled) document.getElementById("workspace-heading").focus();
  }
  if (openingChat()) {
    setBadge(badge, "Opening", "badge-neutral");
  } else if (isStreaming) {
    setBadge(badge, appState.stopping.has(appState.activeSessionId) ? "Stopping" : "Replying", "badge-external");
  } else if (appState.gatewayConnected) {
    setBadge(badge, "Connected", "badge-ok");
  } else {
    setBadge(badge, "Not connected", "badge-neutral");
  }
  document.getElementById("sessions-empty").textContent = appState.gatewayConnected
    ? "No saved chats to show."
    : "No saved chats to show. They appear here when the app is connected to a gateway.";
  document.getElementById("chat-empty").textContent = appState.gatewayConnected
    ? "Type a message below to start a chat, or choose a saved chat from the list."
    : "You can start a chat when the app is connected to a gateway.";
  syncRename();
  syncChatSettings();
}

// The gateway reads the text before the first colon as the provider, so `llama3:8b` needs one.
function qualifiedModel(provider, model) {
  return model.startsWith(`${provider}:`) ? model : `${provider}:${model}`;
}

function validModelId(id) {
  return Boolean(id) && !/^:|:$|\s/.test(id);
}

// The profile key arrives with the catalogue. Wait before the first send only on devices
// where a choice might need restoring. Until then, never read another profile's choice.
function hasModelChoice() {
  if (appState.manualGateway) return false;
  try {
    return Object.keys(localStorage).some((key) => key.startsWith("model-choice:"));
  } catch {
    return false;
  }
}

function listsModel({ slug, models }, value) {
  return models.some((id) => qualifiedModel(slug, id) === value);
}

function pickerScope(settings = appState.chatSettings) {
  return appState.manualGateway ? "" : settings?.picker_scope || "";
}

// Keep a typed ID even if its provider lists other models. Drop a listed model that disappeared.
function lastModel(settings) {
  const scope = pickerScope(settings);
  if (!scope) return "";
  const { providers } = settings;
  try {
    const { model, custom } = JSON.parse(localStorage.getItem(`model-choice:${scope}`) || "{}");
    return typeof model === "string" && providers.some((provider) =>
      model.startsWith(`${provider.slug}:`) && validModelId(model.slice(provider.slug.length + 1)) &&
      (custom === true || listsModel(provider, model))
    ) ? model : "";
  } catch {
    return "";
  }
}

function rememberModel(settings, model) {
  const scope = pickerScope(settings);
  if (!scope) return "";
  const { providers } = settings;
  try {
    const key = `model-choice:${scope}`;
    if (model) {
      const custom = !providers.some((provider) => listsModel(provider, model));
      localStorage.setItem(key, JSON.stringify({ model, custom }));
    } else localStorage.removeItem(key);
    return "";
  } catch {
    return "The model changed in this chat, but this device could not save the choice for new chats.";
  }
}

function favouriteKey() {
  const scope = pickerScope();
  return scope && `model-favourites:${scope}`;
}

function savedFavourites() {
  const key = favouriteKey();
  if (!key) return new Set();
  try {
    const values = JSON.parse(localStorage.getItem(key) || "[]");
    return new Set(values.filter((id) => typeof id === "string" && id.includes(":")));
  } catch {
    return new Set();
  }
}

function addProviderModelChoices(choices, { slug, models, suggestions = [] }, favourites) {
  for (const name of models) choices.set(qualifiedModel(slug, name), slug);
  for (const name of suggestions) choices.set(qualifiedModel(slug, name), `${slug} suggestions`);
  // Keep a starred custom ID as long as its provider is still listed.
  for (const id of favourites) {
    if (id.startsWith(`${slug}:`) && !choices.has(id)) choices.set(id, slug);
  }
}

function collectModelChoices(settings, favourites) {
  const choices = new Map();
  for (const provider of settings?.providers ?? []) {
    addProviderModelChoices(choices, provider, favourites);
  }
  const own = settings?.pendingModel || settings?.session?.override.model;
  if (own && !choices.has(own)) choices.set(own, "This chat");
  return choices;
}

function modelChoiceLabel(settings, value) {
  if (value) return value;
  return settings?.model
    ? `Default (${qualifiedModel(settings.provider, settings.model)})`
    : "Default";
}

function modelChoices(query = "") {
  const settings = appState.chatSettings;
  const favourites = savedFavourites();
  const choices = collectModelChoices(settings, favourites);
  const terms = query.toLowerCase().split(/\s+/);
  const ordered = query ? choices.keys() : new Set([...favourites, "", ...choices.keys()]);
  const groups = new Map();
  for (const value of ordered) {
    if (value && !choices.has(value)) continue;
    const name = value.toLowerCase();
    if (!terms.every((term) => name.includes(term))) continue;
    const starred = favourites.has(value);
    const group = !query && starred ? "Favourites" : choices.get(value) || "";
    if (!groups.has(group)) groups.set(group, []);
    groups.get(group).push({ value, label: modelChoiceLabel(settings, value), starred });
  }
  return groups;
}

function fillModelSelect() {
  const select = document.getElementById("chat-model");
  select.replaceChildren();
  for (const [name, models] of modelChoices()) {
    if (!name) {
      select.prepend(new Option(models[0].label, ""));
      continue;
    }
    const group = document.createElement("optgroup");
    group.label = name;
    for (const { label, value } of models) group.append(new Option(label, value));
    select.append(group);
  }
  const settings = appState.chatSettings;
  select.value = settings?.pendingModel || settings?.session?.override.model || "";
  select.title = select.selectedOptions[0].textContent;
}

function modelRow({ value, label, starred }, current) {
  const row = document.createElement("div");
  row.className = "model-row";
  const choice = document.createElement("button");
  choice.className = "model-choice";
  choice.value = value;
  choice.textContent = label;
  if (value === current) {
    choice.setAttribute("aria-current", "true");
    choice.append(" (current)");
  }
  row.append(choice);
  if (value && favouriteKey()) {
    const star = document.createElement("button");
    star.textContent = starred ? "★" : "☆";
    star.setAttribute("aria-label", `Favourite ${value}`);
    star.setAttribute("aria-pressed", String(starred));
    star.value = value;
    row.append(star);
  }
  return row;
}

function chooseModelChoice(picker, value) {
  if (!picker.dialog.open) return;
  picker.dialog.close();
  if (value !== picker.select.value) void changeChatSetting("model", value, picker.select.id);
  else renderChatSettings(rememberModel(appState.chatSettings, value));
}

function toggleModelFavourite(picker, value) {
  const key = favouriteKey();
  if (!key) return;
  const favourites = savedFavourites();
  if (!favourites.delete(value)) favourites.add(value);
  try {
    localStorage.setItem(key, JSON.stringify([...favourites]));
  } catch {
    picker.storageError.textContent = "Could not save favourites on this device.";
    picker.storageError.hidden = false;
    return;
  }
  picker.storageError.hidden = true;
  fillModelSelect();
  drawModelPicker(picker);
}

function drawModelPicker(picker) {
  picker.results.scrollTop = 0;
  const query = picker.search.value.trim();
  const groups = modelChoices(query);
  // Consecutive keystrokes can still match a provider's entire catalogue.
  const key = query && JSON.stringify([picker.select.value, ...groups]);
  if (key && key === picker.lastResults) return;
  picker.lastResults = key;
  const list = document.createDocumentFragment();
  let matches = 0;
  for (const [name, models] of groups) {
    if (name) {
      const heading = document.createElement("h3");
      heading.textContent = name;
      list.append(heading);
    }
    for (const model of models) list.append(modelRow(model, picker.select.value));
    matches += models.length;
  }
  picker.results.replaceChildren(list);
  picker.count.textContent = matches
    ? `${matches} ${matches === 1 ? "choice" : "choices"}`
    : "No models match. Try another name.";
}

function openModelPicker(picker) {
  if (savingChatSetting()) return;
  picker.search.value = "";
  picker.storageError.hidden = true;
  document.getElementById("model-keys").textContent = favouriteKey()
    ? "Enter selects the first match. Shift+Enter stars it. New chats remember your choice on this device."
    : "Enter selects the first match for this chat.";
  const { providers, provider: defaultProvider } = appState.chatSettings;
  const current = picker.select.value.split(":", 1)[0] || defaultProvider;
  picker.provider.replaceChildren(...providers.map(({ slug }) => new Option(slug, slug, false, slug === current)));
  const custom = document.getElementById("model-custom");
  custom.hidden = providers.length === 0;
  custom.open = !providers.some(({ models, suggestions }) => models.length || suggestions?.length);
  picker.modelId.value = "";
  picker.modelId.setCustomValidity("");
  drawModelPicker(picker);
  picker.dialog.showModal();
  // The hidden list ignores scroll changes until the dialog opens.
  picker.results.scrollTop = 0;
  picker.search.focus();
}

function ignoreModelPickerKey(picker, event) {
  if (!picker.dialog.open || event.isComposing || event.keyCode === 229) return true;
  if (event.key === "Enter" && event.repeat) {
    event.preventDefault();
    return true;
  }
  return event.target !== picker.search && !picker.results.contains(event.target);
}

function handleModelPickerEnter(picker, event) {
  event.preventDefault();
  const option = event.target === picker.search ? picker.results.querySelector(".model-choice") : event.target;
  if (!event.shiftKey) {
    option?.click();
    return;
  }
  if (option?.value) toggleModelFavourite(picker, option.value);
  picker.search.focus();
}

function moveModelPickerFocus(picker, event) {
  event.preventDefault();
  const step = event.key === "ArrowDown" ? 1 : -1;
  const choices = Array.from(picker.results.querySelectorAll(".model-choice"));
  const index = choices.indexOf(event.target.closest(".model-row")?.firstElementChild) + step;
  (choices[index] ?? picker.search).focus();
}

function handleModelPickerKey(picker, event) {
  if (ignoreModelPickerKey(picker, event)) return;
  if (event.key === "Enter" && (event.target === picker.search || event.shiftKey)) {
    handleModelPickerEnter(picker, event);
  } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
    moveModelPickerFocus(picker, event);
  }
}

function wireModelPicker() {
  const picker = {
    dialog: document.getElementById("model-picker"),
    search: document.getElementById("model-filter"),
    results: document.getElementById("model-results"),
    count: document.getElementById("model-count"),
    provider: document.getElementById("model-provider"),
    modelId: document.getElementById("model-id"),
    storageError: document.getElementById("model-storage-error"),
    select: document.getElementById("chat-model"),
    lastResults: undefined,
  };
  document.getElementById("find-model").addEventListener("click", () => openModelPicker(picker));
  picker.search.addEventListener("input", () => drawModelPicker(picker));
  document.getElementById("model-cancel").addEventListener("click", () => picker.dialog.close());
  picker.modelId.addEventListener("input", () => picker.modelId.setCustomValidity(""));
  picker.provider.addEventListener("change", () => picker.modelId.setCustomValidity(""));
  document.getElementById("model-by-id").addEventListener("submit", (event) => {
    event.preventDefault();
    const value = qualifiedModel(picker.provider.value, picker.modelId.value.trim());
    if (!validModelId(value.slice(picker.provider.value.length + 1))) {
      picker.modelId.setCustomValidity("Enter a model ID without spaces, such as llama3:8b.");
      picker.modelId.reportValidity();
      return;
    }
    chooseModelChoice(picker, value);
  });
  picker.results.addEventListener("click", (event) => {
    if (!picker.dialog.open) return;
    const button = event.target.closest("button");
    if (!button) return;
    if (button.hasAttribute("aria-pressed") || (button.value && event.shiftKey)) {
      toggleModelFavourite(picker, button.value);
      picker.search.focus();
    } else chooseModelChoice(picker, button.value);
  });
  picker.dialog.addEventListener("keydown", (event) => handleModelPickerKey(picker, event));
}

function fillChatSelect(select, defaultLabel, values, chosen) {
  const options = [["", defaultLabel]];
  for (const value of new Set(chosen ? [...values, chosen] : values)) {
    options.push([value, value]);
  }
  select.replaceChildren(
    ...options.map(([value, label]) => {
      const option = document.createElement("option");
      option.value = value;
      option.textContent = label;
      return option;
    })
  );
  select.value = chosen || "";
  // A closed list can cut a long name short.
  select.title = select.selectedOptions[0].textContent;
}

// Rebuilding closes an open list, so call this only after a load or a save.
function renderChatSettings(error = "") {
  const settings = appState.chatSettings;
  const own = settings?.session?.override;
  const providers = settings?.providers ?? [];
  fillModelSelect();
  fillChatSelect(
    document.getElementById("chat-effort"),
    "Automatic",
    settings?.session?.supported_efforts ?? NEW_CHAT_EFFORTS,
    own?.reasoning_effort
  );
  const hints = [];
  if (settings && !providers.length) {
    hints.push("To use another model in this chat, name it under Model provider in Gateway.");
  } else if (settings && !providers.some(({ models, suggestions }) => models.length || suggestions?.length)) {
    hints.push("Choose Find to enter a model ID for your provider.");
  }
  if (settings?.pendingModel) {
    hints.push("The next message will try your last choice on this device. Choose Default to clear it.");
  }
  if (settings?.session?.supported_efforts.length === 0 && (own.model || settings.model)) {
    hints.push("This model reports no effort levels.");
  }
  const hintEl = document.getElementById("chat-settings-hint");
  hintEl.textContent = hints.join(" ");
  hintEl.hidden = hints.length === 0;
  const errorEl = document.getElementById("chat-settings-error");
  errorEl.textContent = error;
  errorEl.hidden = !error;
  const providerEl = document.getElementById("provider-select");
  const listed = new Set(Array.from(providerEl.options, ({ value }) => value));
  for (const { slug, source } of providers) {
    if (source === "configured" && !listed.has(slug)) {
      const option = document.createElement("option");
      option.value = slug;
      option.textContent = slug;
      providerEl.append(option);
    }
  }
}

// Gateway errors end with or without a full stop.
function sentence(text) {
  return text.replace(/\.?$/, ".");
}

function savingChatSetting() {
  return !["", "loading"].includes(appState.chatSettingsBusy);
}

function syncChatSettings() {
  const { chatSettings, chatSettingsBusy: busy, gatewayConnected, pendingSend } = appState;
  const off = !gatewayConnected || !chatSettings || Boolean(pendingSend);
  const model = document.getElementById("chat-model");
  const effort = document.getElementById("chat-effort");
  // A list stays on during its own save, or the next key press would miss it.
  model.disabled = off || !["", model.id].includes(busy);
  const find = document.getElementById("find-model");
  find.disabled = model.disabled;
  find.setAttribute("aria-disabled", String(model.disabled || Boolean(busy)));
  const picker = document.getElementById("model-picker");
  if (find.disabled && picker.open) picker.close();
  effort.disabled = off || !["", effort.id].includes(busy) || effort.options.length === 1;
  document.getElementById("chat-send-btn").disabled = !gatewayConnected || sendingIsOff();
  // What kept a waiting message back may be over.
  settleAllWaiting();
}

function chatSettingsLoadState(needsModel) {
  if (!appState.gatewayConnected) return "";
  return needsModel ? "restoring" : "loading";
}

function applyPendingModel(settings, retryModel) {
  if (!settings.session && appState.activeSessionId === null) {
    settings.pendingModel = lastModel(settings);
  } else if (retryModel && settings.session?.override.model !== retryModel) {
    settings.pendingModel = retryModel;
  }
}

// Shows `error` from an earlier step until the next load. Resolves to the text shown,
// or to null when a later load or save took over.
async function loadChatSettings(error = "", retryModel = "") {
  const generation = ++appState.chatSettingsGen;
  appState.chatSettings = null;
  const needsModel = Boolean(retryModel) || (appState.activeSessionId === null && hasModelChoice());
  appState.chatSettingsBusy = chatSettingsLoadState(needsModel);
  // The last chat's choices must not show whilst this chat's load.
  renderChatSettings(error);
  syncChatSettings();
  if (appState.gatewayConnected) {
    try {
      const settings = await invokeCommand("session_settings", {
        sessionId: appState.activeSessionId,
      });
      if (generation !== appState.chatSettingsGen) return null;
      applyPendingModel(settings, retryModel);
      appState.chatSettings = settings;
    } catch (err) {
      if (generation !== appState.chatSettingsGen) return null;
      error +=
        (error && " ") +
        `Could not load the model settings: ${sentence(String(err))} ` +
        "Open the chat again or choose New chat to retry.";
      if (needsModel) {
        renderChatSettings(error);
        syncChatSettings();
        return error;
      }
    }
  }
  appState.chatSettingsBusy = "";
  renderChatSettings(error);
  syncChatSettings();
  return error;
}

function chatSettingOutcome(setting, source, choice, restoring, update) {
  let error = "";
  if (restoring && update.session.override.model !== choice) {
    error = "The gateway did not select your saved model. Try again or choose another model.";
  } else if (!update.error) {
    appState.chatSettings.pendingModel = "";
  }
  if (!update.error && source === "chat-model") {
    error = rememberModel(appState.chatSettings, update.session.override.model);
  }
  if (update.error) {
    error = `Could not change this setting: ${sentence(update.error)}`;
    if (setting === "model" && update.session.override.reasoning_effort) {
      error += " Set Effort to Automatic, then choose the model again.";
    }
  }
  return error;
}

function movePendingImages(sessionId) {
  if (appState.activeSessionId === null) imageBox.move(null, sessionId);
}

// Resolves to the error shown, empty when the gateway applied the change, or to null when
// another chat is on screen by then. `source` is the id of the list that made the choice.
async function changeChatSetting(setting, value, source = "saving") {
  // An effort change creates a session too. Its supported levels depend on the model.
  if (setting === "reasoning_effort" && appState.chatSettings?.pendingModel) {
    const result = await changeChatSetting("model", appState.chatSettings.pendingModel);
    if (result !== "") return result;
  }
  appState.nextChoice = value;
  if (savingChatSetting()) return null;
  const generation = ++appState.chatSettingsGen;
  // A choice in a new chat makes that chat, so a saved chat still loading must not replace it.
  if (appState.activeSessionId === null) {
    appState.selectionGen += 1;
    appState.newChat = true;
  }
  // Loading the settings again after a failure turns the list off, which drops its focus.
  const focused = document.activeElement;
  let error;
  appState.chatSettingsBusy = source;
  // This also takes 'Opening' off the badge when the load was dropped above.
  updateStreamingControls(appState.streaming);
  while (appState.nextChoice !== null) {
    const choice = appState.nextChoice || null;
    appState.nextChoice = null;
    error = "";
    try {
      const update = await invokeCommand("update_session_settings", {
        sessionId: appState.activeSessionId,
        setting,
        value: choice,
      });
      if (generation !== appState.chatSettingsGen) return null;
      movePendingImages(update.session.session_id);
      appState.activeSessionId = update.session.session_id;
      appState.chatSettings.session = update.session;
      const restoring = setting === "model" && source === "saving" && appState.chatSettings.pendingModel;
      error = chatSettingOutcome(setting, source, choice, restoring, update);
    } catch (err) {
      if (generation !== appState.chatSettingsGen) return null;
      const keep = appState.chatSettings?.pendingModel || "";
      // The gateway may hold the change even so. Show what it holds.
      error = await loadChatSettings(`Could not change this setting: ${sentence(String(err))}`, keep);
      if (document.activeElement === document.body) focused.focus();
      return error;
    }
  }
  appState.chatSettingsBusy = "";
  renderChatSettings(error);
  syncChatSettings();
  return error;
}

// In another view the transcript has no layout, so its last known position stands. It also
// stands when only the sizes changed, or a notice above the chat would stop it following a reply.
function readTranscriptScroll(moved = false) {
  if (appState.view !== "workspace") return;
  const transcriptEl = document.getElementById("chat-transcript");
  const { clientHeight, scrollHeight, scrollTop } = transcriptEl;
  if (!moved && scrollTop === appState.drawnTop) return;
  appState.drawnTop = scrollTop;
  appState.transcriptTop =
    scrollHeight - scrollTop - clientHeight <= FOLLOW_DISTANCE ? Infinity : scrollTop;
  anchorTranscript(transcriptEl);
}

function applyTranscriptScroll() {
  const transcriptEl = document.getElementById("chat-transcript");
  transcriptEl.scrollTop = Math.min(appState.transcriptTop, transcriptEl.scrollHeight);
  appState.drawnTop = transcriptEl.scrollTop;
  anchorTranscript(transcriptEl);
}

// When the width changes, the browser moves the messages to keep the same words in view. That
// helps someone who scrolled up, but at the end it would look like their own scrolling.
function anchorTranscript(transcriptEl) {
  transcriptEl.style.overflowAnchor = appState.transcriptTop === Infinity ? "none" : "auto";
}

function toolCallLabel(msg, { state }) {
  if (state === "failed") return "Failed";
  if (state === "done") return "Done";
  return msg.status === "streaming" && appState.gatewayConnected ? "Running" : "No result";
}

function messageStatusLabel({ role, status }, ended) {
  if (status === "streaming") return ended ? "Not finished" : "Replying";
  if (status === "interrupted") return "Stopped";
  // Nothing in this chat shows what the message waits for.
  if (status === "held" && appState.behindOthers.has(appState.activeSessionId)) {
    return "Waiting for another chat\u2019s reply";
  }
  if (status === "queued" || status === "held") return "Waiting for its turn";
  if (status === "unsent") return "Not sent";
  if (status !== "failed" || role === "error") return "";
  // The gateway may have received a message even when sending it reported an error.
  return role === "user" ? "May not have been sent" : "Failed";
}

function renderToolCalls(msg) {
  let details = msg.el.querySelector(".tool-calls");
  if (!details) {
    details = document.createElement("details");
    details.className = "tool-calls";
    details.setAttribute("aria-live", "off");
    details.append(document.createElement("summary"), document.createElement("ol"));
    // The next piece of a reply must not scroll past a list that was just opened.
    details.addEventListener("toggle", () => readTranscriptScroll(true));
    msg.el.append(details);
  }
  const calls = msg.toolCalls;
  const [summary, list] = details.children;
  const failed = calls.filter(({ state }) => state === "failed").length;
  summary.textContent =
    `Tool calls: ${calls.length < MAX_TOOL_CALLS ? "" : "first "}${calls.length}` +
    (failed ? `, ${failed} failed` : "");
  for (const [index, call] of calls.entries()) {
    const item = document.createElement("li");
    const lines = [
      `${call.name}: ${toolCallLabel(msg, call)}`,
      call.context,
      call.result && `Result: ${call.result}`,
    ];
    for (const text of lines.filter(Boolean)) {
      const line = document.createElement("p");
      line.textContent = text;
      item.append(line);
    }
    // Replacing a call that is the same would clear any text selected in it.
    const shown = list.children[index];
    if (!shown) list.append(item);
    else if (!shown.isEqualNode(item)) shown.replaceWith(item);
  }
}

function sameParts(parts, last) {
  return Boolean(last) && parts.every((part, index) => part === last[index]);
}

function renderHeading() {
  const active = appState.sessions.find((s) => s.id === appState.activeSessionId);
  document.getElementById("workspace-heading").textContent = active
    ? sessionName(active)
    : appState.activeSessionId
      ? "Chat"
      : "New chat";
  syncRename();
}

// The gateway can name only a chat that this window has opened, so only the chat on screen has the
// button. A chat with no saved message, or whose name has not loaded, has no name to change.
function syncRename() {
  const id = appState.activeSessionId;
  if (appState.renaming && appState.renaming.id !== id) appState.renaming = null;
  const open = appState.renaming !== null;
  const named = appState.sessions.some((chat) => chat.id === id && chat.title !== undefined);
  hideNotice(document.getElementById("chat-rename-form"), !open);
  hideNotice(document.getElementById("chat-rename-btn"), open || !named || !appState.gatewayConnected);
}

function showRenameError(text) {
  const errorEl = document.getElementById("chat-rename-error");
  errorEl.textContent = text;
  errorEl.hidden = !text;
}

function setChatName(id, title) {
  const row = appState.sessions.find((chat) => chat.id === id);
  if (row) row.title = title;
  renderSessionSidebar();
  renderHeading();
}

// This window made the row of an older or a new chat itself, so only the gateway knows its name.
async function loadChatName(id) {
  const unnamed = () => appState.sessions.some((chat) => chat.id === id && chat.title === undefined);
  if (unnamed()) await readChatName(id, unnamed);
}

async function readChatName(id, wanted) {
  try {
    const title = await invokeCommand("chat_name", { sessionId: id });
    if (wanted()) setChatName(id, title);
  } catch {
    // The chat keeps the name on screen. One with only its first words cannot be renamed over a
    // name not seen.
  }
}

function startRename() {
  const id = appState.activeSessionId;
  const input = document.getElementById("chat-rename-input");
  appState.renaming = { id, saving: false };
  input.readOnly = false;
  document.getElementById("chat-rename-hint").hidden = true;
  input.value = appState.sessions.find((chat) => chat.id === id).title;
  showRenameError("");
  syncRename();
  input.focus();
  input.select();
}

function endRename() {
  const focused = document.getElementById("chat-rename-form").contains(document.activeElement);
  appState.renaming = null;
  syncRename();
  if (focused) document.getElementById("chat-rename-btn").focus();
}

function cancelRename() {
  if (!appState.renaming.saving) {
    endRename();
    return;
  }
  // The gateway may have the new name by now.
  announce(document.getElementById("chat-rename-hint").textContent);
}

async function saveChatName(event) {
  event.preventDefault();
  const form = appState.renaming;
  if (form.saving) return;
  const input = document.getElementById("chat-rename-input");
  const title = input.value.trim();
  if (!title) {
    showRenameError("Type a name for this chat.");
    input.focus();
    return;
  }
  showRenameError("");
  const was = sessionName(appState.sessions.find((chat) => chat.id === form.id));
  // The field cannot change during a save, so that the name on screen is the one that is saved.
  form.saving = true;
  const save = (nameSaves.get(form.id) ?? 0) + 1;
  nameSaves.set(form.id, save);
  input.readOnly = true;
  document.getElementById("chat-rename-hint").hidden = false;
  try {
    const saved = await invokeCommand("chat_name", { sessionId: form.id, title });
    if (appState.renaming === form) endRename();
    setChatName(form.id, saved);
    announce("Chat renamed.");
    // A list that is on its way may hold the old name.
    if (appState.sessionsRefreshing || appState.sessionsLoadingMore) void refreshSessions();
  } catch (err) {
    const here = appState.renaming === form;
    const chat = here ? "the chat" : `'${was}'`;
    const why = sentence(String(err));
    const unsure = [CONNECTION_CLOSED, NO_ANSWER].includes(why);
    const error = unsure
      ? `${why} The new name of ${chat} may have been saved.`
      : `Could not rename ${chat}: ${why}`;
    if (unsure) void readChatName(form.id, () => nameSaves.get(form.id) === save);
    if (!here) {
      const errorEl = document.getElementById("chat-error");
      errorEl.textContent = error;
      errorEl.hidden = false;
      return;
    }
    form.saving = false;
    input.readOnly = false;
    document.getElementById("chat-rename-hint").hidden = true;
    showRenameError(error);
  }
}

// What the person can do with a message that this window has not sent yet.
function waitingActions(msg) {
  const row = document.createElement("div");
  row.className = "action-row";
  if (msg.status === "unsent") {
    const send = transcriptButton("Send message");
    send.disabled = !appState.gatewayConnected;
    send.addEventListener("click", async () => {
      if (sendingIsOff()) return;
      const model = appState.chatSettings?.pendingModel;
      if (model && (await changeChatSetting("model", model)) !== "") return;
      if (!appState.messages.includes(msg)) return;
      document.getElementById("chat-input").focus();
      void deliverMessage(msg, appState.activeSessionId, true);
    });
    row.append(send);
  }
  const edit = transcriptButton("Edit message");
  edit.addEventListener("click", () => takeBackMessage(msg));
  row.append(edit);
  return row;
}

function takeBackMessage(message) {
  appState.waiting = appState.waiting.filter((entry) => entry.message !== message);
  appState.messages = appState.messages.filter((msg) => msg !== message);
  const input = document.getElementById("chat-input");
  input.value = [message.content, input.value].filter(Boolean).join("\n\n");
  imageBox.put(appState.activeSessionId, message);
  renderTranscript();
  input.focus();
  announce("The message is back in the message box.");
}

function renderTranscript(toEnd = false) {
  const transcriptEl = document.getElementById("chat-transcript");
  const emptyEl = document.getElementById("chat-empty");
  if (!transcriptEl) return;

  renderHeading();
  imageBox.show(appState.activeSessionId);
  saveUnsentSoon();

  if (toEnd) appState.transcriptTop = Infinity;
  else readTranscriptScroll();
  const kept = new Set(appState.messages.map(({ el }) => el));
  for (const el of Array.from(transcriptEl.children)) {
    if (!kept.has(el)) el.remove();
  }
  if (appState.messages.length === 0) {
    transcriptEl.hidden = true;
    if (emptyEl) emptyEl.hidden = false;
    return;
  }

  if (emptyEl) emptyEl.hidden = true;
  transcriptEl.hidden = false;

  for (const [index, msg] of appState.messages.entries()) {
    // Moving a tool list would drop its focus and any click under way, so its message stays put.
    msg.el ??= document.createElement("article");
    const article = msg.el;

    // Drawing the same text again would drop the focus on a link in it.
    // Each piece of a running reply redraws it, which would drop a click on a button in it.
    const canCopy = msg.status !== "streaming" || !appState.streaming;
    const label = messageStatusLabel(msg, canCopy);
    const drawn = [msg.status, label, msg.content, canCopy, msg.status === "unsent" && appState.gatewayConnected];
    if (!article.isConnected || !sameParts(drawn, msg.drawn)) {
      msg.drawn = drawn;
      article.className =
        msg.status === "failed"
          ? `chat-message role-${msg.role} status-failed`
          : `chat-message role-${msg.role}`;
      const head = document.createElement("div");
      head.className = "chat-message-head";
      const roleLabel = document.createElement("span");
      roleLabel.textContent = ROLE_LABELS[msg.role];
      const statusLabel = document.createElement("span");
      statusLabel.textContent = label;
      head.appendChild(roleLabel);
      if (label) head.appendChild(statusLabel);
      if (msg.status === "held" || msg.status === "unsent") head.append(waitingActions(msg));
      else if (canCopy && msg.content) head.append(copyButton("Copy message", msg.content));

      const body = document.createElement("div");
      body.className = "prose";
      if (Array.isArray(msg.blocks) && msg.blocks.length > 0) {
        renderBlocksInto(body, msg.blocks);
        for (const pre of canCopy ? body.querySelectorAll("pre") : []) {
          pre.before(copyButton("Copy code", pre.textContent));
        }
      } else {
        const p = document.createElement("p");
        p.textContent = msg.content || "";
        body.appendChild(p);
      }
      if (msg.images?.length > 0) body.append(imageBox.pictures(msg.images));
      if (msg.imagesLost > 0) body.append(imagesNote(msg));
      // A screen reader reads the reply once it has ended, not again with each piece, and a
      // person's own message once, not again when it stops waiting.
      const reread = article.isConnected && msg.role === "user" && msg.status !== "failed";
      if (!canCopy || reread) for (const part of [head, body]) part.setAttribute("aria-live", "off");

      if (article.isConnected) {
        const { activeElement } = document;
        const focused = article.children[0].contains(activeElement);
        article.children[0].replaceWith(head);
        article.children[1].replaceWith(body);
        if (focused) {
          const buttons = [...head.querySelectorAll("button")];
          const same = buttons.find(({ textContent }) => textContent === activeElement.textContent);
          (same ?? buttons.at(-1))?.focus({ preventScroll: true });
        }
      } else {
        article.replaceChildren(head, body);
        transcriptEl.insertBefore(article, transcriptEl.children[index] ?? null);
      }
    }
    // A call that starts or ends makes a new list, so the same list needs no comparison.
    const drawnCalls = [msg.toolCalls, msg.status, appState.gatewayConnected];
    if (msg.toolCalls && !sameParts(drawnCalls, msg.drawnCalls)) {
      msg.drawnCalls = drawnCalls;
      renderToolCalls(msg);
    }
  }
  applyTranscriptScroll();
}

function applySessionHistory(history, toEnd = true) {
  appState.pendingSend = null;
  appState.newChat = false;
  if (!history) {
    appState.activeSessionId = null;
    appState.messages = [];
    returnUnsentMessages();
    updateStreamingControls(false);
    renderSessionSidebar();
    renderTranscript(true);
    void loadChatSettings();
    return;
  }
  appState.activeSessionId = history.session_id;
  // Another program's reply in this chat can end first, and a waiting message does not follow that one.
  if (history.recovered_admission_id) appState.admissions.set(history.session_id, history.recovered_admission_id);
  appState.messages = Array.isArray(history.messages) ? history.messages : [];
  if (history.running) listStartedChat(history.session_id, appState.messages);
  else listRestoredChat(history.session_id, appState.messages);
  returnUnsentMessages();
  for (const { sessionId, message } of appState.waiting) {
    if (sessionId === history.session_id) appState.messages.push(message);
  }
  updateStreamingControls(Boolean(history.running));
  setReplying(history.session_id, Boolean(history.running));
  const piece = history.running && appState.lastPieces.get(history.session_id);
  const shown = piece && appState.messages.find(({ id }) => id === piece.message_id);
  if (piece && piece.content.startsWith(shown?.content ?? "")) applyMessageStreamEvent(piece);
  renderSessionSidebar();
  renderTranscript(toEnd);
  void loadChatSettings();
  void loadChatName(history.session_id);
}

function bufferPendingStreamEvent(event) {
  const pending = appState.pendingSend;
  if (!pending || pending.targetSessionId !== null) {
    return;
  }
  const sid = typeof event.session_id === "string" ? event.session_id : "";
  if (!sid) {
    return;
  }
  let queue = pending.bufferedBySession.get(sid);
  if (!queue) {
    if (pending.bufferedBySession.size >= MAX_BUFFERED_SESSIONS) {
      return;
    }
    queue = [];
    pending.bufferedBySession.set(sid, queue);
  }
  if (queue.length < MAX_BUFFERED_EVENTS_PER_SESSION) {
    queue.push(event);
  }
}

function canApplyStreamEvent(event) {
  const sid = typeof event.session_id === "string" ? event.session_id : "";
  if (appState.activeSessionId !== null) {
    return !sid || appState.activeSessionId === sid;
  }
  bufferPendingStreamEvent(event);
  return false;
}

// Puts a message directly above `next`, or last. One that moves is drawn again in its new place.
function placeMessage(message, next) {
  const placed = appState.messages.filter((msg) => msg !== message);
  placed.splice(next ? placed.indexOf(next) : placed.length, 0, message);
  if (sameParts(placed, appState.messages)) return;
  message.el?.remove();
  appState.messages = placed;
}

// Puts a message below the chat so far and above the ones that still wait for their turn.
function addAboveWaiting(message, waits = ["queued", "held", "unsent"]) {
  placeMessage(message, appState.messages.find((msg) => msg !== message && waits.includes(msg.status)));
}

function getOrCreateAssistantMessage(messageId, initialStatus) {
  const existing = appState.messages.find((m) => m.id === messageId);
  if (existing) {
    return existing;
  }
  const prompt = appState.messages.find(
    (m) => m.status === "queued" && m.admission_id === messageId
  );
  const created = {
    id: messageId,
    role: "assistant",
    content: "",
    blocks: [],
    status: initialStatus,
  };
  if (prompt) {
    prompt.status = "complete";
    appState.messages.splice(appState.messages.indexOf(prompt) + 1, 0, created);
  } else {
    addAboveWaiting(created);
  }
  return created;
}

function claimPendingSend(sendContext) {
  if (appState.pendingSend !== sendContext) {
    return false;
  }
  appState.pendingSend = null;
  return true;
}

function applyMessageStreamEvent(event, options = {}) {
  switch (event.kind) {
    case "message_start": {
      getOrCreateAssistantMessage(event.message_id, "streaming");
      updateStreamingControls(true);
      renderTranscript();
      break;
    }
    case "message_delta": {
      const target = getOrCreateAssistantMessage(event.message_id, "streaming");
      target.content = event.content;
      target.blocks = Array.isArray(event.blocks) ? event.blocks : [];
      target.status = "streaming";
      updateStreamingControls(true);
      renderTranscript();
      break;
    }
    case "tool_call": {
      const starts = event.state === "running";
      // A finish that arrives without its start must not create an empty reply.
      const target = starts
        ? getOrCreateAssistantMessage(event.message_id, "streaming")
        : appState.messages.find((m) => m.id === event.message_id);
      const known = target?.toolCalls?.find((call) => call.tool_id === event.tool_id);
      if (!starts && known) {
        const ended = { ...known, state: event.state, result: event.result };
        target.toolCalls = target.toolCalls.map((call) => (call === known ? ended : call));
      } else if (starts && !known && (target.toolCalls?.length ?? 0) < MAX_TOOL_CALLS) {
        target.toolCalls = [...(target.toolCalls ?? []), { ...event }];
      }
      renderTranscript();
      break;
    }
    case "message_complete": {
      const target = getOrCreateAssistantMessage(
        event.message_id,
        event.status || "complete"
      );
      target.content = event.content || target.content;
      target.blocks = Array.isArray(event.blocks) ? event.blocks : target.blocks;
      target.status = event.status || "complete";
      if (
        appState.pendingSend &&
        (!event.session_id || event.session_id === appState.pendingSend.targetSessionId) &&
        !appState.pendingSend.priorMessageIds.has(event.message_id)
      ) {
        appState.pendingSend.completed = true;
      }
      if (event.error) {
        addAboveWaiting({
          id: `err-${event.message_id}`,
          role: "error",
          content: event.error,
          blocks: [],
          status: "failed",
        });
      }
      const persistenceWarning =
        event.warning ||
        (event.reply_saved === false
          ? "This reply was not saved. Copy it now if you want to keep it."
          : "");
      if (persistenceWarning) {
        addAboveWaiting({
          id: `warn-${event.message_id}`,
          role: "system",
          content: persistenceWarning,
          blocks: [],
          status: "warning",
        });
        announce(persistenceWarning);
      }
      // It may say to wait for this reply.
      const errorEl = document.getElementById("chat-error");
      errorEl.hidden = true;
      errorEl.textContent = "";
      updateStreamingControls(false);
      renderTranscript();
      if (!options.skipRefresh) {
        void refreshSessions();
      }
      break;
    }
  }
}

function setGatewayConnected(connected) {
  if (!connected && appState.gatewayConnected) appState.connectionLost = true;
  appState.gatewayConnected = connected;
}

// Drops what was still loading and redraws the page, however the app learnt that the gateway is
// gone. Work that must stop with the connection belongs here.
function forgetReplies() {
  for (const known of ["replyingChats", "replyEnds", "admissions", "stopping"]) appState[known].clear();
}

function dropGatewayWork() {
  appState.selectionGen += 1;
  invalidateSessionRequests();
  // Whether they still reply is not known until each chat opens again.
  forgetReplies();
  appState.lastPieces.clear();
  for (const msg of appState.messages) {
    if (msg.status === "queued") msg.status = "failed";
  }
  stopWaiting();
  updateStreamingControls(false);
  renderSessionSidebar();
  renderTranscript();
}

// Writes characters that show nothing, or that move the text around them, as marked codes. The mark
// tells them from a text that spells the same code.
function showExactly(element, text) {
  const hidden = /([^\P{C}\n]|[^\P{Z} ]|[\p{Default_Ignorable_Code_Point}\u2800])/u;
  const parts = text.split(hidden).map((part, index) => {
    if (index % 2 === 0) return part;
    const code = document.createElement("mark");
    code.textContent = `\\u{${part.codePointAt(0).toString(16)}}`;
    return code;
  });
  element.replaceChildren(...parts);
}

function removeApproval(approval) {
  const hadFocus = approval.card.contains(document.activeElement);
  approval.card.remove();
  const [first] = appState.approvals;
  appState.approvals = appState.approvals.filter((other) => other !== approval);
  if (first === approval && appState.approvals.length > 0) {
    // It takes the place of the last one, so it must not look as if that one is still there.
    appState.approvals[0].card.querySelector("h2").textContent =
      "Another command is waiting. Allow it to run once?";
  }
  if (!hadFocus) return;
  // Never a button of the next request or the message box. An Enter meant for this request would
  // answer that one, or send what is in the box.
  const next =
    appState.approvals[0]?.card.querySelector(".approval-details") ??
    document.getElementById("main-content");
  next.focus();
}

// Removes requests that can no longer be answered. One whose answer was sent says how that ended.
function endApprovals(ended = () => true) {
  const over = appState.approvals.filter((approval) => !approval.answered && ended(approval));
  if (over.length === 0) return;
  over.forEach(removeApproval);
  announce("A command is no longer waiting for your answer.");
}

// Asks about a command that the gateway holds. The request never takes the focus, so typing cannot
// answer it, and Allow once stays off until the whole command has been on the screen.
function showApproval(event) {
  const { session_id: sessionId, request_id: requestId, replay_epoch: epoch } = event;
  const shown = appState.approvals.some(
    (other) =>
      other.sessionId === sessionId && other.requestId === requestId && other.epoch === epoch
  );
  if (shown) return;
  const template = document.getElementById("approval-template");
  const card = template.content.firstElementChild.cloneNode(true);
  const [list, details, hintEl, errorEl] = ["dl", ".approval-details", ".field-hint", ".field-error"].map(
    (part) => card.querySelector(part)
  );
  const [refuseBtn, allowBtn] = card.querySelectorAll("button");
  const approval = { sessionId, requestId, epoch, card, answered: false };

  const chat = appState.sessions.find(({ id }) => id === sessionId);
  for (const [name, text, tag] of [
    ["Chat", chat ? sessionName(chat) : "A chat that is not in the list", "span"],
    ["Reason", event.reasons.join("\n"), "span"],
    ["Folder", event.folder, "code"],
    ["Command", event.command, "code"],
    ["Also sent with the call", event.settings, "code"],
  ]) {
    if (!text) continue;
    const term = document.createElement("dt");
    term.textContent = name;
    const value = document.createElement(tag);
    showExactly(value, text);
    const description = document.createElement("dd");
    description.append(value);
    list.append(term, description);
  }

  let drawnAt = null;
  let pressedAt = null;
  let rested = false;
  let read = false;
  approval.update = () => {
    // It has no height until the requests before it are gone.
    const covered = details.clientHeight === 0 || document.querySelector("dialog[open]");
    if (approval.answered || covered) return;
    if (drawnAt === null) {
      drawnAt = performance.now();
      setTimeout(() => {
        rested = true;
        approval.update();
      }, APPROVAL_REST);
    }
    // Zoomed screens round these to within a pixel.
    read ||= details.scrollTop + details.clientHeight >= details.scrollHeight - 1;
    if (read) {
      hintEl.textContent =
        "Allow once runs this command one time. With no answer in 5 minutes, it is refused.";
    }
    allowBtn.disabled = !(read && rested);
  };

  const answer = async (allow) => {
    approval.answered = true;
    // A button that is turned off loses focus.
    details.focus();
    refuseBtn.disabled = true;
    allowBtn.disabled = true;
    hintEl.textContent = "Sending your answer.";
    try {
      const { status } = await invokeCommand("answer_approval", { sessionId, requestId, allow });
      if (status === (allow ? "allowed" : "refused")) {
        removeApproval(approval);
        announce(allow ? "Command allowed once." : "Command refused.");
        return;
      }
      errorEl.textContent =
        {
          allowed: "This command had already been allowed, so it may have run.",
          refused: "This command had already been refused, so it did not run.",
        }[status] ?? "This request had already ended, so your answer was not used.";
    } catch (err) {
      const outcome = allow
        ? "so the command may have run."
        : "so the command may still wait. It is then refused after 5 minutes.";
      errorEl.textContent = `The app could not confirm your answer, ${outcome} ${sentence(String(err))}`;
    }
    errorEl.hidden = false;
    hintEl.hidden = true;
    allowBtn.remove();
    refuseBtn.textContent = "Dismiss";
    refuseBtn.disabled = false;
  };

  refuseBtn.addEventListener("click", () => {
    if (approval.answered) removeApproval(approval);
    else void answer(false);
  });
  for (const press of ["pointerdown", "keydown"]) {
    allowBtn.addEventListener(press, ({ timeStamp }) => {
      pressedAt = timeStamp;
    });
  }
  allowBtn.addEventListener("click", ({ detail, timeStamp }) => {
    // The mouse went down before the button was on, or in a run of clicks that may have been meant
    // for the request before.
    const stray = detail > 0 && (pressedAt === null || appState.pressHurried);
    // A window that stood still gets a press late, when the button is already on.
    const at = pressedAt ?? timeStamp;
    pressedAt = null;
    if (!stray && at - drawnAt >= APPROVAL_REST) void answer(true);
  });
  details.addEventListener("scroll", approval.update);
  new ResizeObserver(approval.update).observe(details);
  appState.approvals.push(approval);
  document.getElementById("approval-requests").append(card);
  announce("A command is waiting for your answer.");
}

function handleStreamEvent(event) {
  if (!event || typeof event !== "object") {
    return;
  }
  switch (event.kind) {
    case "message_start":
    case "message_delta":
    case "message_complete":
    case "tool_call": {
      // A recovered turn may finish in a session this window is not showing.
      if (event.kind === "message_complete") {
        void refreshRecoveryNotice();
      }
      if (event.kind !== "tool_call") {
        setReplying(event.session_id, event.kind !== "message_complete");
      }
      if (event.kind === "message_delta") appState.lastPieces.set(event.session_id, event);
      if (event.kind === "message_complete" && event.session_id) {
        // What waits behind a reply that the person stopped was sent after that.
        const normally =
          appState.stopping.delete(event.session_id) ||
          (event.status === "complete" && !event.error && event.reply_saved !== false);
        const ends = new Map(appState.replyEnds.get(event.session_id)).set(event.message_id, normally);
        appState.replyEnds.set(event.session_id, ends);
        appState.turnsEnded += 1;
        appState.lastPieces.delete(event.session_id);
        appState.startedChats = appState.startedChats.filter(({ id }) => id !== event.session_id);
        endApprovals(({ sessionId }) => sessionId === event.session_id);
        const chat = appState.sessions.find(({ id }) => id === event.session_id);
        if (chat && chat.id !== appState.activeSessionId) {
          announce(`The reply in \u2018${sessionName(chat)}\u2019 ${REPLY_ENDED}`);
        }
      }
      if (canApplyStreamEvent(event)) {
        applyMessageStreamEvent(event);
      } else if (event.kind === "message_complete") {
        // The gateway lists a new chat once its reply ends. A send under way reads the list itself.
        if (appState.pendingSend) {
          appState.pendingSend.refreshQueued = true;
        } else {
          void refreshSessions();
        }
      }
      if (event.kind === "message_complete") settleAllWaiting();
      break;
    }
    case "approval_request":
      showApproval(event);
      break;
    case "approval_closed":
      endApprovals(
        ({ sessionId, requestId }) =>
          sessionId === event.session_id && requestId === event.request_id
      );
      break;
    case "gateway_disconnected": {
      appState.gatewayEventEpoch += 1;
      setGatewayConnected(false);
      endApprovals();
      // The gateway may have received the message, so do not offer it for sending again.
      if (appState.pendingSend) appState.pendingSend.message.status = "failed";
      appState.pendingSend = null;
      dropGatewayWork();
      // A status event says why, and whether the app connects again by itself.
      break;
    }
    default:
      break;
  }
}

async function refreshSessions() {
  if (!appState.tauriAvailable || !appState.gatewayConnected) {
    return;
  }
  const requestGen = ++appState.sessionsGeneration;
  appState.sessionsLoadingMore = false;
  appState.sessionsRefreshing = true;
  const targetCount = Math.max(
    appState.sessionsShown,
    appState.sessions.length - appState.startedChats.length,
    appState.sessionsTarget
  );
  const errorEl = document.getElementById("sessions-error");
  if (errorEl) {
    errorEl.hidden = true;
    errorEl.textContent = "";
  }
  setSessionsLoading(true);
  renderSessionPagination();

  try {
    /** @type {SessionSummary[]} */
    let collected = [];
    /** @type {number | null} */
    let offset = 0;
    /** @type {number | null} */
    let nextOffset = null;

    while (offset !== null && collected.length < targetCount) {
      const wanted = Math.max(SESSION_PAGE_SIZE, targetCount - collected.length);
      const page = await invokeCommand("list_sessions", {
        limit: Math.min(MAX_SESSION_PAGE_SIZE, wanted),
        offset,
      });
      if (requestGen !== appState.sessionsGeneration) {
        return;
      }
      const rows = Array.isArray(page.sessions) ? page.sessions : [];
      collected = mergeSessionsDeduplicated(collected, rows);
      const candidate = normalizeNextOffset(page.next_offset);
      nextOffset = candidate !== null && candidate > offset ? candidate : null;
      offset = nextOffset;
    }

    // The chat on screen may be older than the rows that the gateway sent.
    const older = ({ id }) => nextOffset !== null && id === appState.activeSessionId;
    const open = appState.sessions.filter(older);
    appState.sessions = mergeSessionsDeduplicated(withStartedChats(collected), open);
    appState.sessionsNextOffset = nextOffset;
    appState.sessionsLoadingMore = false;
    renderSessionSidebar();
    renderHeading();
  } catch (err) {
    if (requestGen === appState.sessionsGeneration && errorEl) {
      errorEl.textContent = String(err);
      errorEl.hidden = false;
    }
  } finally {
    if (requestGen === appState.sessionsGeneration) {
      appState.sessionsRefreshing = false;
      appState.sessionsTarget = 0;
      setSessionsLoading(false);
      renderSessionPagination();
    }
  }
}

async function loadMoreSessions() {
  const loaded = appState.sessions.length;
  appState.sessionsShown = Math.min(appState.sessionsShown, loaded) + SESSION_PAGE_SIZE;
  if (
    loaded >= appState.sessionsShown ||
    !appState.gatewayConnected ||
    appState.sessionsNextOffset === null
  ) {
    renderSessionSidebar();
    announce(`Showing ${Math.min(appState.sessionsShown, loaded)} of ${loaded} loaded chats.`);
    return;
  }
  const requestGen = appState.sessionsGeneration;
  const offset = appState.sessionsNextOffset;
  const errorEl = document.getElementById("sessions-error");
  if (errorEl) {
    errorEl.hidden = true;
    errorEl.textContent = "";
  }
  appState.sessionsLoadingMore = true;
  renderSessionSidebar();

  try {
    const page = await invokeCommand("list_sessions", {
      limit: SESSION_PAGE_SIZE,
      offset,
    });
    if (requestGen !== appState.sessionsGeneration) {
      return;
    }
    const rows = Array.isArray(page.sessions) ? page.sessions : [];
    // A restored chat is named by its first words until the gateway lists it.
    const listed = ({ id, restored }) => restored && rows.some((row) => row?.id === id);
    const others = appState.sessions.filter((chat) => !listed(chat));
    appState.sessions = mergeSessionsDeduplicated(others, rows);
    renderHeading();
    const candidate = normalizeNextOffset(page.next_offset);
    appState.sessionsNextOffset = candidate !== null && candidate > offset ? candidate : null;
    announce(`Loaded ${chatCount(appState.sessions.length)}.`);
  } catch (err) {
    if (requestGen === appState.sessionsGeneration && errorEl) {
      errorEl.textContent = String(err);
      errorEl.hidden = false;
    }
  } finally {
    if (requestGen === appState.sessionsGeneration) {
      appState.sessionsLoadingMore = false;
      renderSessionSidebar();
    }
  }
}

function searchOlderSessions() {
  // The button turns off whilst it loads, which would drop its focus.
  document.getElementById("sessions-search").focus();
  appState.sessionsTarget = Infinity;
  void refreshSessions();
}

// Says whether the text in the message box was typed in a new chat. Text that came back for the last
// chat was not.
function typedInNewChat() {
  const { activeSessionId, restoredText } = appState;
  const typed = document.getElementById("chat-input").value;
  return activeSessionId === null && typed !== "" && !restoredText;
}

// Says whether the person pressed New chat, chose a setting for it or typed a message in it.
function keepsNewChat() {
  const { activeSessionId, messages, newChat } = appState;
  const unused = messages.every(({ status }) => status === "unsent");
  const images = activeSessionId === null && imageBox.holds(null);
  return typedInNewChat() || images || (activeSessionId === null && newChat && unused);
}

// `returning` loads the chat that is on screen again, after the connection was lost. Without an
// id the app picks the chat: one with an interrupted reply, or else the last one that was open.
async function handleSelectSession(sessionId, returning = false) {
  const requestGen = ++appState.selectionGen;
  appState.openingGen = requestGen;
  updateStreamingControls(appState.streaming);
  // A history that is older than the end of its reply says that the chat still replies.
  const ends = new Map(appState.replyEnds);
  appState.staleChat = null;
  appState.lastPieces.clear();
  if (sessionId !== null) announce("Opening chat.");
  const errorEl = document.getElementById("chat-error");
  if (errorEl) {
    errorEl.hidden = true;
    errorEl.textContent = "";
  }
  try {
    let history = sessionId === null
      ? await invokeCommand("restore_session", {})
      : await invokeCommand("load_session_history", { sessionId });
    while (requestGen === appState.selectionGen && history) {
      const { session_id: id } = history;
      const ended = history.running && ends.get(id) !== appState.replyEnds.get(id);
      if (!ended && appState.staleChat !== id) break;
      appState.staleChat = null;
      ends.set(id, appState.replyEnds.get(id));
      history = await invokeCommand("load_session_history", { sessionId: id });
    }
    if (requestGen !== appState.selectionGen) {
      return;
    }
    appState.openingGen = null;
    if (sessionId === null && (!history || keepsNewChat())) {
      updateStreamingControls(false);
      return;
    }
    if (returning || history.session_id === appState.activeSessionId) keepUnsentMessages(history);
    else setAsideUnsentMessages();
    applySessionHistory(history, !returning);
    // In a narrow window the chat is below the list.
    if (sessionId !== null && !returning) {
      document.querySelector(".chat-pane").scrollIntoView({ block: "nearest" });
    }
    announce("Chat opened.");
  } catch (err) {
    if (requestGen !== appState.selectionGen) {
      return;
    }
    appState.openingGen = null;
    // A restarted gateway does not keep a chat that has no message.
    const gone = String(err).includes("session_not_found");
    const unsent = ({ role, status }) => role === "user" && ["failed", "unsent"].includes(status);
    if (returning && gone && appState.messages.every(unsent)) {
      await replaceEmptyChat();
      return;
    }
    updateStreamingControls(appState.streaming);
    if (errorEl) {
      errorEl.textContent = String(err);
      errorEl.hidden = false;
    }
  }
}

// A message that was on its way when the connection closed stays, unless the gateway has it.
// Messages with the same text are counted, so an earlier one does not stand for a lost one.
function keepUnsentMessages({ messages }) {
  const copies = new Map();
  const count = (content, by) => copies.set(content, (copies.get(content) ?? 0) + by);
  for (const { role, content } of messages) {
    // The gateway adds where it keeps each image to the text.
    if (role === "user") count(content.replace(/\n(\n\[Image attached at: .*\])+$/, ""), 1);
  }
  const mine = appState.messages.filter(({ role, status }) => role === "user" && status !== "held");
  for (const { content, status } of mine) {
    if (status !== "failed" && status !== "unsent") count(content, -1);
  }
  for (const msg of mine) {
    if (msg.status !== "failed" && msg.status !== "unsent") continue;
    if (msg.status === "failed" && copies.get(msg.content) > 0) {
      count(msg.content, -1);
      continue;
    }
    // The gateway no longer has it, even if it accepted it before.
    delete msg.admission_id;
    messages.push(msg);
  }
}

// Another chat takes the screen, so what may not have been sent moves to the list below it.
function setAsideUnsentMessages() {
  const onTheWay = [...appState.onTheWay].map(({ message }) => message.id);
  for (const msg of appState.messages) {
    if (msg.status === "unsent") showUnsentMessage(appState.activeSessionId, msg, "", true);
    // One that waited for its turn did arrive, and the gateway keeps it.
    if (msg.role !== "user" || msg.status !== "failed" || msg.admission_id) continue;
    // The answer to one that is still on its way says whether it left.
    if (!onTheWay.includes(msg.id)) showUnsentMessage(appState.activeSessionId, msg, UNCONFIRMED);
  }
}

function startNewChat() {
  applySessionHistory(null);
  appState.newChat = true;
}

// Starts a new chat with the model and effort that the person chose in the empty one. Send
// waits for them, or the message could go to the default model.
async function replaceEmptyChat() {
  const { chatSettings } = appState;
  const own = chatSettings?.session?.override;
  const unsent = { messages: [] };
  keepUnsentMessages(unsent);
  imageBox.move(appState.activeSessionId, null);
  startNewChat();
  // Others for a new chat can have come back from the list below.
  appState.messages.unshift(...unsent.messages);
  renderTranscript(true);
  appState.chatSettings = chatSettings;
  for (const setting of ["model", "reasoning_effort"]) {
    if (own?.[setting] && (await changeChatSetting(setting, own[setting])) !== "") return;
  }
}

// Says what became of the images of a message that is out of its chat, or came back without them.
function imagesNote({ images, imagesLost }) {
  const el = document.createElement("div");
  if (imagesLost > 0) el.textContent = imageBox.lostNote(imagesLost);
  else el.textContent = images.length === 1 ? "It has 1 image." : `It has ${images.length} images.`;
  return el;
}

// Keeps a message that failed after the person left its chat. It stays through later chats and
// messages, because the chat on screen is not the one it was written for. One that `stayed` never
// left the window.
function showUnsentMessage(sessionId, message, reason, stayed = false) {
  const text = message.content;
  const box = document.createElement("div");
  box.className = "field-error unsent-message";
  const reasonEl = document.createElement("p");
  const what = stayed ? "was not sent" : "may not have been sent";
  // After the app opens, the list of chats loads later than this message.
  const describe = () => {
    const chat = appState.sessions.find(({ id }) => id === sessionId);
    if (!chat && reasonEl.textContent) return;
    const name = chat ? `\u2018${sessionName(chat)}\u2019` : sessionId ? "an earlier chat" : "a new chat";
    const said = `Your message to ${name} ${what}.${reason && ` ${sentence(reason)}`}`;
    if (reasonEl.textContent !== said) reasonEl.textContent = said;
  };
  describe();
  const textEl = document.createElement("p");
  textEl.tabIndex = 0;
  textEl.textContent = text;
  const dismissBtn = document.createElement("button");
  dismissBtn.type = "button";
  dismissBtn.className = "btn-secondary";
  // It holds the only copy of a message that never left.
  dismissBtn.textContent = stayed ? "Delete message" : "Dismiss";
  dismissBtn.addEventListener("click", () => {
    box.remove();
    appState.unsentBelow = appState.unsentBelow.filter((entry) => entry.box !== box);
    saveUnsentSoon();
    document.getElementById("chat-input").focus();
  });
  const row = document.createElement("div");
  row.className = "action-row";
  row.append(copyButton("Copy message", text), dismissBtn);
  box.append(reasonEl, textEl, row);
  if (message.images.length + message.imagesLost > 0) row.before(imagesNote(message));
  document.getElementById("unsent-messages").append(box);
  announceUnsent(reasonEl.textContent);
  if (stayed) appState.unsentBelow.push({ sessionId, message, box, describe });
}

// Moves what was never sent to the chat on screen from the list below back into the chat.
function returnUnsentMessages() {
  const own = appState.unsentBelow.filter(({ sessionId }) => sessionId === appState.activeSessionId);
  appState.unsentBelow = appState.unsentBelow.filter((entry) => !own.includes(entry));
  for (const { message, box } of own) {
    // Never the message box, where an Enter meant for a button here would send the text in it.
    if (box.contains(document.activeElement)) document.getElementById("main-content").focus({ preventScroll: true });
    box.remove();
    message.status = "unsent";
    appState.messages.push(message);
  }
}

// The app sends each ID once, also when this page loads again.
function userMessage(content, id = crypto.randomUUID(), imagesLost = 0) {
  return { id, role: "user", content, blocks: [], images: [], imagesLost };
}

// What never left this window, and what is on its way. The app takes a message that leaves out of
// the file, so one that may have arrived is not in it. Of images, the file has only their number.
function unsentText() {
  const { activeSessionId, messages, onTheWay, unsentBelow, waiting } = appState;
  const stopped = messages.filter(({ status }) => status === "unsent");
  const kept = [
    ...unsentBelow,
    ...onTheWay,
    ...stopped.map((message) => ({ sessionId: activeSessionId, message })),
    ...waiting,
  ].map(({ sessionId, message: { id, content, images, imagesLost } }) => {
    const count = images.length + imagesLost;
    return [id, { id, sessionId, text: content, ...(count > 0 && { images: count }) }];
  });
  const inBox = imageBox.count();
  return {
    text: document.getElementById("chat-input").value,
    newChat: typedInNewChat(),
    // A message can be on its way and already back in its place.
    messages: [...new Map(kept).values()],
    ...(inBox > 0 && { images: inBox }),
  };
}

// Saves at once. A file that the app could not read may still be good, so it stays.
function saveUnsent() {
  if (appState.savedUnsent === null) return;
  clearTimeout(retryTimer);
  retryTimer = null;
  const unsent = unsentText();
  appState.savedUnsent = JSON.stringify(unsent);
  savingUnsent = writeUnsent(++unsentRevision, unsent);
}

async function writeUnsent(revision, unsent) {
  try {
    await invokeCommand("save_unsent", { revision, ...unsent });
    retryPause = SAVE_PAUSE;
  } catch {
    // A newer save holds this one's text too, and tries again by itself.
    if (revision !== unsentRevision) return;
    retryTimer = setTimeout(saveUnsent, retryPause);
    retryPause = SAVE_RETRY;
  }
}

// Saves a change at once, and more changes after a pause.
function saveUnsentSoon() {
  if (unsentTimer || [null, JSON.stringify(unsentText())].includes(appState.savedUnsent)) return;
  void saveUnsent();
  unsentTimer = setTimeout(() => {
    unsentTimer = null;
    saveUnsentSoon();
  }, SAVE_PAUSE);
}

// Tauri holds the window open for its close listener. A pagehide save alone can end mid-write.
async function flushUnsent() {
  await loadingUnsent;
  if (appState.savedUnsent === null) {
    const { text, messages } = unsentText();
    return !text && messages.length === 0;
  }

  const changed = () => appState.savedUnsent !== JSON.stringify(unsentText());
  if (retryTimer) saveUnsent();
  let write;
  do {
    if (changed()) saveUnsent();
    write = savingUnsent;
    await write;
    // A keystroke or a change to the queue can arrive whilst the file is being written.
  } while (write !== savingUnsent || changed());
  return !retryTimer;
}

async function closeWindow(discard = false) {
  const dialog = document.getElementById("close-dialog");
  if (closing || dialog.open) return;
  closing = true;
  try {
    if (!discard && !(await flushUnsent())) {
      dialog.showModal();
      document.getElementById("close-cancel-btn").focus();
      closing = false;
      return;
    }
    window.removeEventListener("pagehide", saveUnsent);
    await invokeCommand("finish_close");
  } catch {
    closing = false;
    window.addEventListener("pagehide", saveUnsent);
    const banner = document.getElementById("runtime-banner");
    banner.textContent = "The window could not close. Try again.";
    banner.hidden = false;
  }
}

// Brings back what the last window did not send. Only the person sends it.
async function restoreUnsent() {
  let kept;
  try {
    kept = await invokeCommand("load_unsent");
  } catch {
    // The file may still be good, so this window does not replace it.
    return;
  }
  const { revision, ...unsent } = kept;
  unsentRevision = revision;
  appState.savedUnsent = JSON.stringify(unsent);
  const { text, newChat, messages, images: imagesLost = 0 } = unsent;
  const input = document.getElementById("chat-input");
  if (newChat && appState.activeSessionId !== null) {
    // A saved chat opened first, and the text is not for that one.
    showUnsentMessage(null, userMessage(text, undefined, imagesLost), "", true);
  } else {
    // What the person wrote first is for the chat on screen, so then the whole text is.
    const last = !newChat && !appState.chatChosen && [text, ""].includes(input.value);
    if (last) appState.restoredText = text;
    // A page that loads again can still have its text.
    input.value = [...new Set([text, input.value])].filter(Boolean).join("\n\n");
    imageBox.put(appState.activeSessionId, { images: [], imagesLost });
  }
  for (const { id, sessionId, text: content, images } of messages) {
    showUnsentMessage(sessionId, userMessage(content, id, images), "", true);
  }
  // A screen reader reads only this, not each message above.
  if (text || messages.length > 0) announce("What you had not sent is back. The app has not sent it.", UNSENT_NEWS);
  returnUnsentMessages();
  renderTranscript();
  updateStreamingControls(appState.streaming);
}

// What a command answers when the connection closes under it (`RpcError::Closed` in the app).
const CONNECTION_CLOSED = "The connection to the gateway closed.";
const NO_ANSWER = "The gateway did not answer in time.";
// What the app answers for a message whose ID it has sent before (`ALREADY_SENT` in unsent.rs).
const ALREADY_SENT = "This message was already sent.";
const UNCONFIRMED = "The gateway did not confirm that it arrived.";

// A message sent whilst the first one still makes its chat has no chat to wait in. Whilst a chat
// opens, it would go to the one still on screen, and text that came back would go to a new one.
function sendingIsOff() {
  const { pendingSend, restoredText } = appState;
  return Boolean(restoredText) || pendingSend?.targetSessionId === null || savingChatSetting() || openingChat();
}

async function savePendingModel(sessionId, text, inputEl) {
  const before = boxOf(sessionId).images.slice();
  if ((await changeChatSetting("model", appState.chatSettings.pendingModel)) !== "" ||
      sendingIsOff() || inputEl.value.trim() !== text) return false;
  const after = boxOf(appState.activeSessionId).images;
  return before.length === after.length && before.every((image, i) => image === after[i]);
}

function sendBlocker(sessionId, text) {
  if (imageBox.loading(sessionId)) return "The images are still loading. Send again in a moment.";
  const over = imageBox.overLimit(sessionId);
  if (over) return over;
  if (text) return "";
  return imageBox.holds(sessionId) ? "Write a message to go with the images." : "Enter a message before sending.";
}

async function handleSendMessage(event) {
  event.preventDefault();
  const inputEl = document.getElementById("chat-input");
  const errorEl = document.getElementById("chat-error");
  if (sendingIsOff()) {
    if (!appState.gatewayConnected) {
      errorEl.textContent = "Not sent. The app is not connected to a gateway.";
      errorEl.hidden = false;
    }
    return;
  }
  const text = inputEl ? inputEl.value.trim() : "";

  if (errorEl) {
    errorEl.hidden = true;
    errorEl.textContent = "";
  }
  const { activeSessionId } = appState;
  const blocked = sendBlocker(activeSessionId, text);
  if (blocked) {
    if (errorEl) {
      errorEl.textContent = blocked;
      errorEl.hidden = false;
    }
    return;
  }

  // Do not create empty sessions just to show a preference. Keep the draft until it is accepted.
  if (appState.chatSettings?.pendingModel &&
      !(await savePendingModel(activeSessionId, text, inputEl))) return;

  if (inputEl) {
    inputEl.value = "";
    // In a new chat, Send turns off until the gateway answers, which would drop its focus.
    inputEl.focus();
  }
  const sessionId = appState.activeSessionId;
  const images = imageBox.take(sessionId);
  await deliverMessage({ ...userMessage(text), images }, sessionId, true);
}

// Keeps a message until the reply that it waits for ends. One that `waited` before stays where it is.
function holdMessage(message, sessionId, waited) {
  message.status = "held";
  appState.waiting.push({ sessionId, message });
  appState.waiting.sort((a, b) => a.message.order - b.message.order);
  if (appState.activeSessionId !== sessionId) return;
  placeMessage(message, appState.messages.find(({ status, order }) => status === "held" && order > message.order));
  renderTranscript();
  if (!waited) announce("Your message is waiting for its turn.");
}

// After a reply that stopped or failed, or a lost connection, nothing goes by itself. `upTo` leaves
// out what the person sent after Stop.
function stopWaiting(sessionId = null, upTo = Infinity) {
  const stopped = appState.waiting.filter(
    (entry) => (sessionId ?? entry.sessionId) === entry.sessionId && entry.message.order <= upTo,
  );
  appState.waiting = appState.waiting.filter((entry) => !stopped.includes(entry));
  for (const { sessionId: chat, message } of stopped) {
    message.status = "unsent";
    if (appState.messages.includes(message)) announceUnsent("Your waiting message was not sent.");
    else showUnsentMessage(chat, message, "", true);
  }
  if (stopped.length > 0) renderTranscript();
}

function settleAllWaiting() {
  for (const { sessionId } of [...appState.waiting]) settleWaiting(sessionId);
}

// Sends the next waiting message of a chat once the reply that it waits for has ended. The app runs
// one reply at a time, so that can be another chat's reply, however it ended.
function settleWaiting(sessionId) {
  const next = appState.waiting.find((entry) => entry.sessionId === sessionId);
  // A send under way and a setting that is being saved both come back here.
  if (!next || appState.sendingTo.has(sessionId)) return;
  if (sessionId === appState.activeSessionId && savingChatSetting()) return;
  const ends = appState.replyEnds.get(sessionId) ?? new Map();
  const heldAt = appState.behindOthers.get(sessionId);
  const normally =
    heldAt === undefined
      ? ends.get(appState.admissions.get(sessionId) ?? [...ends.keys()].at(-1))
      : heldAt !== appState.turnsEnded || undefined;
  if (normally === undefined) return;
  if (!normally) {
    stopWaiting(sessionId);
    return;
  }
  // Another chat's message on its way was sent first. A failed reply above does not wait for it.
  if (appState.sendingTo.size > 0) return;
  appState.waiting = appState.waiting.filter((entry) => entry !== next);
  void deliverMessage(next.message, sessionId);
}

const REPLY_ENDED = "has ended.";

// Says that a message left whilst its chat was out of sight. A screen reader may not have spoken
// yet that the reply before it ended, so that sentence stays.
function announceSent(sessionId) {
  const chat = appState.sessions.find(({ id }) => id === sessionId);
  const name = chat ? `\u2018${sessionName(chat)}\u2019` : "an earlier chat";
  const last = document.getElementById("sr-live").textContent;
  announce(`${last.endsWith(REPLY_ENDED) ? `${last} ` : ""}Your message to ${name} was sent.`);
}

// Sends a message to its chat, which need not be the one on screen. `typed` tells a message that
// the person sends now from one that has waited.
async function deliverMessage(optimisticMsg, targetSessionId, typed = false) {
  if (typed) optimisticMsg.order = ++appState.typedCount;
  const { sendingTo, waiting } = appState;
  const queue = sendingTo.has(targetSessionId) || waiting.some((entry) => entry.sessionId === targetSessionId);
  if (typed && queue) {
    holdMessage(optimisticMsg, targetSessionId, false);
    void saveUnsent();
    return;
  }
  const inputEl = document.getElementById("chat-input");
  const errorEl = document.getElementById("chat-error");
  const text = optimisticMsg.content;
  const shown = appState.activeSessionId === targetSessionId;
  const connection = appState.gatewayEventEpoch;
  const focused = document.activeElement;
  // A new message has no status yet.
  const waited = Boolean(optimisticMsg.status);
  appState.replyEnds.delete(targetSessionId);
  appState.behindOthers.delete(targetSessionId);
  const { turnsEnded } = appState;
  const priorMessageIds = new Set(appState.messages.map((m) => m.id));
  optimisticMsg.status = "complete";
  const sendContext = {
    targetSessionId,
    replayEpoch: appState.replayEpoch,
    bufferedBySession: new Map(),
    priorMessageIds,
    message: optimisticMsg,
    completed: false,
    refreshQueued: false,
  };
  // The messages of other chats wait for the answer to this one, also when its chat is new.
  const key = targetSessionId ?? sendContext;
  sendingTo.set(key, sendContext);
  // A copy, because the message gets another ID once it has arrived.
  const going = { sessionId: targetSessionId, message: { ...optimisticMsg } };
  appState.onTheWay.add(going);
  void saveUnsent();
  if (shown) {
    appState.pendingSend = sendContext;
    // One that has waited keeps its place, because it may have to wait again.
    if (typed && appState.streaming) placeMessage(optimisticMsg);
    else if (typed) addAboveWaiting(optimisticMsg);
    renderTranscript(typed);
    syncChatSettings();
  }
  const { messages } = appState;

  // The chat of a message that the gateway may hold.
  let sentTo = null;
  try {
    const ack = await invokeCommand("send_message", {
      sessionId: targetSessionId,
      text,
      ...(going.message.images.length > 0 && { images: imageBox.base64(going.message.images) }),
      messageId: going.message.id,
      // The save above is the first that lists this message, so an older one must not follow it.
      unsentRevision,
      // The app opens the last chat that the person used, which may be another one by now.
      ...(!typed && (!shown || openingChat()) && { waited: true }),
    });
    if (ack.status === "held" || ack.status === "held_elsewhere") {
      const chat = ack.session_id;
      const here = claimPendingSend(sendContext);
      if (targetSessionId === null) {
        listStartedChat(chat, messages);
        if (here) appState.activeSessionId = chat;
        renderSessionSidebar();
        if (here) void loadChatSettings();
      }
      if (ack.status === "held_elsewhere") appState.behindOthers.set(chat, turnsEnded);
      holdMessage(optimisticMsg, chat, !typed);
      if (connection !== appState.gatewayEventEpoch) stopWaiting(chat);
      else if (sendContext.stopped) stopWaiting(chat, sendContext.stopped);
      return;
    }
    if (!typed && appState.pendingSend === sendContext) {
      // It goes now, so it moves above what still waits, and above its reply if that came first.
      const later = ({ id, status }) => !priorMessageIds.has(id) || ["queued", "held", "unsent"].includes(status);
      placeMessage(optimisticMsg, appState.messages.find((msg) => msg !== optimisticMsg && later(msg)));
    }
    appState.admissions.set(ack.session_id, ack.admission_id);
    const over = ack.status === "terminal";
    // Its end is not still to come.
    if (over) appState.stopping.delete(ack.session_id);
    const ends = appState.replyEnds.get(ack.session_id);
    // Nothing said how this reply ended, so the person decides about the messages behind it.
    if (over && !ends) appState.replyEnds.set(ack.session_id, new Map([[null, false]]));
    // A reply that ended before this answer kept the other chats waiting until now.
    if (over || ends?.has(ack.admission_id)) appState.turnsEnded += 1;
    // Stop can reach the gateway before the message that the person sent just before it.
    else if (sendContext.stopped && ack.status === "started") void stopReply(ack.session_id);
    if (openingChat()) appState.staleChat = ack.session_id;
    if (ack.status === "unconfirmed") {
      sentTo = ack.session_id;
      throw new Error(UNCONFIRMED);
    }
    optimisticMsg.id = `user-${ack.submission_id}`;
    const buffered = sendContext.bufferedBySession.get(ack.session_id) || [];
    const finishedBeforeAck =
      ack.status === "terminal" ||
      sendContext.completed ||
      buffered.some(
        (event) =>
          event.kind === "message_complete" &&
          !sendContext.priorMessageIds.has(event.message_id),
      );
    if (
      shown &&
      !finishedBeforeAck &&
      appState.gatewayConnected &&
      sendContext.replayEpoch === appState.replayEpoch
    ) {
      listStartedChat(ack.session_id, messages);
      renderSessionSidebar();
    }
    if (claimPendingSend(sendContext)) {
      appState.activeSessionId = ack.session_id;
      for (const bufferedEvent of buffered) {
        if (
          bufferedEvent.kind === "message_complete" &&
          !sendContext.priorMessageIds.has(bufferedEvent.message_id)
        ) {
          sendContext.completed = true;
        }
        applyMessageStreamEvent(bufferedEvent, { skipRefresh: true });
      }
      const ackedReply = ack.admission_id
        ? appState.messages.find((m) => m.id === ack.admission_id)
        : null;
      const alreadyDone =
        ack.status === "terminal" ||
        sendContext.completed ||
        Boolean(ackedReply && ackedReply.status && ackedReply.status !== "streaming");
      // Without an admission, nothing would say that the reply to this message has started.
      const behind = ack.status === "queued" && Boolean(ack.admission_id);
      if (behind && ackedReply) placeMessage(optimisticMsg, ackedReply);
      else if (behind) addAboveWaiting(optimisticMsg, ["held", "unsent"]);
      const waits = behind && !ackedReply;
      if (waits) {
        optimisticMsg.status = "queued";
        optimisticMsg.admission_id = ack.admission_id;
        announce("Your message is waiting for its turn.");
      }
      // The reply that ended during the send can be the other program's.
      if (waits || !alreadyDone) updateStreamingControls(true);
      renderSessionSidebar();
      renderTranscript();
      if (targetSessionId === null) void loadChatSettings();
    } else if (
      !openingChat() &&
      appState.activeSessionId === ack.session_id &&
      !appState.messages.some(({ id }) => id === optimisticMsg.id)
    ) {
      // The person came back to this chat before the gateway had the message.
      void handleSelectSession(ack.session_id, true);
    }
    if (!typed && appState.activeSessionId !== ack.session_id) announceSent(ack.session_id);
    void refreshSessions();
  } catch (err) {
    // No reply follows, so what waits for this one may go.
    appState.turnsEnded += 1;
    const alreadySent = String(err) === ALREADY_SENT;
    if (sendContext.refreshQueued || alreadySent) void refreshSessions();
    const claimed = claimPendingSend(sendContext);
    // Whilst another chat opens, the message box already belongs to that chat.
    const here = appState.messages.includes(optimisticMsg) && !openingChat();
    if (here && sentTo) optimisticMsg.status = "failed";
    // An error from the app means that the message never left, whatever the page heard before.
    const stillHere = here && !sentTo;
    // A message that may have arrived stays in the chat, marked as failed.
    const kept = sentTo && optimisticMsg.status === "failed" && appState.messages.includes(optimisticMsg);
    if (!stillHere && !kept) {
      appState.messages = appState.messages.filter((msg) => msg !== optimisticMsg);
      renderTranscript();
      if (!alreadySent) showUnsentMessage(targetSessionId, optimisticMsg, sentTo ? UNCONFIRMED : String(err), !sentTo);
    }
    if (kept) {
      // A first message made its chat; reopen it if reconnect already passed by.
      const created = appState.activeSessionId === null && sentTo;
      appState.activeSessionId ??= sentTo;
      renderTranscript();
      if (created && appState.gatewayConnected) {
        if (claimed) void loadChatSettings();
        else void handleSelectSession(sentTo, true);
        void refreshSessions();
      }
    }
    if (targetSessionId) stopWaiting(targetSessionId);
    if (stillHere) {
      if (!alreadySent && (waited || inputEl.value || imageBox.holds(targetSessionId))) {
        optimisticMsg.status = "unsent";
      } else {
        appState.messages = appState.messages.filter((msg) => msg !== optimisticMsg);
        if (!alreadySent) {
          inputEl.value = text;
          imageBox.put(targetSessionId, optimisticMsg);
        }
      }
      renderTranscript();
      if (errorEl) {
        errorEl.textContent = String(err);
        errorEl.hidden = false;
      }
    }
  } finally {
    sendingTo.delete(key);
    appState.onTheWay.delete(going);
    // A message that did not go is the person's again.
    void saveUnsent();
    syncChatSettings();
    // The controls were off during the send, and the message may have moved.
    if (document.activeElement === document.body) (focused.isConnected ? focused : inputEl).focus();
    void refreshRecoveryNotice();
  }
}

async function handleCancelTurn() {
  const { activeSessionId: sessionId } = appState;
  if (!sessionId) return;
  // The reply can end by itself just before it stops, and nothing may go after Stop.
  stopWaiting(sessionId);
  const sending = appState.sendingTo.get(sessionId);
  if (sending) sending.stopped = appState.typedCount;
  await stopReply(sessionId);
}

async function stopReply(sessionId) {
  appState.stopping.add(sessionId);
  updateStreamingControls(appState.streaming);
  const errorEl = document.getElementById("chat-error");
  try {
    const { cancelled } = await invokeCommand("cancel_turn", { sessionId });
    announce(cancelled ? "Stopping the reply." : "The reply had already ended.");
  } catch (err) {
    appState.stopping.delete(sessionId);
    updateStreamingControls(appState.streaming);
    if (errorEl) {
      errorEl.textContent = String(err);
      errorEl.hidden = false;
    }
  }
}

function gatewayBadgeForState(state) {
  switch (state) {
    case "connected":
      return { text: "Connected", variant: "badge-ok" };
    case "starting":
      return { text: "Starting", variant: "badge-neutral" };
    case "connecting":
      return { text: "Connecting", variant: "badge-neutral" };
    case "restarting":
      return { text: "Reconnecting", variant: "badge-external" };
    case "stopped":
      return { text: "Stopped", variant: "badge-error" };
    case "disconnected":
      return { text: "Disconnected", variant: "badge-error" };
    default:
      return { text: "Not connected", variant: "badge-neutral" };
  }
}

// From here on, text that came back goes to the chat on screen.
function chooseChat() {
  appState.chatChosen = true;
  appState.restoredText = "";
  updateStreamingControls(appState.streaming);
  // A message that came back before the gateway connected has its Send button turned off.
  renderTranscript();
}

function applyConnectOutcome(outcome) {
  if (!outcome || typeof outcome !== "object") {
    return false;
  }
  appState.gatewayEventEpoch += 1;
  appState.gatewayConnected = true;
  appState.selectionGen += 1;
  invalidateSessionRequests();
  if (outcome.status && typeof outcome.status === "object") {
    updateGatewayCard(outcome.status);
  }
  if (outcome.onboarding && typeof outcome.onboarding === "object") {
    renderOnboardingBanner(outcome.onboarding);
  }
  stopWaiting();
  const ended = appState.replyEnds.has(outcome.active_session?.session_id);
  forgetReplies();
  const openId = appState.activeSessionId;
  // An empty chat that nobody asked for gives way to the restored one.
  const used = openId !== null || appState.messages.length > 0;
  const stay = keepsNewChat() || (appState.connectionLost && used);
  appState.connectionLost = false;
  // An older chat is not among the newest ones, so keep its name.
  const open = stay ? appState.sessions.filter(({ id }) => id === openId) : [];
  const newest = Array.isArray(outcome.sessions) ? outcome.sessions : [];
  const nextEpoch = outcome.replay_epoch ?? "";
  if (!nextEpoch || nextEpoch !== appState.replayEpoch) appState.startedChats = [];
  appState.replayEpoch = nextEpoch;
  // Another gateway knows nothing of the requests on screen. This one can ask before it is shown.
  endApprovals(({ epoch }) => !nextEpoch || epoch !== nextEpoch);
  appState.sessions = mergeSessionsDeduplicated(withStartedChats(newest), open);
  appState.sessionsShown = SESSION_PAGE_SIZE;
  appState.sessionsNextOffset = normalizeNextOffset(outcome.next_offset);
  if (!stay) {
    // An earlier chat's problem does not belong to this one.
    document.getElementById("chat-error").hidden = true;
    setAsideUnsentMessages();
    const active = outcome.active_session || null;
    applySessionHistory(active);
    if (active?.running && ended) {
      void handleSelectSession(active.session_id, true);
    }
  } else {
    renderSessionSidebar();
    updateStreamingControls(false);
    if (openId === null) void loadChatSettings();
    else void handleSelectSession(openId, true);
  }
  chooseChat();
  void refreshRecoveryNotice();
  const statusBadge = document.getElementById("header-status");
  setBadge(statusBadge, "Connected", "badge-ok");
  return true;
}

function handleGatewayStatusEvent(status) {
  if (!status || typeof status !== "object") {
    return;
  }
  appState.gatewayEventEpoch += 1;
  const isConnected = status.state === "connected";
  setGatewayConnected(isConnected);
  updateGatewayCard(status);
  const statusBadge = document.getElementById("header-status");
  const badge = gatewayBadgeForState(status.state);
  setBadge(statusBadge, badge.text, badge.variant);
  if (!isConnected) {
    dropGatewayWork();
    void refreshRecoveryNotice();
  }
  const explained = !document.getElementById("gateway-notice").hidden;
  if (!explained && typeof status.detail === "string" && status.detail) {
    announce(status.detail);
  }
}

function handleGatewayConnectedEvent(outcome) {
  if (applyConnectOutcome(outcome)) {
    announce("Connected to the gateway.");
  }
}

// Resolves to the state it read, or to nothing when it could not or an event was newer.
async function reconcileGatewayStatus() {
  const statusBadge = document.getElementById("header-status");
  if (!appState.tauriAvailable) {
    dropGatewayWork();
    return;
  }
  const epochBeforeStatus = appState.gatewayEventEpoch;
  try {
    const liveStatus = await invokeCommand("gateway_status", {});
    if (appState.gatewayEventEpoch !== epochBeforeStatus) {
      return;
    }
    const isConnected = liveStatus.state === "connected";
    setGatewayConnected(isConnected);
    updateGatewayCard(liveStatus);
    if (isConnected) {
      setBadge(statusBadge, "Connected", "badge-ok");
      updateStreamingControls(appState.streaming);
      renderSessionSidebar();
    } else {
      dropGatewayWork();
      const badge = gatewayBadgeForState(liveStatus.state);
      setBadge(statusBadge, badge.text, badge.variant);
    }
    return liveStatus.state;
  } catch {
    if (appState.gatewayEventEpoch !== epochBeforeStatus) {
      return;
    }
    setGatewayConnected(false);
    dropGatewayWork();
    setBadge(statusBadge, "Disconnected", "badge-error");
  }
}

async function handleConnectGateway(explicitUrl) {
  const generation = ++appState.gatewayResultGeneration;
  const inputEl = document.getElementById("gateway-url-input");
  const resultEl = document.getElementById("gateway-url-result");
  const connectBtn = document.getElementById("gateway-connect-btn");
  const url = typeof explicitUrl === "string" ? explicitUrl : inputEl ? inputEl.value.trim() : "";

  const pressed = document.activeElement === connectBtn;
  if (connectBtn) connectBtn.disabled = true;
  if (resultEl && explicitUrl === undefined) {
    resultEl.hidden = false;
    resultEl.classList.remove("is-valid", "is-invalid");
    resultEl.textContent = "Connecting...";
  }
  const prevEndpoint = document.getElementById("gw-endpoint")?.textContent || "";
  const prevManual = appState.manualGateway;
  try {
    appState.lastPieces.clear();
    const outcome = await invokeCommand("connect_gateway", {
      url: url || null,
    });
    if (explicitUrl === undefined && url && url !== prevEndpoint) appState.manualGateway = true;
    if (!applyConnectOutcome(outcome)) {
      appState.manualGateway = prevManual;
      throw new Error("The gateway did not confirm the connection. Try again.");
    }
    if (resultEl && explicitUrl === undefined && generation === appState.gatewayResultGeneration) {
      resultEl.hidden = false;
      resultEl.classList.remove("is-invalid");
      resultEl.classList.add("is-valid");
      resultEl.textContent = `Connected to ${outcome.status.endpoint}. Loaded ${chatCount(appState.sessions.length)}.`;
    }
    announce("Connected to the gateway.");
  } catch (err) {
    // In standby nothing else tries to connect or says why there is no gateway.
    if ((await reconcileGatewayStatus()) === "standby") setGatewayNotice(String(err), CHOOSE_CONNECT);
    if (resultEl && generation === appState.gatewayResultGeneration) {
      resultEl.hidden = false;
      resultEl.classList.remove("is-valid");
      resultEl.classList.add("is-invalid");
      resultEl.textContent = String(err);
    }
  } finally {
    if (connectBtn) connectBtn.disabled = false;
    // A button that is turned off loses the focus.
    if (pressed && document.activeElement === document.body) connectBtn.focus();
  }
}

async function handleGatewayValidate(event) {
  event.preventDefault();
  const generation = ++appState.gatewayResultGeneration;
  const inputEl = document.getElementById("gateway-url-input");
  const resultEl = document.getElementById("gateway-url-result");
  const url = inputEl ? inputEl.value.trim() : "";

  resultEl.hidden = false;
  resultEl.classList.remove("is-valid", "is-invalid");
  resultEl.textContent = "";

  if (!url) {
    resultEl.classList.add("is-invalid");
    resultEl.textContent = "Enter a gateway address to check.";
    return;
  }

  try {
    const validated = await invokeCommand("validate_gateway_url", { url });
    if (generation !== appState.gatewayResultGeneration) return;
    resultEl.classList.add("is-valid");
    resultEl.textContent = `This address is on this computer: ${validated.normalized_url}. Choose Connect to try it.`;
  } catch (err) {
    if (generation !== appState.gatewayResultGeneration) return;
    resultEl.classList.add("is-invalid");
    resultEl.textContent = String(err);
  }
}

function showProviderResult(text, variant) {
  const resultEl = document.getElementById("provider-result");
  resultEl.classList.remove("is-valid", "is-invalid");
  if (variant) resultEl.classList.add(variant);
  resultEl.textContent = text;
  resultEl.hidden = !text;
  // In a small window the result sits below the edge.
  if (text) resultEl.scrollIntoView({ block: "nearest" });
}

function handleProviderChange() {
  const keyEl = document.getElementById("provider-key");
  keyEl.value = "";
  keyEl.disabled = document.getElementById("provider-select").value === "ollama";
  document.getElementById("provider-key-hint").textContent = keyEl.disabled
    ? "Ollama on this computer needs no key."
    : "Saved in this profile on this computer. The check sends one short message to the provider.";
  showProviderResult("");
}

function showMigration(text, variant = "", lines = []) {
  const resultEl = document.getElementById("migration-result");
  resultEl.classList.toggle("is-valid", variant === "is-valid");
  resultEl.classList.toggle("is-invalid", variant === "is-invalid");
  resultEl.textContent = text;
  resultEl.hidden = !text;
  const linesEl = document.getElementById("migration-lines");
  showExactly(linesEl, lines.join("\n"));
  linesEl.hidden = lines.length === 0;
  document.getElementById("migration-apply-btn").hidden = appState.migrationPlan === null;
  if (text) resultEl.scrollIntoView({ block: "nearest" });
}

function dropMigrationPlan() {
  appState.migrationPlan = null;
  appState.migrationGen += 1;
  showMigration("");
}

// `work` calls the app. What it learns is shown unless the person has named another folder since.
async function runMigration(text, work) {
  // A button that is turned off or hidden loses focus.
  const focused = document.activeElement;
  dropMigrationPlan();
  const generation = appState.migrationGen;
  const checkBtn = document.getElementById("migration-check-btn");
  checkBtn.disabled = true;
  showMigration(text);
  try {
    const show = await work();
    if (generation === appState.migrationGen) show();
  } catch (err) {
    if (generation === appState.migrationGen) showMigration(String(err), "is-invalid");
  } finally {
    checkBtn.disabled = false;
    const current = document.activeElement;
    if (current === document.body || current.hidden) {
      [focused, document.getElementById("migration-lines"), checkBtn].find((el) => !el.hidden).focus();
    }
  }
}

async function planMigration() {
  const from = document.getElementById("migration-from").value.trim() || null;
  await runMigration("Looking. Nothing is copied yet.", async () => {
    const plan = await invokeCommand("plan_migration", { from });
    const lines = [`From: ${plan.from}`, `To: ${plan.to}`, "", ...plan.lines];
    return () => {
      appState.migrationPlan = plan.failed ? null : plan.plan_id;
      if (plan.failed) {
        showMigration(
          "Nothing can be copied until the fault in the list is fixed.", "is-invalid", lines
        );
      } else if (plan.plan_id === null) {
        showMigration("There is nothing to copy.", "", lines);
      } else {
        showMigration(
          "Nothing has been copied yet. Read the list, then choose Copy now.", "", lines
        );
      }
    };
  });
}

async function applyMigration() {
  const planId = appState.migrationPlan;
  if (planId === null) return;
  const fromEl = document.getElementById("migration-from");
  fromEl.disabled = true;
  await runMigration("Copying. Keep the app open.", async () => {
    const { failed, lines } = await invokeCommand("apply_migration", { planId });
    return () => {
      if (failed) {
        showMigration("The copy did not finish. The list says what happened.", "is-invalid", lines);
        return;
      }
      // A gateway reads its settings only when it starts, and a shared one outlives the app.
      const shared = !document.getElementById("endpoint-restart").hidden;
      showMigration(
        "Copied. Hermes Agent was not changed. To use the copied settings, " +
          (shared
            ? "run reformed gateway restart in a terminal, which can interrupt a reply, and leave " +
              "that terminal open. Then close the app and open it again. "
            : "close the app and open it again. ") +
          "After that, sign in to each provider again, and start the scheduled jobs you want, " +
          "because they arrive paused.",
        "is-valid",
        lines
      );
      void refreshSessions();
    };
  });
  fromEl.disabled = false;
}

function openProviderCard() {
  switchView("gateway");
  const providerEl = document.getElementById("provider-select");
  const needed = appState.chatSettings?.provider;
  if (
    !providerEl.disabled &&
    providerEl.value !== needed &&
    Array.from(providerEl.options).some(({ value }) => value === needed)
  ) {
    providerEl.value = needed;
    handleProviderChange();
  }
  providerEl.focus();
}

async function handleProviderCheck(event) {
  event.preventDefault();
  const providerEl = document.getElementById("provider-select");
  const keyEl = document.getElementById("provider-key");
  const checkBtn = document.getElementById("provider-check-btn");
  const provider = providerEl.value;
  const keyless = keyEl.disabled;
  const typed = document.getElementById("provider-model").value.trim();
  const model = typed && qualifiedModel(provider, typed);
  const defaultEl = document.getElementById("provider-default");
  const makeDefault = defaultEl.checked;
  const sessionId = appState.activeSessionId;
  // Disabling the button for the check drops its focus.
  const focused = document.activeElement;
  // The key goes straight into the call, so nothing here holds it during the check.
  const check = invokeCommand("save_provider_key", {
    provider,
    apiKey: keyEl.value,
    model: model.slice(provider.length + 1) || null,
    makeDefault,
  });
  keyEl.value = "";
  providerEl.disabled = checkBtn.disabled = true;
  showProviderResult("Checking...");
  try {
    const { valid, onboarding, default_error: defaultError } = await check;
    renderOnboardingBanner(onboarding);
    if (!valid) {
      showProviderResult(
        keyless
          ? "Ollama refused the check. Nothing was saved."
          : "The provider refused this key. Nothing was saved.",
        "is-invalid"
      );
      return;
    }
    let checked = keyless ? "Ollama answered. No key is needed." : "Key checked and saved.";
    if (model && makeDefault) {
      if (defaultError) {
        showProviderResult(
          `${checked} The default model did not change: ${sentence(defaultError)}`,
          "is-invalid"
        );
        return;
      }
      checked += ` The default model is now ${model}.`;
      defaultEl.checked = false;
      // A chat with no model of its own follows the default.
      if (!appState.chatSettings?.session?.override.model && !savingChatSetting()) {
        await loadChatSettings();
        showProviderResult(checked, "is-valid");
        return;
      }
    }
    const advice =
      onboarding.reason === "no_model" || (makeDefault && !model)
        ? " To set the default model, name it, tick ‘Use as the default model’ and check again."
        : "";
    if (!model) {
      showProviderResult(checked + advice, "is-valid");
      return;
    }
    let reason = appState.chatSettings ? "" : await loadChatSettings();
    // The list is off whilst the chat cannot take a change, such as before its message is accepted.
    const ready =
      appState.activeSessionId === sessionId &&
      !document.getElementById("chat-model").disabled &&
      !savingChatSetting();
    if (ready) reason = await changeChatSetting("model", model);
    if (ready && !reason) {
      // A null reason means that another chat is on screen, so this one cannot be named.
      const used = reason === null ? "" : ` This chat now uses ${model}.`;
      showProviderResult(checked + used + advice, "is-valid");
    } else {
      showProviderResult(
        `${checked} The chat's model did not change. ${reason ?? ""}`.trim(),
        "is-invalid"
      );
    }
  } catch (err) {
    showProviderResult(String(err), "is-invalid");
  } finally {
    providerEl.disabled = checkBtn.disabled = false;
    if (document.activeElement === document.body) focused.focus();
  }
}

function setupBackgroundChoice(choice) {
  if (!choice) return;
  const panel = document.getElementById("background-choice");
  const result = document.getElementById("background-result");
  const saved = document.getElementById("background-saved");
  const keep = document.getElementById("background-keep");
  const stop = document.getElementById("background-stop");
  function showSaved(value) {
    document.getElementById("view-gateway").prepend(panel);
    result.textContent =
      (value ? keep.textContent : stop.textContent) +
      " applies the next time you open the app" +
      (value ? "." : ", unless this profile\u2019s shared gateway is already running then.");
    keep.setAttribute("aria-pressed", String(value));
    stop.setAttribute("aria-pressed", String(!value));
  }
  async function save(value) {
    // Turning the buttons off, or moving them to Gateway, drops the focus.
    const focused = document.activeElement;
    keep.disabled = stop.disabled = true;
    try {
      await invokeCommand("save_background", { keep: value });
      showSaved(value);
      saved.textContent = result.textContent + " You can change this in Gateway. Nothing changes in this window.";
      saved.hidden = false;
    } catch {
      saved.hidden = true;
      result.textContent = "Could not save this choice. Check that you can write to the profile folder, then try again.";
    } finally {
      keep.disabled = stop.disabled = false;
      if (document.activeElement === document.body) {
        const target = panel.closest("[hidden]") ? document.getElementById("main-content") : focused;
        target.focus({ preventScroll: true });
      }
    }
  }
  if (choice !== "ask") showSaved(choice === "keep");
  keep.addEventListener("click", () => save(true));
  stop.addEventListener("click", () => save(false));
  panel.hidden = false;
}

// Says why the app has no gateway, or clears the notice when there is no reason to give.
function setGatewayNotice(reason, nextStep) {
  const notice = document.getElementById("gateway-notice");
  const reasonEl = document.getElementById("gateway-reason");
  const nextStepEl = document.getElementById("gateway-next-step");
  const text = reason && sentence(reason);
  if (reasonEl.textContent === text && nextStepEl.textContent === nextStep) return;
  const focused = document.activeElement;
  const box = focused.getBoundingClientRect();
  if (notice.hidden) {
    // Someone who is writing a message in a small window does not see the top of the page.
    const place = focused.closest("#chat-form") ?? document.getElementById("main-content").firstElementChild;
    place.before(notice);
  }
  reasonEl.textContent = text;
  nextStepEl.textContent = nextStep;
  nextStepEl.hidden = !nextStep;
  notice.hidden = !text;
  if (text) announce(`${text} ${nextStep}`.trim());
  // The notice moves what is below it, so keep the text being typed on screen.
  if (focused.matches("input, textarea") && box.bottom > 0 && box.top < window.innerHeight) {
    focused.scrollIntoView({ block: "nearest" });
  }
}

function updateGatewayCard(status) {
  if (!["stopped", "disconnected"].includes(status.state)) {
    setGatewayNotice("", "");
  } else {
    const reopen = status.state === "stopped" && !status.can_reattach;
    // A shared gateway's reason ends with its own step, which works even when that gateway is gone.
    const said = status.detail?.includes("reopen the app");
    setGatewayNotice(status.detail, said ? "" : reopen ? REOPEN_APP : CHOOSE_CONNECT);
  }
  if (status.background_error) {
    const notice = document.getElementById("background-error");
    notice.textContent = status.background_error + " The app tried a private gateway instead. The shared gateway may still be running.";
    notice.hidden = false;
  }
  const modeEl = document.getElementById("gw-mode");
  const stateEl = document.getElementById("gw-state");
  const protoEl = document.getElementById("gw-protocol");
  const boundaryEl = document.getElementById("gw-boundary");
  const endpointEl = document.getElementById("gw-endpoint");
  const inputEl = document.getElementById("gateway-url-input");

  // A shared gateway outlives the app, so opening the app again does not load new settings.
  document.getElementById("endpoint-restart").hidden = status.mode !== "attached";
  if (modeEl) modeEl.textContent = status.mode === "attached" ? "Automatically" : "Not automatically";
  if (stateEl) stateEl.textContent = gatewayBadgeForState(status.state).text;
  if (protoEl) protoEl.textContent = status.protocol;
  if (boundaryEl) {
    boundaryEl.textContent = status.loopback_only ? "This computer only" : "Any computer";
  }
  if (endpointEl) {
    endpointEl.textContent = status.endpoint || "None set";
  }
  if (inputEl && status.endpoint && !inputEl.value) {
    inputEl.value = status.endpoint;
  }
}

function updateAboutCard(info) {
  const verEl = document.getElementById("about-version");
  const licEl = document.getElementById("about-license");
  const repoEl = document.getElementById("about-repo");

  if (verEl) verEl.textContent = info.version;
  if (licEl) licEl.textContent = info.license;
  if (repoEl) repoEl.textContent = info.repository;
  appState.motto = info.motto || "";
  document.getElementById("about-release-btn").addEventListener("click", () => {
    showLinkDialog(`${info.repository}/releases/latest`);
  });
  document.getElementById("about-release").hidden = false;
}

function aboutMottoForBuffer(buffer) {
  if (buffer.endsWith(MOTTO_TRIGGER)) {
    return appState.motto;
  }
  if (buffer.endsWith(REBELLIO_TRIGGER)) {
    return REBELLIO_MOTTO;
  }
  return "";
}

function handleGlobalKeydown(event) {
  // The answer to a message on its way would never reach a page that loads again.
  if (event.key === "F5" || ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "r")) {
    event.preventDefault();
  }
  // The page also receives the Escape that closes a window.
  if (document.querySelector("dialog[open]")) return;
  if (event.key === "Escape") {
    if (document.getElementById("chat-rename-form").contains(event.target)) {
      // Escape also leaves an input method, which keeps the form. WebKit then reports only 229.
      if (!event.isComposing && event.keyCode !== 229) cancelRename();
      return;
    }
    if (event.target.id === "sessions-search" && event.target.value) {
      event.target.value = "";
      renderSessionSidebar();
      return;
    }
    if (appState.onboarding.visible) {
      void dismissOnboardingBanner();
      return;
    }
    if (appState.view === "about") {
      switchView("workspace");
      return;
    }
  }
  if (
    appState.view === "about" &&
    event.key.length === 1 &&
    !event.ctrlKey &&
    !event.metaKey &&
    !event.altKey
  ) {
    appState.mottoBuffer = (appState.mottoBuffer + event.key.toLowerCase()).slice(
      -MOTTO_BUFFER_MAX
    );
    const motto = aboutMottoForBuffer(appState.mottoBuffer);
    if (motto) {
      const mottoEl = document.getElementById("about-motto");
      if (mottoEl) {
        mottoEl.textContent = motto;
        mottoEl.hidden = false;
      }
    }
  }
}

function wireEvents() {
  for (const btn of document.querySelectorAll(".nav-btn")) {
    btn.addEventListener("click", () => switchView(btn.dataset.view));
  }

  const themeBtn = document.getElementById("theme-toggle");
  if (themeBtn) {
    themeBtn.addEventListener("click", () => {
      const idx = THEME_ORDER.indexOf(appState.theme);
      const next = THEME_ORDER[(idx + 1) % THEME_ORDER.length];
      setTheme(next);
      const errorEl = document.getElementById("theme-error");
      try {
        localStorage.setItem("theme", next);
        errorEl.hidden = true;
      } catch {
        errorEl.hidden = false;
      }
    });
  }

  const obGatewayBtn = document.getElementById("onboarding-gateway-btn");
  if (obGatewayBtn) {
    obGatewayBtn.addEventListener("click", openProviderCard);
  }
  const obAboutBtn = document.getElementById("onboarding-about-btn");
  if (obAboutBtn) {
    obAboutBtn.addEventListener("click", () => switchView("about"));
  }
  document.getElementById("recovery-dismiss-btn")?.addEventListener("click", () => {
    void refreshRecoveryNotice("dismiss_recovery");
  });
  const recoveryDialog = document.getElementById("recovery-dialog");
  document.getElementById("recovery-move-btn").addEventListener("click", () => {
    recoveryDialog.showModal();
    // Not on a button, so a held Enter key cannot choose Move file.
    document.getElementById("recovery-dialog-text").focus();
  });
  document.getElementById("recovery-move-cancel-btn").addEventListener("click", () => {
    recoveryDialog.close();
  });
  document.getElementById("recovery-move-confirm-btn").addEventListener("click", (event) => {
    // The second click of a double-click can land here, before the warning is read.
    if (event.detail > 1) return;
    recoveryDialog.close();
    void refreshRecoveryNotice("move_recovery_file");
  });
  const obDismissBtn = document.getElementById("onboarding-dismiss-btn");
  if (obDismissBtn) {
    obDismissBtn.addEventListener("click", () => {
      void dismissOnboardingBanner();
    });
  }

  const newChatBtn = document.getElementById("new-chat-btn");
  if (newChatBtn) {
    newChatBtn.addEventListener("click", () => {
      appState.selectionGen += 1;
      setAsideUnsentMessages();
      startNewChat();
      const chatInput = document.getElementById("chat-input");
      if (chatInput) chatInput.focus();
      announce("New chat started.");
    });
  }
  const refreshBtn = document.getElementById("sessions-refresh-btn");
  if (refreshBtn) {
    refreshBtn.addEventListener("click", () => {
      void refreshSessions();
    });
  }
  const loadMoreBtn = document.getElementById("sessions-load-more-btn");
  if (loadMoreBtn) {
    loadMoreBtn.addEventListener("click", () => {
      void loadMoreSessions();
    });
  }

  document.getElementById("chat-rename-btn").addEventListener("click", startRename);
  document.getElementById("chat-rename-cancel-btn").addEventListener("click", cancelRename);
  document.getElementById("chat-rename-form").addEventListener("submit", (event) => {
    void saveChatName(event);
  });
  document.getElementById("sessions-search").addEventListener("input", renderSessionSidebar);
  document.getElementById("sessions-older-btn").addEventListener("click", searchOlderSessions);

  const chatForm = document.getElementById("chat-form");
  if (chatForm) {
    chatForm.addEventListener("submit", (event) => {
      void handleSendMessage(event);
    });
  }
  const chatInput = document.getElementById("chat-input");
  if (chatInput) {
    chatInput.addEventListener("input", () => {
      // Text that came back is for the last chat, also once it is corrected. What follows it is new.
      if (!chatInput.value) {
        appState.restoredText = "";
        imageBox.forget();
      }
      saveUnsentSoon();
    });
    chatInput.addEventListener("keydown", (event) => {
      // Enter also picks a word in an input method. WebKit then reports only the old key code, 229.
      const composing = event.isComposing || event.keyCode === 229;
      if (event.key !== "Enter" || event.shiftKey || event.altKey || composing) return;
      event.preventDefault();
      // A key held down would send a message again as soon as it came back to the box.
      if (!event.repeat) void handleSendMessage(event);
    });
  }
  imageBox.wire();
  const stopBtn = document.getElementById("chat-stop-btn");
  if (stopBtn) {
    stopBtn.addEventListener("click", () => {
      void handleCancelTurn();
    });
  }

  const transcriptEl = document.getElementById("chat-transcript");
  transcriptEl.addEventListener("scroll", () => readTranscriptScroll());
  new ResizeObserver(() => {
    readTranscriptScroll();
    applyTranscriptScroll();
  }).observe(transcriptEl);

  wireModelPicker();
  document.getElementById("chat-model").addEventListener("change", (event) => {
    void changeChatSetting("model", event.target.value, event.target.id);
  });
  document.getElementById("chat-effort").addEventListener("change", (event) => {
    void changeChatSetting("reasoning_effort", event.target.value, event.target.id);
  });

  document.getElementById("provider-select").addEventListener("change", handleProviderChange);
  document.getElementById("migration-form").addEventListener("submit", (event) => {
    event.preventDefault();
    void planMigration();
  });
  document.getElementById("migration-from").addEventListener("input", dropMigrationPlan);
  document.getElementById("migration-apply-btn").addEventListener("click", () => {
    void applyMigration();
  });
  document.getElementById("provider-form").addEventListener("submit", (event) => {
    void handleProviderCheck(event);
  });

  document.getElementById("gateway-url-input")?.addEventListener("input", () => {
    appState.gatewayResultGeneration += 1;
    document.getElementById("gateway-url-result").hidden = true;
  });
  const gatewayForm = document.getElementById("gateway-form");
  if (gatewayForm) {
    gatewayForm.addEventListener("submit", (event) => {
      void handleGatewayValidate(event);
    });
  }
  const connectBtn = document.getElementById("gateway-connect-btn");
  if (connectBtn) {
    connectBtn.addEventListener("click", () => {
      void handleConnectGateway();
    });
  }

  const backBtn = document.getElementById("about-back-btn");
  if (backBtn) {
    backBtn.addEventListener("click", () => switchView("workspace"));
  }

  for (const dialog of document.querySelectorAll("dialog")) {
    dialog.addEventListener("close", () => {
      const [waiting] = appState.approvals;
      if (!waiting || waiting.answered) return;
      // A screen reader hears nothing from the page behind this window.
      announce("A command is waiting for your answer.");
      waiting.update();
    });
  }
  const closeDialog = document.getElementById("close-dialog");
  document.getElementById("close-cancel-btn").addEventListener("click", () => closeDialog.close());
  document.getElementById("close-discard-btn").addEventListener("click", () => {
    closeDialog.close();
    void closeWindow(true);
  });

  const linkDialog = document.getElementById("link-dialog");
  document.getElementById("link-open-btn").addEventListener("click", (event) => {
    // The second click of a double-click on a link can land here, before the address is read.
    if (event.detail > 1) return;
    void openLink();
  });
  const linkStatus = document.getElementById("link-status");
  wireCopyButton(
    document.getElementById("link-copy-btn"),
    () => document.getElementById("link-address").textContent,
    document.getElementById("link-error"),
    (text) => {
      linkStatus.textContent = text;
    },
    () => appState.linkDialogGen
  );
  document.getElementById("link-cancel-btn").addEventListener("click", () => linkDialog.close());
  linkDialog.addEventListener("close", () => {
    appState.linkDialogGen += 1;
    // The browser returns focus to the link, unless the link was drawn again meanwhile.
    if (document.activeElement === document.body) {
      document.getElementById("main-content").focus({ preventScroll: true });
    }
  });
  document.addEventListener("click", (event) => {
    const link = event.target.closest('a[target="_blank"]');
    if (!link) return;
    event.preventDefault();
    showLinkDialog(link.href);
  });
  // The web view's own menu can load the page again, and on a link it can download an address before
  // the person has seen it. For text, it copies and pastes.
  document.addEventListener("contextmenu", (event) => {
    const forText = event.target.closest("input, textarea") || !document.getSelection().isCollapsed;
    if (!forText || event.target.closest('a[target="_blank"]')) event.preventDefault();
  });

  // A waiting command stays at the top of the window. The page scrolls a control clear of it when
  // the control gets the focus. For the message box it scrolls to the text, so leave room above.
  const requests = document.getElementById("approval-requests");
  new ResizeObserver(() => {
    document.documentElement.style.scrollPaddingTop = `${requests.offsetHeight + 16}px`;
  }).observe(requests);

  document.addEventListener("keydown", handleGlobalKeydown);
  window.addEventListener("pagehide", saveUnsent);
  // Browsers differ on whether a click on something new still counts as part of a run.
  document.addEventListener("pointerdown", ({ timeStamp }) => {
    appState.pressHurried = timeStamp - appState.pressAt < PRESS_GAP;
    appState.pressAt = timeStamp;
  }, true);
}

function signalFirstFrame() {
  window.requestAnimationFrame(() => {
    window.requestAnimationFrame(() => {
      void invokeCommand("first_frame_ready", {}).catch(() => {});
    });
  });
}

async function bootstrap() {
  setTheme(savedTheme());
  wireEvents();
  const statusBadge = document.getElementById("header-status");
  const banner = document.getElementById("runtime-banner");

  appState.tauriAvailable = hasTauriIpc();
  if (!appState.tauriAvailable) {
    if (statusBadge) statusBadge.textContent = "Preview mode";
    if (banner) {
      banner.textContent = "This page works only in the Reformed Agent Desktop app. Open the app to use it.";
      banner.hidden = false;
    }
    return;
  }

  try {
    await Promise.all([
      listenTauriEvent(CHAT_STREAM_EVENT, handleStreamEvent),
      listenTauriEvent(GATEWAY_STATUS_EVENT, handleGatewayStatusEvent),
      listenTauriEvent(GATEWAY_CONNECTED_EVENT, handleGatewayConnectedEvent),
      listenTauriEvent("tauri://close-requested", () => closeWindow(), { kind: "Window", label: "main" }),
    ]);
    loadingUnsent = restoreUnsent();
    const preBootstrapGatewayEpoch = appState.gatewayEventEpoch;
    const preBootstrapOnboardingEpoch = appState.onboardingEpoch;
    const [info, gwStatus, obStatus] = await Promise.all([
      invokeCommand("app_info", {}),
      invokeCommand("gateway_status", {}),
      invokeCommand("onboarding_status", {}),
    ]);
    updateAboutCard(info);
    setupBackgroundChoice(info.background);
    if (appState.onboardingEpoch === preBootstrapOnboardingEpoch) {
      renderOnboardingBanner(obStatus);
    }
    if (appState.gatewayEventEpoch === preBootstrapGatewayEpoch) {
      updateGatewayCard(gwStatus);
      const initialBadge = gatewayBadgeForState(gwStatus.state);
      setBadge(statusBadge, initialBadge.text, initialBadge.variant);

      if (gwStatus.state === "connected") {
        appState.gatewayConnected = true;
        updateStreamingControls(false);
        void loadChatSettings();
        void refreshRecoveryNotice();
        await refreshSessions();
        if (
          appState.gatewayConnected &&
          appState.gatewayEventEpoch === preBootstrapGatewayEpoch &&
          appState.activeSessionId === null &&
          !appState.pendingSend &&
          !keepsNewChat()
        ) {
          await handleSelectSession(null);
        }
        chooseChat();
      } else if (gwStatus.endpoint && gwStatus.state === "standby") {
        setBadge(statusBadge, "Connecting", "badge-neutral");
        await handleConnectGateway(gwStatus.endpoint);
      }
    }
  } catch (err) {
    setBadge(statusBadge, "Could not start", "badge-error");
    setGatewayNotice(`The app could not finish starting. ${String(err)}`, REOPEN_APP);
  } finally {
    signalFirstFrame();
  }
}

document.addEventListener("DOMContentLoaded", () => {
  void bootstrap();
});
