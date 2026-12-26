// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import { PassThrough } from 'stream'

import { renderSync } from '@hermes/ink'
import React from 'react'
import { describe, expect, it, vi } from 'vitest'

import { turnController } from '../app/turnController.js'
import { useConfigSync, type UseConfigSyncOptions, watchDisplayConfig } from '../app/useConfigSync.js'

import { advertisedGateway } from './advertisedGateway.js'

// Failed reads, file times and reload retries of the display watcher, and the hook around it.
describe('watchDisplayConfig failures', () => {
  it('keeps the last display while the file does not parse and applies it once fixed', async () => {
    vi.useFakeTimers()

    let mtime = 1
    let parses = true

    const gw = { request: vi.fn(async (_method, params) => {
      if (params.key === 'mtime') {
        return { mcp_rev: '', mtime }
      }

      // The gateway's reply to a file it cannot parse, as the client surfaces it.
      if (!parses) {
        throw new Error('config.yaml could not be read')
      }

      return { config: { display: { bell_on_complete: mtime > 1 } } }
    }) } as any

    const fullReads = () => gw.request.mock.calls.filter(([, params]: any) => params.key === 'full').length
    const bell = vi.fn()
    const stop = watchDisplayConfig(gw, 'session', bell)

    try {
      await vi.advanceTimersByTimeAsync(0)
      expect(bell).toHaveBeenLastCalledWith(false)
      bell.mockClear()
      mtime = 2
      parses = false
      await vi.advanceTimersByTimeAsync(10000)
      expect(bell).not.toHaveBeenCalled()
      expect(fullReads()).toBe(4)
      parses = true
      await vi.advanceTimersByTimeAsync(5000)
      expect(bell.mock.calls).toEqual([[true]])
    } finally {
      stop()
      vi.useRealTimers()
    }
  })

  it('ignores a zero file time, which the gateway reports for a missing file', async () => {
    vi.useFakeTimers()

    let mtime = 0
    const full = vi.fn().mockResolvedValue({ config: {} })
    const reload = vi.fn().mockResolvedValue({ status: 'reloaded' })

    const gw = { supports: () => true, request: vi.fn((method, params) => {
      if (method === 'reload.mcp') {
        return reload()
      }

      return params.key === 'mtime' ? { mtime } : full()
    }) } as any

    const stop = watchDisplayConfig(gw, 'session', vi.fn())

    try {
      await vi.advanceTimersByTimeAsync(5000)
      expect(full).toHaveBeenCalledTimes(1)
      mtime = 1
      await vi.advanceTimersByTimeAsync(5000)
      expect(full).toHaveBeenCalledTimes(2)
      mtime = 0
      await vi.advanceTimersByTimeAsync(10000)
      mtime = 1
      await vi.advanceTimersByTimeAsync(5000)
      expect(full).toHaveBeenCalledTimes(2)
      expect(reload).not.toHaveBeenCalled()
    } finally {
      stop()
      vi.useRealTimers()
    }
  })

  it('confirms nothing until the file time can be read', async () => {
    vi.useFakeTimers()

    let stamp = () => Promise.reject(new Error('unavailable'))
    const full = vi.fn().mockResolvedValue({ config: { display: { bell_on_complete: true } } })
    const reload = vi.fn().mockResolvedValue({ status: 'reloaded' })

    const gw = { supports: () => true, request: vi.fn((method, params) => {
      if (method === 'reload.mcp') {
        return reload()
      }

      return params.key === 'mtime' ? stamp() : full()
    }) } as any

    const bell = vi.fn()
    const stop = watchDisplayConfig(gw, 'session', bell)

    try {
      await vi.advanceTimersByTimeAsync(5000)
      expect(full).toHaveBeenCalledTimes(1)
      expect(bell.mock.calls).toEqual([[true]])
      stamp = () => Promise.resolve({ mcp_rev: 'a', mtime: 1 })
      await vi.advanceTimersByTimeAsync(5000)
      expect(full).toHaveBeenCalledTimes(2)
      expect(reload).not.toHaveBeenCalled()
    } finally {
      stop()
      vi.useRealTimers()
    }
  })

  it('does not reload the running revision after its first confirmation failed', async () => {
    vi.useFakeTimers()

    const full = vi.fn()
      .mockResolvedValueOnce({ config: {} })
      .mockRejectedValueOnce(new Error('unavailable'))
      .mockResolvedValue({ config: { display: { bell_on_complete: true } } })

    const reload = vi.fn().mockResolvedValue({ status: 'reloaded' })

    const gw = { supports: () => true, request: vi.fn((method, params) => {
      if (method === 'reload.mcp') {
        return reload()
      }

      return params.key === 'mtime' ? { mcp_rev: 'a', mtime: 1 } : full()
    }) } as any

    const bell = vi.fn()
    const stop = watchDisplayConfig(gw, 'session', bell)

    try {
      await vi.advanceTimersByTimeAsync(0)
      expect(full).toHaveBeenCalledTimes(2)
      await vi.advanceTimersByTimeAsync(10000)
      expect(bell.mock.calls).toEqual([[false], [true]])
      expect(full).toHaveBeenCalledTimes(3)
      expect(reload).not.toHaveBeenCalled()
    } finally {
      stop()
      vi.useRealTimers()
    }
  })

  it('backs off a reload the gateway keeps refusing and tries a new revision at once', async () => {
    vi.useFakeTimers()

    let revision = 'a'
    const reload = vi.fn().mockResolvedValue({ status: 'refused' })

    const gw = { supports: () => true, request: vi.fn((method, params) => {
      if (method === 'reload.mcp') {
        return reload()
      }

      return params.key === 'mtime' ? { mcp_rev: revision, mtime: 1 } : { config: {} }
    }) } as any

    const stop = watchDisplayConfig(gw, 'session', vi.fn())

    try {
      await vi.advanceTimersByTimeAsync(0)
      revision = 'b'
      await vi.advanceTimersByTimeAsync(5000)
      expect(reload).toHaveBeenCalledTimes(1)
      // Retries after 5, 10 and 20 seconds; the next is 40 seconds away.
      await vi.advanceTimersByTimeAsync(60000)
      expect(reload).toHaveBeenCalledTimes(4)
      revision = 'c'
      await vi.advanceTimersByTimeAsync(5000)
      expect(reload).toHaveBeenCalledTimes(5)
      // The wait doubles to 5 minutes and stays there: 6 retries in the first 315 seconds,
      // then one every 5 minutes, 16 in the hour.
      reload.mockClear()
      await vi.advanceTimersByTimeAsync(60 * 60_000)
      expect(reload).toHaveBeenCalledTimes(16)
    } finally {
      stop()
      vi.useRealTimers()
    }
  })

  it.each([undefined, 'refused', 'reloaded'])('reports only confirmed refreshes without revisions (%s)', async status => {
    vi.useFakeTimers()

    let mtime = 1
    const activity = vi.spyOn(turnController, 'pushActivity').mockImplementation(() => {})
    const reload = vi.fn().mockResolvedValue({ status })

    const gw = { supports: () => true, request: vi.fn((method, params) => {
      if (method === 'reload.mcp') {
        return reload()
      }

      return params.key === 'mtime' ? { mtime } : { config: {} }
    }) } as any

    const stop = watchDisplayConfig(gw, 'session', vi.fn())

    try {
      await vi.advanceTimersByTimeAsync(0)
      mtime = 2
      await vi.advanceTimersByTimeAsync(30000)
      expect(reload).toHaveBeenCalledTimes(1)

      if (status === 'reloaded') {
        expect(activity).toHaveBeenCalledExactlyOnceWith('MCP tools refreshed after config change')
      } else {
        expect(activity).not.toHaveBeenCalled()
      }
    } finally {
      activity.mockRestore()
      stop()
      vi.useRealTimers()
    }
  })
})

