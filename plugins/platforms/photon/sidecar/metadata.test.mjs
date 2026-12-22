import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";

test("the compatibility package reports the traversal version used by both consumers", () => {
  const require = createRequire(import.meta.url);
  const { version, dependencies } = require("domutils/package.json");
  assert.equal(dependencies["domutils-current"], `npm:domutils@${version.split("+")[0]}`);
  const upstream = createRequire(require.resolve("domutils"))("domutils-current");
  assert.equal(require("domutils").findOne, upstream.findOne);
});

test("Photon's link preview parser reads Open Graph metadata offline", async () => {
  const require = createRequire(import.meta.resolve("spectrum-ts"));
  const scrape = require("open-graph-scraper");
  const html = '<html><head><meta property="og:title" content="Sample"></head></html>';
  const { result } = await scrape({ html });
  assert.equal(result.ogTitle, "Sample");
});
