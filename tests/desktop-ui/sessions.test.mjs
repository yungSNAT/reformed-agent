// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import test from "node:test";
import {
  connected, history, message, openDesktop, outcome, ready, session, settle,
} from "./shell.mjs";

const page = (sessions, next_offset = null) => ({ sessions, next_offset });
const attached = "desktop://gateway-connected";
const stream = "desktop://chat-stream";
const titles = (get) =>
  Array.from(get("session-list").querySelectorAll(".session-item-title"), (el) => el.textContent);

test("connected startup shows the transcript of the restored chat", async (t) => {
  const one = { ...session("1", "First"), source: "desktop" };
  const two = { ...session("2", ""), preview: "Preview", message_count: 4 };
  const { get, calls, document } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => page([one, two, session("3", "")]),
    restore_session: () => history("1", [message("a", "<b>literal</b>")]),
    load_session_history: ({ sessionId }) => history(sessionId),
  });
  assert.deepEqual(calls("list_sessions"), [{ limit: 50, offset: 0 }]);
  assert.deepEqual(calls("restore_session"), [{}]);
  assert.deepEqual(titles(get), ["First", "Preview", "3"]);
  const items = document.querySelectorAll(".session-item");
  assert.equal(items[0].getAttribute("aria-current"), "true");
  // The gateway's count includes messages that the app never shows, so the list leaves it out.
  assert.equal(items[0].textContent, "Firstdesktop");
  assert.equal(items[1].textContent, "Preview");
  assert.equal(get("workspace-heading").textContent, "First");
  assert.equal(get("chat-transcript").querySelector("p").textContent, "<b>literal</b>");
  assert.equal(get("chat-transcript").querySelector("b"), null);
  items[1].click();
  await settle();
  assert.equal(get("workspace-heading").textContent, "Preview");
  assert.equal(get("sr-live").textContent, "Chat opened.");
  get("new-chat-btn").click();
  assert.equal(document.activeElement, get("chat-input"));
  assert.equal(get("chat-transcript").hidden, true);
  assert.equal(get("workspace-heading").textContent, "New chat");
});

test("pagination deduplicates sessions and stops at a non-advancing offset", async (t) => {
  const pending = Promise.withResolvers();
  const { get, emit, calls } = await openDesktop(t, {
    list_sessions: () => pending.promise,
  });
  emit(attached, outcome(page([session("a")], 1)));
  const more = get("sessions-load-more-btn");
  assert.equal(get("sessions-count").textContent, "1+");
  more.click();
  more.click();
  assert.equal(more.disabled, true);
  assert.match(more.textContent, /Loading/);
  assert.deepEqual(calls("list_sessions"), [{ offset: 1, limit: 50 }]);
  pending.resolve(page([session("a", "Duplicate"), null, session("b")], 1));
  await settle();
  assert.deepEqual(titles(get), ["a", "b"]);
  assert.equal(get("sessions-count").textContent, "2");
  assert.equal(get("sessions-pagination").hidden, true);
  assert.equal(get("sr-live").textContent, "Loaded 2 chats.");
  more.click();
  assert.equal(calls("list_sessions").length, 1);
});

test("refresh supersedes load more and follows only forward offsets", async (t) => {
  const pending = Promise.withResolvers();
  const { get, emit, calls } = await openDesktop(t, {
    list_sessions({ offset }) {
      if (offset === 10) return pending.promise;
      if (!offset) return page([session("first")], 1);
      return page([session("first"), session("second")], 0);
    },
  });
  emit(attached, outcome(page([session("old")], 10)));
  get("sessions-load-more-btn").click();
  get("sessions-refresh-btn").click();
  assert.equal(get("sessions-loading").hidden, false);
  await settle();
  pending.resolve(page([session("stale")]));
  await settle();
  assert.deepEqual(calls("list_sessions").map((args) => args.offset), [10, 0, 1]);
  assert.deepEqual(titles(get), ["first", "second"]);
  assert.equal(get("sessions-loading").hidden, true);
  assert.equal(get("sessions-pagination").hidden, true);
});

test("failed page and refresh keep the current list and a retry clears the error", async (t) => {
  let failures = 2;
  const { get, emit } = await openDesktop(t, {
    list_sessions() {
      if (failures-- > 0) throw new Error("offline");
      return page([]);
    },
  });
  emit(attached, outcome(page([session("old")], 3)));
  for (const id of ["sessions-load-more-btn", "sessions-refresh-btn"]) {
    get(id).click();
    await settle();
    assert.match(get("sessions-error").textContent, /offline/);
    assert.equal(get("sessions-error").hidden, false);
    assert.equal(get("sessions-load-more-btn").disabled, false);
    assert.deepEqual(titles(get), ["old"]);
  }
  get("sessions-refresh-btn").click();
  await settle();
  assert.equal(get("sessions-error").hidden, true);
  assert.equal(get("sessions-empty").hidden, false);
  assert.deepEqual(titles(get), []);
});

