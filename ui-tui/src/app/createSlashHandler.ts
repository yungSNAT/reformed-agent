// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import { gatewayCommandName, parseSlashCommand } from '../domain/slash.js'
import type { SlashExecResponse } from '../gatewayTypes.js'
import { asCommandDispatch, rpcErrorMessage } from '../lib/rpc.js'

import type { SlashHandlerContext } from './interfaces.js'
import { findSlashCommand, localSlashHelp, localSlashNames } from './slash/registry.js'
import type { SlashRunCtx } from './slash/types.js'
import { getUiState } from './uiStore.js'

type CatalogResolution = { kind: 'ambiguous'; matches: string[] } | { kind: 'expand'; target: string }

function resolveCatalogCommand(
  canon: Record<string, string>,
  needle: string,
  viaAlias: boolean
): CatalogResolution | null {
  const exact = Object.entries(canon).find(([alias]) => gatewayCommandName(alias) === needle)?.[1]

  if (exact) {
    return { kind: 'expand', target: exact }
  }

  if (viaAlias) {
    return null
  }

  // The gateway leaves this terminal's commands out of `canon`, so they join the test here.
  const local = localSlashNames.filter(name => `/${name}`.startsWith(needle))

  const matches = [
    ...new Set([
      ...Object.entries(canon)
        .filter(([alias]) => gatewayCommandName(alias).startsWith(needle))
        .map(([, target]) => target),
      ...local.map(name => `/${findSlashCommand(name)!.name}`)
    ])
  ]

  if (matches.length === 1) {
    // A lone terminal alias runs under its own name, which `/new` reads.
    return { kind: 'expand', target: local.length === 1 ? `/${local[0]}` : matches[0]! }
  }

  if (matches.length > 1) {
    return { kind: 'ambiguous', matches }
  }

  return null
}

export function createSlashHandler(ctx: SlashHandlerContext): (cmd: string) => boolean {
  const { gw } = ctx.gateway
  const { catalog } = ctx.local
  const { page, send, sys } = ctx.transcript

  // `viaAlias`: an alias's target runs only as a full name, as it did before the catalogue.
  const handler = (cmd: string, viaAlias = false, seen?: ReadonlySet<string>): boolean => {
    const flight = ++ctx.slashFlightRef.current
    const ui = getUiState()
    const sid = ui.sid
    const parsed = parseSlashCommand(cmd)
    const legacy = parsed.name.replaceAll('_', '-')

    if (legacy === 'reload-mcp' || legacy === 'mcp-reload' || legacy === 'reload-skills') {
      sys(`\`/${legacy}\` is now \`/reload ${legacy === 'reload-skills' ? 'skills' : 'mcp'}\`.`)

      return true
    }

    const argTail = parsed.arg ? ` ${parsed.arg}` : ''

    const stale = () => flight !== ctx.slashFlightRef.current || getUiState().sid !== sid

    const guarded =
      <T>(fn: (r: T) => void) =>
      (r: null | T): void => {
        if (!stale() && r) {
          fn(r)
        }
      }

    const guardedErr = (e: unknown) => {
      if (!stale()) {
        sys(`error: ${rpcErrorMessage(e)}`)
      }
    }

    const runCtx: SlashRunCtx = { ...ctx, flight, guarded, guardedErr, localSlashHelp, localSlashNames, sid, stale, ui }

    const found = findSlashCommand(parsed.name)

    if (found) {
      found.run(parsed.arg, runCtx, cmd)

      return true
    }

    const needle = `/${parsed.name}`

    const expandTo = (target: string, nextViaAlias: boolean): boolean | null => {
      const trimmed = target.trim()

      if (!trimmed.startsWith('/')) {
        return null
      }

      const targetName = parseSlashCommand(trimmed).name

      if (!targetName || `/${targetName}` === needle || seen?.has(`/${targetName}`)) {
        return null
      }

      const nextSeen = new Set(seen)
      nextSeen.add(needle)

      return handler(`${trimmed}${argTail}`, nextViaAlias, nextSeen)
    }

    if (catalog?.canon) {
      const resolved = resolveCatalogCommand(catalog.canon, needle, viaAlias)

      if (resolved?.kind === 'ambiguous') {
        sys(`ambiguous command: ${resolved.matches.slice(0, 6).join(', ')}${resolved.matches.length > 6 ? ', …' : ''}`)

        return true
      }

      if (resolved?.kind === 'expand') {
        const result = expandTo(resolved.target, viaAlias)

        if (result !== null) {
          return result
        }
      }
    }

    gw.request<SlashExecResponse>('slash.exec', { command: cmd.slice(1), session_id: sid })
      .then(r => {
        if (stale()) {
          return
        }

        const body = r?.output || `/${parsed.name}: no output`
        const text = r?.warning ? `warning: ${r.warning}\n${body}` : body
        const long = text.length > 180 || text.split('\n').filter(Boolean).length > 2

        long ? page(text, parsed.name[0]!.toUpperCase() + parsed.name.slice(1)) : sys(text)
      })
      .catch(() => {
        gw.request('command.dispatch', { arg: parsed.arg, name: parsed.name, session_id: sid })
          .then((raw: unknown) => {
            if (stale()) {
              return
            }

            const d = asCommandDispatch(raw)

            if (!d) {
              return sys('error: invalid response: command.dispatch')
            }

            if (d.type === 'exec' || d.type === 'plugin') {
              return sys(d.output || '(no output)')
            }

            if (d.type === 'alias') {
              const target = d.target.trim().replace(/^\/+/, '')

              if (!target) {
                return sys('error: invalid response: command.dispatch')
              }

              const result = expandTo(`/${target}`, true)

              return result === null ? sys(`/${parsed.name}: alias loop`) : result
            }

            if (d.type === 'skill') {
              sys(`⚡ loading skill: ${d.name}`)

              return d.message?.trim() ? send(d.message) : sys(`/${parsed.name}: skill payload missing message`)
            }

            if (d.type === 'send') {
              if (d.notice?.trim()) {
                sys(d.notice)
              }

              return d.message?.trim() ? send(d.message) : sys(`/${parsed.name}: empty message`)
            }
          })
          .catch(guardedErr)
      })

    return true
  }

  return (cmd: string) => handler(cmd)
}
