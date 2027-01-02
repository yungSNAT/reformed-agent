// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import sliceAnsi from '../utils/sliceAnsi.js'

import { lruEvict } from './lru.js'
import { stringWidth } from './stringWidth.js'
import type { Styles } from './styles.js'
import { wrapAnsi } from './wrapAnsi.js'

const ELLIPSIS = '…'

// CPU profile (Apr 2026) showed `wrap-ansi` → `string-width` consuming 30% of
// total runtime during fast scroll: every layout pass re-wraps every visible
// line via wrap-ansi, which calls string-width once per grapheme. The output
// is pure of (text, maxWidth, wrapType), so memoize it. LRU-bounded so long
// sessions don't accrete unbounded cache.
const WRAP_CACHE_LIMIT = 4096
const wrapCache = new Map<string, string>()

function memoizedWrap(text: string, maxWidth: number, wrapType: Styles['textWrap']): string {
  // Key folds maxWidth + wrapType into the prefix so the same text re-wrapped
  // at a different width doesn't collide. Width prefix bounded by viewport
  // (~10 distinct widths in a session); wrapType bounded by enum (~6 values).
  const key = `${maxWidth}|${wrapType}|${text}`
  const cached = wrapCache.get(key)

  if (cached !== undefined) {
    // LRU touch
    wrapCache.delete(key)
    wrapCache.set(key, cached)

    return cached
  }

  const result = computeWrap(text, maxWidth, wrapType)

  if (wrapCache.size >= WRAP_CACHE_LIMIT) {
    wrapCache.delete(wrapCache.keys().next().value!)
  }

  wrapCache.set(key, result)

  return result
}

// sliceAnsi may include a boundary-spanning wide char (e.g. CJK at position
// end-1 with width 2 overshoots by 1). Retry with a tighter bound once.
function sliceFit(text: string, start: number, end: number): string {
  const s = sliceAnsi(text, start, end)

  return stringWidth(s) > end - start ? sliceAnsi(text, start, end - 1) : s
}

function truncate(text: string, columns: number, position: 'start' | 'middle' | 'end'): string {
  if (columns < 1) {
    return ''
  }

  if (columns === 1) {
    return ELLIPSIS
  }

  const length = stringWidth(text)

  if (length <= columns) {
    return text
  }

  if (position === 'start') {
    return ELLIPSIS + sliceFit(text, length - columns + 1, length)
  }

  if (position === 'middle') {
    const half = Math.floor(columns / 2)

    return sliceFit(text, 0, half) + ELLIPSIS + sliceFit(text, length - (columns - half) + 1, length)
  }

  return sliceFit(text, 0, columns - 1) + ELLIPSIS
}

function isPlainPrintableAscii(text: string): boolean {
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i)

    if ((code < 0x20 || code >= 0x7f) && code !== 0x0a) {
      return false
    }
  }

  return true
}

function canWrapAscii(text: string, maxWidth: number): boolean {
  return maxWidth >= 1 && Number.isInteger(maxWidth) && isPlainPrintableAscii(text)
}

function wrapAsciiWord(rows: string[], word: string, columns: number): void {
  const current = rows[rows.length - 1]!
  const remaining = columns - current.length
  let pos = 0

  if (remaining > 0) {
    const take = Math.min(remaining, word.length)
    rows[rows.length - 1] = current + word.slice(0, take)
    pos = take
  }

  while (pos < word.length) {
    const end = Math.min(pos + columns, word.length)
    rows.push(word.slice(pos, end))
    pos = end
  }
}

function appendAsciiSpace(rows: string[], columns: number): number {
  let rowLength = rows[rows.length - 1]!.length

  if (rowLength >= columns) {
    rows.push('')
    rowLength = 0
  }

  rows[rows.length - 1] += ' '

  return rowLength + 1
}

function appendOversizedAsciiWord(rows: string[], word: string, rowLength: number, columns: number): void {
  const remaining = columns - rowLength
  const breaksThisLine = 1 + Math.floor((word.length - remaining - 1) / columns)
  const breaksNextLine = Math.floor((word.length - 1) / columns)

  if (breaksNextLine < breaksThisLine) {
    rows.push('')
  }

  wrapAsciiWord(rows, word, columns)
}

