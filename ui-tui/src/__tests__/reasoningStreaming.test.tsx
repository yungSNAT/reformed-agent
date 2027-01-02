// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { PassThrough } from 'stream'

import { renderSync } from '@hermes/ink'
import React from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { createGatewayEventHandler } from '../app/createGatewayEventHandler.js'
import { resetOverlayState } from '../app/overlayStore.js'
import { turnController } from '../app/turnController.js'
import { $turnState, getTurnState, resetTurnState } from '../app/turnStore.js'
import { patchUiState, resetUiState } from '../app/uiStore.js'
import { resetThinkingPreviewCache, resolveThinkingFull, Thinking, ToolTrail } from '../components/thinking.js'
import { REASONING_PULSE_MS, STREAM_BATCH_MS } from '../config/timing.js'
import * as textLib from '../lib/text.js'
import { DEFAULT_THEME } from '../theme.js'
import type { Msg } from '../types.js'

const BEL = String.fromCharCode(7)
const ESC = String.fromCharCode(27)
const CSI_RE = new RegExp(`${ESC}\\[[0-?]*[ -/]*[@-~]`, 'g')
const OSC_RE = new RegExp(`${ESC}\\][\\s\\S]*?(?:${BEL}|${ESC}\\\\)`, 'g')

const renderPlain = (node: React.ReactNode) => {
  const stdout = new PassThrough()
  const stdin = new PassThrough()
  const stderr = new PassThrough()
  let output = ''

  Object.assign(stdout, { columns: 100, isTTY: false, rows: 24 })
  Object.assign(stdin, { isTTY: false })
  Object.assign(stderr, { isTTY: false })
  stdout.on('data', chunk => {
    output += chunk.toString()
  })

  const instance = renderSync(node, {
    patchConsole: false,
    stderr: stderr as NodeJS.WriteStream,
    stdin: stdin as NodeJS.ReadStream,
    stdout: stdout as NodeJS.WriteStream
  })

  instance.unmount()
  instance.cleanup()

  return output
    .replace(OSC_RE, '')
    .split('\n')
    .map(line => textLib.stripAnsi(line).replace(CSI_RE, '').trimEnd())
    .join('\n')
}

const buildCtx = (appended: Msg[]) =>
  ({
    composer: {
      dequeue: () => undefined,
      queueEditRef: { current: null },
      sendQueued: vi.fn(),
      setInput: vi.fn()
    },
    gateway: {
      gw: { request: vi.fn(async () => ({ status: 'interrupted' })) },
      rpc: vi.fn(async () => null)
    },
    session: {
      STARTUP_RESUME_ID: '',
      colsRef: { current: 80 },
      newSession: vi.fn(),
      resetSession: vi.fn(),
      resumeById: vi.fn(),
      setCatalog: vi.fn()
    },
    submission: {
      submitRef: { current: vi.fn() }
    },
    system: {
      bellOnComplete: false,
      sys: vi.fn()
    },
    transcript: {
      appendMessage: (msg: Msg) => appended.push(msg),
      panel: (title: string, sections: any[]) =>
        appended.push({ kind: 'panel', panelData: { sections, title }, role: 'system', text: '' }),
      setHistoryItems: vi.fn()
    },
    voice: {
      setProcessing: vi.fn(),
      setRecording: vi.fn(),
      setVoiceEnabled: vi.fn()
    }
  }) as any

