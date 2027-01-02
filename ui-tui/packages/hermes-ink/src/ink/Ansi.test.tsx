// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import React from 'react'
import { describe, expect, it } from 'vitest'

import { Ansi, parseToSpans } from './Ansi.js'
import { renderToScreen } from './render-to-screen.js'
import { cellAt } from './screen.js'
import { type NamedColor, Parser, type Color as TermioColor, type TextStyle } from './termio.js'

const NAMED_COLORS: Record<NamedColor, string> = {
  black: 'ansi:black',
  red: 'ansi:red',
  green: 'ansi:green',
  yellow: 'ansi:yellow',
  blue: 'ansi:blue',
  magenta: 'ansi:magenta',
  cyan: 'ansi:cyan',
  white: 'ansi:white',
  brightBlack: 'ansi:blackBright',
  brightRed: 'ansi:redBright',
  brightGreen: 'ansi:greenBright',
  brightYellow: 'ansi:yellowBright',
  brightBlue: 'ansi:blueBright',
  brightMagenta: 'ansi:magentaBright',
  brightCyan: 'ansi:cyanBright',
  brightWhite: 'ansi:whiteBright'
}

function refColor(color: TermioColor): string | undefined {
  if (color.type === 'named') {
    return NAMED_COLORS[color.name]
  }

  if (color.type === 'indexed') {
    return `ansi256(${color.index})`
  }

  if (color.type === 'rgb') {
    return `rgb(${color.r},${color.g},${color.b})`
  }

  return undefined
}

const BOOL_STYLE_KEYS = ['bold', 'dim', 'italic', 'strikethrough', 'inverse'] as const

function refProps(style: TextStyle, hyperlink?: string): Record<string, unknown> {
  const props: Record<string, unknown> = {}

  for (const key of BOOL_STYLE_KEYS) {
    if (style[key]) {
      props[key] = true
    }
  }

  if (style.underline !== 'none') {
    props['underline'] = true
  }

  const fg = refColor(style.fg)

  if (fg) {
    props['color'] = fg
  }

  const bg = refColor(style.bg)

  if (bg) {
    props['backgroundColor'] = bg
  }

  if (hyperlink) {
    props['hyperlink'] = hyperlink
  }

  return props
}

function refParseToSpans(input: string): Array<{ text: string; props: Record<string, unknown> }> {
  const actions = new Parser().feed(input)
  const spans: Array<{ text: string; props: Record<string, unknown> }> = []
  let link: string | undefined

  for (const action of actions) {
    if (action.type === 'link') {
      link = action.action.type === 'start' ? action.action.url : undefined

      continue
    }

    if (action.type !== 'text') {
      continue
    }

    const text = action.graphemes.map(g => g.value).join('')

    if (!text) {
      continue
    }

    const props = refProps(action.style, link)
    const prev = spans[spans.length - 1]

    if (prev && JSON.stringify(prev.props) === JSON.stringify(props)) {
      prev.text += text
    } else {
      spans.push({ text, props })
    }
  }

  return spans
}

describe('Ansi parseToSpans parity and edge cases', () => {
  it('matches Termio Parser across SGR colors, attributes, resets, and span merging', () => {
    const samples = [
      '',
      'plain ascii text',
      '\x1b[31mred\x1b[0m normal \x1b[1;3;4;7;9;92;44mstyled\x1b[m reset',
      '\x1b[38;5;196;48;2;10;20;30m256+rgb\x1b[22m\x1b[2mdim\x1b[0m',
      '\x1b[32ma\x1b[32mb\x1b[2Jc\x1b[0m',
      'hello \x07 world \x07',
      '\x07\x07',
      '\x1b[36m👨‍👩‍👧‍👦 日本語 한국어\x1b[0m'
    ]

    for (const sample of samples) {
      expect(parseToSpans(sample)).toEqual(refParseToSpans(sample))
    }
  })

  it('handles OSC-8 hyperlinks with BEL and ST terminators plus non-link OSC sequences', () => {
    const belLink = '\x1b]8;;https://example.com/bel\x07click\x1b]8;;\x07 after'
    const stLink = '\x1b[34m\x1b]8;;https://example.com/st\x1b\\blue link\x1b]8;;\x1b\\\x1b[0m'
    const nonLinkOsc = '\x1b]0;Window Title\x07visible\x1b]133;A\x1b\\text'

    expect(parseToSpans(belLink)).toEqual(refParseToSpans(belLink))
    expect(parseToSpans(stLink)).toEqual(refParseToSpans(stLink))
    expect(parseToSpans(nonLinkOsc)).toEqual(refParseToSpans(nonLinkOsc))

    expect(parseToSpans(belLink)[0]).toEqual({
      text: 'click',
      props: { hyperlink: 'https://example.com/bel' }
    })
    expect(parseToSpans(stLink)[0]).toEqual({
      text: 'blue link',
      props: { color: 'ansi:blue', hyperlink: 'https://example.com/st' }
    })
  })

  it('ignores private CSI-m, short ESC sequences, and malformed/truncated escapes safely', () => {
    const edgeCases = [
      '\x1b[?31mnot-red\x1b[>4;2mstill-plain\x1b[=1mplain',
      '\x1b7saved\x1b8restored\x1bcreset-esc',
      '\x1b[38;5mmalformed\x1b[999munknown\x1b[',
      '\x1b[31mred\x1b[2K\x1b[Hcontinued\x1b[0m'
    ]

    for (const sample of edgeCases) {
      expect(parseToSpans(sample)).toEqual(refParseToSpans(sample))
    }
  })

  it('renders styled ANSI and OSC-8 hyperlink content through the Ansi component', () => {
    const { screen } = renderToScreen(
      <Ansi>{'\x1b[32mOK\x1b[0m \x1b]8;;https://example.com\x07docs\x1b]8;;\x07'}</Ansi>,
      40
    )

    const row = Array.from({ length: 7 }, (_, x) => cellAt(screen, x, 0)?.char).join('')
    expect(row).toBe('OK docs')

    const dimmed = renderToScreen(<Ansi dimColor>{'\x1b[31mwarn\x1b[0m'}</Ansi>, 40)
    const dimRow = Array.from({ length: 4 }, (_, x) => cellAt(dimmed.screen, x, 0)?.char).join('')
    expect(dimRow).toBe('warn')
  })
})
