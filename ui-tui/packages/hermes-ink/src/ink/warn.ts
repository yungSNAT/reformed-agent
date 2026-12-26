// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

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
