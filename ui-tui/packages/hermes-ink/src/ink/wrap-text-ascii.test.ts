// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { describe, expect, it } from 'vitest'

import wrapText, { evictWrapCache } from './wrap-text.js'
import { wrapAnsi } from './wrapAnsi.js'

function refWrapTrim(text: string, maxWidth: number): string {
  return text
    .split('\n')
    .map(line => {
      const pieces = wrapAnsi(line, maxWidth, { trim: false, hard: true }).split('\n')

      if (pieces.length === 1) {
        return pieces[0]!
      }

      for (let i = 0; i < pieces.length - 1; i++) {
        const current = pieces[i]!
        const next = pieces[i + 1]!

        if (/\s$/.test(current)) {
          pieces[i] = current.replace(/\s$/, '')
        } else if (/^\s/.test(next)) {
          pieces[i + 1] = next.replace(/^\s/, '')
        }
      }

      return pieces.join('\n')
    })
    .join('\n')
}

function refWrap(text: string, maxWidth: number, mode: 'wrap' | 'wrap-char' | 'wrap-trim'): string {
  if (mode === 'wrap') {
    return wrapAnsi(text, maxWidth, { trim: false, hard: true })
  }

  if (mode === 'wrap-char') {
    return wrapAnsi(text, maxWidth, { trim: false, hard: true, wordWrap: false })
  }

  return refWrapTrim(text, maxWidth)
}

function nextRand(state: { seed: number }): number {
  state.seed = (state.seed * 1664525 + 1013904223) >>> 0

  return state.seed
}

function generateAsciiSample(state: { seed: number }): string {
  const alphabet = 'abcde   \n1234567890-_'
  const len = 1 + (nextRand(state) % 45)
  let out = ''

  for (let i = 0; i < len; i++) {
    out += alphabet[nextRand(state) % alphabet.length]!
  }

  return out
}

describe('wrapText ASCII fast path and fallbacks', () => {
  it('matches wrapAnsi bit-for-bit on tricky ASCII word/space/hard-break boundaries', () => {
    const cases = [
      '',
      'short',
      'exact',
      '   leading spaces and words',
      'trailing spaces   ',
      'a   b    c   d',
      'ab 123456789012345',
      'abcdef 123456789012345',
      'abcde 123456789012345',
      'abc defgh',
      'abc defghij',
      '12345 1234567890',
      '     ',
      'line one\n\nline three with superlongtoken1234567890 end',
      'export async function run(x: number): Promise<boolean> { return x > 0; }'
    ]

    const modes: Array<'wrap' | 'wrap-char' | 'wrap-trim'> = ['wrap', 'wrap-char', 'wrap-trim']

    for (const text of cases) {
      for (const width of [1, 3, 5, 8, 10, 20]) {
        for (const mode of modes) {
          expect(wrapText(text, width, mode)).toBe(refWrap(text, width, mode))
        }
      }
    }
  })

  it('matches wrapAnsi across 400 deterministic pseudo-random ASCII strings', () => {
    evictWrapCache(0)
    const rng = { seed: 0x12345678 }
    const modes: Array<'wrap' | 'wrap-char' | 'wrap-trim'> = ['wrap', 'wrap-char', 'wrap-trim']

    for (let i = 0; i < 400; i++) {
      const sample = generateAsciiSample(rng)
      const width = 1 + (nextRand(rng) % 14)

      for (const mode of modes) {
        expect(wrapText(sample, width, mode)).toBe(refWrap(sample, width, mode))
      }
    }
  })

  it('falls back cleanly for CRLF, tabs, ANSI, DEL, CJK, emoji, and non-positive or fractional widths', () => {
    const fallbacks = [
      'hello\r\nworld wrapping here',
      'tab\tseparated words here',
      '\x1b[31mcolored text wrapping\x1b[0m',
      'del\x7fchar here',
      '你好世界这是一段中文测试文本',
      '🔥🚀🎉✨ emoji wrapping test'
    ]

    for (const text of fallbacks) {
      expect(wrapText(text, 8, 'wrap')).toBe(refWrap(text, 8, 'wrap'))
      expect(wrapText(text, 8, 'wrap-char')).toBe(refWrap(text, 8, 'wrap-char'))
      expect(wrapText(text, 8, 'wrap-trim')).toBe(refWrap(text, 8, 'wrap-trim'))
    }

    // Bad widths must never infinite-loop and must match wrapAnsi fallback
    expect(wrapText('hello world', 0, 'wrap')).toBe(refWrap('hello world', 0, 'wrap'))
    expect(wrapText('hello world', -4, 'wrap-char')).toBe(refWrap('hello world', -4, 'wrap-char'))
    expect(wrapText('hello world', 4.5, 'wrap')).toBe(refWrap('hello world', 4.5, 'wrap'))
  })
})
