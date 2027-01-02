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
check "plain" "hello" "$(trim "hello")"
check "both ends" "hello" "$(trim "  hello  ")"
check "tabs" "tabbed" "$(trim "	 tabbed 	 ")"
check "empty" "" "$(trim "")"
printf 'ok trim_whitespace_both_ends\n'
