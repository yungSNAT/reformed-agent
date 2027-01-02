// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { beforeEach, describe, expect, it, vi } from 'vitest'

import {
  $turnState,
  archiveDoneTodos,
  archiveTodosAtTurnEnd,
  getTurnState,
  patchTurnState,
  resetTurnState,
  toggleTodoCollapsed
} from '../app/turnStore.js'

describe('turnStore live progress helpers', () => {
  beforeEach(() => resetTurnState())

  it('archives completed todos into a transcript trail and clears the live anchor', () => {
    patchTurnState({
      todos: [
        { content: 'prep', id: 'prep', status: 'completed' },
        { content: 'serve', id: 'serve', status: 'completed' }
      ]
    })

    expect(archiveTodosAtTurnEnd()).toEqual([
      {
        kind: 'trail',
        role: 'system',
        text: '',
        todoCollapsedByDefault: true,
        todos: [
          { content: 'prep', id: 'prep', status: 'completed' },
          { content: 'serve', id: 'serve', status: 'completed' }
        ]
      }
    ])
    expect(getTurnState().todos).toEqual([])
  })

  it('archives incomplete todos with an incomplete flag so the hint renders', () => {
    patchTurnState({
      todos: [
        { content: 'cook', id: 'cook', status: 'completed' },
        { content: 'serve', id: 'serve', status: 'in_progress' },
        { content: 'eat', id: 'eat', status: 'pending' }
      ]
    })

    const archived = archiveTodosAtTurnEnd()
    expect(archived).toHaveLength(1)
    expect(archived[0]!.todoIncomplete).toBe(true)
    expect(archived[0]!.todos?.map(t => t.id)).toEqual(['cook', 'serve', 'eat'])
    expect(getTurnState().todos).toEqual([])
  })

  it('returns nothing when there are no todos at turn end', () => {
    expect(archiveTodosAtTurnEnd()).toEqual([])
    expect(archiveDoneTodos()).toEqual([])
  })

  it('tracks collapsed state independently of todo content', () => {
    toggleTodoCollapsed()
    expect(getTurnState().todoCollapsed).toBe(true)

    toggleTodoCollapsed()
    expect(getTurnState().todoCollapsed).toBe(false)
  })

  it('skips state allocations and subscriber notifications on no-op patches', () => {
    const listener = vi.fn()
    const unsub = $turnState.listen(listener)

    try {
      const before = getTurnState()

      patchTurnState({})
      patchTurnState({ reasoningActive: false, reasoningStreaming: false })
      patchTurnState(state => state)

      expect(getTurnState()).toBe(before)
      expect(listener).not.toHaveBeenCalled()

      patchTurnState({ reasoningActive: true })
      expect(listener).toHaveBeenCalledTimes(1)
      expect(getTurnState().reasoningActive).toBe(true)

      const activeSnapshot = getTurnState()
      patchTurnState({ reasoningActive: true })
      expect(getTurnState()).toBe(activeSnapshot)
      expect(listener).toHaveBeenCalledTimes(1)

      patchTurnState(state => ({ ...state, outcome: 'done' }))
      expect(listener).toHaveBeenCalledTimes(2)
      expect(getTurnState().outcome).toBe('done')
    } finally {
      unsub()
    }
  })
})
