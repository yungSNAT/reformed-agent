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
check "empty" 0 "$(word_count "")"
check "two words" 2 "$(word_count "one two")"
check "extra spaces" 2 "$(word_count "one   two")"
check "mixed whitespace" 3 "$(word_count "one	two
three")"
printf 'ok count_words_whitespace\n'
