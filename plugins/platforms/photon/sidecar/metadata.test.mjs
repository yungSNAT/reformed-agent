// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import "domutils/version.test.mjs";

test("Photon's link preview parser reads Open Graph metadata offline", async () => {
  const require = createRequire(import.meta.resolve("spectrum-ts"));
  const scrape = require("open-graph-scraper");
  const html = '<html><head><meta property="og:title" content="Sample"></head></html>';
  const { result } = await scrape({ html });
  assert.equal(result.ogTitle, "Sample");
});
