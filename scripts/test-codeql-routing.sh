#!/usr/bin/env bash
# Exercise the workflow's own shell step, with NUL-delimited Git output.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
workflow=.github/workflows/codeql.yml
tmp=$(mktemp -d)
trap 'rm -f "$tmp/paths" "$tmp/output" "$tmp/classify"; rmdir "$tmp"' EXIT

# The scheduler applies these rules even if the path classifier fails.
routing=$(tr -d '\r' < "$workflow")
rust_job=$(sed -n '/^  analyze-rust:/,/^    runs-on:/p' <<< "$routing")
grep -Fxq "    if: github.event_name != 'pull_request' && (github.event_name != 'push' || github.ref == 'refs/heads/main')" <<< "$rust_job" || {
    echo "Rust must run on main pushes, weekly and on demand only" >&2
    exit 1
}
grep -Fxq "  cancel-in-progress: \${{ github.event_name == 'pull_request' }}" <<< "$routing" || {
    echo "Only a newer pull request run may cancel a running scan" >&2
    exit 1
}

awk '
    { sub(/\r$/, "") }
    /^        id: classify$/ { step = 1 }
    step && /^        run: \|$/ { body = 1; next }
    body && NF && !/^          / { exit }
    body { sub(/^          /, ""); print }
' "$workflow" > "$tmp/classify"
test -s "$tmp/classify"
bash -n "$tmp/classify"
export GITHUB_OUTPUT="$tmp/output" ROUTE_PATHS="$tmp/paths"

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
    local name=$1 expected=,$2, key
    shift 2
    printf '%s\0' "$@" > "$ROUTE_PATHS"
    : > "$GITHUB_OUTPUT"
    ROUTE_CASE=$name GITHUB_EVENT_NAME=$event bash "$tmp/classify"
    for key in js_ts python actions; do
        if [[ $expected == *",$key,"* ]]; then
            echo "$key=true"
        else
            echo "$key=false"
        fi
    done | diff -u - "$GITHUB_OUTPUT" || {
        echo "Wrong CodeQL languages for $name" >&2
        exit 1
    }
}

event=pull_request
all=js_ts,python,actions
check python python scripts/publish.py
check type-stub python file.pyi
check windowed python file.pyw
check docs '' README.md docs/guide.md
check website-doc '' website/docs/user-guide/features/kanban.md
check website-ts js_ts website/sidebars.ts
check skill-shell '' optional-skills/productivity/here-now/scripts/drive.sh optional-skills/creative/kanban-video-orchestrator/assets/setup.sh.tmpl skills/foo/setup.sh skills/foo/setup.sh.tmpl
check skill-py python optional-skills/mcp/foo/diagnose.py
check skill-rs '' optional-skills/foo/helper.rs
check skill-unknown "$all" optional-skills/foo/unknown.bin
check under-docs python docs/example.py
check docs-rs '' docs/foo.rs
check docs-js js_ts docs/foo.js
check whitespace python $'plugins/test name\nfile.py'
check mixed js_ts,python lib/main.rs index.ts script.py
check rust-only '' crates/app/src/main.rs Cargo.toml Cargo.lock rust-toolchain.toml .cargo/config.toml
check root-build '' build.rs
check crate-build '' crates/tools/build.rs
check renamed python before.py after.md
check deleted python old/module.py
check other-workflow actions .github/workflows/prerelease.yml
check workflow "$all" "$workflow"
check unknown "$all" changed.lock
check badref "$all" unrelated.md
check baddiff "$all" unrelated.md
for event in push schedule workflow_dispatch; do
    check "$event" "$all" README.md
done
