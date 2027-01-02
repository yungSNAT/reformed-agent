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
check "sum_to 0" 0 "$(sum_to 0)"
check "sum_to 1" 1 "$(sum_to 1)"
check "sum_to 5" 15 "$(sum_to 5)"
printf 'ok range_sum_off_by_one\n'
