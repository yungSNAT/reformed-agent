// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { describe, expect, it } from 'vitest'

import type { Frame } from './frame.js'
import { LogUpdate } from './log-update.js'
import {
  CellWidth,
  CharPool,
  createScreen,
  diffEach,
  type DiffRowBounds,
  HyperlinkPool,
  type Screen,
  setCellAt,
  StylePool
} from './screen.js'

const stylePool = new StylePool()
const charPool = new CharPool()
const hyperlinkPool = new HyperlinkPool()

const mkScreen = (w: number, h: number) => createScreen(w, h, stylePool, charPool, hyperlinkPool)

const paint = (screen: Screen, y: number, text: string) => {
  for (let x = 0; x < text.length; x++) {
    setCellAt(screen, x, y, {
      char: text[x]!,
      styleId: stylePool.none,
      width: CellWidth.Narrow,
      hyperlink: undefined
    })
  }
}

const mkFrame = (screen: Screen, viewportW: number, viewportH: number, cursorY = 0): Frame => ({
  screen,
  viewport: { width: viewportW, height: viewportH },
  cursor: { x: 0, y: cursorY, visible: true }
})

const collectDiff = (prev: Screen, next: Screen, bounds?: DiffRowBounds) => {
  const rows: Array<{ x: number; y: number; removed?: string; added?: string }> = []
  diffEach(
    prev,
    next,
    (x, y, removed, added) => {
      rows.push({ x, y, removed: removed?.char, added: added?.char })
    },
    bounds
  )

  return rows
}

const stdoutOnly = (diff: ReturnType<LogUpdate['render']>) =>
  diff
    .filter(p => p.type === 'stdout')
    .map(p => (p as { type: 'stdout'; content: string }).content)
    .join('')

describe('diffEach row bounds', () => {
  it('matches filtered unbounded diffEach for minY, maxY, and combined bounds', () => {
    const prev = mkScreen(12, 10)
    const next = mkScreen(12, 10)

    for (let y = 0; y < 10; y++) {
      paint(prev, y, `row-${y}-old`)
      paint(next, y, y % 2 === 0 ? `row-${y}-new` : `row-${y}-old`)
    }

    prev.damage = { x: 0, y: 0, width: 12, height: 10 }
    next.damage = { x: 0, y: 0, width: 12, height: 10 }

    const all = collectDiff(prev, next)

    expect(collectDiff(prev, next, { minY: 4 })).toEqual(all.filter(c => c.y >= 4))
    expect(collectDiff(prev, next, { maxY: 6 })).toEqual(all.filter(c => c.y < 6))
    expect(collectDiff(prev, next, { minY: 2, maxY: 7 })).toEqual(all.filter(c => c.y >= 2 && c.y < 7))
    expect(collectDiff(prev, next, { minY: -5, maxY: 50 })).toEqual(all)
  })

  it('handles different widths, shrinking heights, and empty prev screens with bounds', () => {
    const widePrev = mkScreen(10, 6)
    const narrowNext = mkScreen(6, 4)

    for (let y = 0; y < 6; y++) {
      paint(widePrev, y, '0123456789')
    }

    for (let y = 0; y < 4; y++) {
      paint(narrowNext, y, 'abcdef')
    }

    widePrev.damage = { x: 0, y: 0, width: 10, height: 6 }
    narrowNext.damage = { x: 0, y: 0, width: 6, height: 4 }

    const allDifferent = collectDiff(widePrev, narrowNext)
    expect(collectDiff(widePrev, narrowNext, { minY: 2, maxY: 5 })).toEqual(
      allDifferent.filter(c => c.y >= 2 && c.y < 5)
    )

    const emptyPrev = mkScreen(0, 0)
    const freshNext = mkScreen(6, 4)
    paint(freshNext, 0, 'top')
    paint(freshNext, 2, 'mid')
    paint(freshNext, 3, 'bot')

    expect(collectDiff(emptyPrev, freshNext, { minY: 2, maxY: 3 })).toEqual(
      collectDiff(emptyPrev, freshNext).filter(c => c.y >= 2 && c.y < 3)
    )
  })

  it('handles partial/missing damage and empty or inverted ranges cleanly', () => {
    const prev = mkScreen(10, 5)
    const next = mkScreen(10, 5)
    paint(prev, 1, 'old')
    paint(next, 1, 'new')

    // Neither screen has damage
    prev.damage = undefined
    next.damage = undefined
    expect(collectDiff(prev, next)).toEqual([])

    // Only prev has damage
    prev.damage = { x: 0, y: 1, width: 3, height: 1 }
    expect(collectDiff(prev, next)).toHaveLength(3)
    expect(collectDiff(prev, next, { minY: 2 })).toEqual([])
    expect(collectDiff(prev, next, { minY: 3, maxY: 1 })).toEqual([])

    // Only next has damage with zero width (startY < endY && region.x >= endX)
    prev.damage = undefined
    next.damage = { x: 10, y: 0, width: 0, height: 5 }
    expect(collectDiff(prev, next)).toEqual([])

    // Zero-width prev with non-zero height takes the non-empty-prev path
    const zeroW = mkScreen(0, 3)
    zeroW.damage = undefined
    next.damage = { x: 0, y: 1, width: 3, height: 1 }
    expect(collectDiff(zeroW, next, { minY: 1, maxY: 2 })).toHaveLength(3)
  })

  it('supports early exit within clamped bounds', () => {
    const prev = mkScreen(10, 6)
    const next = mkScreen(10, 6)
    paint(prev, 0, 'aaa')
    paint(next, 0, 'bbb')
    paint(prev, 4, 'ccc')
    paint(next, 4, 'ddd')
    next.damage = { x: 0, y: 0, width: 10, height: 6 }

    const visited: number[] = []

    const stopped = diffEach(
      prev,
      next,
      (_x, y) => {
        visited.push(y)

        return true
      },
      { minY: 3 }
    )

    expect(stopped).toBe(true)
    expect(visited).toEqual([4])
  })
})

