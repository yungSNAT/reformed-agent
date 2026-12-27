#!/usr/bin/env bash
# Exercise the classifier from the workflow with the checked-in desktop lockfile.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
workflow=.github/workflows/desktop-tauri.yml
tmp=$(mktemp -d)
trap 'rm -f "$tmp/classify" "$tmp/output" "$tmp/desktop/Cargo.lock"; rmdir "$tmp/desktop" "$tmp"' EXIT
mkdir "$tmp/desktop"
cp desktop/Cargo.lock "$tmp/desktop/"
awk '
    { sub(/\r$/, "") }
    /^        id: classify$/ { step = 1 }
    step && /^        run: \|$/ { body = 1; next }
    body && NF && !/^          / { exit }
    body { sub(/^          /, ""); print }
' "$workflow" > "$tmp/classify"
test "$(grep -c 'needs.changes.outputs.release !=' "$workflow")" = 3
test "$(grep -c 'needs.changes.outputs.desktop !=' "$workflow")" = 3

cd "$tmp"
export GITHUB_OUTPUT="$tmp/output"
git() {
    case "$1" in
        rev-parse) [[ $case_name != badref ]] ;;
        diff)
            [[ $case_name != baddiff ]] || return 1
            [[ "$*" == 'diff --name-only --no-renames HEAD^1 HEAD -- desktop crates Cargo.toml Cargo.lock rust-toolchain* .cargo third_party packaging/desktop tests/desktop-ui .github/workflows/desktop-tauri.yml' ]] || exit 1
            printf '%s\n' "$paths"
            ;;
        *) exit 1 ;;
    esac
}
export -f git
check() {
    local case_name=$1 expected=$2 paths=$3
    export case_name paths
    : > "$GITHUB_OUTPUT"
    GITHUB_EVENT_NAME=${4:-pull_request} bash "$tmp/classify"
    if [[ $(paste -sd, "$GITHUB_OUTPUT") != "$expected" ]]; then
        echo "Wrong desktop routing for $case_name" >&2
        cat "$GITHUB_OUTPUT" >&2
        exit 1
    fi
}

all=desktop=true,release=true
tests=desktop=true,release=false
engine=crates/hermes-tools/src/backends/file.rs
check unrelated desktop=false,release=false ''
check engine "$tests" "$engine"
check parity "$tests" $'crates/hermes-parity-tools/src/upstream_queue.rs\ncrates/hermes-parity-tools/src/upstream_queue_coverage_gen.rs'
check cli_tests "$tests" "crates/hermes-cli/tests/e2e_kanban.rs"
check core_tests "$all" "crates/hermes-core/tests/core_test.rs"
check config_tests "$all" "crates/hermes-config/tests/config_test.rs"
check cli_fixture "$all" "crates/hermes-cli/tests/fixtures/sample.json"
check mixed "$all" "$engine"$'\ndesktop/src/main.rs'
check push "$all" "$engine" push
check manual "$all" "$engine" workflow_dispatch
check renamed "$all" $'crates/hermes-tools/src/moved.rs\ncrates/hermes-config/src/old.rs'
check badref "$all" "$engine"
check baddiff "$all" "$engine"
for path in crates/hermes-{config,core}/src/lib.rs crates/hermes-tools/{Cargo.toml,build.rs} \
    Cargo.lock desktop/Cargo.lock .github/workflows/desktop-tauri.yml packaging/desktop/build.sh; do
    check "$path" "$all" "$path"
done
printf '\n[[package]]\nname = "new-local-crate"\nversion = "1.0.0"\n' >> desktop/Cargo.lock
check new_dependency "$all" "$engine"
