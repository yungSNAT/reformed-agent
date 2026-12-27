#!/usr/bin/env bash
# Both Linux jobs must measure their checked-out workspace with the same settings.
# With a share such as 1/2, run only that slice of the tests. Otherwise run them all.
export REFORMED_TEST_REQUIRE_ENGINE=1
set -euo pipefail
tools=$(mktemp -d "$RUNNER_TEMP/coverage.XXXXXXXX")
sysroot=$(rustc --print sysroot)
host=$(rustc -vV | sed -n 's/^host: //p')
export REAL_LLVM="$sysroot/lib/rustlib/$host/bin"
export PROFILES="$PWD/target/llvm-cov-target"
export LLVM_PROFDATA="$tools/llvm-profdata" LLVM_COV="$tools/llvm-cov"

# Record names, sizes, modification times and inodes before the merge.
cat > "$tools/inventory" <<'INVENTORY'
set -euo pipefail
find "$PROFILES" -maxdepth 1 -type f -name '*.profraw' -printf '%p\t%s\t%T@\t%i\n' | LC_ALL=C sort
INVENTORY
cat > "$tools/verify" <<'VERIFY'
set -euo pipefail
dir=${0%/*}
bash "$dir/inventory" > "$dir/after"
if [[ ! -s "$dir/before" ]]; then
  echo "::error::No raw profiles were recorded before the merge." >&2
  exit 1
fi
diff -U0 "$dir/before" "$dir/after"
shopt -s nullglob
lists=("$PROFILES"/*-profraw-list)
if ((${#lists[@]} != 1)); then
  echo "::error::Expected one profile list, found ${#lists[@]}." >&2
  exit 1
fi
LC_ALL=C sort < "${lists[0]}" > "$dir/merged"
cut -f1 "$dir/before" > "$dir/expected"
diff -U0 "$dir/expected" "$dir/merged"
VERIFY

# Check the guard on a private fixture before starting the workspace.
(
  export PROFILES="$tools/fixture"
  mkdir "$PROFILES"
  list="$PROFILES/example-profraw-list"
  file="$PROFILES/example.profraw"
  reject() {
    if bash "$tools/verify" >/dev/null 2>&1; then
      echo "::error::Profile check accepted $1"
      exit 1
    fi
  }
  touch "$list"
  bash "$tools/inventory" > "$tools/before"
  reject 'an empty inventory'
  echo profile > "$file"
  bash "$tools/inventory" > "$tools/before"
  reject 'an unlisted profile'
  echo "$file" > "$list"
  bash "$tools/verify"
  cp "$list" "$PROFILES/extra-profraw-list"
  reject 'multiple input lists'
  mv "$PROFILES/extra-profraw-list" "$PROFILES/late.profraw"
  reject 'a late profile'
  mv "$PROFILES/late.profraw" "$tools/late"
  echo changed >> "$file"
  reject 'a changed profile'
)

cat > "$LLVM_PROFDATA" <<'TIMER'
#!/usr/bin/env bash
set -euo pipefail
tool=${0##*/}
dir=${0%/*}
case "$tool:${1-}" in
  llvm-profdata:merge) bash "$dir/inventory" > "$dir/before" ;;
  llvm-cov:export) ;;
  *) exec "$REAL_LLVM/$tool" "$@" ;;
esac
start=$(date +%s%3N)
rc=0
"$REAL_LLVM/$tool" "$@" || rc=$?
echo "$tool $1 took $(( $(date +%s%3N) - start )) ms (exit $rc)" >> "$dir/times"
exit "$rc"
TIMER
chmod +x "$LLVM_PROFDATA"
ln "$LLVM_PROFDATA" "$LLVM_COV"

with_timings() (
  trap 'cat "$tools/times"' EXIT
  "$@"
)
verify_timings() {
  if [[ $(cut -d' ' -f1,2 "$tools/times") != $'llvm-profdata merge\nllvm-cov export' ]]; then
    echo "::error::Expected one llvm-profdata merge followed by one llvm-cov export." >&2
    return 1
  fi
}

# A failed suite must emit completed timings and remain a failure.
printf '%s\n' 'llvm-profdata merge' 'llvm-profdata merge' > "$tools/times"
if with_timings false > "$tools/probe"; then exit 1; fi
cmp "$tools/times" "$tools/probe"
if verify_timings 2>/dev/null; then
  echo "::error::Timing check accepted a second merge instead of an export." >&2
  exit 1
fi

: > "$tools/times"
with_timings xvfb-run -a cargo llvm-cov nextest --locked --workspace --no-fail-fast --lcov --output-path coverage-rust.lcov \
  ${1:+--partition "slice:$1"} 2>&1 | tee "$RUNNER_TEMP/reformed-coverage.log"

verify_timings
bash "$tools/verify"
echo "Verified $(wc -l < "$tools/merged") raw profiles."