describe('reasoning streaming pipeline (throttling, capping, flushes, cleanup)', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    resetOverlayState()
    resetUiState()
    resetTurnState()
    resetThinkingPreviewCache()
    turnController.fullReset()
    patchUiState({ showReasoning: true, streaming: true })
  })

  afterEach(() => {
    turnController.fullReset()
    vi.runAllTimers()
    vi.useRealTimers()
    vi.restoreAllMocks()
  })

  it('coalesces 2,000 rapid reasoning deltas into one batched store update per frame', () => {
    const notifications = vi.fn()
    const unsub = $turnState.listen(notifications)

    try {
      for (let i = 0; i < 2000; i++) {
        turnController.recordReasoningDelta(`step ${i} `)
      }

      // Immediately after the burst: only the initial pulse patch ran;
      // streamSegments and reasoning wait for the 16ms batch timer.
      expect(notifications).toHaveBeenCalledTimes(1)
      expect(getTurnState().reasoningActive).toBe(true)
      expect(getTurnState().reasoningStreaming).toBe(true)
      expect(getTurnState().streamSegments).toEqual([])

      vi.advanceTimersByTime(STREAM_BATCH_MS)

      // Exactly 1 batched flush updating reasoning, reasoningTokens, and streamSegments together.
      expect(notifications).toHaveBeenCalledTimes(2)
      expect(getTurnState().streamSegments).toHaveLength(1)
      expect(getTurnState().streamSegments[0]?.thinking).toContain('step 0')
      expect(getTurnState().streamSegments[0]?.thinking).toContain('step 1999')
    } finally {
      unsub()
    }
  })

  it('refreshes the reasoning pulse deadline during sustained streams and clears after idle', () => {
    turnController.recordReasoningDelta('part 1')
    expect(getTurnState().reasoningStreaming).toBe(true)

    // Advance 500ms (< 700ms pulse timeout), then send another delta;
    // pulse refresh (>= 100ms since last pulse) must push deadline out by 700ms.
    vi.advanceTimersByTime(500)
    expect(getTurnState().reasoningStreaming).toBe(true)

    turnController.recordReasoningDelta('\npart 2')
    vi.advanceTimersByTime(500)

    // 1000ms total elapsed, but only 500ms since refreshed pulse → still streaming!
    expect(getTurnState().reasoningStreaming).toBe(true)
    expect(getTurnState().reasoningActive).toBe(true)

    // Updating existing reasoning segment in-place preserves a single segment entry.
    expect(getTurnState().streamSegments).toHaveLength(1)
    expect(getTurnState().streamSegments[0]?.thinking).toBe('part 1\npart 2')

    // Another 250ms crosses 700ms idle threshold → streaming stops, active stays true.
    vi.advanceTimersByTime(250)
    expect(getTurnState().reasoningStreaming).toBe(false)
    expect(getTurnState().reasoningActive).toBe(true)
  })

  it('skips empty segment sync on whitespace-only reasoning and updates once content arrives', () => {
    turnController.recordReasoningDelta('   \n  ')
    vi.advanceTimersByTime(STREAM_BATCH_MS)

    expect(getTurnState().streamSegments).toEqual([])
    expect(getTurnState().reasoning).toBe('   \n  ')

    turnController.recordReasoningDelta('actual thought')
    vi.advanceTimersByTime(STREAM_BATCH_MS)

    expect(getTurnState().streamSegments).toHaveLength(1)
    expect(getTurnState().streamSegments[0]?.thinking).toBe('actual thought')
  })

  it('caps both reasoningText and activeReasoningText at 80 KB on huge reasoning traces (>200 KB)', () => {
    const appended: Msg[] = []
    const onEvent = createGatewayEventHandler(buildCtx(appended))

    onEvent({ payload: {}, type: 'message.start' } as any)

    for (let i = 0; i < 5000; i++) {
      onEvent({
        payload: { text: `line ${String(i).padStart(4, '0')} inspecting constraint graph state\n` },
        type: 'reasoning.delta'
      } as any)

      if (i % 500 === 0) {
        vi.advanceTimersByTime(STREAM_BATCH_MS)
        expect(turnController.reasoningText.length).toBeLessThanOrEqual(80_000)

        const segThinking = getTurnState().streamSegments[0]?.thinking ?? ''
        expect(segThinking.length).toBeLessThanOrEqual(80_000)
      }
    }

    vi.advanceTimersByTime(STREAM_BATCH_MS)

    const liveThinking = getTurnState().streamSegments[0]?.thinking ?? ''
    expect(liveThinking.length).toBeGreaterThan(0)
    expect(liveThinking.length).toBeLessThanOrEqual(80_000)
    expect(liveThinking).toContain('line 4999')
    expect(turnController.reasoningText.length).toBeLessThanOrEqual(80_000)

    onEvent({ payload: { text: 'Done.' }, type: 'message.complete' } as any)

    const finalThinking = appended.find(m => m.thinking)?.thinking ?? ''
    expect(finalThinking.length).toBeLessThanOrEqual(80_000)
    expect(finalThinking).toContain('line 4999')
  })

  it('caps oversized fallback reasoning.available and inline <think> tags consistently', () => {
    const huge = 'a'.repeat(120_000)

    turnController.recordReasoningAvailable(huge)
    vi.advanceTimersByTime(STREAM_BATCH_MS)

    expect(turnController.reasoningText.length).toBe(60_000)
    expect(getTurnState().streamSegments[0]?.thinking?.length).toBe(60_000)

    // Test inline <think> extraction in flushStreamingSegment as well.
    turnController.fullReset()
    patchUiState({ showReasoning: true, streaming: true })
    turnController.bufRef = `<think>${'b'.repeat(100_000)}</think>visible reply`
    turnController.flushStreamingSegment()

    expect(turnController.reasoningText.length).toBe(60_000)
    expect(getTurnState().streamSegments[0]?.thinking?.length).toBe(60_000)
    expect(getTurnState().streamSegments[1]?.text).toBe('visible reply')
  })

  it('flushes reasoning before message.delta and emits zero no-op store updates over 5,000 text deltas', () => {
    const appended: Msg[] = []
    const onEvent = createGatewayEventHandler(buildCtx(appended))

    onEvent({ payload: {}, type: 'message.start' } as any)
    onEvent({ payload: { text: 'plan before reply' }, type: 'reasoning.delta' } as any)

    // Before 16ms elapses, first message.delta arrives → must flush reasoning first!
    onEvent({ payload: { text: 'Hello ' }, type: 'message.delta' } as any)

    expect(getTurnState().streamSegments).toHaveLength(1)
    expect(getTurnState().streamSegments[0]?.thinking).toBe('plan before reply')
    expect(getTurnState().reasoningActive).toBe(false)
    expect(getTurnState().reasoningStreaming).toBe(false)

    // Now stream 5,000 text deltas synchronously without advancing the 16ms stream timer.
    const notifications = vi.fn()
    const unsub = $turnState.listen(notifications)

    try {
      for (let i = 0; i < 5000; i++) {
        onEvent({ payload: { text: 'x' }, type: 'message.delta' } as any)
      }

      // Zero state allocations / zero subscriber notifications during the unthrottled text loop!
      expect(notifications).toHaveBeenCalledTimes(0)
    } finally {
      unsub()
    }

    vi.advanceTimersByTime(STREAM_BATCH_MS)
    expect(getTurnState().streaming.length).toBeGreaterThan(0)

    onEvent({ payload: {}, type: 'message.complete' } as any)
    expect(appended[0]?.thinking).toBe('plan before reply')
    expect(appended[1]?.text).toBe(`Hello ${'x'.repeat(5000)}`)
  })

  it('preserves exact segment ordering across reasoning <-> tool <-> reasoning <-> text and fragmented 1-char deltas', () => {
    const appended: Msg[] = []
    const onEvent = createGatewayEventHandler(buildCtx(appended))

    onEvent({ payload: {}, type: 'message.start' } as any)

    // Fragmented 1-char reasoning deltas (no timer advance before tool.start!)
    for (const ch of 'first thought') {
      onEvent({ payload: { text: ch }, type: 'reasoning.delta' } as any)
    }

    onEvent({ payload: { context: 'a.ts', name: 'read_file', tool_id: 't1' }, type: 'tool.start' } as any)
    expect(getTurnState().streamSegments[0]?.thinking).toBe('first thought')
    expect(getTurnState().reasoningActive).toBe(false)

    onEvent({ payload: { name: 'read_file', summary: 'ok', tool_id: 't1' }, type: 'tool.complete' } as any)

    // Interleaved second reasoning phase, then message.complete before 16ms elapses
    for (const ch of 'second thought') {
      onEvent({ payload: { text: ch }, type: 'reasoning.delta' } as any)
    }

    // Transient trail line ('analyzing tool output…') pruned when message.delta arrives
    for (const ch of 'final answer') {
      onEvent({ payload: { text: ch }, type: 'message.delta' } as any)
    }

    expect(getTurnState().turnTrail.some(l => l.includes('analyzing'))).toBe(false)

    onEvent({ payload: {}, type: 'message.complete' } as any)

    expect(
      appended.map(m => ({
        role: m.role,
        text: m.text,
        thinking: m.thinking,
        toolTokens: Boolean(m.toolTokens),
        tools: m.tools?.length
      }))
    ).toEqual([
      { role: 'system', text: '', thinking: 'first thought', toolTokens: false, tools: 1 },
      { role: 'system', text: '', thinking: 'second thought', toolTokens: true, tools: undefined },
      { role: 'system', text: '', thinking: undefined, toolTokens: true, tools: undefined },
      { role: 'assistant', text: 'final answer', thinking: undefined, toolTokens: false, tools: undefined }
    ])
  })

  it('flushes pending tools before new reasoning and flushes reasoning before direct tool.complete', () => {
    const appended: Msg[] = []
    const onEvent = createGatewayEventHandler(buildCtx(appended))

    // Case 1: pending tool sitting in pendingSegmentTools when reasoning begins
    onEvent({ payload: {}, type: 'message.start' } as any)
    turnController.pendingSegmentTools = ['Read File("x") ✓']
    onEvent({ payload: { text: 'thinking after pending tool' }, type: 'reasoning.delta' } as any)
    vi.advanceTimersByTime(STREAM_BATCH_MS)

    expect(getTurnState().streamSegments[0]?.tools).toEqual(['Read File("x") ✓'])
    expect(getTurnState().streamSegments[1]?.thinking).toBe('thinking after pending tool')

    // Case 2: pending tools while reasoning is already active does not prematurely flush
    turnController.pendingSegmentTools = ['Search("y") ✓']
    onEvent({ payload: { text: ' continued' }, type: 'reasoning.delta' } as any)
    vi.advanceTimersByTime(STREAM_BATCH_MS)
    expect(getTurnState().streamSegments[1]?.thinking).toBe('thinking after pending tool continued')

    // Case 3: tool.complete arrives directly while reasoning is dirty (before 16ms timer)
    turnController.fullReset()
    patchUiState({ showReasoning: true, streaming: true })
    onEvent({ payload: {}, type: 'message.start' } as any)
    onEvent({ payload: { text: 'pre-tool reasoning' }, type: 'reasoning.delta' } as any)
    onEvent({ payload: { name: 'search', summary: 'found', tool_id: 'direct-1' }, type: 'tool.complete' } as any)

    expect(getTurnState().streamSegments).toHaveLength(1)
    expect(getTurnState().streamSegments[0]?.thinking).toBe('pre-tool reasoning')
    expect(getTurnState().streamSegments[0]?.tools).toHaveLength(1)
  })

  it('clears all pending timers with zero ghost updates on abort, error, disconnect reset, and session switch', () => {
    const triggerPendingTimers = () => {
      turnController.startMessage()
      turnController.recordReasoningDelta('in-flight reasoning')
      turnController.recordToolStart('t1', 'search', 'q')
      turnController.recordToolProgress('search', 'scanning...')
      turnController.recordReasoningDelta('more in-flight reasoning')
      turnController.bufRef = 'partial text'
      turnController.scheduleStreaming()
    }

    // 1. Mid-stream abort (interruptTurn) preserves partial reasoning and leaks zero timers.
    const appended: Msg[] = []
    const ctx = buildCtx(appended)
    triggerPendingTimers()

    turnController.interruptTurn({
      appendMessage: msg => appended.push(msg),
      gw: ctx.gateway.gw,
      sid: 's1',
      sys: ctx.system.sys
    })

    expect(appended.some(m => m.thinking === 'more in-flight reasoning')).toBe(true)

    const afterAbort = vi.fn()
    let unsub = $turnState.listen(afterAbort)

    try {
      vi.advanceTimersByTime(REASONING_PULSE_MS * 3)
      expect(afterAbort).not.toHaveBeenCalled()
    } finally {
      unsub()
    }

    // 2. Mid-stream error clears all timers and leaks zero ghost updates.
    triggerPendingTimers()
    turnController.recordError()

    const afterError = vi.fn()
    unsub = $turnState.listen(afterError)

    try {
      vi.advanceTimersByTime(REASONING_PULSE_MS * 3)
      expect(afterError).not.toHaveBeenCalled()
    } finally {
      unsub()
    }

    // 3. Dropped connection (gateway exit → reset) clears all timers.
    triggerPendingTimers()
    turnController.reset()

    const afterReset = vi.fn()
    unsub = $turnState.listen(afterReset)

    try {
      vi.advanceTimersByTime(REASONING_PULSE_MS * 3)
      expect(afterReset).not.toHaveBeenCalled()
    } finally {
      unsub()
    }

    // 4. Session switch (fullReset) clears all timers.
    triggerPendingTimers()
    turnController.fullReset()

    const afterFullReset = vi.fn()
    unsub = $turnState.listen(afterFullReset)

    try {
      vi.advanceTimersByTime(REASONING_PULSE_MS * 3)
      expect(afterFullReset).not.toHaveBeenCalled()
    } finally {
      unsub()
    }
  })

  it('flushes unbatched reasoning cleanly on normal message.complete without leaving timers behind', () => {
    const appended: Msg[] = []
    const onEvent = createGatewayEventHandler(buildCtx(appended))

    onEvent({ payload: {}, type: 'message.start' } as any)
    onEvent({ payload: { text: 'quick thought before fast completion' }, type: 'reasoning.delta' } as any)
    onEvent({ payload: { text: 'Fast answer' }, type: 'message.complete' } as any)

    expect(appended.map(m => m.thinking).filter(Boolean)).toEqual(['quick thought before fast completion'])
    expect(appended.at(-1)).toMatchObject({ role: 'assistant', text: 'Fast answer' })

    const lateUpdates = vi.fn()
    const unsub = $turnState.listen(lateUpdates)

    try {
      vi.advanceTimersByTime(REASONING_PULSE_MS * 3)
      expect(lateUpdates).not.toHaveBeenCalled()
    } finally {
      unsub()
    }
  })
})

