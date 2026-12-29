#!/usr/bin/env bash
# Exercise the actual plan, test command and report join in an isolated directory.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tmp=$(mktemp -d)
trap 'rm -f "$tmp"/{plan,measure-head,join,error,output,ci-linux-coverage.sh,coverage-rust.lcov,scripts/ci-{linux,merge}-coverage.sh,half-{1,2}/coverage-rust.lcov}; rmdir "$tmp"/{scripts,half-1,half-2} "$tmp"' EXIT
mkdir "$tmp"/{scripts,half-1,half-2}
for id in plan measure-head join; do
    awk -v id="$id" '
        { sub(/\r$/, "") }
        $0 == "        id: " id { step = 1 }
        step && /^        run: \|$/ { body = 1; next }
        body && NF && !/^          / { exit }
        body { sub(/^          /, ""); print }
    ' .github/workflows/sonar-pr.yml > "$tmp/$id"
    test -s "$tmp/$id"
    bash -n "$tmp/$id"
done
cp scripts/ci-merge-coverage.sh "$tmp/scripts/"
cd "$tmp"
export RUNNER_TEMP="$tmp" BASE_SHA=base GITHUB_OUTPUT="$tmp/output"
unset SLICE

git() {
    case "$*" in
        'diff --quiet base HEAD -- scripts/ci-linux-coverage.sh scripts/ci-merge-coverage.sh') return "${HELPERS:-0}" ;;
        'diff --quiet base...HEAD -- .github/sonar/*.rs desktop/ui/app.js') return "${MIXED:-0}" ;;
        'diff --quiet base...HEAD -- crates/*.rs') return "${RUST:-1}" ;;
        'diff --quiet base...HEAD -- scripts/ci-linux-coverage.sh') return "$DIFF_STATUS" ;;
        'show base:scripts/ci-linux-coverage.sh')
            [[ $SHOW_STATUS == 0 ]] || return "$SHOW_STATUS"
            echo 'echo base' ;;
        *) return 99 ;;
    esac
}
export -f git

check() {
    local label=$1 expected=$2 text=$3 code=0
    DIFF_STATUS=${4:-99} SHOW_STATUS=${5:-99} bash -e measure-head > output 2> error || code=$?
    if [[ $code != "$expected" || $(cat output) != "$text" ]]; then
        echo "$label: expected $expected ($text), got $code ($(cat output))" >&2
        cat error >&2
        exit 1
    fi
}

# Missing or changed helpers, mixed coverage and non-Rust PRs stay serial.
plan() {
    : > output
    bash -e plan
    [[ $(cat output) == "$1" ]]
}
plan ''
cat > scripts/ci-linux-coverage.sh <<'MEASURE'
echo "head${1:+ $1}"
MEASURE
plan split=true
HELPERS=1 plan ''
MIXED=1 plan ''
RUST=0 plan ''
if RUST=128 bash -e plan; then exit 1; fi
check current 0 head
SLICE=1/2 check first 0 'head 1/2'
SLICE=2/2 check second 0 'head 2/2'
echo 'exit 17' > scripts/ci-linux-coverage.sh
check failed-build 17 ''
SLICE=2/2 check failed-half 17 ''
rm scripts/ci-linux-coverage.sh
check older-branch 0 base 0 0
check deletion 1 '' 1 0
grep -q '^::error::.*scripts/ci-linux-coverage.sh' error
check invalid-ref 128 '' 128 0
check missing-script 128 '' 0 128

# The final report requires 2 complete inputs, even when only one covered a line.
printf '%s\n' 'SF:src/lib.rs' 'DA:2,0' 'DA:3,1' end_of_record > half-1/coverage-rust.lcov
if bash -e join 2>error; then exit 1; fi
printf '%s\n' 'SF:src/lib.rs' end_of_record > half-2/coverage-rust.lcov
if bash -e join 2>error; then exit 1; fi
printf '%s\n' 'SF:src/lib.rs' 'DA:2,1' > half-2/coverage-rust.lcov
if bash -e join 2>error; then exit 1; fi
for bad in 'DA:1,2,extra' 'DA:1:2' 'DA:2,3:4' 'DA:0,1' 'DA:000,1' 'DA:4294967296,1' 'DA:1,00018446744073709551616'; do
    printf '%s\n' 'SF:src/lib.rs' "$bad" end_of_record > half-2/coverage-rust.lcov
    if bash -e join 2>error; then exit 1; fi
    [[ ! -s coverage-rust.lcov ]]
done
# Match padded lines to their unpadded counterparts without rounding the count.
printf '%s\n' 'SF:src/lib.rs' 'DA:02,000000000000000000000001' 'DA:003,000000000000000000000000' end_of_record > half-2/coverage-rust.lcov
bash -e join
printf '%s\n' 'SF:src/lib.rs' 'DA:2,1' 'DA:3,1' end_of_record | cmp - coverage-rust.lcov
