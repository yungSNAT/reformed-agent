// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { describe, expect, it } from 'vitest'

import {
  appendChildNode,
  createNode,
  createTextNode,
  insertBeforeNode,
  markDirty,
  removeChildNode,
  setStyle
} from './dom.js'
import Output from './output.js'
import renderNodeToOutput, { resetScrollHint } from './render-node-to-output.js'
import { CharPool, createScreen, HyperlinkPool, StylePool } from './screen.js'
import applyStyles from './styles.js'

function applyBoxStyle(node: ReturnType<typeof createNode>, style: Parameters<typeof setStyle>[1]): void {
  setStyle(node, style)

  if (node.yogaNode) {
    applyStyles(node.yogaNode, style)
  }
}

function readRow(screen: ReturnType<typeof createScreen>, y: number, width: number): string {
  let out = ''

  for (let x = 0; x < width; x++) {
    out += screen.charPool.get(screen.cells[(y * screen.width + x) << 1]!)
  }

  return out
}

function renderFrame(
  root: ReturnType<typeof createNode>,
  pools: { sp: StylePool; cp: CharPool; hp: HyperlinkPool },
  prevScreen?: ReturnType<typeof createScreen>
) {
  const screen = createScreen(20, 6, pools.sp, pools.cp, pools.hp)
  const out = new Output({ width: 20, height: 6, stylePool: pools.sp, screen })
  resetScrollHint()
  renderNodeToOutput(root, out, { prevScreen })
  out.get()

  return screen
}

function makeTextBox(label: string, style: Parameters<typeof setStyle>[1]) {
  const box = createNode('ink-box')
  applyBoxStyle(box, style)
  const textNode = createNode('ink-text')
  const leaf = createTextNode(label)
  insertBeforeNode(textNode, leaf, leaf)
  appendChildNode(box, textNode)

  return box
}

function buildEscapingOverlayTree() {
  const root = createNode('ink-root')
  applyBoxStyle(root, { flexDirection: 'column', width: 20, height: 6 })
  const topBox = makeTextBox('BACKGROUND', { width: 20, height: 3, overflow: 'hidden' })
  const footer = createNode('ink-box')
  applyBoxStyle(footer, { width: 20, height: 3 })
  const wrapper = createNode('ink-box')
  applyBoxStyle(wrapper, { width: 20, height: 3 })
  const overlay = makeTextBox('OVERLAY', { position: 'absolute', top: -2, left: 0, width: 7, height: 1 })

  appendChildNode(wrapper, overlay)
  appendChildNode(footer, wrapper)
  appendChildNode(root, topBox)
  appendChildNode(root, footer)

  return { root, topBox, footer, wrapper, overlay }
}

describe('DOMElement absoluteDescendants tracking', () => {
  it('tracks dynamic add, insertBefore, and reparent across nested subtrees', () => {
    const root = createNode('ink-root')
    const branchA = createNode('ink-box')
    const branchB = createNode('ink-box')
    const mid = createNode('ink-box')
    const abs1 = createNode('ink-box')
    const abs2 = createNode('ink-box')
    const text = createTextNode('label')

    setStyle(abs1, { position: 'absolute' })
    setStyle(abs2, { position: 'absolute' })

    const anchor = createNode('ink-box')
    appendChildNode(mid, abs1)
    appendChildNode(mid, anchor)
    insertBeforeNode(mid, text, anchor)
    insertBeforeNode(mid, abs2, anchor)
    expect(mid.absoluteDescendants).toBe(2)

    appendChildNode(root, branchA)
    appendChildNode(root, branchB)
    appendChildNode(branchA, mid)
    expect(branchA.absoluteDescendants).toBe(2)
    expect(root.absoluteDescendants).toBe(2)
    expect(branchB.absoluteDescendants).toBe(0)

    const target = createNode('ink-box')
    appendChildNode(branchB, target)
    insertBeforeNode(branchB, mid, target)
    expect(branchA.absoluteDescendants).toBe(0)
    expect(branchB.absoluteDescendants).toBe(2)
    expect(root.absoluteDescendants).toBe(2)

    root.yogaNode?.freeRecursive()
  })

  it('tracks style toggles, text nodes, and idempotent removals without underflow', () => {
    const root = createNode('ink-root')
    const branch = createNode('ink-box')
    const mid = createNode('ink-box')
    const abs1 = createNode('ink-box')
    const abs2 = createNode('ink-box')
    const text = createTextNode('label')

    setStyle(abs1, { position: 'absolute' })
    setStyle(abs2, { position: 'absolute' })
    appendChildNode(mid, abs1)
    appendChildNode(mid, abs2)
    appendChildNode(branch, mid)
    appendChildNode(root, branch)

    setStyle(abs1, { position: 'relative' })
    expect(mid.absoluteDescendants).toBe(1)
    expect(root.absoluteDescendants).toBe(1)

    setStyle(abs1, { position: 'absolute' })
    setStyle(text, { position: 'absolute' })
    expect(root.absoluteDescendants).toBe(2)

    removeChildNode(mid, abs2)
    removeChildNode(mid, abs2)
    expect(mid.absoluteDescendants).toBe(1)
    expect(root.absoluteDescendants).toBe(1)

    removeChildNode(branch, mid)
    expect(branch.absoluteDescendants).toBe(0)
    expect(root.absoluteDescendants).toBe(0)

    root.yogaNode?.freeRecursive()
    mid.yogaNode?.freeRecursive()
    abs2.yogaNode?.freeRecursive()
  })

  it('re-blits escaping nested absolute overlays on clean blit and skips when count is zero', () => {
    const pools = { sp: new StylePool(), cp: new CharPool(), hp: new HyperlinkPool() }
    const { root, topBox, footer, wrapper, overlay } = buildEscapingOverlayTree()

    expect(footer.absoluteDescendants).toBe(1)
    expect(wrapper.absoluteDescendants).toBe(1)
    root.yogaNode!.calculateLayout(20, 6)

    const screen1 = renderFrame(root, pools)
    expect(readRow(screen1, 1, 7)).toBe('OVERLAY')

    // Clean root blit: overlay stays inside root bounds (rectEscapesBounds false)
    const screen1Clean = renderFrame(root, pools, screen1)
    expect(readRow(screen1Clean, 1, 7)).toBe('OVERLAY')

    // Dirty sibling above clean footer: footer blits and re-blits escaping overlay (rectEscapesBounds true)
    markDirty(topBox)
    const screen2 = renderFrame(root, pools, screen1Clean)
    expect(readRow(screen2, 1, 7)).toBe('OVERLAY')

    removeChildNode(wrapper, overlay)
    expect(footer.absoluteDescendants).toBe(0)
    expect(root.absoluteDescendants).toBe(0)
    root.yogaNode!.calculateLayout(20, 6)

    const screen3 = renderFrame(root, pools, screen2)
    markDirty(topBox)
    const screen4 = renderFrame(root, pools, screen3)
    expect(readRow(screen4, 0, 10)).toBe('BACKGROUND')

    root.yogaNode?.freeRecursive()
    overlay.yogaNode?.freeRecursive()
  })
})
