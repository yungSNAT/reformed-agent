// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

import { describe, expect, it } from 'vitest'

import Yoga, { Align, Display, Edge, FlexDirection, getYogaCounters, type Node, Overflow, Wrap } from './index.js'

function collectLayouts(node: Node, out: number[] = []): number[] {
  out.push(node.getComputedLeft(), node.getComputedTop(), node.getComputedWidth(), node.getComputedHeight())

  for (let i = 0; i < node.getChildCount(); i++) {
    collectLayouts(node.getChild(i), out)
  }

  return out
}

function buildDepthTree(depth: number, leafCount: number): { root: Node; leaves: Node[] } {
  const root = Yoga.Node.create()
  root.setFlexDirection(FlexDirection.Column)
  root.setWidth(120)
  root.setHeight(42)

  let parent = root

  for (let d = 0; d < depth; d++) {
    const box = Yoga.Node.create()
    box.setFlexDirection(d % 2 === 0 ? FlexDirection.Column : FlexDirection.Row)

    if (d === 1) {
      box.setFlexGrow(1)
      box.setFlexShrink(1)
      box.setOverflow(Overflow.Scroll)
    } else if (d === 2) {
      box.setFlexGrow(1)
      box.setFlexShrink(0)
      box.setWidthPercent(100)
    }

    parent.insertChild(box, 0)
    parent = box
  }

  const leaves: Node[] = []

  for (let i = 0; i < leafCount; i++) {
    const leaf = Yoga.Node.create()
    leaf.setMeasureFunc(w => ({ width: Math.min(w || 80, 60 + (i % 20)), height: 2 + (i % 3) }))
    parent.insertChild(leaf, i)
    leaves.push(leaf)
  }

  return { root, leaves }
}

function buildTranscriptMessageBox(): { box: Node; lastLine: Node } {
  const box = Yoga.Node.create()
  box.setFlexDirection(FlexDirection.Column)
  let lastLine!: Node

  for (let j = 0; j < 5; j++) {
    const line = Yoga.Node.create()
    line.setMeasureFunc(w => ({ width: Math.min(w || 80, 80), height: 2 }))
    box.insertChild(line, j)
    lastLine = line
  }

  return { box, lastLine }
}

function buildTranscriptTree(numMsgs: number): { root: Node; inputLeaf: Node; streamLeaf: Node } {
  const root = Yoga.Node.create()
  root.setFlexDirection(FlexDirection.Column)
  root.setWidth(120)
  root.setHeight(42)

  const scroll = Yoga.Node.create()
  scroll.setFlexDirection(FlexDirection.Column)
  scroll.setFlexGrow(1)
  scroll.setFlexShrink(1)
  scroll.setOverflow(Overflow.Scroll)
  root.insertChild(scroll, 0)

  const content = Yoga.Node.create()
  content.setFlexDirection(FlexDirection.Column)
  content.setFlexGrow(1)
  content.setFlexShrink(0)
  content.setWidthPercent(100)
  scroll.insertChild(content, 0)

  let streamLeaf!: Node

  for (let i = 0; i < numMsgs; i++) {
    const { box, lastLine } = buildTranscriptMessageBox()
    content.insertChild(box, i)
    streamLeaf = lastLine
  }

  const composer = Yoga.Node.create()
  composer.setHeight(3)
  composer.setFlexShrink(0)
  const inputLeaf = Yoga.Node.create()
  inputLeaf.setMeasureFunc(w => ({ width: Math.min(w || 40, 40), height: 1 }))
  composer.insertChild(inputLeaf, 0)
  root.insertChild(composer, 1)

  return { root, inputLeaf, streamLeaf }
}

function makeWrappingLeaf(naturalWidth: number, wrapAt: number): Node {
  const leaf = Yoga.Node.create()
  leaf.setMeasureFunc(w => {
    const limit = Number.isNaN(w) ? naturalWidth : w

    return limit <= wrapAt ? { width: Math.min(naturalWidth, limit), height: 2 } : { width: naturalWidth, height: 1 }
  })

  return leaf
}

