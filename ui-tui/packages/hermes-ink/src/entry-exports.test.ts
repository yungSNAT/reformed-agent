// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { execFileSync } from 'node:child_process'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

import { describe, expect, it } from 'vitest'

import * as sourceExports from './entry-exports.js'

const pkgRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
const indexUrl = pathToFileURL(path.join(pkgRoot, 'index.js')).href
const textInputUrl = pathToFileURL(path.join(pkgRoot, 'text-input.js')).href

const EXPECTED_ROOT_EXPORTS = [
  'AlternateScreen',
  'Ansi',
  'Box',
  'Link',
  'Newline',
  'NoSelect',
  'RawAnsi',
  'ScrollBox',
  'Spacer',
  'Text',
  'createRoot',
  'detectLightMode',
  'evictInkCaches',
  'forceRedraw',
  'highlightInk',
  'isXtermJs',
  'measureElement',
  'parseHex',
  'relativeLuminance',
  'render',
  'renderSync',
  'scrollFastPathStats',
  'stringWidth',
  'useApp',
  'useDeclaredCursor',
  'useExternalProcess',
  'useHasSelection',
  'useInput',
  'useSelection',
  'useStderr',
  'useStdin',
  'useStdout',
  'useTabStatus',
  'useTerminalFocus',
  'useTerminalTitle',
  'useTerminalViewport',
  'withInkSuspended'
] as const

const runNodeModule = (script: string, extraEnv?: Record<string, string>): string =>
  execFileSync(process.execPath, ['--input-type=module', '-e', script], {
    cwd: path.resolve(pkgRoot, '../..'),
    encoding: 'utf8',
    env: { ...process.env, NODE_ENV: 'production', ...extraEnv }
  }).trim()

describe('@hermes/ink entry exports and bundled runtime', () => {
  it('omits dead ink-text-input re-exports from source entry while keeping all core exports', () => {
    const keys = Object.keys(sourceExports)

    expect(keys).not.toContain('TextInput')
    expect(keys).not.toContain('UncontrolledTextInput')

    for (const name of EXPECTED_ROOT_EXPORTS) {
      expect(sourceExports).toHaveProperty(name)
    }
  })

  it('loads built dist bundle in a fresh Node process with a shared React instance and working bundled deps', () => {
    const script = [
      "import React from 'react'",
      "import { PassThrough } from 'node:stream'",
      `const ink = await import(${JSON.stringify(indexUrl)})`,
      'const keys = Object.keys(ink).sort()',
      'const stdout = new PassThrough()',
      'const stdin = new PassThrough()',
      'stdout.columns = 60',
      'stdout.rows = 10',
      'stdout.isTTY = true',
      'stdin.isTTY = true',
      'stdin.setRawMode = () => stdin',
      'stdin.ref = () => stdin',
      'stdin.unref = () => stdin',
      'let output = ""',
      'stdout.on("data", chunk => { output += chunk.toString("utf8") })',
      'function Probe() {',
      '  const [label] = React.useState("bundle-ok")',
      '  ink.useInput(() => {})',
      '  return React.createElement(ink.Box, null,',
      '    React.createElement(ink.Text, { color: "#ff8800", bold: true }, label),',
      '    React.createElement(ink.Link, { url: "https://example.com" }, "link")',
      '  )',
      '}',
      'const instance = ink.renderSync(React.createElement(Probe), { stdin, stdout, exitOnCtrlC: false, patchConsole: false })',
      'instance.unmount()',
      'const width = ink.stringWidth("A\\u4e2d")',
      'const hasAnsiColor = output.includes("\\u001b[")',
      'console.log("\\nRESULT:" + JSON.stringify({ keys, width, hasAnsiColor, hasLabel: output.includes("bundle-ok"), hasLink: output.includes("link") }))'
    ].join('\n')

    const raw = runNodeModule(script, { FORCE_COLOR: '3' })
    const resultLine = raw.split('\n').find(line => line.startsWith('RESULT:')) ?? ''

    const parsed = JSON.parse(resultLine.slice('RESULT:'.length)) as {
      keys: string[]
      width: number
      hasAnsiColor: boolean
      hasLabel: boolean
      hasLink: boolean
    }

    expect(parsed.keys).not.toContain('TextInput')
    expect(parsed.keys).not.toContain('UncontrolledTextInput')

    for (const name of EXPECTED_ROOT_EXPORTS) {
      expect(parsed.keys).toContain(name)
    }

    expect(parsed.width).toBe(3)
    expect(parsed.hasAnsiColor).toBe(true)
    expect(parsed.hasLabel).toBe(true)
    expect(parsed.hasLink).toBe(true)
  })

  it('keeps the @hermes/ink/text-input subpath export intact in a fresh Node process', () => {
    const script = [
      `const mod = await import(${JSON.stringify(textInputUrl)})`,
      'console.log(JSON.stringify({ def: typeof mod.default, uncontrolled: typeof mod.UncontrolledTextInput }))'
    ].join('\n')

    const parsed = JSON.parse(runNodeModule(script)) as { def: string; uncontrolled: string }
    expect(parsed.def).toBe('function')
    expect(parsed.uncontrolled).toBe('function')
  })
})
