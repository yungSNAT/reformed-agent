// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

import { Children, isValidElement, type ReactNode } from 'react'
import { expect, it } from 'vitest'

import { StatusRule } from '../components/appChrome.js'
import { DARK_THEME } from '../theme.js'

function labelProps(node: ReactNode, label: string): unknown {
  for (const child of Children.toArray(node)) {
    if (!isValidElement<{ children?: ReactNode }>(child)) {
      continue
    }

    if (child.props.children === label) {
      return child.props
    }

    const found = labelProps(child.props.children, label)

    if (found) {
      return found
    }
  }
}

it.each([
  [80, false, false],
  [81, true, false],
  [94, true, false],
  [95, true, true]
] as const)('shows the context warning level at %i percent', (pct, bold, underline) => {
  const status = pct > 80 ? 'error in task' : 'ready'

  const bar = StatusRule({
    bgCount: 0,
    busy: false,
    cols: 120,
    cwdLabel: '.',
    model: 'test',
    showCost: false,
    status,
    statusColor: DARK_THEME.color.text,
    t: DARK_THEME,
    usage: { calls: 0, context_max: 100, context_percent: pct, input: 0, output: 0, total: 0 }
  })

  expect(labelProps(bar, `${pct}%`)).toMatchObject({ bold, underline })
  expect(labelProps(bar, status)).toMatchObject({ bold: status.startsWith('error') })
})
