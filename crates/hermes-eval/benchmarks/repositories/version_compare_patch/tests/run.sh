#!/bin/sh
set -eu
. ./lib.sh
expect_true() {
  if ! version_gt "$1" "$2"; then
    printf 'FAIL expected %s > %s\n' "$1" "$2" >&2
    exit 1
  fi
}
expect_false() {
  if version_gt "$1" "$2"; then
    printf 'FAIL expected %s <= %s\n' "$1" "$2" >&2
    exit 1
  fi
}
expect_true 1.2.0 1.1.9
expect_true 1.2.1 1.2.0
expect_true 1.10.0 1.2.0
expect_true 2.0.0 1.99.99
expect_false 1.2.0 1.10.0
expect_false 1.2.0 1.2.0
expect_false 1.2.0 1.2.1
printf 'ok version_compare_patch\n'
