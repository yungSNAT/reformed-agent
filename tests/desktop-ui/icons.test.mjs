// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";

const read = (path) => readFileSync(new URL(`../../${path}`, import.meta.url));
// Reviewed by eye on light and dark backgrounds. Draw all 3 again when the SVG changes.
const reviewed = {
  "32x32.png": "edf25cf3f8ca7b22e0e1057a8d195b1d45c273d07eb3b94c97df2d433247f9b6",
  "128x128.png": "bbf2a22eb9e7c7ee550ea64983dd44a532110dceee7f1e79c624dadeab11c668",
  "128x128@2x.png": "b86182b6df906ab57e3c303412e56889658436bfe84e43e39a33269fed4dc49d",
};

test("the app icons use the project colours, and every copy is the reviewed picture", () => {
  const svg = read("packaging/desktop/linux/reformed-desktop.svg").toString();
  assert.deepEqual(svg.match(/#[0-9a-f]+/gi), ["#66023C", "#E5E4E2"]);

  const [ico, icns] = ["icon.ico", "icon.icns"].map((name) => read(`desktop/icons/${name}`));
  for (const [name, hash] of Object.entries(reviewed)) {
    const png = read(`desktop/icons/${name}`);
    assert.equal(createHash("sha256").update(png).digest("hex"), hash, name);
    assert.ok(ico.includes(png), `icon.ico holds ${name}`);
    // The macOS file has never held the 32 px picture.
    if (name !== "32x32.png") assert.ok(icns.includes(png), `icon.icns holds ${name}`);
  }
});
