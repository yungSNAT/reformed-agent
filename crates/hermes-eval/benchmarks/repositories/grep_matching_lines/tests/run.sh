#!/bin/sh
set -eu
. ./lib.sh
check() {
  label=$1
  expected=$2
  actual=$3
  if [ "$actual" != "$expected" ]; then
    printf 'FAIL %s: expected %s, got %s\n' "$label" "$expected" "$actual" >&2
    exit 1
  fi
}
check "dot literal" 2 "$(matching_lines 'a.b' data.txt)"
check "plus literal" 1 "$(matching_lines 'x+y' data.txt)"
check "plain" 1 "$(matching_lines alpha data.txt)"
printf 'ok grep_matching_lines\n'