for (const [what, sends] of [["a message on its way", true], ["typed text", false]]) {
  test(`start-up opens no saved chat over ${what}`, async (t) => {
    const pending = Promise.withResolvers();
    const { get, calls } = await openDesktop(t, {
      gateway_status: () => connected,
      list_sessions: () => pending.promise,
      send_message: () => new Promise(() => {}),
    });
    get("chat-input").value = "first thought";
    if (sends) get("chat-send-btn").click();
    pending.resolve(page([session("old")]));
    await settle();
    assert.equal(calls("send_message").length, sends ? 1 : 0);
    assert.deepEqual(calls("restore_session"), []);
    assert.equal(get("workspace-heading").textContent, "New chat");
    assert.equal(get("chat-input").value, sends ? "" : "first thought");
  });
}

test("disconnect discards an in-flight initial list and never loads stale history", async (t) => {
  const pending = Promise.withResolvers();
  const { get, emit, calls } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => pending.promise,
  });
  assert.equal(get("chat-stream-badge").textContent, "Connected");
  emit(stream, { kind: "gateway_disconnected" });
  pending.resolve(page([session("old")]));
  await settle();
  assert.equal(get("sessions-loading").hidden, true);
  assert.deepEqual(titles(get), []);
  assert.equal(get("chat-stream-badge").textContent, "Not connected");
  get("sessions-refresh-btn").click();
  assert.equal(calls("list_sessions").length, 1);
  assert.deepEqual(calls("restore_session"), []);
});

for (const fail of [false, true]) {
  test(`a newer selection supersedes a late history ${fail ? "error" : "result"}`, async (t) => {
    const pending = Promise.withResolvers();
    const { get, emit } = await openDesktop(t, {
      load_session_history: ({ sessionId }) =>
        sessionId === "old" ? pending.promise : history("new", [message("b", "newer")]),
    });
    emit(attached, outcome(page([session("old"), session("new")])));
    const items = get("session-list").querySelectorAll("button");
    items[0].click();
    items[1].click();
    await settle();
    if (fail) pending.reject(new Error("old selection"));
    else pending.resolve(history("old"));
    await settle();
    assert.equal(get("workspace-heading").textContent, "new");
    assert.match(get("chat-transcript").textContent, /newer/);
    assert.equal(get("chat-error").hidden, true);
  });
}

test("a chat that a person chooses comes into view, and one that reopens itself does not", async (t) => {
  const { emit, get, scrolled } = await openDesktop(t, {
    list_sessions: () => page([session("a")]),
    load_session_history: ({ sessionId }) => history(sessionId, [message("m", "First answer")]),
  });
  emit(attached, outcome({ ...page([session("a")]), active_session: history("a") }));
  await settle();
  emit(stream, { kind: "gateway_disconnected", reason: "closed" });
  emit(attached, outcome(page([session("a")])));
  await settle();
  const panes = () => scrolled.filter(([, text]) => text.includes("First answer"));
  assert.match(get("chat-transcript").textContent, /First answer/);
  assert.deepEqual(panes(), []);
  get("session-list").querySelector("button").click();
  await settle();
  assert.deepEqual(panes().map(([, , block]) => block), ["nearest"]);
});

test("a list that loads moves no rows and does not say that it is empty", async (t) => {
  const first = Promise.withResolvers();
  const { get, window } = await openDesktop(t, {
    gateway_status: () => connected,
    list_sessions: () => first.promise,
    restore_session: () => null,
  });
  const [loading, empty] = [get("sessions-loading"), get("sessions-empty")];
  const { DOCUMENT_POSITION_FOLLOWING: follows } = window.Node;
  assert.equal(get("session-list").compareDocumentPosition(loading), follows);
  assert.deepEqual([loading.hidden, empty.hidden], [false, true]);
  first.resolve(page([]));
  await settle();
  assert.deepEqual([loading.hidden, empty.hidden], [true, false]);
});

test("history failure leaves the selected session visible", async (t) => {
  const { get, emit } = await openDesktop(t, {
    load_session_history() { throw new Error("session unavailable"); },
  });
  emit(attached, outcome({
    ...page([session("other")]),
    active_session: history("present", [message("a", "keep")]),
  }));
  get("session-list").querySelector("button").click();
  await settle();
  assert.equal(get("chat-error").hidden, false);
  assert.match(get("chat-error").textContent, /session unavailable/);
  assert.match(get("chat-transcript").textContent, /keep/);
});

