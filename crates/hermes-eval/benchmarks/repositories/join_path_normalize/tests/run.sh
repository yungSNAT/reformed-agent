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
check "slashes" "root/child" "$(join_path "root/" "/child")"
check "plain" "root/child" "$(join_path "root" "child")"
check "empty left" "child" "$(join_path "" "/child")"
check "nested" "a/b/c/d" "$(join_path "a/b/" "c/d")"
printf 'ok join_path_normalize\n'
