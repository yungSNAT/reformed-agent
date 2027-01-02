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
check "exact key" "right" "$(kv_get key none otherkey=wrong key=right)"
check "missing" "none" "$(kv_get missing none key=right)"
check "empty value" "" "$(kv_get empty fallback empty=)"
check "single" "right" "$(kv_get key none key=right)"
printf 'ok parse_kv_default\n'
