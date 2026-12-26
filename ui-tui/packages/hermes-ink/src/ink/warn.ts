// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { logForDebugging } from '../utils/debug.js'

export function ifNotInteger(value: number | undefined, name: string): void {
  if (value === undefined) {
    return
  }

  if (Number.isInteger(value)) {
    return
  }

  logForDebugging(`${name} should be an integer, got ${value}`, {
    level: 'warn'
  })
}
