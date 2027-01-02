// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { describe, expect, it } from 'vitest'

import Output from './output.js'
import {
  cellAt,
  CellWidth,
  CharPool,
  createScreen,
  diffEach,
  HyperlinkPool,
  isWrittenCellAt,
  setCellAt,
  StylePool
} from './screen.js'

function makeEnv(width = 40, height = 10) {
  const stylePool = new StylePool()
  const charPool = new CharPool()
  const hyperlinkPool = new HyperlinkPool()
  const screen = createScreen(width, height, stylePool, charPool, hyperlinkPool)
  const output = new Output({ width, height, stylePool, screen })

  return { stylePool, charPool, hyperlinkPool, screen, output }
}

describe('Output writeLineToScreen ASCII fast path', () => {
  it('writes printable ASCII with zero cell diffs and exact damage bounds across all directions', () => {
    const fast = makeEnv(30, 8)
    const ref = makeEnv(30, 8)

    // Exercise damage creation, expansion left/right/up/down, and contained writes
    const ops: Array<[number, number, string]> = [
      [10, 4, 'middle'],
      [4, 4, 'left'],
      [18, 4, 'right'],
      [8, 1, 'above'],
      [12, 6, 'below'],
      [10, 4, 'in']
    ]

    for (const [x, y, text] of ops) {
      fast.output.write(x, y, text)
      // Force slow path in reference via leading reset SGR (visually identical empty style)
      ref.output.write(x, y, `\x1b[0m${text}`)
    }

    fast.output.get()
    ref.output.get()

    let diffs = 0
    diffEach(fast.screen, ref.screen, () => {
      diffs++
    })
    expect(diffs).toBe(0)
    expect(fast.screen.damage).toEqual(ref.screen.damage)
    expect(isWrittenCellAt(fast.screen, 10, 4)).toBe(true)
    expect(isWrittenCellAt(fast.screen, 0, 0)).toBe(false)
  })

  it('clears orphaned wide/spacer cells when ASCII overwrites CJK, emoji, or SpacerHead', () => {
    const { screen, output, stylePool } = makeEnv(20, 4)

    // Row 0: write CJK wide char at x=2 (occupies 2=Wide, 3=SpacerTail) and emoji at x=6 (6=Wide, 7=SpacerTail)
    output.write(2, 0, '中')
    output.write(6, 0, '🔥')
    // Overwrite x=2 (Wide head) with ASCII -> x=3 SpacerTail must be cleared
    output.write(2, 0, 'A')
    // Overwrite x=7 (SpacerTail) with ASCII -> x=6 Wide head must be cleared
    output.write(7, 0, 'B')
    output.get()

    expect(cellAt(screen, 2, 0)?.char).toBe('A')
    expect(cellAt(screen, 2, 0)?.width).toBe(CellWidth.Narrow)
    expect(cellAt(screen, 3, 0)?.char).toBe(' ')
    expect(cellAt(screen, 3, 0)?.width).toBe(CellWidth.Narrow)

    expect(cellAt(screen, 6, 0)?.char).toBe(' ')
    expect(cellAt(screen, 6, 0)?.width).toBe(CellWidth.Narrow)
    expect(cellAt(screen, 7, 0)?.char).toBe('B')
    expect(cellAt(screen, 7, 0)?.width).toBe(CellWidth.Narrow)

    // Overwrite SpacerHead cell directly placed on row 1
    setCellAt(screen, 5, 1, { char: ' ', styleId: stylePool.none, width: CellWidth.SpacerHead, hyperlink: undefined })
    output.reset(20, 4, screen)
    output.write(0, 1, 'hello')
    output.get()
    expect(cellAt(screen, 4, 1)?.char).toBe('o')
  })

  it('handles out-of-bounds coordinates, overflow clipping, softWrap contentEnd, and non-ASCII fallbacks', () => {
    const fast = makeEnv(10, 4)
    const ref = makeEnv(10, 4)

    // Out-of-bounds y, negative x (partial and fully off-screen), x past right edge, overflow with softWrap
    fast.output.write(0, -1, 'above')
    fast.output.write(0, 9, 'below')
    fast.output.write(-5, 0, 'ab')
    fast.output.write(-2, 0, 'wxyz')
    fast.output.write(12, 0, 'off')
    fast.output.write(6, 1, '12345678\nnext', [false, true])
    fast.output.write(0.5, 2, 'frac')
    fast.output.write(0, 3, 'tab\t\x1b[32mhi\x1b[0m \x7f שלום')

    ref.output.write(0, -1, '\x1b[0mabove')
    ref.output.write(0, 9, '\x1b[0mbelow')
    ref.output.write(-5, 0, '\x1b[0mab')
    ref.output.write(-2, 0, '\x1b[0mwxyz')
    ref.output.write(12, 0, '\x1b[0moff')
    ref.output.write(6, 1, '\x1b[0m12345678\n\x1b[0mnext', [false, true])
    ref.output.write(0.5, 2, '\x1b[0mfrac')
    ref.output.write(0, 3, 'tab\t\x1b[32mhi\x1b[0m \x7f שלום')

    fast.output.get()
    ref.output.get()

    let diffs = 0
    diffEach(fast.screen, ref.screen, () => {
      diffs++
    })
    expect(diffs).toBe(0)
    expect(Array.from(fast.screen.softWrap)).toEqual(Array.from(ref.screen.softWrap))
    expect(cellAt(fast.screen, 0, 0)?.char).toBe('y')
    expect(cellAt(fast.screen, 1, 0)?.char).toBe('z')
  })
})
