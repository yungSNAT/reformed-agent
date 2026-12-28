#!/usr/bin/env bash
# Joins the line coverage of the LCOV reports given into 1 report on standard
# output, with 1 record a file. Sum each line's hits up to the reader's u64
# limit. An invalid input fails the join, even if the sum would be capped.
set -euo pipefail
for report in "$@"; do
  # A whole report ends with end_of_record.
  if [[ $(tail -n 1 "$report") != end_of_record ]]; then
    echo "::error::$report is empty or cut off." >&2
    exit 1
  fi
done
awk -F'[:,]' '
  function invalid() {
    printf "::error::Invalid or overflowing LCOV hit count in %s at record %d.\n", FILENAME, FNR > "/dev/stderr"
    failed = 1
    exit 1
  }
  # A double rounds counts near u64::MAX to 2^64. Add large counts in
  # decimal parts so both the digits and the carry are exact.
  function overflow(high, low) {
    return high > 18446744073 || (high == 18446744073 && low > 709551615)
  }
  function add(a, b,    high, low) {
    # The reader accepts zero padding. Bound the significant digits only.
    sub(/^0+/, "", b)
    if (length(b) > 20) invalid()
    if (length(a) < 16 && length(b) < 16) return sprintf("%.0f", a + b)
    a = "000000000" a
    b = "000000000" b
    low = substr(b, length(b) - 8) + 0
    high = substr(b, 1, length(b) - 9) + 0
    if (overflow(high, low)) invalid()
    low += substr(a, length(a) - 8)
    high += substr(a, 1, length(a) - 9) + int(low / 1e9)
    low %= 1e9
    if (overflow(high, low)) {
      capped++
      return "18446744073709551615"
    }
    return high ? sprintf("%.0f%09d", high, low) : sprintf("%d", low)
  }
  $1 == "SF" {
    file = $0
    if (!(file in last)) { files[++count] = file; last[file] = 0 }
  }
  $0 == "end_of_record" { file = "" }
  $1 == "DA" {
    # The Rust reader expects exactly a positive line number and a u64 count.
    line = $2 + 0
    if (!file || $0 !~ /^DA:[0-9]+,[0-9]+$/ || !line || line > 4294967295) invalid()
    hits[file, line] = add(hits[file, line], $3)
    if (line > last[file]) last[file] = line
  }
  END {
    if (failed) exit 1
    if (capped) printf "::warning::Capped %d LCOV hit sums at u64::MAX.\n", capped > "/dev/stderr"
    for (i = 1; i <= count; i++) {
      file = files[i]
      print file
      for (line = 1; line <= last[file]; line++)
        if ((file, line) in hits) printf "DA:%d,%s\n", line, hits[file, line]
      print "end_of_record"
    }
  }
' "$@"