describe('LogUpdate.render bounded diffing', () => {
  it('main-screen growing updates visible rows and appends new rows while skipping scrollback', () => {
    const w = 24
    const viewportH = 4
    const prev = mkScreen(w, 8)
    const next = mkScreen(w, 10)

    for (let y = 0; y < 8; y++) {
      paint(prev, y, `line-${y}`)
      paint(next, y, `line-${y}`)
    }

    // Mutate offscreen scrollback (y < viewportY=5) and visible row (y=6), plus new rows 8..9
    paint(next, 1, 'scrollback-edit')
    paint(next, 6, 'VISIBLE-EDIT')
    paint(next, 8, 'appended-8')
    paint(next, 9, 'appended-9')
    prev.damage = { x: 0, y: 0, width: w, height: 8 }
    next.damage = { x: 0, y: 0, width: w, height: 10 }

    const log = new LogUpdate({ isTTY: true, stylePool })
    const diff = log.render(mkFrame(prev, w, viewportH, 8), mkFrame(next, w, viewportH, 10), false, false)
    const written = stdoutOnly(diff)

    expect(diff.some(p => p.type === 'clearTerminal')).toBe(false)
    expect(written).not.toContain('scrollback-edit')
    expect(written).toContain('VISIBLE-EDIT')
    expect(written).toContain('appended-8')
    expect(written).toContain('appended-9')
  })

  it('alt-screen steady state updates visible rows without full reset when scrollback is unchanged', () => {
    const w = 24
    const viewportH = 4
    const h = 8
    const prev = mkScreen(w, h)
    const next = mkScreen(w, h)

    for (let y = 0; y < h; y++) {
      paint(prev, y, `row-${y}`)
      paint(next, y, `row-${y}`)
    }

    paint(next, 6, 'visible-only')
    next.damage = { x: 0, y: 0, width: w, height: h }

    const log = new LogUpdate({ isTTY: true, stylePool })
    const diff = log.render(mkFrame(prev, w, viewportH, h), mkFrame(next, w, viewportH, h), true, false)

    expect(diff.some(p => p.type === 'clearTerminal')).toBe(false)
    expect(stdoutOnly(diff)).toContain('visible-only')
  })

  it('alt-screen growing triggers full reset when an offscreen scrollback row changes', () => {
    const w = 24
    const viewportH = 4
    const prev = mkScreen(w, 8)
    const next = mkScreen(w, 10)

    for (let y = 0; y < 8; y++) {
      paint(prev, y, `row-${y}`)
      paint(next, y, `row-${y}`)
    }

    paint(next, 1, 'offscreen-change')
    paint(next, 8, 'grown-row')
    next.damage = { x: 0, y: 0, width: w, height: 10 }

    const log = new LogUpdate({ isTTY: true, stylePool })
    const diff = log.render(mkFrame(prev, w, viewportH, 8), mkFrame(next, w, viewportH, 10), true, false)

    expect(diff.some(p => p.type === 'clearTerminal')).toBe(true)
    expect(stdoutOnly(diff)).toContain('offscreen-change')
    expect(stdoutOnly(diff)).toContain('grown-row')
  })

  it('alt-screen growing appends new rows in place when offscreen rows are unchanged', () => {
    const w = 24
    const viewportH = 4
    const prev = mkScreen(w, 8)
    const next = mkScreen(w, 9)

    for (let y = 0; y < 8; y++) {
      paint(prev, y, `row-${y}`)
      paint(next, y, `row-${y}`)
    }

    paint(next, 6, 'edited-visible')
    paint(next, 8, 'new-bottom-row')
    next.damage = { x: 0, y: 0, width: w, height: 9 }

    const log = new LogUpdate({ isTTY: true, stylePool })
    const diff = log.render(mkFrame(prev, w, viewportH, 8), mkFrame(next, w, viewportH, 9), true, false)

    expect(diff.some(p => p.type === 'clearTerminal')).toBe(false)
    expect(stdoutOnly(diff)).toContain('edited-visible')
    expect(stdoutOnly(diff)).toContain('new-bottom-row')
  })

  it('main-screen shrinking clears removed rows and updates visible rows while skipping scrollback', () => {
    const w = 24
    const viewportH = 4
    const prev = mkScreen(w, 10)
    const next = mkScreen(w, 8)

    for (let y = 0; y < 10; y++) {
      paint(prev, y, `row-${y}`)
    }

    for (let y = 0; y < 8; y++) {
      paint(next, y, `row-${y}`)
    }

    paint(next, 1, 'scrollback-ignored')
    paint(next, 7, 'visible-shrunk')
    prev.damage = { x: 0, y: 0, width: w, height: 10 }
    next.damage = { x: 0, y: 0, width: w, height: 8 }

    const log = new LogUpdate({ isTTY: true, stylePool })
    const diff = log.render(mkFrame(prev, w, viewportH, 10), mkFrame(next, w, viewportH, 8), false, false)
    const written = stdoutOnly(diff)

    expect(diff.some(p => p.type === 'clearTerminal')).toBe(false)
    expect(diff.some(p => p.type === 'clear')).toBe(true)
    expect(written).not.toContain('scrollback-ignored')
    expect(written).toContain('visible-shrunk')
  })
})