const many = (count, from = 0) =>
  Array.from({ length: count }, (_, index) => session(`c${from + index}`));
// Answers as the gateway does: at most 200 rows, and an offset whilst rows remain.
const pagesOf = (all) => ({ limit, offset }) => {
  const end = offset + Math.min(limit, 200);
  return page(all.slice(offset, end), end < all.length ? end : null);
};

async function openList(t, commands, sessions, next_offset = null, rest = {}) {
  const desktop = await openDesktop(t, commands);
  const { document, emit, get, window } = desktop;
  emit(attached, outcome({ ...page(sessions, next_offset), ...rest }));
  await settle();
  return {
    ...desktop,
    rows: () => Array.from(get("session-list").querySelectorAll("button")),
    find(text) {
      get("sessions-search").focus();
      get("sessions-search").value = text;
      get("sessions-search").dispatchEvent(new window.Event("input"));
    },
    status: () => get("sessions-search-status").textContent,
    focused: () => document.activeElement.dataset.sessionId ?? document.activeElement.id,
  };
}

test("typing finds chats by name or start of first message, in any case and order", async (t) => {
  const { find, get, rows, status } = await openList(t, {}, [
    { ...session("1", "Quarterly Budget"), preview: "Plan the <b>money</b>", source: "terminal" },
    { ...session("2", ""), preview: "Budget for <i>March</i>" },
    session("untitled-3", ""),
  ]);
  assert.equal(get("sessions-find").hidden, false);
  assert.equal(status(), "");
  assert.equal(rows()[0].children.length, 2);

  find("  BUDGET quarter ");
  assert.deepEqual(titles(get), ["Quarterly Budget"]);
  assert.equal(rows()[0].children.length, 2);
  assert.equal(status(), "Showing 1 of 3 chats.");

  // The name does not hold both words, so the row shows where the other one is.
  find("budget money");
  assert.deepEqual(titles(get), ["Quarterly Budget"]);
  assert.deepEqual(
    Array.from(rows()[0].children, (el) => el.textContent),
    ["Quarterly Budget", "Plan the <b>money</b>", "terminal"]
  );

  find("march");
  assert.deepEqual(titles(get), ["Budget for <i>March</i>"]);
  assert.equal(rows()[0].children.length, 2);
  find("untitled");
  assert.deepEqual(titles(get), ["untitled-3"]);

  find("terminal");
  assert.deepEqual(titles(get), []);
  assert.equal(status(), "No match in names or the start of first messages.");
  assert.equal(get("sessions-empty").hidden, true);

  find("  ");
  assert.equal(rows().length, 3);
  assert.equal(status(), "");
});

test("a list of 1 chat reads well, and the field is hidden with no chats", async (t) => {
  const { emit, find, get, status } = await openList(t, {}, [session("only")]);
  find("only");
  assert.equal(status(), "Showing 1 of 1 chat.");
  emit(attached, outcome());
  assert.equal(get("sessions-find").hidden, true);
  assert.equal(get("sessions-empty").hidden, false);
});

test("each chat shows the day it started, unless the gateway does not know it", async (t) => {
  // Midday on 3 December 2026 in the computer's own time zone.
  const started_at = new Date(2026, 11, 3, 12).getTime() / 1000;
  const { rows } = await openList(t, {}, [{ ...session("a"), started_at }, session("b")]);
  assert.deepEqual(rows().map((row) => row.lastChild.textContent), [
    "Started 3 Dec 2026", "",
  ]);
});

test("500 loaded chats draw 50 rows, and each one can be found", async (t) => {
  const { calls, find, get, rows, status } = await openList(t, {}, many(500), 500);
  const more = get("sessions-load-more-btn");
  assert.equal(rows().length, 50);
  assert.equal(get("sessions-count").textContent, "500+");

  find("c");
  assert.equal(rows().length, 50);
  assert.equal(
    status(),
    "Showing the first 50 of 500 matches. Type more to narrow the list. " +
      "Only the 500 newest chats are loaded."
  );
  assert.equal(get("sessions-pagination").hidden, true);
  find("c499");
  assert.deepEqual(titles(get), ["c499"]);
  find("");
  assert.equal(rows().length, 50);

  more.click();
  assert.equal(rows().length, 100);
  assert.equal(get("sr-live").textContent, "Showing 100 of 500 loaded chats.");
  find("c");
  assert.equal(rows().length, 50);
  assert.deepEqual(calls("list_sessions"), []);
});

