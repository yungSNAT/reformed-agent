// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import { vi } from 'vitest'

import { GatewayClient } from '../gatewayClient.js'

/** A real client told `methods` by `gateway.ready`, with `reply` in place of the socket. */
export const advertisedGateway = (
  methods: string[] | undefined,
  reply: (method: string, params: Record<string, unknown>) => Promise<unknown>
) => {
  const gw = new GatewayClient()
  const sent = vi.fn(reply)

  Object.assign(gw, { attachUrl: process.env.HERMES_TUI_GATEWAY_URL?.trim() || null, requestOverWebSocket: sent })
  ;(gw as any).publish({ payload: { supported_methods: methods }, type: 'gateway.ready' })

  return { gw, sent }
}
