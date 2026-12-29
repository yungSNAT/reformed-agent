#!/usr/bin/env bash
# The new image can still be busy just after hdiutil create returns.
set -euo pipefail

verify_dmg() {
  local attempt status result
  for attempt in 1 2 3; do
    status=0
    result=$(hdiutil verify "$1" 2>&1) || status=$?
    printf '%s\n' "$result"
    if (( status == 0 )); then return 0; fi
    if (( attempt == 3 )) || [[ "$result" != *"Resource temporarily unavailable"* ]]; then
      return "$status"
    fi
    sleep "$attempt"
  done
}

if [[ "$1" != --self-test ]]; then
  verify_dmg "$1"
  exit
fi

# Each simulated wait lets the next attempt see a new result.
hdiutil() {
  [[ $# == 2 && $1 == verify && $2 == 'test image.dmg' ]] || return 2
  if (( busy > 0 )); then
    echo 'hdiutil: verify failed - Resource temporarily unavailable' >&2
    return 35
  fi
  return "$final"
}
sleep() {
  waits+="$1"
  busy=$((busy - 1))
}
check() {
  local busy=$1 final=$2 waits='' code=0
  verify_dmg 'test image.dmg' >/dev/null || code=$?
  if [[ "$code" != "$3" || "$waits" != "$4" ]]; then
    echo "Expected status $3 and waits '$4', got $code and '$waits'" >&2
    return 1
  fi
}
check 0 0 0 ''
check 1 0 0 1
check 2 0 0 12
check 3 0 35 12
check 0 74 74 ''
check 1 74 74 1
