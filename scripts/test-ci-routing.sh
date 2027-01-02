#!/usr/bin/env bash
# Exercise the workflow's classifier and required check without a runner.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -f "$tmp"/{classify,gate,output,summary,docs}; rmdir "$tmp"' EXIT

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
extract 'Docs/metadata fast-pass check' docs
extract 'Check required test jobs' gate

routing=$(tr -d '\r' < .github/workflows/ci.yml)
grep -Fxq "  group: ci-\${{ github.event_name }}-\${{ github.event.pull_request.number || github.sha }}" <<< "$routing" || {
    echo "Each ci push needs its own concurrency group" >&2
    exit 1
}
grep -Fxq "  cancel-in-progress: \${{ github.event_name == 'pull_request' }}" <<< "$routing" || {
    echo "Only a newer pull request run may cancel a running ci build" >&2
    exit 1
}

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
grep -qx rust_changed=false "$GITHUB_OUTPUT"
grep -qx ci_script_changed=false "$GITHUB_OUTPUT"
for path in README.md crates/foo/src/lib.rs clippy.toml crates/hermes-agent/clippy.toml sgconfig.yml .ast-grep/rules/no-ai-stubs.yml scripts/check-ai-lints.sh scripts/tool.sh ui-tui/index.ts unknown badref baddiff; do
    classify "$path"
    grep -Eq '^(rust_changed|ci_script_changed)=true$' "$GITHUB_OUTPUT"
done
for path in clippy.toml crates/hermes-agent/clippy.toml scripts/check-ai-lints.sh; do
    classify "$path"
    grep -qx rust_changed=true "$GITHUB_OUTPUT"
done
for path in sgconfig.yml .ast-grep/rules/no-ai-stubs.yml scripts/check-ai-lints.sh; do
    classify "$path"
    grep -qx ci_script_changed=true "$GITHUB_OUTPUT"
done
for path in ui-tui/index.ts crates/hermes-cli/src/commands/command_catalog.rs; do
    classify "$path"
    grep -qx rust_changed=true "$GITHUB_OUTPUT"
    grep -qx ui_tui=true "$GITHUB_OUTPUT"
done
classify crates/foo/src/lib.rs
grep -qx ui_tui=false "$GITHUB_OUTPUT"
for event in push workflow_dispatch; do
    classify docs/guide.md "$event"
    grep -qx rust_changed=true "$GITHUB_OUTPUT"
done
ROUTE_CASE=docs.md bash -e "$tmp/docs"
if ROUTE_CASE=bad.md bash -e "$tmp/docs"; then exit 1; fi

gate() {
    GITHUB_EVENT_NAME=${5:-pull_request} CLASSIFIER=${4:-success} FAST_PASS=$1 RESULTS="$2 $3" \
        bash -e "$tmp/gate" > /dev/null
}
gate true skipped 'skipped skipped'
gate false success 'success success'
for event in push workflow_dispatch; do
    gate false success 'success success' skipped "$event"
    if gate false success 'skipped success' skipped "$event" ||
        gate false success 'success skipped' skipped "$event" ||
        gate false skipped 'success success' skipped "$event"; then exit 1; fi
done
if gate false success 'success success' skipped || gate true success 'skipped skipped'; then exit 1; fi
if gate false skipped 'skipped skipped' || gate true skipped 'failure skipped' ||
    gate false skipped 'skipped skipped' failure || gate true cancelled 'skipped skipped'; then exit 1; fi
