// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

const TRUE_RE = /^(?:1|true|yes|on)$/
const FALSE_RE = /^(?:0|false|no|off)$/

const LIGHT_DEFAULT_TERM_PROGRAMS = new Set<string>(['Apple_Terminal'])

const LUMA_LIGHT_THRESHOLD = 0.6

// Reject the entire value when parseInt would only accept a prefix.
export function parseHex(raw: string): [number, number, number] | null {
  let hex = raw.startsWith('#') ? raw.slice(1) : raw

  if (/^[0-9a-f]{3}$/i.test(hex)) {
    hex = hex.replace(/./g, '$&$&')
  } else if (!/^[0-9a-f]{6}$/i.test(hex)) {
    return null
  }

  const n = parseInt(hex, 16)

  return [(n >> 16) & 0xff, (n >> 8) & 0xff, n & 0xff]
}

function channelLuminance(value: number): number {
  const normalized = value / 255

  return normalized <= 0.04045 ? normalized / 12.92 : ((normalized + 0.055) / 1.055) ** 2.4
}

export function relativeLuminance(red: number, green: number, blue: number): number {
  return 0.2126 * channelLuminance(red) + 0.7152 * channelLuminance(green) + 0.0722 * channelLuminance(blue)
}

// Keep a custom highlight fill and choose the higher contrast palette text.
export function highlightInk(background: string, fallback?: string) {
  const rgb = parseHex(background)

  if (!rgb) {
    return fallback
  }

  const fill = relativeLuminance(...rgb) + 0.05

  return (relativeLuminance(229, 228, 226) + 0.05) / fill > fill / 0.05 ? '#E5E4E2' : '#000000'
}

function backgroundLuminance(raw: string): null | number {
  const rgb = parseHex(raw.trim())

  if (!rgb) {
    return null
  }

  // Estimate background brightness using Rec. 709 luma.
  return (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]) / 255
}

// An explicit mode takes precedence over background hints and terminal defaults.
export function detectLightMode(
  env: NodeJS.ProcessEnv = process.env,
  lightDefaultTermPrograms: ReadonlySet<string> = LIGHT_DEFAULT_TERM_PROGRAMS
): boolean {
  const lightFlag = (env.HERMES_TUI_LIGHT ?? '').trim().toLowerCase()

  if (TRUE_RE.test(lightFlag)) {
    return true
  }

  if (FALSE_RE.test(lightFlag)) {
    return false
  }

  const themeFlag = (env.HERMES_TUI_THEME ?? '').trim().toLowerCase()

  if (themeFlag === 'light') {
    return true
  }

  if (themeFlag === 'dark') {
    return false
  }

  const bgHint = backgroundLuminance(env.HERMES_TUI_BACKGROUND ?? '')

  if (bgHint !== null) {
    return bgHint >= LUMA_LIGHT_THRESHOLD
  }

  const colorfgbg = (env.COLORFGBG ?? '').trim()

  if (colorfgbg) {
    // Require digits before conversion. Number('') is 0, so a trailing
    // separator would otherwise suppress the TERM_PROGRAM fallback.
    const lastField = colorfgbg.split(';').at(-1) ?? ''

    if (/^\d+$/.test(lastField)) {
      const bg = Number(lastField)

      if (bg === 7 || bg === 15) {
        return true
      }

      // The remaining ANSI slots take precedence over TERM_PROGRAM.
      if (bg >= 0 && bg < 16) {
        return false
      }
    }
  }

  const termProgram = (env.TERM_PROGRAM ?? '').trim()

  return lightDefaultTermPrograms.has(termProgram)
}
