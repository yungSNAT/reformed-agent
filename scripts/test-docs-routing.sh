#!/usr/bin/env bash
# Exercise the docs.yml settings classifier with NUL-delimited Git output.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
workflow=.github/workflows/docs.yml
tmp=$(mktemp -d)
trap 'rm -f "$tmp/paths" "$tmp/output" "$tmp/summary" "$tmp/classify"; rmdir "$tmp"' EXIT

awk '
    { sub(/\r$/, "") }
    /^        id: classify$/ { step = 1 }
    step && /^        run: \|$/ { body = 1; next }
    body && NF && !/^          / { exit }
    body { sub(/^          /, ""); print }
' "$workflow" > "$tmp/classify"
test -s "$tmp/classify"
bash -n "$tmp/classify"
export GITHUB_OUTPUT="$tmp/output" GITHUB_STEP_SUMMARY="$tmp/summary" ROUTE_PATHS="$tmp/paths"

git() {
    if [[ "$*" == 'rev-parse --verify --quiet HEAD^2' ]]; then
        [[ $ROUTE_CASE != badref ]]
        return
    fi
    [[ "$*" == 'diff --name-only --no-renames -z HEAD^1 HEAD' ]] || exit 1
    [[ $ROUTE_CASE != baddiff ]] || return 1
    cat "$ROUTE_PATHS"
}
export -f git

check() {
    local name=$1 expected=$2
    shift 2
    if (( $# )); then
        printf '%s\0' "$@" > "$ROUTE_PATHS"
    else
        : > "$ROUTE_PATHS"
    fi
    : > "$GITHUB_OUTPUT"
    : > "$GITHUB_STEP_SUMMARY"
    ROUTE_CASE=$name GITHUB_EVENT_NAME=$event bash "$tmp/classify"
    if [[ "$(cat "$GITHUB_OUTPUT")" != "run_settings=$expected" ]]; then
        echo "Wrong docs settings routing for $name: got $(cat "$GITHUB_OUTPUT"), want run_settings=$expected" >&2
        exit 1
    fi
}

event=pull_request
check optional-skill false optional-skills/blockchain/evm/scripts/evm_client.py optional-skills/creative/hyperframes/SKILL.md
check bundled-skill false skills/productivity/foo/SKILL.md skills/productivity/google-workspace/SKILL.md
check generated-skill-page false website/docs/user-guide/skills/bundled/foo.md
check website-ui false website/src/pages/index.tsx website/sidebars.ts website/static/img/logo.svg llms.txt
check guide-doc true website/docs/user-guide/features/kanban.md
check docs-entry-bare true website/docs
check skills-index-page true website/docs/user-guide/skills.md
check slash-commands-page true website/docs/reference/slash-commands.md
check exceptions true docs/architecture/documented-settings-exceptions.txt
check installer true scripts/install.sh
check plugin true plugins/platforms/photon/sidecar/domutils-compat/index.js
check rust-code true crates/hermes-parity-tools/src/lib.rs
check workflow true .github/workflows/docs.yml
check test-script true scripts/test-docs-routing.sh
check mixed true optional-skills/foo/SKILL.md website/docs/user-guide/docker.md
check empty-diff true
check badref true optional-skills/foo/SKILL.md
check baddiff true optional-skills/foo/SKILL.md
for event in push workflow_dispatch; do
    check "$event" true optional-skills/foo/SKILL.md
done