describe('thinking.tsx incremental cleaning & render deduplication', () => {
  beforeEach(() => {
    resetThinkingPreviewCache()
  })

  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('matches thinkingPreview(raw, "full") identically across streaming appends, noise, headings, and cache eviction', () => {
    const samples = [
      '',
      'single line',
      'single line extended',
      '\nleading newline',
      'line 1\n',
      'line 1\nline 2',
      'line 1\nline 2 more',
      'line 1\nline 2 more\n**Step 2** checking inline heading',
      'line 1\nline 2 more\n**Step 2** checking inline heading\n(¬_¬) pondering...\nnext step',
      'line 1\nline 2 more\n**Step 2** checking inline heading\n(¬_¬) pondering...\nnext step\n\nfinal',
      '(¬_¬) synthesizing...\nonly real line',
      '(¬_¬) synthesizing...\nonly real line continued',
      'trimmed slice after 80KB cap\nnew prefix line\ntail'
    ]

    for (const sample of samples) {
      expect(resolveThinkingFull(sample)).toBe(textLib.thinkingPreview(sample, 'full'))
    }

    // Exact cache hit returns the identical cleaned result without recomputing.
    const spy = vi.spyOn(textLib, 'thinkingPreview')
    const repeated = samples[samples.length - 1]!
    expect(resolveThinkingFull(repeated)).toBe(textLib.thinkingPreview(repeated, 'full'))
    expect(spy).toHaveBeenCalledTimes(1) // only the explicit expectation call, 0 inside resolveThinkingFull

    spy.mockClear()

    // Evict LRU cache past THINKING_CACHE_LIMIT (32) with distinct entries.
    for (let i = 0; i < 40; i++) {
      const entry = `distinct entry ${i}\nline b ${i}`
      expect(resolveThinkingFull(entry)).toBe(`distinct entry ${i}\nline b ${i}`)
    }
  })

  it('cleans only newly appended lines during incremental multi-line streaming', () => {
    const spy = vi.spyOn(textLib, 'thinkingPreview')
    let acc = ''

    for (let i = 0; i < 50; i++) {
      acc += (i > 0 ? '\n' : '') + `**Step ${i}**: inspect module path ${i}`
      const out = resolveThinkingFull(acc)
      expect(out).toContain(`**Step ${i}**: inspect module path ${i}`)
    }

    // Every call passed to thinkingPreview during the streaming fast path should be tiny
    // (the newly appended line/tail), never the growing multi-kilobyte prefix.
    const maxChunkSeen = Math.max(...spy.mock.calls.map(args => args[0].length))
    expect(maxChunkSeen).toBeLessThan(100)
    expect(acc.length).toBeGreaterThan(1500)
  })

  it('deduplicates thinkingPreview between ToolTrail and Thinking (1x total, 0x when hidden)', () => {
    const spy = vi.spyOn(textLib, 'thinkingPreview')
    const raw = '**Inspecting graph**\nchecking paths\n(¬_¬) pondering...\nready'

    const renderedIdle = renderPlain(
      <ToolTrail detailsMode="expanded" reasoning={raw} sections={{ thinking: 'expanded' }} t={DEFAULT_THEME} />
    )

    expect(renderedIdle).toContain('**Inspecting graph**')
    expect(renderedIdle).toContain('checking paths')
    expect(renderedIdle).toContain('ready')
    expect(renderedIdle).not.toContain('pondering')
    // Resolved once in ToolTrail; Thinking receives precleaned cot and skips regexes.
    // (Two small chunk calls on first miss: prefix + tail, zero calls from Thinking!)
    const callsAfterFirst = spy.mock.calls.length

    // Second render (busy=true) hits cache → ZERO additional thinkingPreview calls!
    const renderedBusy = renderPlain(
      <ToolTrail
        busy
        detailsMode="expanded"
        reasoning={raw}
        reasoningActive
        reasoningStreaming
        sections={{ thinking: 'expanded' }}
        t={DEFAULT_THEME}
      />
    )

    expect(renderedBusy).toContain('**Inspecting graph**')
    expect(renderedBusy).toContain('ready')
    expect(spy.mock.calls.length).toBe(callsAfterFirst)

    // Hidden thinking section runs ZERO thinkingPreview calls even on a brand-new string.
    spy.mockClear()

    const renderedHidden = renderPlain(
      <ToolTrail
        detailsMode="collapsed"
        reasoning="brand new hidden reasoning"
        sections={{ thinking: 'hidden' }}
        t={DEFAULT_THEME}
      />
    )

    expect(renderedHidden.trim()).toBe('')
    expect(spy).not.toHaveBeenCalled()
  })

  it('renders Thinking cleanly across collapsed, empty, noise-only, truncated, and precleaned modes', () => {
    expect(renderPlain(<Thinking mode="collapsed" reasoning="hidden" t={DEFAULT_THEME} />).trim()).toBe('')
    expect(renderPlain(<Thinking mode="full" reasoning="" t={DEFAULT_THEME} />).trim()).toBe('')
    expect(renderPlain(<Thinking mode="full" reasoning="(¬_¬) pondering..." t={DEFAULT_THEME} />).trim()).toBe('')

    const truncRaw = renderPlain(<Thinking mode="truncated" reasoning={'alpha\n   beta\n\ngamma'} t={DEFAULT_THEME} />)

    expect(truncRaw).toContain('alpha beta gamma')

    const truncPrecleaned = renderPlain(
      <Thinking mode="truncated" precleaned reasoning={'first\nsecond'} t={DEFAULT_THEME} />
    )

    expect(truncPrecleaned).toContain('first second')

    const activePaused = renderPlain(
      <Thinking active mode="full" reasoning="paused thought" streaming={false} t={DEFAULT_THEME} />
    )

    expect(activePaused).toContain('paused thought')
  })
})