test("Load more chats asks the gateway only when it runs out", async (t) => {
  const all = many(200);
  const { calls, get, rows } = await openList(t, {
    list_sessions: pagesOf(all),
  }, all.slice(0, 100), 100);
  for (const [shown, requests] of [[100, 0], [150, 1], [200, 2]]) {
    assert.equal(get("sessions-pagination").hidden, false);
    assert.equal(get("sessions-load-more-btn").textContent, "Load more chats");
    get("sessions-load-more-btn").click();
    await settle();
    assert.equal(rows().length, shown);
    assert.equal(calls("list_sessions").length, requests);
  }
  assert.equal(get("sessions-pagination").hidden, true);
  assert.deepEqual(calls("list_sessions"), [
    { limit: 50, offset: 100 }, { limit: 50, offset: 150 },
  ]);
});

test("a refresh loads as many chats as before in full pages", async (t) => {
  const all = many(300);
  const { calls, get } = await openList(t, {
    list_sessions: pagesOf(all),
  }, all.slice(0, 230), 230);
  get("sessions-refresh-btn").click();
  await settle();
  assert.deepEqual(calls("list_sessions"), [
    { limit: 200, offset: 0 }, { limit: 50, offset: 200 },
  ]);
});

test("a failed load draws the same rows, and a refresh asks for as many as were wanted", async (t) => {
  const all = many(120);
  let failing = true;
  const { calls, get, rows } = await openList(t, {
    list_sessions(args) {
      if (failing) throw new Error("busy");
      return pagesOf(all)(args);
    },
  }, all.slice(0, 50), 50);
  const more = get("sessions-load-more-btn");
  for (let tries = 0; tries < 2; tries += 1) {
    more.click();
    await settle();
    assert.equal(rows().length, 50);
  }
  failing = false;
  get("sessions-refresh-btn").click();
  await settle();
  assert.equal(rows().length, 100);
  assert.deepEqual(calls("list_sessions"), [
    { limit: 50, offset: 50 }, { limit: 50, offset: 50 }, { limit: 100, offset: 0 },
  ]);
  // The gateway has more, but the last 20 rows still need no more than 1 request.
  more.click();
  await settle();
  assert.equal(rows().length, 120);
  assert.equal(get("sessions-pagination").hidden, true);
});

test("Search older chats loads all of 2,000 chats and still draws 50", async (t) => {
  const all = many(2000);
  const { calls, find, focused, get, rows, status } = await openList(t, {
    list_sessions: pagesOf(all),
  }, all.slice(0, 50), 50);
  const older = get("sessions-older-btn");
  assert.equal(older.hidden, true);
  find("c");
  assert.equal(status(), "Showing 50 of 50 chats. Only the 50 newest chats are loaded.");
  find("c1999");
  assert.equal(older.hidden, false);
  assert.equal(
    status(),
    "No match in names or the start of first messages. Only the 50 newest chats are loaded."
  );
  older.focus();
  older.click();
  assert.equal(focused(), "sessions-search");
  assert.equal(older.disabled, true);
  assert.equal(get("sessions-loading").hidden, false);
  while (older.disabled) await settle();
  assert.deepEqual(titles(get), ["c1999"]);
  assert.equal(status(), "Showing 1 of 2,000 chats.");
  assert.equal(older.hidden, true);
  assert.deepEqual(
    calls("list_sessions"),
    Array.from({ length: 10 }, (_, index) => ({ limit: 200, offset: index * 200 }))
  );
  find("c1");
  assert.equal(rows().length, 50);
  assert.match(status(), /^Showing the first 50 of 1,111 matches\./);
});

test("large counts are easy to read", async (t) => {
  const { find, get, status } = await openList(t, {}, many(1200), 1200);
  assert.equal(get("sessions-count").textContent, "1,200+");
  find("c1199");
  assert.equal(status(), "Showing 1 of 1,200 chats. Only the 1,200 newest chats are loaded.");
});

test("typing still filters during a load, and a reply that ends then does not cut it short", async (t) => {
  const all = many(450);
  const first = Promise.withResolvers();
  let held = true;
  const { calls, emit, find, get, status } = await openList(t, {
    list_sessions(args) {
      if (!held) return pagesOf(all)(args);
      held = false;
      return first.promise;
    },
  }, all.slice(0, 50), 50, { active_session: history("c0") });
  find("c4");
  get("sessions-older-btn").click();
  find("c44");
  assert.deepEqual(titles(get), ["c44"]);
  emit(stream, { kind: "message_complete", message_id: "m", content: "Done" });
  // The first load was dropped, so its end must not take the target of the second with it.
  first.reject(new Error("late"));
  while (get("sessions-older-btn").disabled) await settle();
  assert.equal(status(), "Showing 11 of 450 chats.");
  assert.equal(get("sessions-error").hidden, true);
  assert.deepEqual(calls("list_sessions").map(({ offset }) => offset), [0, 0, 200, 400]);
});

