#!/usr/bin/env bash
# Exercise the workflow's own shell step, with NUL-delimited Git output.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
workflow=.github/workflows/codeql.yml
tmp=$(mktemp -d)
trap 'rm -f "$tmp"/{paths,output,classify,rust-load,rust-stop,stat,meminfo,cpuinfo,hardware}; rmdir "$tmp"' EXIT

# The scheduler applies these rules even if the path classifier fails.
routing=$(tr -d '\r' < "$workflow")
job_header() {
    sed -n "/^  $1:/,/^    runs-on:/p" <<< "$routing"
}
grep -Fxq "    if: github.event_name == 'pull_request' && !github.event.pull_request.draft" <<< "$(job_header changes)" || {
    echo "Only non-draft pull requests need a language classifier" >&2
    exit 1
}
# An explicit status check lets these scans run when their dependency was skipped.
for job in analyze-js-ts analyze-python analyze-actions; do
    header=$(job_header "$job")
    if [[ $header != *'!cancelled() &&'* || $header != *"(github.event_name != 'pull_request' ||"* ]]; then
        echo "$job must still run without a classifier outside pull requests" >&2
        exit 1
    fi
done
grep -Fxq "    if: github.event_name != 'pull_request' && (github.event_name != 'push' || github.ref == 'refs/heads/main')" <<< "$(job_header analyze-rust)" || {
    echo "Rust must run on main pushes, weekly and on demand only" >&2
    exit 1
}
grep -Fxq "  group: codeql-\${{ github.event_name }}-\${{ github.event.pull_request.number || github.sha }}" <<< "$routing" || {
    echo "Each CodeQL push needs its own concurrency group" >&2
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
    ROUTE_CASE=$name bash "$tmp/classify"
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
check mixed-unknown "$all" main.rs unknown.bin docs/readme.md
check badref "$all" unrelated.md
check baddiff "$all" unrelated.md

# Feed two snapshots to the manual job's reporter. CPU is a delta across
# all cores. Memory excludes reclaimable space, as reported by MemAvailable.
sample=$(sed -n '/^      - name: Sample Rust runner usage$/,/^      - name: Perform CodeQL Analysis$/s/^          //p' <<< "$routing")
report=$(sed -n '/^      - name: Report Rust runner usage$/,/^  [a-z]/s/^          //p' <<< "$routing")
[[ -n $sample && -n $report ]]
export RUNNER_TEMP="$tmp"
missing=$(bash -euc "$report")
grep -q '^::warning::' <<< "$missing"
rm -f "$tmp/rust-stop"
printf 'processor\t: 0\nmodel name\t: Example CPU\nprocessor\t: 1\nmodel name\t: Example CPU\n' > "$tmp/cpuinfo"
printf 'cpu 20 3 22 40 5 2 3 5 2 1\n' > "$tmp/stat"
printf 'MemTotal: 16777216 kB\nMemAvailable: 11264000 kB\n' > "$tmp/meminfo"
sample=${sample//\/proc\//"\$RUNNER_TEMP/"}
sample=${sample/'sleep 5'/break}
bash -euc "$sample"$'\nwait' > "$tmp/hardware"
grep -Fxq 'rust-runner cpus=2 model=Example CPU' "$tmp/hardware"
grep -Eq '^[0-9]+ 50 100 16384 11000$' "$tmp/rust-load"
printf '105 150 300 16384 10240\n' >> "$tmp/rust-load"
grep -Fxq 'rust-usage 105 cpu=50.0% memory=6144/16384 MiB' <<< "$(bash -euc "$report")"
test -e "$tmp/rust-stop"
