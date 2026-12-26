// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import { describe, expect, it } from 'vitest'

import { dimColorFallback, shouldUseAnsiDim } from './Text.js'

describe('shouldUseAnsiDim', () => {
  it('disables ANSI dim on VTE terminals by default', () => {
    expect(shouldUseAnsiDim({ VTE_VERSION: '7603' } as NodeJS.ProcessEnv)).toBe(false)
  })

  it('disables ANSI dim on Apple Terminal by default', () => {
    expect(shouldUseAnsiDim({ TERM_PROGRAM: 'Apple_Terminal' } as NodeJS.ProcessEnv)).toBe(false)
  })

  it('keeps ANSI dim enabled elsewhere by default', () => {
    expect(shouldUseAnsiDim({ TERM: 'xterm-256color' } as NodeJS.ProcessEnv)).toBe(true)
  })

  it('honors explicit env override', () => {
    expect(shouldUseAnsiDim({ HERMES_TUI_DIM: '1', VTE_VERSION: '7603' } as NodeJS.ProcessEnv)).toBe(true)
    expect(shouldUseAnsiDim({ HERMES_TUI_DIM: '1', TERM_PROGRAM: 'Apple_Terminal' } as NodeJS.ProcessEnv)).toBe(true)
    expect(shouldUseAnsiDim({ HERMES_TUI_DIM: '0' } as NodeJS.ProcessEnv)).toBe(false)
  })
})

describe('dimColorFallback', () => {
  it('renders Apple Terminal dim as muted gray by default', () => {
    expect(dimColorFallback({ TERM_PROGRAM: 'Apple_Terminal' } as NodeJS.ProcessEnv)).toBe('#5B5B63')
  })

  it('normalizes Apple Terminal names before matching', () => {
    expect(dimColorFallback({ TERM_PROGRAM: ' Apple_Terminal ' } as NodeJS.ProcessEnv)).toBe('#5B5B63')
  })

  it('keeps dim text readable when Apple Terminal is set to dark', () => {
    const env = { TERM_PROGRAM: 'Apple_Terminal' } as NodeJS.ProcessEnv

    expect(dimColorFallback({ ...env, HERMES_TUI_THEME: 'dark' })).toBe('#A8A8B4')
    expect(dimColorFallback({ ...env, HERMES_TUI_LIGHT: '0' })).toBe('#A8A8B4')
    expect(dimColorFallback({ ...env, HERMES_TUI_LIGHT: '0', HERMES_TUI_THEME: 'light' })).toBe('#A8A8B4')
    expect(dimColorFallback({ ...env, HERMES_TUI_LIGHT: '1', HERMES_TUI_THEME: 'dark' })).toBe('#5B5B63')
    expect(dimColorFallback({ ...env, COLORFGBG: '7;0' })).toBe('#A8A8B4')
    expect(dimColorFallback({ ...env, COLORFGBG: '0;15' })).toBe('#5B5B63')
    expect(dimColorFallback({ ...env, HERMES_TUI_BACKGROUND: '#000000' })).toBe('#A8A8B4')
    expect(dimColorFallback({ ...env, HERMES_TUI_BACKGROUND: '#E5E4E2' })).toBe('#5B5B63')
  })

  it('does not apply when dim is explicitly configured', () => {
    expect(dimColorFallback({ HERMES_TUI_DIM: '1', TERM_PROGRAM: 'Apple_Terminal' } as NodeJS.ProcessEnv)).toBeUndefined()
    expect(dimColorFallback({ HERMES_TUI_DIM: '0', TERM_PROGRAM: 'Apple_Terminal' } as NodeJS.ProcessEnv)).toBeUndefined()
  })
})
