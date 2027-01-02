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
check "attempt 1" 1 "$(retry_delay 1 30)"
check "attempt 3" 4 "$(retry_delay 3 30)"
check "attempt 10 cap" 30 "$(retry_delay 10 30)"
check "custom cap" 5 "$(retry_delay 5 5)"
printf 'ok retry_delay_cap\n'
