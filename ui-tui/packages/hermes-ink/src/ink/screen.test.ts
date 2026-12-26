// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import { expect, it } from 'vitest'

import { StylePool } from './screen.js'

it('selects dark text and blank cells with contrasting ink and resets the cached selection style', () => {
  const pool = new StylePool()
  const dark = { type: 'ansi', code: '\x1b[38;2;0;0;0m', endCode: '\x1b[39m' } as const
  const light = { ...dark, code: '\x1b[38;2;229;228;226m' }
  const bg = { type: 'ansi', code: '\x1b[48;2;102;2;60m', endCode: '\x1b[49m' } as const
  const bold = { type: 'ansi', code: '\x1b[1m', endCode: '\x1b[22m' } as const
  const original = pool.intern([dark, bold])

  pool.setSelectionBg(bg, light)
  expect(pool.get(pool.withSelectionBg(original))).toEqual([bold, light, bg])
  expect(pool.get(pool.withSelectionBg(pool.none))).toEqual([light, bg])
  pool.setSelectionBg(bg)
  expect(pool.get(pool.withSelectionBg(original))).toEqual([dark, bold, bg])
  pool.setSelectionBg(null)
  expect(pool.withSelectionBg(original)).toBe(pool.withInverse(original))
})