describe('reload.mcp support', () => {
  it.each([
    { calls: 2, methods: ['config.get', 'reload.mcp'], name: 'present' },
    { calls: 2, methods: undefined, name: 'not advertised' },
    { calls: 0, methods: ['config.get'], name: 'absent' }
  ])('follows a config change when the method is $name', async ({ calls, methods }) => {
    vi.useFakeTimers()

    let revision = 'a'
    const activity = vi.spyOn(turnController, 'pushActivity').mockImplementation(() => {})

    const { gw, sent } = advertisedGateway(methods, async (method, params) => {
      if (method === 'reload.mcp') {
        return { status: 'reloaded' }
      }

      return params.key === 'mtime' ? { mcp_rev: revision, mtime: 1 } : { config: {} }
    })

    const servers = {}
    const reloads = () => sent.mock.calls.filter(([method]) => method === 'reload.mcp').length
    let stop = watchDisplayConfig(gw, 'first', vi.fn(), undefined, servers)

    const notice = calls
      ? ['MCP tools refreshed after config change']
      : [
          'Display settings reloaded. MCP tools were not: this gateway cannot refresh them.',
          'warn'
        ]

    try {
      await vi.advanceTimersByTimeAsync(0)
      expect(activity).not.toHaveBeenCalled()
      revision = 'b'
      await vi.advanceTimersByTimeAsync(10 * 60_000)
      expect(activity.mock.calls).toEqual([notice])

      // Another session on the same gateway does not repeat the notice.
      stop()
      stop = watchDisplayConfig(gw, 'second', vi.fn(), undefined, servers)
      await vi.advanceTimersByTimeAsync(5000)
      expect(activity).toHaveBeenCalledTimes(1)

      revision = 'c'
      await vi.advanceTimersByTimeAsync(5000)
      expect(activity.mock.calls).toEqual([notice, notice])
      expect(reloads()).toBe(calls)
    } finally {
      stop()
      activity.mockRestore()
      vi.useRealTimers()
    }
  })
})