test("a failed search of older chats keeps the rows and can be tried again", async (t) => {
  const all = many(300);
  let failures = 1;
  const { calls, emit, find, get, rows, status } = await openList(t, {
    list_sessions(args) {
      if (args.offset === 200 && failures-- > 0) throw new Error("busy");
      return pagesOf(all)(args);
    },
  }, all.slice(0, 50), 50, { active_session: history("c0") });
  find("c");
  get("sessions-older-btn").click();
  while (get("sessions-older-btn").disabled) await settle();
  assert.match(get("sessions-error").textContent, /busy/);
  assert.equal(rows().length, 50);
  assert.match(status(), /Only the 50 newest chats are loaded\.$/);
  // The failure ended the request for all chats, so a later reply asks only for those shown.
  emit(stream, { kind: "message_complete", message_id: "m", content: "Done" });
  await settle();
  assert.deepEqual(calls("list_sessions").at(-1), { limit: 50, offset: 0 });
  get("sessions-older-btn").click();
  while (get("sessions-older-btn").disabled) await settle();
  assert.equal(get("sessions-error").hidden, true);
  assert.match(status(), /of 300 matches/);
});

test("without the gateway the field filters and the loaded chats can still be drawn", async (t) => {
  const { calls, emit, find, get, rows, status } = await openList(t, {}, many(80), 80);
  emit(stream, { kind: "gateway_disconnected" });
  const pagination = get("sessions-pagination");
  assert.equal(pagination.hidden, false);
  find("c7");
  assert.equal(status(), "Showing 11 of 80 chats. Only the 80 newest chats are loaded.");
  assert.equal(get("sessions-older-btn").hidden, true);
  find("");
  get("sessions-load-more-btn").click();
  assert.equal(rows().length, 80);
  assert.equal(get("sr-live").textContent, "Showing 80 of 80 loaded chats.");
  assert.equal(pagination.hidden, true);
  assert.deepEqual(calls("list_sessions"), []);
});

test("a disconnect ends a search of older chats, and a new gateway starts at 50 rows", async (t) => {
  const all = many(300);
  const pending = Promise.withResolvers();
  let held = true;
  const { calls, emit, find, get, rows } = await openList(t, {
    list_sessions(args) {
      if (!held) return pagesOf(all)(args);
      return pending.promise;
    },
  }, all.slice(0, 100), 100);
  get("sessions-load-more-btn").click();
  assert.equal(rows().length, 100);
  find("c");
  get("sessions-older-btn").click();
  emit(stream, { kind: "gateway_disconnected" });
  held = false;
  emit(attached, outcome(page(all.slice(0, 100), 100)));
  find("");
  assert.equal(rows().length, 50);
  get("sessions-refresh-btn").click();
  await settle();
  assert.deepEqual(calls("list_sessions").slice(1), [{ limit: 100, offset: 0 }]);
});

test("Escape clears the field before it dismisses the setup notice", async (t) => {
  const onboarding = { visible: true, blocking: false, reason: "no_key" };
  const { emit, find, get, key, rows, status } = await openList(t, {
    dismiss_onboarding: () => ready,
  }, many(3), null, { onboarding });
  find("c1");
  key("Escape", {}, get("sessions-search"));
  await settle();
  assert.equal(get("sessions-search").value, "");
  assert.equal(status(), "");
  assert.equal(rows().length, 3);
  assert.equal(get("onboarding-banner").hidden, false);
  // With an empty field, or elsewhere, the key keeps its other uses.
  for (const [text, id] of [["", "sessions-search"], ["c1", "chat-input"]]) {
    emit(attached, outcome({ ...page(many(3)), onboarding }));
    assert.equal(get("onboarding-banner").hidden, false);
    find(text);
    key("Escape", {}, get(id));
    await settle();
    assert.equal(get("sessions-search").value, text);
    assert.equal(get("onboarding-banner").hidden, true);
  }
});

test("Load more chats keeps the keyboard, or gives it to the last chat", async (t) => {
  const chats = Array.from({ length: 120 }, (_, i) => session(`chat-${i}`));
  const { document, emit, get } = await openDesktop(t, {
    list_sessions({ limit, offset }) {
      // A browser takes the focus off a button that is turned off. jsdom does not.
      document.activeElement.blur();
      const end = offset + limit;
      return { sessions: chats.slice(offset, end), next_offset: end < chats.length ? end : null };
    },
  });
  emit("desktop://gateway-connected", outcome({ sessions: chats.slice(0, 50), next_offset: 50 }));
  const more = get("sessions-load-more-btn");
  more.focus();
  more.click();
  await settle();
  assert.equal(document.activeElement.id, "sessions-load-more-btn");
  more.click();
  await settle();
  assert.equal(get("sessions-pagination").hidden, true);
  assert.equal(document.activeElement.dataset.sessionId, "chat-119");
});

