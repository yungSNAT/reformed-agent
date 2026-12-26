// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { TerminalEvent } from './terminal-event.js'

export class ResizeEvent extends TerminalEvent {
  readonly columns: number
  readonly rows: number

  constructor(columns: number, rows: number) {
    super('resize', { bubbles: true, cancelable: true })
    this.columns = columns
    this.rows = rows
  }
}
