// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { lstatSync } from 'node:fs'
import { join, sep } from 'node:path'

// The variables in order of precedence, and what makes a home hold data. Both are as in
// `select_home_at_start` (crates/hermes-config/src/paths.rs).
const HOME_VARS = ['HERMES_HOME', 'REFORMED_AGENT_HOME', 'HERMES_AGENT_ULTRA_HOME']
const DATA_MARKERS = ['config.yaml', 'cli-config.yaml', 'gateway.json', 'state.db', 'auth.json', '.env', 'profiles']

const holdsData = (home: string) =>
  DATA_MARKERS.some(marker => {
    try {
      return Boolean(lstatSync(join(home, marker), { throwIfNoEntry: false }))
    } catch {
      return true // It is there, but this user may not look at it.
    }
  })

/**
 * The folder the engine keeps this user's data in. A shell can pass `~` and
 * `$VAR` through unexpanded, so both are expanded here, as the engine does. An
 * earlier home that holds data is kept until the new one does.
 */
export function agentHome(env: NodeJS.ProcessEnv = process.env): string {
  const user = env.HOME || env.USERPROFILE || '.'

  for (const name of HOME_VARS) {
    const path = (env[name] ?? '')
      .trim()
      .replace(/\$(?:\{([^}]*)\}|(\w+))/g, (ref, braced?: string, bare?: string) => env[braced ?? bare ?? ''] ?? ref)

    if (path === '~' || path.startsWith('~/') || path.startsWith(`~${sep}`)) {
      return join(user, path.slice(1))
    }

    if (path) {
      return path
    }
  }

  const own = join(user, '.reformed-agent')
  const earlier = join(user, '.hermes-agent-ultra')

  return !holdsData(own) && holdsData(earlier) ? earlier : own
}
