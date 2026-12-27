// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Readable } from 'node:stream'
import type * as V8 from 'node:v8'

import { afterEach, describe, expect, it, vi } from 'vitest'

import { agentHome } from '../lib/agentHome.js'
import { performHeapDump } from '../lib/memory.js'

vi.mock('node:v8', async importOriginal => ({
  ...(await importOriginal<typeof V8>()),
  getHeapSnapshot: () => Readable.from(['snapshot'])
}))

const HOME = join(tmpdir(), 'someone')

describe('agentHome', () => {
  it.each([
    ['nothing set', {}, join(HOME, '.reformed-agent')],
    ['blank variables', { HERMES_HOME: ' ', REFORMED_AGENT_HOME: '' }, join(HOME, '.reformed-agent')],
    ['HERMES_HOME first', { HERMES_AGENT_ULTRA_HOME: '/c', HERMES_HOME: '/a', REFORMED_AGENT_HOME: '/b' }, '/a'],
    ['REFORMED_AGENT_HOME next', { HERMES_AGENT_ULTRA_HOME: '/c', REFORMED_AGENT_HOME: ' /b ' }, '/b'],
    ['HERMES_AGENT_ULTRA_HOME last', { HERMES_AGENT_ULTRA_HOME: '/c' }, '/c'],
    ['a literal ~', { HERMES_HOME: '~' }, HOME],
    ['a literal ~/', { HERMES_HOME: '~/work' }, join(HOME, 'work')],
    ['another user', { HERMES_HOME: '~sam/work' }, '~sam/work'],
    ['literal variables', { HERMES_HOME: '$BASE/${NAME}/$MISSING', BASE: '/base', NAME: 'n' }, '/base/n/$MISSING']
  ])('resolves %s', (_name, env, expected) => {
    expect(agentHome({ HOME, ...env })).toBe(expected)
  })

  it('uses USERPROFILE when HOME is empty', () => {
    expect(agentHome({ HOME: '', USERPROFILE: HOME })).toBe(join(HOME, '.reformed-agent'))
  })

  it('uses the working folder when neither is set, as the engine does', () => {
    expect(agentHome({})).toBe('.reformed-agent')
  })
})

describe('files in the home folder', () => {
  let home = ''

  afterEach(() => {
    vi.unstubAllEnvs()
    rmSync(home, { force: true, recursive: true })
  })

  it('keeps an earlier home until the new one holds data', () => {
    home = mkdtempSync(join(tmpdir(), 'tui-home-'))
    const [own, earlier] = [join(home, '.reformed-agent'), join(home, '.hermes-agent-ultra')]

    mkdirSync(own)
    mkdirSync(join(earlier, 'profiles'), { recursive: true })
    writeFileSync(join(own, '.hermes_history'), '')
    expect(agentHome({ HOME: home })).toBe(earlier)
    expect(agentHome({ HERMES_HOME: '/a', HOME: home })).toBe('/a')

    writeFileSync(join(own, 'config.yaml'), '')
    expect(agentHome({ HOME: home })).toBe(own)
  })

  it('puts heap dumps there unless a folder is named', async () => {
    home = mkdtempSync(join(tmpdir(), 'tui-heap-'))
    vi.stubEnv('HERMES_HOME', home)
    vi.stubEnv('HERMES_HEAPDUMP_DIR', undefined)
    expect((await performHeapDump()).success).toBe(true)
    expect(readdirSync(join(home, 'heapdumps'))).toHaveLength(2)

    vi.stubEnv('HERMES_HEAPDUMP_DIR', join(home, 'named'))
    await performHeapDump()
    expect(readdirSync(join(home, 'named'))).toHaveLength(2)
  })

  it("keeps input history in the agent's own folder, not another agent's", async () => {
    home = mkdtempSync(join(tmpdir(), 'tui-history-'))
    vi.stubEnv('HOME', home)
    vi.stubEnv('HERMES_HOME', undefined)
    vi.stubEnv('REFORMED_AGENT_HOME', undefined)
    vi.stubEnv('HERMES_AGENT_ULTRA_HOME', undefined)
    vi.resetModules()

    const history = await import('../lib/history.js')

    history.append('first prompt')

    expect(readFileSync(join(home, '.reformed-agent', '.hermes_history'), 'utf8')).toContain('+first prompt')
    expect(existsSync(join(home, '.hermes'))).toBe(false)
  })
})