function appendAsciiWord(rows: string[], word: string, rowLength: number, columns: number, wordWrap: boolean): void {
  if (word.length > columns) {
    appendOversizedAsciiWord(rows, word, rowLength, columns)

    return
  }

  if (rowLength + word.length > columns && rowLength > 0 && word.length > 0) {
    if (!wordWrap && rowLength < columns) {
      wrapAsciiWord(rows, word, columns)

      return
    }

    rows.push('')
  }

  rows[rows.length - 1] += word
}

function wrapAsciiLine(line: string, columns: number, wordWrap: boolean): string[] {
  if (line.length <= columns) {
    return [line]
  }

  const words = line.split(' ')
  const rows: string[] = ['']

  for (let i = 0; i < words.length; i++) {
    const rowLength = i === 0 ? 0 : appendAsciiSpace(rows, columns)
    appendAsciiWord(rows, words[i]!, rowLength, columns, wordWrap)
  }

  return rows
}

function wrapAsciiText(text: string, maxWidth: number, wordWrap: boolean): string {
  if (!text.includes('\n')) {
    return text.length <= maxWidth ? text : wrapAsciiLine(text, maxWidth, wordWrap).join('\n')
  }

  return text
    .split('\n')
    .map(line => wrapAsciiLine(line, maxWidth, wordWrap).join('\n'))
    .join('\n')
}

function trimSoftWrapBoundaries(text: string, maxWidth: number): string {
  const ascii = canWrapAscii(text, maxWidth)

  return text
    .split('\n')
    .map(line => {
      const pieces = ascii
        ? wrapAsciiLine(line, maxWidth, true)
        : wrapAnsi(line, maxWidth, { trim: false, hard: true }).split('\n')

      if (pieces.length === 1) {
        return pieces[0]!
      }

      for (let index = 0; index < pieces.length - 1; index++) {
        const current = pieces[index]!
        const next = pieces[index + 1]!

        if (/\s$/.test(current)) {
          pieces[index] = current.replace(/\s$/, '')
        } else if (/^\s/.test(next)) {
          pieces[index + 1] = next.replace(/^\s/, '')
        }
      }

      return pieces.join('\n')
    })
    .join('\n')
}

function wrapPlainOrAnsi(text: string, maxWidth: number, wordWrap: boolean): string {
  if (canWrapAscii(text, maxWidth)) {
    return wrapAsciiText(text, maxWidth, wordWrap)
  }

  return wordWrap
    ? wrapAnsi(text, maxWidth, { trim: false, hard: true })
    : wrapAnsi(text, maxWidth, { trim: false, hard: true, wordWrap: false })
}

function computeWrap(text: string, maxWidth: number, wrapType: Styles['textWrap']): string {
  if (wrapType === 'wrap') {
    return wrapPlainOrAnsi(text, maxWidth, true)
  }

  if (wrapType === 'wrap-char') {
    return wrapPlainOrAnsi(text, maxWidth, false)
  }

  if (wrapType === 'wrap-trim') {
    return trimSoftWrapBoundaries(text, maxWidth)
  }

  if (wrapType!.startsWith('truncate')) {
    const position: 'end' | 'middle' | 'start' =
      wrapType === 'truncate-middle' ? 'middle' : wrapType === 'truncate-start' ? 'start' : 'end'

    return truncate(text, maxWidth, position)
  }

  return text
}

export default function wrapText(text: string, maxWidth: number, wrapType: Styles['textWrap']): string {
  // Skip cache for trivial inputs (faster than Map lookup).
  if (!text || maxWidth <= 0) {
    return computeWrap(text, maxWidth, wrapType)
  }

  return memoizedWrap(text, maxWidth, wrapType)
}

export function wrapCacheSize(): number {
  return wrapCache.size
}

export function evictWrapCache(keepRatio = 0): void {
  lruEvict(wrapCache, keepRatio)
}