const Harness = (props: UseConfigSyncOptions) => {
  useConfigSync(props)

  return null
}

const quietStreams = () => {
  const stdout = new PassThrough()
  const stdin = new PassThrough()
  const stderr = new PassThrough()

  Object.assign(stdout, { columns: 80, isTTY: false, rows: 20 })
  Object.assign(stdin, { isTTY: false })
  Object.assign(stderr, { isTTY: false })
  stdout.on('data', () => {})

  return {
    patchConsole: false,
    stderr: stderr as unknown as NodeJS.WriteStream,
    stdin: stdin as unknown as NodeJS.ReadStream,
    stdout: stdout as unknown as NodeJS.WriteStream
  }
}

it.each(['reloaded', 'refused'])('shares an in-flight reload across sessions when it is %s', async status => {
  vi.useFakeTimers()

  const servers = { applied: 'a' }
  const activity = vi.spyOn(turnController, 'pushActivity').mockImplementation(() => {})
  let finish!: (reply: { status: string }) => void
  const pending = new Promise(done => { finish = done })
  const reload = vi.fn().mockReturnValueOnce(pending).mockResolvedValue({ status: 'reloaded' })

  const gw = { supports: () => true, request: vi.fn((method, params) => {
    if (method === 'reload.mcp') {
      return reload(params)
    }

    return params.key === 'mtime' ? { mcp_rev: 'b', mtime: 1 } : { config: {} }
  }) } as any

  let stop = watchDisplayConfig(gw, 'first', vi.fn(), undefined, servers)

  try {
    await vi.advanceTimersByTimeAsync(0)
    expect(reload).toHaveBeenCalledTimes(1)
    stop()
    stop = watchDisplayConfig(gw, 'second', vi.fn(), undefined, servers)
    await vi.advanceTimersByTimeAsync(0)
    expect(reload).toHaveBeenCalledTimes(1)
    finish({ status })
    await vi.advanceTimersByTimeAsync(5000)
    expect(servers.applied).toBe('b')
    expect(reload).toHaveBeenCalledTimes(status === 'reloaded' ? 1 : 2)
    expect(activity).toHaveBeenCalledTimes(status === 'reloaded' ? 0 : 1)
  } finally {
    stop()
    activity.mockRestore()
    vi.useRealTimers()
  }
})

describe('useConfigSync', () => {
  it('waits for a session and reloads a change still pending when the session changes', async () => {
    vi.useFakeTimers()

    let revision = 'a'
    const reload = vi.fn().mockResolvedValueOnce({ status: 'refused' }).mockResolvedValue({ status: 'reloaded' })

    const gw = { supports: () => true, request: vi.fn((method, params) => {
      if (method === 'reload.mcp') {
        return reload(params)
      }

      return params.key === 'mtime' ? { mcp_rev: revision, mtime: 1 } : { config: {} }
    }) } as any

    const props = { gw, setBellOnComplete: vi.fn(), setVoiceEnabled: vi.fn(), sid: null as null | string }
    const activity = vi.spyOn(turnController, 'pushActivity').mockImplementation(() => {})
    const instance = renderSync(React.createElement(Harness, props), quietStreams())

    try {
      await vi.advanceTimersByTimeAsync(5000)
      expect(gw.request).not.toHaveBeenCalled()

      instance.rerender(React.createElement(Harness, { ...props, sid: 'first' }))
      await vi.advanceTimersByTimeAsync(0)
      expect(props.setVoiceEnabled).toHaveBeenCalledWith(process.env.HERMES_VOICE === '1')
      revision = 'b'
      await vi.advanceTimersByTimeAsync(5000)
      expect(reload).toHaveBeenCalledTimes(1)

      instance.rerender(React.createElement(Harness, { ...props, setBellOnComplete: vi.fn(), sid: 'first' }))
      await vi.advanceTimersByTimeAsync(0)
      expect(reload).toHaveBeenCalledTimes(1)

      instance.rerender(React.createElement(Harness, { ...props, sid: 'second' }))
      await vi.advanceTimersByTimeAsync(0)
      expect(reload).toHaveBeenCalledTimes(2)
      expect(reload).toHaveBeenLastCalledWith(expect.objectContaining({ session_id: 'second' }))
      expect(activity).toHaveBeenCalledTimes(1)

      // A different gateway already runs its own initial revision.
      revision = 'c'
      instance.rerender(React.createElement(Harness, { ...props, gw: { ...gw }, sid: 'second' }))
      await vi.advanceTimersByTimeAsync(5000)
      expect(reload).toHaveBeenCalledTimes(2)

      instance.unmount()
      const calls = gw.request.mock.calls.length
      await vi.advanceTimersByTimeAsync(10000)
      expect(gw.request).toHaveBeenCalledTimes(calls)
    } finally {
      instance.unmount()
      instance.cleanup()
      activity.mockRestore()
      vi.useRealTimers()
    }
  })
})
