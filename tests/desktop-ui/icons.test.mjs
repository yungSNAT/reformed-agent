// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import test from "node:test";

const read = (path) => readFileSync(new URL(`../../${path}`, import.meta.url));
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");

// Reviewed on light and dark backgrounds. Regenerate every size when the SVG changes.
const reviewed = {
  "32x32.png": "500ed05571d537bcdc3c8b2e9521a7e94f336037e6e01adfa1e08f41c4bc01ef",
  "128x128.png": "ccf8229215d40cf1fe05bdd9ba02a2920ff4de804244e1a4092d60f2e5bc16f8",
  "128x128@2x.png": "42aa622db61e8f13e19c80ac2b5e43755106c4db439cef66f823e1252d647e42",
};

test("the desktop packages use the reviewed hammer and anvil icon", () => {
  const svg = read("packaging/desktop/linux/reformed-desktop.svg").toString().replaceAll("\r\n", "\n");
  assert.equal(sha256(svg), "b09dfe86a906c2876b3e75d8034d1bc01906f2b42122819b54be115219647181");

  const [ico, icns] = ["icon.ico", "icon.icns"].map((name) => read(`desktop/icons/${name}`));
  assert.equal(sha256(ico), "084de50384dae02cb8c91c45dfc64097495e0cb1271523d965211a245f888e53");
  assert.equal(sha256(icns), "713566a81da7844555ecace058d83ddfd95c814d84dbd6fe4d08988ce9dd8955");
  for (const [name, hash] of Object.entries(reviewed)) {
    const png = read(`desktop/icons/${name}`);
    assert.equal(sha256(png), hash, name);
    assert.ok(ico.includes(png), `icon.ico holds ${name}`);
    assert.ok(icns.includes(png), `icon.icns holds ${name}`);
  }
});
