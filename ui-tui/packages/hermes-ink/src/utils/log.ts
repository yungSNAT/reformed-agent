// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

export function logError(error: unknown): void {
  if (!process.env.HERMES_INK_DEBUG_ERRORS) {
    return
  }

  console.error(error)
}
