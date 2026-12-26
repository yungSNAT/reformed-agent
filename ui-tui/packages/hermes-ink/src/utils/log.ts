// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

export function logError(error: unknown): void {
  if (!process.env.HERMES_INK_DEBUG_ERRORS) {
    return
  }

  console.error(error)
}
