#!/bin/sh
set -eu
. ./lib.sh
check() {
  label=$1
  expected=$2
  actual=$3
  if [ "$actual" != "$expected" ]; then
    printf 'FAIL %s: expected [%s], got [%s]\n' "$label" "$expected" "$actual" >&2
    exit 1
  fi
}
check "punct" "hello-world" "$(slugify "Hello, World!")"
check "padding" "a-b" "$(slugify "  A  B  ")"
check "underscore" "rust-2026" "$(slugify "Rust_2026")"
check "already" "clean-slug" "$(slugify "clean-slug")"
printf 'ok slugify_punctuation\n'