describe('yoga-layout performance caches and parity', () => {
  it('avoids exponential measure blowup on depth-12 nested flex with exact layout parity', () => {
    const { root, leaves } = buildDepthTree(12, 50)
    const ref = buildDepthTree(12, 50)

    root.calculateLayout(120, 42)
    ref.root.calculateLayout(120, 42)
    expect(collectLayouts(root)).toEqual(collectLayouts(ref.root))

    for (const leaf of leaves) {
      leaf.markDirty()
    }

    root.calculateLayout(120, 42)
    const allDirty = getYogaCounters()
    expect(allDirty.measured).toBeLessThanOrEqual(250)
    expect(collectLayouts(root)).toEqual(collectLayouts(ref.root))

    leaves[49]!.markDirty()
    root.calculateLayout(120, 42)
    const oneDirty = getYogaCounters()
    expect(oneDirty.measured).toBeLessThanOrEqual(10)
    expect(collectLayouts(root)).toEqual(collectLayouts(ref.root))

    root.freeRecursive()
    ref.root.freeRecursive()
  })

  it('maintains bit-for-bit parity on 2,000-message transcript with incremental roundLayout', () => {
    const { root, inputLeaf, streamLeaf } = buildTranscriptTree(2000)
    const ref = buildTranscriptTree(2000)

    root.calculateLayout(120, 42)
    ref.root.calculateLayout(120, 42)
    expect(collectLayouts(root)).toEqual(collectLayouts(ref.root))

    // Clean re-layout hits root roundLayout cache
    root.calculateLayout(120, 42)
    expect(collectLayouts(root)).toEqual(collectLayouts(ref.root))

    // Dirty composer leaf keeps all 2,000 messages clean
    inputLeaf.markDirty()
    root.calculateLayout(120, 42)
    expect(collectLayouts(root)).toEqual(collectLayouts(ref.root))

    // Dirty stream leaf at bottom of transcript
    streamLeaf.markDirty()
    root.calculateLayout(120, 42)
    expect(collectLayouts(root)).toEqual(collectLayouts(ref.root))

    root.freeRecursive()
    ref.root.freeRecursive()
  })

  it('does not skip second measure pass when descendant width depends on owner percentage', () => {
    // Row parent (width 120) -> Column child (auto width) containing a 60-wide sibling
    // and a 50%-width wrapping leaf. During computeFlexBasis, ownerW is 120 (50% = 60, h=1),
    // but in the second pass ownerW narrows to 60 (50% = 30, wraps to h=2).
    const root = Yoga.Node.create()
    root.setFlexDirection(FlexDirection.Row)
    root.setWidth(120)

    const col = Yoga.Node.create()
    col.setFlexDirection(FlexDirection.Column)
    root.insertChild(col, 0)

    const fixed = Yoga.Node.create()
    fixed.setWidth(60)
    fixed.setHeight(1)
    col.insertChild(fixed, 0)

    const pctBox = Yoga.Node.create()
    pctBox.setWidthPercent(50)
    pctBox.insertChild(makeWrappingLeaf(60, 40), 0)
    col.insertChild(pctBox, 1)

    root.calculateLayout(120, undefined)
    expect(col.getComputedWidth()).toBe(60)
    expect(col.getComputedHeight()).toBe(3)
    expect(pctBox.getComputedWidth()).toBe(30)
    expect(pctBox.getComputedHeight()).toBe(2)

    root.freeRecursive()
  })

  it('propagates percentage dependencies across dimensions, padding, margin, and position', () => {
    const cases: Array<(child: Node) => void> = [
      c => c.setMinWidthPercent(20),
      c => c.setMaxWidthPercent(80),
      c => c.setFlexBasisPercent(25),
      c => c.setPaddingPercent(Edge.Left, 5),
      c => c.setMarginPercent(Edge.Top, 2),
      c => c.setPositionPercent(Edge.Left, 1),
      c => {
        c.setPadding(Edge.Left, 2)
        c.setMargin(Edge.Top, 1)
        c.setPosition(Edge.Top, 0)
        c.setWidth(10)
        c.setHeight(4)
      },
      c => c.setHeightPercent(40),
      c => c.setMinHeightPercent(10),
      c => c.setMaxHeightPercent(90),
      c => c.setPositionPercent(Edge.Top, 2)
    ]

    for (const dir of [FlexDirection.Row, FlexDirection.Column]) {
      for (const configure of cases) {
        const root = Yoga.Node.create()
        root.setFlexDirection(dir)
        root.setWidth(100)
        root.setHeight(50)

        const child = Yoga.Node.create()
        configure(child)
        root.insertChild(child, 0)

        root.calculateLayout(100, 50)
        expect(root.getComputedWidth()).toBe(100)
        expect(root.getComputedHeight()).toBe(50)
        root.freeRecursive()
      }
    }
  })

  it('handles Display.Contents updates, Display.None toggling, and scale changes', () => {
    const config = Yoga.Config.create()
    const root = Yoga.Node.create(config)
    root.setFlexDirection(FlexDirection.Column)
    root.setWidth(80)

    const contents = Yoga.Node.create(config)
    contents.setDisplay(Display.Contents)
    root.insertChild(contents, 0)

    let leafHeight = 2
    const inner = Yoga.Node.create(config)
    inner.setMeasureFunc(() => ({ width: 20, height: leafHeight }))
    contents.insertChild(inner, 0)

    const hidden = Yoga.Node.create(config)
    hidden.setWidth(10)
    hidden.setHeight(3)
    const hiddenChild = Yoga.Node.create(config)
    hiddenChild.setWidth(5)
    hiddenChild.setHeight(1)
    hidden.insertChild(hiddenChild, 0)
    root.insertChild(hidden, 1)

    root.calculateLayout(80, undefined)
    expect(inner.getComputedHeight()).toBe(2)
    expect(hidden.getComputedHeight()).toBe(3)

    leafHeight = 5
    inner.markDirty()
    hidden.setDisplay(Display.None)
    root.calculateLayout(80, undefined)
    expect(inner.getComputedHeight()).toBe(5)
    expect(hidden.getComputedHeight()).toBe(0)
    expect(hiddenChild.getComputedHeight()).toBe(0)

    config.setPointScaleFactor(2)
    root.calculateLayout(80, undefined)
    expect(inner.getComputedHeight()).toBe(5)

    root.freeRecursive()
  })

  it('handles unsetMeasureFunc, undefined measure return fallback, and node reset', () => {
    const root = Yoga.Node.create()
    root.setFlexDirection(FlexDirection.Column)
    root.setWidth(80)

    const inner = Yoga.Node.create()
    inner.setMeasureFunc(() => ({ width: 20, height: 2 }))
    root.insertChild(inner, 0)
    root.calculateLayout(80, undefined)

    inner.unsetMeasureFunc()
    inner.setMeasureFunc(() => ({}) as unknown as { width: number; height: number })
    root.calculateLayout(80, undefined)
    expect(inner.getComputedWidth()).toBe(80)
    expect(inner.getComputedHeight()).toBe(0)

    const scratch = Yoga.Node.create()
    scratch.setWidth(10)
    scratch.calculateLayout(10, 10)
    scratch.reset()
    expect(scratch.isDirty()).toBe(true)

    root.freeRecursive()
    scratch.free()
  })

  it('handles baseline alignment, flexWrap, and parent flexDirection switches without stale cache', () => {
    const root = Yoga.Node.create()
    root.setFlexDirection(FlexDirection.Row)
    root.setAlignItems(Align.Baseline)
    root.setWidth(80)

    const a = Yoga.Node.create()
    a.setMeasureFunc(() => ({ width: 20, height: 2 }))
    const b = Yoga.Node.create()
    b.setFlexWrap(Wrap.Wrap)
    b.setMeasureFunc(() => ({ width: 30, height: 4 }))
    root.insertChild(a, 0)
    root.insertChild(b, 1)

    root.calculateLayout(80, undefined)
    expect(root.getComputedHeight()).toBe(4)

    // Switch parent direction without marking children dirty
    root.setFlexDirection(FlexDirection.Column)
    root.calculateLayout(80, undefined)
    expect(root.getComputedHeight()).toBe(6)

    root.freeRecursive()
  })

  it('re-measures flex-grown children inside auto-sized parents when main size changes', () => {
    const root = Yoga.Node.create()
    root.setFlexDirection(FlexDirection.Column)
    root.setWidth(100)

    const row = Yoga.Node.create()
    row.setFlexDirection(FlexDirection.Row)
    row.setWidth(100)
    root.insertChild(row, 0)

    const grown = Yoga.Node.create()
    grown.setFlexGrow(1)
    grown.setFlexDirection(FlexDirection.Column)
    grown.insertChild(makeWrappingLeaf(60, 40), 0)
    row.insertChild(grown, 0)

    const sibling = Yoga.Node.create()
    sibling.setWidth(20)
    sibling.setHeight(1)
    row.insertChild(sibling, 1)

    root.calculateLayout(100, undefined)
    expect(grown.getComputedWidth()).toBe(80)
    expect(grown.getComputedHeight()).toBe(1)

    root.freeRecursive()
  })
})
