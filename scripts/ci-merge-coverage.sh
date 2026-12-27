#!/usr/bin/env bash
# Joins the line coverage of the LCOV reports given into 1 report on standard
# output, with 1 record a file. A line's hits are the sum of its hits in each
# report. Codecov and the SonarCloud reader use no other records without branches.
set -euo pipefail
for report in "$@"; do
  # A whole report ends with end_of_record.
  if [[ $(tail -n 1 "$report") != end_of_record ]]; then
    echo "::error::$report is empty or cut off." >&2
    exit 1
  fi
done
awk -F'[:,]' '
  $1 == "SF" {
    file = $0
    if (!(file in last)) { files[++count] = file; last[file] = 0 }
  }
  $1 == "DA" {
    hits[file, $2] += $3
    if ($2 + 0 > last[file]) last[file] = $2 + 0
  }
  END {
    for (i = 1; i <= count; i++) {
      file = files[i]
      print file
      for (line = 1; line <= last[file]; line++)
        if ((file, line) in hits) printf "DA:%d,%.0f\n", line, hits[file, line]
      print "end_of_record"
    }
  }
' "$@"
