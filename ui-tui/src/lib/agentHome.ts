// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { homedir, tmpdir } from 'node:os'
import { join, sep } from 'node:path'

// In order of precedence, as in `hermes_home` (crates/hermes-config/src/paths.rs).
const HOME_VARS = ['HERMES_HOME', 'REFORMED_AGENT_HOME', 'HERMES_AGENT_ULTRA_HOME']

/**
 * The folder the engine keeps this user's data in. A shell can pass `~` and
 * `$VAR` through unexpanded, so both are expanded here, as the engine does.
 */
export function agentHome(env: NodeJS.ProcessEnv = process.env): string {
  const user = env.HOME || env.USERPROFILE || homedir() || tmpdir()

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

  return join(user, '.reformed-agent')
}
