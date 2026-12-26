// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

export function flushInteractionTime(): void {}

export function updateLastInteractionTime(): void {}

export function markScrollActivity(): void {}

export function getIsInteractive(): boolean {
  return !!process.stdin.isTTY && !!process.stdout.isTTY
}
