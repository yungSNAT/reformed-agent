// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

export function flushInteractionTime(): void {}

export function updateLastInteractionTime(): void {}

export function markScrollActivity(): void {}

export function getIsInteractive(): boolean {
  return !!process.stdin.isTTY && !!process.stdout.isTTY
}