test("a redrawn list keeps the focus on the same chat, or moves it to the nearest control", async (t) => {
  let listed = [session("new"), session("a"), session("b")];
  const { emit, focused, get, rows } = await openList(t, {
    list_sessions: () => page(listed),
    load_session_history: ({ sessionId }) => history(sessionId),
  }, [session("a"), session("b")]);
  const finish = async () => {
    emit(stream, { kind: "message_complete", message_id: "m", content: "Done" });
    await settle();
  };
  rows()[1].focus();
  const [, old] = rows();
  old.click();
  await settle();
  assert.equal(old.isConnected, false);
  assert.equal(focused(), "b");
  await finish();
  assert.equal(focused(), "b");
  assert.equal(rows().length, 3);
  get("chat-input").focus();
  await finish();
  assert.equal(focused(), "chat-input");
  rows()[2].focus();
  listed = [session("a")];
  await finish();
  assert.equal(focused(), "sessions-search");
  await finish();
  assert.equal(focused(), "sessions-search");
  rows()[0].focus();
  listed = [];
  await finish();
  assert.equal(focused(), "new-chat-btn");
});

test("a redraw that changes nothing neither scrolls to the focused chat nor repeats the count", async (t) => {
  const listed = [session("a"), session("b")];
  const { emit, find, focused, get, rows, status, window } = await openList(t, {
    list_sessions: () => page(listed),
  }, listed, null, { active_session: history("b") });
  find("a");
  const [old] = rows();
  old.focus();
  const { focus } = window.HTMLElement.prototype;
  const moves = [];
  window.HTMLElement.prototype.focus = function (options) {
    moves.push(options);
    focus.call(this, options);
  };
  let writes = 0;
  new window.MutationObserver(() => {
    writes += 1;
  }).observe(get("sessions-search-status"), { childList: true });
  emit(stream, { kind: "message_complete", message_id: "m", content: "Done" });
  await settle();
  assert.equal(old.isConnected, false);
  assert.equal(focused(), "a");
  assert.ok(moves.length > 0 && moves.every((options) => options?.preventScroll));
  assert.equal(status(), "Showing 1 of 2 chats.");
  assert.equal(writes, 0);
});

test("the badge says Opening until the chat opens, fails or gives way to another", async (t) => {
  const answers = [];
  const both = [session("a"), session("b")];
  const { calls, emit, get, rows } = await openList(t, {
    load_session_history() {
      const answer = Promise.withResolvers();
      answers.push(answer);
      return answer.promise;
    },
    list_sessions: () => page(both),
    send_message: () => new Promise(() => {}),
  }, both);
  const badge = () => get("chat-stream-badge").textContent;
  assert.equal(badge(), "Connected");

  rows()[0].click();
  assert.equal(badge(), "Opening");
  assert.equal(get("sr-live").textContent, "Opening chat.");
  answers[0].resolve(history("a"));
  await settle();
  assert.equal(badge(), "Connected");

  // A reply in the chat still shown does not hide that another one is opening.
  rows()[1].click();
  emit(stream, { kind: "message_delta", session_id: "a", message_id: "m", content: "Hi" });
  assert.equal(badge(), "Opening");
  answers[1].reject(new Error("gone"));
  await settle();
  assert.equal(badge(), "Replying");
  emit(stream, { kind: "message_complete", session_id: "a", message_id: "m", content: "Hi" });

  rows()[0].click();
  rows()[1].click();
  answers[2].resolve(history("a"));
  await settle();
  assert.equal(badge(), "Opening");
  answers[3].resolve(history("b"));
  await settle();
  assert.equal(badge(), "Connected");

  // Another chat is still on screen, so a message would go to the wrong one.
  rows()[0].click();
  get("chat-input").value = "Hello";
  get("chat-form").requestSubmit();
  assert.equal(calls("send_message").length, 0);
  assert.equal(badge(), "Opening");
  answers[4].resolve(history("a"));
  await settle();
  get("chat-form").requestSubmit();
  assert.deepEqual(calls("send_message"), [{ sessionId: "a", text: "Hello" }]);
});

// A chat whose first reply runs, which the gateway does not list yet.
const running = (id, text) => ({
  ...history(id, [{ ...message("user-sub", text), role: "user" }]), running: true,
});

