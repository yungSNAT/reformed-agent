// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

test("the adapter reports the installed domutils version", () => {
  const manifest = url => JSON.parse(readFileSync(url, "utf8"));
  const adapter = manifest(new URL("./package.json", import.meta.url));
  // The pinned library exports dist/index.js but not its package.json.
  const entry = import.meta.resolve("domutils-current");
  const installed = manifest(new URL("../package.json", entry));
  assert.equal(installed.name, "domutils");
  assert.equal(adapter.version.split("+")[0], installed.version);
  assert.equal(adapter.dependencies["domutils-current"], `npm:domutils@${installed.version}`);
});
