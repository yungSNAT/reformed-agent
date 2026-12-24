#!/usr/bin/env bash
# Exercise the PR workflow's actual coverage step in a temporary checkout.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
tmp=$(mktemp -d)
trap 'rm -f "$tmp"/{measure,error,output,ci-linux-coverage.sh,scripts/ci-linux-coverage.sh}; rmdir "$tmp/scripts" "$tmp"' EXIT
awk '
    { sub(/\r$/, "") }
    /^        id: measure-head$/ { step = 1 }
    step && /^        run: \|$/ { body = 1; next }
    body && NF && !/^          / { exit }
    body { sub(/^          /, ""); print }
' .github/workflows/sonar-pr.yml > "$tmp/measure"
test -s "$tmp/measure"
bash -n "$tmp/measure"
cd "$tmp"
mkdir scripts
export RUNNER_TEMP="$tmp" BASE_SHA=base

git() {
    case "$*" in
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
    DIFF_STATUS=${4:-99} SHOW_STATUS=${5:-99} bash -e measure > output 2> error || code=$?
    if [[ $code != "$expected" || $(cat output) != "$text" ]]; then
        echo "$label: expected $expected ($text), got $code ($(cat output))" >&2
        cat error >&2
        exit 1
    fi
}

echo 'echo head' > scripts/ci-linux-coverage.sh
check current 0 head
echo 'exit 17' > scripts/ci-linux-coverage.sh
check failed-build 17 ''
rm scripts/ci-linux-coverage.sh
check older-branch 0 base 0 0
check deletion 1 '' 1 0
grep -q '^::error::.*scripts/ci-linux-coverage.sh' error
check invalid-ref 128 '' 128 0
check missing-script 128 '' 0 128