test("a new chat can be reopened and stopped whilst its first reply runs", async (t) => {
  const old = Array.from({ length: 50 }, (_, i) => session(`old-${i}`));
  let first = old;
  const { calls, document, emit, get } = await openDesktop(t, {
    list_sessions: () => page(first, 50),
    send_message: () => ({
      session_id: "made", submission_id: "sub", admission_id: "reply", status: "started",
    }),
    load_session_history: ({ sessionId }) => running(sessionId, "Compare the budgets"),
    cancel_turn: () => {},
  });
  const rows = () => document.querySelectorAll('[data-session-id="made"]');
  emit(attached, outcome({ sessions: old, next_offset: 50 }));
  get("chat-input").value = "Compare the budgets";
  get("chat-send-btn").click();
  await settle();
  assert.equal(get("workspace-heading").textContent, "Compare the budgets");

  get("new-chat-btn").click();
  for (let i = 0; i < 2; i++) {
    get("sessions-refresh-btn").click();
    await settle();
  }
  assert.deepEqual(calls("list_sessions"), Array(3).fill({ limit: 50, offset: 0 }));
  assert.equal(titles(get)[0], "Compare the budgets");
  assert.equal(rows().length, 1);
  rows()[0].click();
  await settle();
  assert.match(get("chat-transcript").textContent, /Compare the budgets/);
  assert.equal(rows().length, 1);
  get("chat-stop-btn").click();
  assert.deepEqual(calls("cancel_turn"), [{ sessionId: "made" }]);

  // Once the reply ends the gateway lists the chat, and its own row takes over.
  get("new-chat-btn").click();
  first = [session("made", "Budgets"), ...old.slice(1)];
  emit(stream, { kind: "message_complete", session_id: "made", message_id: "reply" });
  await settle();
  assert.deepEqual(titles(get).slice(0, 2), ["Budgets", "old-1"]);
  first = old;
  get("sessions-refresh-btn").click();
  await settle();
  assert.equal(rows().length, 0);
});

test("a new chat that was left before its message arrived is listed by its first words", async (t) => {
  const sending = Promise.withResolvers();
  const { emit, get } = await openDesktop(t, {
    list_sessions: () => page([session("old")]),
    send_message: () => sending.promise,
  });
  emit(attached, outcome());
  get("chat-input").value = "\u{1f600}".repeat(130);
  get("chat-send-btn").click();
  get("new-chat-btn").click();
  sending.resolve({ session_id: "made", submission_id: "sub", admission_id: "reply" });
  await settle();
  assert.deepEqual(titles(get), ["\u{1f600}".repeat(120), "old"]);
  assert.equal(get("workspace-heading").textContent, "New chat");
});

test("a running chat that is not listed keeps its row until its gateway ends", async (t) => {
  const { emit, get } = await openDesktop(t);
  const connect = (replay_epoch, more) =>
    emit(attached, outcome({ sessions: [session("old")], replay_epoch, ...more }));
  connect("one", { active_session: running("made", "Compare the budgets") });
  assert.deepEqual(titles(get), ["Compare the budgets", "old"]);
  connect("one");
  assert.deepEqual(titles(get), ["Compare the budgets", "old"]);
  connect("two");
  assert.deepEqual(titles(get), ["old"]);
  connect("two", { active_session: { ...running("made", "Compare the budgets"), running: false } });
  assert.deepEqual(titles(get), ["old"]);
});

test("a late send ack after gateway change does not list a stale chat, and previews strip bidi", async (t) => {
  const sending = Promise.withResolvers();
  const { emit, get } = await openDesktop(t, {
    list_sessions: () => page([session("old")]),
    send_message: () => sending.promise,
  });
  emit(attached, outcome({ sessions: [session("old")], replay_epoch: "one" }));
  get("chat-input").value = "safe\n\t\u202Eevil\u061C";
  get("chat-send-btn").click();
  emit(attached, outcome({ sessions: [session("old")], replay_epoch: "two" }));
  sending.resolve({ session_id: "stale", submission_id: "sub", admission_id: "reply" });
  await settle();
  assert.deepEqual(titles(get), ["old"]);

  const live = Promise.withResolvers();
  const { emit: emitLive, get: getLive } = await openDesktop(t, {
    list_sessions: () => page([session("old")]),
    send_message: () => live.promise,
  });
  emitLive(attached, outcome({ sessions: [session("old")], replay_epoch: "three" }));
  getLive("chat-input").value = "hello\n\tworld\u202E!";
  getLive("chat-send-btn").click();
  live.resolve({ session_id: "live", submission_id: "sub2", admission_id: "reply2" });
  await settle();
  assert.deepEqual(titles(getLive), ["hello world!", "old"]);
});

