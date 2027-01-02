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
check "plain" "abc" "$(csv_field "abc")"
check "comma" '"a,b"' "$(csv_field "a,b")"
check "quote" '"a""b"' "$(csv_field 'a"b')"
check "comma and quote" '"a,""b"""' "$(csv_field 'a,"b"')"
printf 'ok csv_quote_escape\n'
