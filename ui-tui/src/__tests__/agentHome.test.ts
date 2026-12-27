// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { afterEach, describe, expect, it, vi } from 'vitest'

import { agentHome } from '../lib/agentHome.js'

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
})

describe('input history', () => {
  let home = ''

  afterEach(() => {
    vi.unstubAllEnvs()
    rmSync(home, { force: true, recursive: true })
  })

  it("is kept in the agent's own folder, not another agent's", async () => {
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