test("a left new chat renders in the sidebar even whilst session refresh fails", async (t) => {
  const sending = Promise.withResolvers();
  const { emit, get } = await openDesktop(t, {
    list_sessions: () => Promise.reject(new Error("offline")),
    send_message: () => sending.promise,
  });
  emit(attached, outcome({ sessions: [session("old")] }));
  get("chat-input").value = "Pending chat";
  get("chat-send-btn").click();
  get("new-chat-btn").click();
  sending.resolve({ session_id: "made", submission_id: "sub", admission_id: "reply" });
  await settle();
  assert.deepEqual(titles(get), ["Pending chat", "old"]);
});

test("a targeted chat whose reply completed before ack is not reinserted into started chats", async (t) => {
  const sending = Promise.withResolvers();
  const { emit, get } = await openDesktop(t, {
    list_sessions: () => page([session("old")]),
    send_message: () => sending.promise,
  });
  emit(attached, outcome({
    sessions: [session("old")],
    active_session: history("preset"),
  }));
  get("chat-input").value = "Quick question";
  get("chat-send-btn").click();
  emit(stream, {
    kind: "message_complete",
    session_id: "preset",
    message_id: "reply",
    content: "Done",
    reply_saved: false,
  });
  sending.resolve({ session_id: "preset", submission_id: "sub", admission_id: "reply", status: "started" });
  await settle();
  assert.deepEqual(titles(get), ["old"]);
});

test("the list marks every chat that still replies", async (t) => {
  const chats = page([session("a"), session("b"), session("c")]);
  const { document, emit, get } = await openDesktop(t, {
    list_sessions: () => chats,
    load_session_history: ({ sessionId }) => ({ ...history(sessionId), running: sessionId === "c" }),
  });
  const rows = () => [...get("session-list").querySelectorAll("button")];
  const marked = () => rows()
    .filter((row) => row.querySelector(".badge.badge-external")?.textContent === "Replying")
    .map((row) => row.dataset.sessionId);
  const reply = (kind, session_id, more) =>
    emit(stream, { kind, session_id, message_id: `reply-${session_id}`, ...more });
  emit(attached, outcome({ ...chats, active_session: history("a") }));
  assert.deepEqual(marked(), []);

  rows()[1].focus();
  reply("message_start", "b");
  reply("message_start", "a");
  assert.deepEqual(marked(), ["a", "b"]);
  assert.equal(document.activeElement.dataset.sessionId, "b");
  const row = rows()[1];
  reply("message_delta", "b", { content: "More", blocks: [] });
  assert.equal(rows()[1], row, "a row that says the same is not drawn again");

  // A failed or stopped reply has ended too, and a late tool result does not start it again.
  reply("message_complete", "a", { status: "interrupted" });
  reply("message_complete", "b", { status: "failed", error: "It broke" });
  reply("tool_call", "b", { tool_id: "x", state: "done" });
  assert.deepEqual(marked(), []);

  // A chat that opens says whether it still replies.
  rows()[2].click();
  await settle();
  assert.deepEqual(marked(), ["c"]);
  reply("message_start", "b");
  emit(stream, { kind: "gateway_disconnected" });
  assert.deepEqual(marked(), []);
  reply("message_start", "b");
  emit(attached, outcome(chats));
  assert.deepEqual(marked(), [], "a new connection knows only what it hears");
});

for (const [when, open] of [
  ["it opens", async ({ get, emit, ended }, chats) => {
    emit(attached, outcome(chats));
    get("session-list").querySelector("button").click();
    ended();
  }],
  ["the app connects", async ({ emit, ended }, chats) => {
    ended();
    emit(attached, outcome({ ...chats, active_session: running("a", "Hello") }));
  }],
]) {
  test(`a chat whose reply ends whilst ${when} is not marked as replying`, async (t) => {
    const chats = page([session("a"), session("b")]);
    const answers = [];
    const desktop = await openDesktop(t, {
      list_sessions: () => chats,
      load_session_history: () => {
        answers.push(Promise.withResolvers());
        return answers.at(-1).promise;
      },
    });
    const { calls, get } = desktop;
    const ended = () => desktop.emit(stream, {
      kind: "message_complete", session_id: "a", message_id: "r", status: "complete", content: "Hi",
    });
    await open({ ...desktop, ended }, chats);
    if (when === "it opens") answers.shift().resolve(running("a", "Hello"));
    await settle();
    answers.shift().resolve({ ...running("a", "Hello"), running: false });
    await settle();
    assert.equal(get("session-list").querySelectorAll(".badge").length, 0);
    assert.equal(get("chat-stream-badge").textContent, "Connected");
    assert.equal(calls("load_session_history").length, when === "it opens" ? 2 : 1);
    assert.equal(answers.length, 0);
  });
}
