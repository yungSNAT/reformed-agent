#!/usr/bin/env bash
# Exercise the workflow's classifier and required check without a runner.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -f "$tmp"/{classify,gate,output,summary}; rmdir "$tmp"' EXIT

extract() {
    awk -v name="$1" '
        { sub(/\r$/, "") }
        $0 == "      - name: " name { step = 1 }
        step && /^        run: \|$/ { body = 1; next }
        body && NF && !/^          / { exit }
        body { sub(/^          /, ""); print }
    ' .github/workflows/ci.yml > "$tmp/$2"
    test -s "$tmp/$2"
}
extract 'Classify changed paths' classify
extract 'Check required test jobs' gate
export GITHUB_OUTPUT="$tmp/output" GITHUB_STEP_SUMMARY="$tmp/summary"
git() {
    case "$1" in
        rev-parse) [[ $ROUTE_CASE != badref ]] ;;
        diff) [[ $ROUTE_CASE != baddiff ]] && printf '%s\0' "$ROUTE_CASE" ;;
        *) exit 1 ;;
    esac
}
python3() {
    [[ $* == '-m py_compile scripts/upstream_webhook_sync.py scripts/publish_automation_summary.py' && $ROUTE_CASE != bad.md ]]
}
export -f git python3

classify() {
    : > "$GITHUB_OUTPUT"
    ROUTE_CASE=$1 GITHUB_EVENT_NAME=${2:-pull_request} bash "$tmp/classify"
}
classify docs/agents/guide.md
grep -qx fast_pass=true "$GITHUB_OUTPUT"
for path in README.md crates/foo/src/lib.rs scripts/tool.sh ui-tui/index.ts unknown badref baddiff; do
    classify "$path"
    if grep -qx fast_pass=true "$GITHUB_OUTPUT"; then exit 1; fi
done
for event in push workflow_dispatch; do
    classify docs/guide.md "$event"
    if grep -qx fast_pass=true "$GITHUB_OUTPUT"; then exit 1; fi
done
if classify bad.md; then exit 1; fi
test ! -s "$GITHUB_OUTPUT"

gate() {
    FAST_PASS=$1 TEST_CORE=$2 RESULTS="success $2 $3" bash -e "$tmp/gate" > /dev/null
}
gate true skipped 'skipped skipped'
gate false success 'success success'
if gate false skipped 'skipped skipped' || gate true skipped 'failure skipped' ||
    gate true cancelled 'skipped skipped'; then exit 1; fi
