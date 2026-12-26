// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

// Older selectors still import these node predicates from domutils.
export * from "domutils-current";
export { isTag, isCDATA, isText, isComment, isDocument, hasChildren } from "domhandler";
