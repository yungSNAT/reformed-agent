#!/usr/bin/env bash
# Exercise the actual platform selector offline, including both sides of the hand-off.
set -euo pipefail
cd "$(dirname "$0")/.."

routing=$(tr -d '\r' < .github/workflows/ci-ready.yml)
grep -Fxq "  group: ci-ready-\${{ github.event_name }}-\${{ github.event.pull_request.number || github.sha }}" <<< "$routing" || {
    echo "Each ci-ready push needs its own concurrency group" >&2
    exit 1
}
grep -Fxq "  cancel-in-progress: \${{ github.event_name == 'pull_request' }}" <<< "$routing" || {
    echo "Only a newer pull request run may cancel a running ci-ready build" >&2
    exit 1
}

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
export FIXTURE="$tmp" GITHUB_OUTPUT="$tmp/output" GITHUB_STEP_SUMMARY="$tmp/summary"
export PR_NUMBER=42 GITHUB_REPOSITORY=example/project
export HEAD_SHA=aaaaaaaabbbbbbbbccccccccddddddddeeeeeeee
export BASE_SHA=1111111122222222333333334444444455555555
export GITHUB_SHA=0000000011111111222222223333333344444444
export TREE=ffffffffeeeeeeeeddddddddccccccccbbbbbbbb
export BUILD_MODE=true-false GATEWAY=false MAC_GATEWAY=false
export EXPECT="-draft-$PR_NUMBER-$BASE_SHA-$HEAD_SHA-$TREE-$BUILD_MODE"

git() {
    case "$*" in
        'rev-parse --verify HEAD') [[ ${FAIL_HEAD:-false} == false ]] && echo "${ACTUAL_HEAD:-$GITHUB_SHA}" ;;
        'rev-parse --verify HEAD^1') [[ ${FAIL_P1:-false} == false ]] && echo "${MERGE_BASE:-$BASE_SHA}" ;;
        'rev-parse --verify HEAD^2') [[ ${FAIL_P2:-false} == false ]] && echo "${ACTUAL_P2:-$HEAD_SHA}" ;;
        'rev-parse --verify HEAD^{tree}') echo "$TREE" ;;
        'diff --quiet HEAD^2 HEAD') [[ ${DRIFT:-false} == false ]] ;;
        'diff --quiet HEAD^1 HEAD -- .github/sonar/*.rs') [[ ${READER:-false} == false ]] ;;
        'diff --quiet HEAD^1 HEAD -- crates/*.rs scripts/ci-linux-coverage.sh') [[ ${RUST:-false} == false ]] ;;
        *) return 1 ;;
    esac
}

gh() {
    case "$1 $2" in
        'api repos/example/project/actions/workflows/'*'.yml/runs?'*)
            [[ $2 == "repos/example/project/actions/workflows/${WORKFLOW:-ci-ready}.yml/runs?"* ]] || return 1
            cat "$FIXTURE/runs" ;;
        'api repos/example/project/actions/runs/'*'/jobs?per_page=100')
            local id=${2#repos/example/project/actions/runs/}
            id=${id%/jobs?per_page=100}
            if [[ -f "$FIXTURE/jobs-$id" ]]; then
                cat "$FIXTURE/jobs-$id"
            elif [[ $id == 123 ]]; then
                cat "$FIXTURE/jobs"
            else
                return 1
            fi ;;
        'run download')
            [[ $4 == --repo && $5 == example/project && $6 == --name &&
               $8 == --dir && $IS_DRAFT == false ]] || return 1
            if [[ $3 == 125 ]]; then
                mkdir -p "$9"
                printf 'SF:src/file.rs\n' > "$9/coverage-rust-windows.lcov"
                printf 'SF:src/file.rs\n' > "$9/coverage-rust-macos.lcov"
                printf 'SF:src/file.rs\n' > "$9/coverage-rust-macos-reply.lcov"
                return
            fi
            [[ $3 == 123 ]] || return 1
            if [[ $7 == coverage-rust ]]; then
                mkdir -p "$9"
                cp "$FIXTURE/fixture.lcov" "$9/coverage-rust.lcov"
                return
            fi
            local os
            case "$7" in
                "coverage-rust-windows-cli$EXPECT") os=windows-cli ;;
                "coverage-rust-windows-libraries$EXPECT") os=windows-libraries ;;
                "coverage-rust-macos$EXPECT") os=macos ;;
                *) return 1 ;;
            esac
            mkdir -p "$9"
            cp "$FIXTURE/$os/"*.lcov "$9/"
            ;;
        *) return 1 ;;
    esac
}
export -f git gh

check() {
    : > "$GITHUB_OUTPUT"
    RUNNER_TEMP=$(mktemp -d "$tmp/runner.XXXXXX")
    export RUNNER_TEMP
    IS_DRAFT=$1 bash scripts/ci-ready-platforms.sh "${WORKFLOW:-ci-ready}"
    if [[ $(cat "$GITHUB_OUTPUT") != "$2" ]]; then
        echo "Unexpected platform decision for $3" >&2
        cat "$GITHUB_OUTPUT" >&2
        exit 1
    fi
}
check true "early=$EXPECT"$'\nworkspace=true' workflow
RUST=true check true "early=$EXPECT" rust
RUST=true DRIFT=true check true "early=$EXPECT"$'\nworkspace=true' changed-base
RUST=true READER=true check true "early=$EXPECT"$'\nworkspace=true' reader-records
PR_NUMBER=incorrect check true '' bad-pr
HEAD_SHA=missing check true '' bad-head
BASE_SHA=missing check true '' bad-base
OTHER_BASE=2222222233333333444444445555555566666666
OTHER_EXPECT="-draft-$PR_NUMBER-$OTHER_BASE-$HEAD_SHA-$TREE-$BUILD_MODE"
MERGE_BASE=invalid check true '' bad-merge-base
FAIL_HEAD=true check true '' missing-head
FAIL_P1=true check true '' missing-merge-base
FAIL_P2=true check true '' missing-head-parent
ACTUAL_HEAD=$BASE_SHA check true '' wrong-github-sha
ACTUAL_P2=$BASE_SHA check true '' wrong-head-parent
# When main advances between the PR webhook snapshot and merge commit, HEAD^1 is the tested base.
MERGE_BASE=$OTHER_BASE check true "early=$OTHER_EXPECT"$'\nworkspace=true' moved-base-draft
RUST=true MERGE_BASE=$OTHER_BASE check true "early=$OTHER_EXPECT" moved-base-draft-rust
mkdir "$tmp/windows-cli" "$tmp/windows-libraries" "$tmp/macos"
for report in "$tmp"/windows-{cli,libraries}/coverage-rust-windows.lcov "$tmp/macos/coverage-rust-macos"{,-reply}.lcov; do
    printf 'SF:src/file.rs\r\nDA:1,1\r\nend_of_record\r\n' > "$report"
done
jq -n '{
    workflow_runs: [{id: 123, path: ".github/workflows/ci-ready.yml", status: "completed", conclusion: "success", event: "pull_request",
        head_sha: env.HEAD_SHA, head_repository: {full_name: env.GITHUB_REPOSITORY}, run_attempt: 1,
        pull_requests: [{number: 42, base: {sha: env.BASE_SHA}, head: {sha: env.HEAD_SHA}}]}]
}' > "$tmp/good-runs"
jq -n '
    def job($name; $steps): {name: $name, conclusion: "success", run_id: 123, run_attempt: 1, head_sha: env.HEAD_SHA,
        steps: [$steps[] | {name: ., conclusion: "success"}]};
    {total_count: 10, jobs: [
        job("windows-test"; ["Require both Windows halves"]),
        job("macos-test"; ["Native tests with line coverage", "Reply recovery and media cache tests with line coverage",
            "Native documentation tests", "Keep the macOS coverage reports", "Token store key in Keychain",
            "Webhook launchd lifecycle", "Write guard, update, home selection, backup and linked-home tests", "Plugin provenance tests"]),
        job("macos-build (macos-latest, aarch64-apple-darwin)"; ["Pass the required check without a Mac"]),
        job("macos-build (macos-latest, x86_64-apple-darwin)"; ["Check hermes"]),
        (("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "x86_64-unknown-linux-musl", "x86_64-pc-windows-gnu") |
            job("cross-build (\(.))"; ["Cross build hermes"])),
        job("windows-half (cli)"; ["Native tests with line coverage", "Keep the Windows coverage report"]),
        job("windows-half (libraries)"; ["Native tests with line coverage", "Keep the Windows coverage report",
            "Native documentation tests", "Token store key in Credential Manager by default"])]}' > "$tmp/good-jobs"
cp "$tmp/good-jobs" "$tmp/jobs"
printf 'invalid response\n' > "$tmp/runs"
check false '' unavailable 2>/dev/null
for edit in '.path="other"' '.pull_requests[0].head.sha="other"' 'del(.pull_requests)' '.head_sha="other"' '.head_repository.full_name="fork/project"' '.event="push"' \
    '.pull_requests[0].base.sha="old"' '.pull_requests[0].base.sha=null' 'del(.pull_requests[0].base.sha)' '.pull_requests[0].number=43' '.status="in_progress"' \
    '.conclusion="failure"' '.run_attempt=2' '.id="invalid"'; do
    jq ".workflow_runs[0] |= ($edit)" "$tmp/good-runs" > "$tmp/runs"
    check false '' "$edit"
done
cp "$tmp/good-runs" "$tmp/runs"
for edit in '.jobs[0].conclusion="skipped"' '.jobs[1].conclusion="cancelled"' \
    '.jobs[2].conclusion="failure"' '.jobs[4]=.jobs[5]' '.total_count=9' \
    '.jobs[0].run_attempt=2' '.jobs[1].head_sha="other"' '.jobs[2].run_id=100' \
    '.jobs[0].steps=[]' '.jobs[1].steps[1].conclusion="skipped"' \
    '.jobs[8].conclusion="skipped"' '.jobs[9].conclusion="failure"' '.jobs[9]=.jobs[8]' \
    '.jobs[8].steps[0].conclusion="skipped"' '.jobs[9].steps[1].conclusion="failure"' \
    '.jobs[9].steps[2].conclusion="skipped"' '.jobs[9].steps[3].conclusion="skipped"' \
    '.jobs[1].steps[2].conclusion="skipped"' '.jobs[1].steps[3].conclusion="skipped"' \
    '.jobs[1].steps[4].conclusion="skipped"' '.jobs[1].steps[5].conclusion="skipped"' \
    '.jobs[1].steps[6].conclusion="skipped"' '.jobs[1].steps[7].conclusion="skipped"' \
    '.jobs[3].steps[0].conclusion="skipped"' '.jobs[4].steps[0].name="Pass the required check without a build"'; do
    jq "$edit" "$tmp/good-jobs" > "$tmp/jobs"
    check false '' "$edit"
done
cp "$tmp/good-jobs" "$tmp/jobs"
TREE=$BASE_SHA check false '' changed-tree
MERGE_BASE=$OTHER_BASE check false '' changed-merge-base
# A stale 40-hex webhook base SHA on the draft run still reuses when HEAD^1 and tree match.
jq --arg base "$OTHER_BASE" '.workflow_runs[0].pull_requests[0].base.sha=$base' "$tmp/good-runs" > "$tmp/runs"
check false 'run=123' stale-webhook-base
# A newer non-matching run (different merge base/artifacts) falls through to an older verified run.
jq '.workflow_runs = [(.workflow_runs[0] | .id = 124), .workflow_runs[0]]' "$tmp/good-runs" > "$tmp/runs"
jq '.jobs |= map(.run_id = 124)' "$tmp/good-jobs" > "$tmp/jobs-124"
check false 'run=123' fallback-candidate-run
# A newer run with corrupt LCOV cleans up draft-platforms and falls through to an older verified run.
jq '.workflow_runs = [(.workflow_runs[0] | .id = 125), .workflow_runs[0]]' "$tmp/good-runs" > "$tmp/runs"
jq '.jobs |= map(.run_id = 125)' "$tmp/good-jobs" > "$tmp/jobs-125"
check false 'run=123' fallback-corrupt-lcov-run
jq '.workflow_runs = [(.workflow_runs[0] | .id = 124)]' "$tmp/good-runs" > "$tmp/runs"
check false '' unmatched-candidate-run
[[ ! -e "$RUNNER_TEMP/draft-platforms" ]]
rm -f "$tmp/jobs-124" "$tmp/jobs-125"
cp "$tmp/good-runs" "$tmp/runs"
BUILD_MODE=true-true check false '' release-changed
BUILD_MODE=false-false check false '' targets-changed
BUILD_MODE=invalid check false '' invalid-plan
GATEWAY=true check false '' missing-gateways
MAC_GATEWAY=true check false '' missing-mac-gateway
jq '.jobs[2].steps[0].name="Build hermes"' "$tmp/good-jobs" > "$tmp/jobs"
BUILD_MODE=true-true EXPECT="${EXPECT%true-false}true-true" check false 'run=123' release
jq '(.jobs[4:8][] | .steps[0].name)="Pass the required check without a build"' "$tmp/good-jobs" > "$tmp/jobs"
BUILD_MODE=false-false EXPECT="${EXPECT%true-false}false-false" check false 'run=123' tests-only
jq '.jobs[0] as $job | .jobs += (["ubuntu-latest","windows-latest","macos-latest"] |
    map($job + {name: ("desktop-gateway (" + . + ")"),
        steps: [("Desktop gateway tests", "Desktop gateway clippy", "TUI starts the desktop gateway") | {name: ., conclusion: "success"}]})) |
    .total_count += 3' "$tmp/good-jobs" > "$tmp/jobs"
GATEWAY=true MAC_GATEWAY=true check false 'run=123' all-gateways
cp "$tmp/jobs" "$tmp/gateways"
for step in 0 1 2; do
    jq ".jobs[-1].steps[$step].conclusion=\"skipped\"" "$tmp/gateways" > "$tmp/jobs"
    GATEWAY=true MAC_GATEWAY=true check false '' "skipped-gateway-$step"
done
cp "$tmp/good-jobs" "$tmp/jobs"
printf 'SF:src/file.rs\n' > "$report"
check false '' truncated
printf 'SF:src/file.rs\nend_of_record\n' > "$report"
check false '' no-lines
rm "$report"
check false '' missing-reply
cp "$tmp/macos/coverage-rust-macos.lcov" "$report"
check false 'run=123' matched
for side in cli libraries; do
    path=windows-$side/coverage-rust-windows.lcov
    cmp "$tmp/$path" "$RUNNER_TEMP/draft-platforms/$path"
    mv "$tmp/$path" "$tmp/held"
    check false '' "missing-$side" 2>/dev/null
    mv "$tmp/held" "$tmp/$path"
    check false 'run=123' "restored-$side"
done
for origin in "$tmp/macos/"*.lcov; do
    cmp "$origin" "$RUNNER_TEMP/draft-platforms/${origin##*/}"
done
jq '
    .jobs[0] as $template |
    def job($name; $steps): $template + {name: $name, steps: [$steps[] | {name: ., conclusion: "success"}]};
    .jobs += [job("coverage"; ["Join the halves", "Keep the coverage report for Codecov and SonarCloud"]),
              ((1, 2) | job("coverage-half (\(.))"; ["Keep this half\u0027s coverage report"]))] |
    .total_count += 3' "$tmp/good-jobs" > "$tmp/workspace"
cp "$tmp/workspace" "$tmp/jobs"
check false $'run=123\nworkspace_run=123' workspace
for edit in '.jobs[10].steps[0].conclusion="skipped"' '.jobs[10].steps[1].conclusion="skipped"' \
    '.jobs[11].conclusion="failure"' '.jobs[12].steps=[]'; do
    jq "$edit" "$tmp/workspace" > "$tmp/jobs"
    check false 'run=123' "$edit"
done
# Verified draft Codecov uploads skip duplicate Ready uploads; failed steps under continue-on-error still re-upload.
jq '
    .jobs[0] as $template |
    def job($name; $steps): $template + {name: $name, steps: [$steps[] | {name: ., conclusion: "success"}]};
    .jobs += [job("upload coverage to Codecov"; ["Upload core coverage to Codecov"]),
              job("upload macOS coverage to Codecov"; ["Upload macOS coverage to Codecov"])] |
    .total_count += 2' "$tmp/workspace" > "$tmp/codecov-both"
cp "$tmp/codecov-both" "$tmp/jobs"
check false $'run=123\nworkspace_run=123\ncodecov_uploaded=true\ncodecov_macos_uploaded=true' codecov-both
jq '.jobs[13].steps[0].conclusion="failure"' "$tmp/codecov-both" > "$tmp/jobs"
check false $'run=123\nworkspace_run=123\ncodecov_macos_uploaded=true' codecov-core-step-failed
jq '.jobs[13].conclusion="failure"' "$tmp/codecov-both" > "$tmp/jobs"
check false $'run=123\nworkspace_run=123\ncodecov_macos_uploaded=true' codecov-core-job-failed
jq '.jobs[13].steps[0].conclusion="skipped"' "$tmp/codecov-both" > "$tmp/jobs"
check false $'run=123\nworkspace_run=123\ncodecov_macos_uploaded=true' codecov-core-step-skipped
jq '.jobs[14].steps[0].conclusion="failure"' "$tmp/codecov-both" > "$tmp/jobs"
check false $'run=123\nworkspace_run=123\ncodecov_uploaded=true' codecov-macos-step-failed
jq '.jobs[14].conclusion="failure"' "$tmp/codecov-both" > "$tmp/jobs"
check false $'run=123\nworkspace_run=123\ncodecov_uploaded=true' codecov-macos-job-failed
jq '.jobs[10].steps[0].conclusion="skipped"' "$tmp/codecov-both" > "$tmp/jobs"
check false 'run=123' codecov-without-workspace
# End-to-end moved-base draft -> Ready reuse with stale webhook base SHA and Codecov uploads.
cp "$tmp/codecov-both" "$tmp/jobs"
jq --arg base "$BASE_SHA" '.workflow_runs[0].pull_requests[0].base.sha=$base' "$tmp/good-runs" > "$tmp/runs"
MERGE_BASE=$OTHER_BASE BASE_SHA=$OTHER_BASE EXPECT=$OTHER_EXPECT check false \
    $'run=123\nworkspace_run=123\ncodecov_uploaded=true\ncodecov_macos_uploaded=true' moved-base-ready-reuse-codecov
cp "$tmp/good-runs" "$tmp/runs"
# A verified merge report works even if the head alone would be stale.
# A partial file, a reader record or a miss must fall through to live coverage.
for id in reuse join; do
    awk -v id="$id" '
        { sub(/\r$/, "") }
        $0 == "        id: " id { step = 1 }
        step && /^        run: \|$/ { body = 1; next }
        body && NF && !/^          / { exit }
        body { sub(/^          /, ""); print }
    ' .github/workflows/ci-ready.yml > "$tmp/$id"
    test -s "$tmp/$id"
done
mkdir "$tmp/scripts"
cp scripts/ci-merge-coverage.sh "$tmp/scripts/"
(
    cd "$tmp"
    export IS_DRAFT=false WORKSPACE_RUN=123
    printf 'SF:src/lib.rs\nDA:1,1\nend_of_record\n' > fixture.lcov
    : > "$GITHUB_OUTPUT"
    bash -eo pipefail reuse
    grep -qx 'reused=true' "$GITHUB_OUTPUT"
    cmp fixture.lcov coverage-whole.lcov
    mkdir half-1 half-2
    # A complete report from either or both jobs must contribute exactly once.
    for first in whole rust; do
        for second in whole rust; do
            cp coverage-whole.lcov "half-1/coverage-$first.lcov"
            cp coverage-whole.lcov "half-2/coverage-$second.lcov"
            bash -eo pipefail join
            if [[ $first-$second == rust-rust ]]; then
                grep -Fxq 'DA:1,2' coverage-rust.lcov
            else
                cmp fixture.lcov coverage-rust.lcov
            fi
            rm "half-1/coverage-$first.lcov" "half-2/coverage-$second.lcov" coverage-rust.lcov
        done
    done
    rm coverage-whole.lcov
    : > "$GITHUB_OUTPUT"
    for invalid in 'SF:src/lib.rs' 'SF:.github/sonar/main.rs\nDA:1,1\nend_of_record' \
        'SF:src/lib.rs\nDA:1,2,extra\nend_of_record'; do
        printf '%b\n' "$invalid" > fixture.lcov
        bash -eo pipefail reuse 2>error
        [[ ! -s $GITHUB_OUTPUT && ! -s coverage-whole.lcov ]]
    done
)
export WORKFLOW=ci-arm64
jq '.workflow_runs[0].path=".github/workflows/ci-arm64.yml"' "$tmp/good-runs" > "$tmp/runs"
export ARM="Tests-draft-$PR_NUMBER-$BASE_SHA-$HEAD_SHA-$TREE"
check true "early=${ARM#Tests}" arm-draft
MERGE_BASE=$OTHER_BASE check true "early=-draft-$PR_NUMBER-$OTHER_BASE-$HEAD_SHA-$TREE" arm-moved-base-draft
check false '' arm-no-job
jq -n '{total_count: 1, jobs: [{name: "test-linux-arm64", conclusion: "success", run_id: 123,
       run_attempt: 1, head_sha: env.HEAD_SHA, steps: [{name: env.ARM, conclusion: "success"}]}]}' > "$tmp/arm"
cp "$tmp/arm" "$tmp/jobs"
check false 'run=123' arm-matched
MERGE_BASE=$OTHER_BASE check false '' arm-changed-merge-base
jq --arg base "$OTHER_BASE" '.workflow_runs[0].pull_requests[0].base.sha=$base' "$tmp/runs" > "$tmp/runs-stale"
mv "$tmp/runs-stale" "$tmp/runs"
check false 'run=123' arm-stale-webhook-base
# Newer arm64 run with a different merge-base step suffix falls through to an older verified run.
jq '.workflow_runs = [(.workflow_runs[0] | .id = 124), .workflow_runs[0]]' "$tmp/runs" > "$tmp/runs-multi"
mv "$tmp/runs-multi" "$tmp/runs"
jq --arg step "Tests-draft-$PR_NUMBER-$OTHER_BASE-$HEAD_SHA-$TREE" \
    '.jobs[0].run_id = 124 | .jobs[0].steps[0].name = $step' "$tmp/arm" > "$tmp/jobs-124"
check false 'run=123' arm-fallback-candidate-run
rm -f "$tmp/jobs-124"
jq '.workflow_runs[0].path=".github/workflows/ci-arm64.yml"' "$tmp/good-runs" > "$tmp/runs"
jq '.total_count=2' "$tmp/arm" > "$tmp/jobs"
check false '' arm-truncated
cp "$tmp/arm" "$tmp/jobs"
TREE=$BASE_SHA check false '' arm-tree
for edit in '.name="other"' '.conclusion="cancelled"' '.steps[0].name="Tests"' '.steps[0].conclusion="skipped"'; do
    jq ".jobs[0] |= ($edit)" "$tmp/arm" > "$tmp/jobs"
    check false '' "$edit"
done
# A partial restore reports a miss too. Do not overwrite those compiled crates.
sed -n '/^        id: gateway_fallback$/,/^      - \&gateway_restore$/p' .github/workflows/ci-ready.yml |
    sed -n '/^        run: |$/,$ {s/^          //p;}' > "$tmp/fallback"
test -s "$tmp/fallback"
(
    cd "$tmp"
    export GITHUB_ENV="$tmp/env"
    mkdir -p target/debug/deps
    cat > scripts/ci-install-build-deps.sh <<'INSTALLER'
test "$1" = mold && test "$INSTALL" = ok
INSTALLER
    fallback() {
        : > "$GITHUB_OUTPUT"
        : > "$GITHUB_ENV"
        RUNNER_OS="$1" INSTALL="$2" bash -eo pipefail fallback
        [[ $(cat "$GITHUB_OUTPUT") == "$3" ]]
        if [[ $3 == key=test ]]; then
            grep -Fxq 'CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=clang' "$GITHUB_ENV"
            grep -Fxq 'RUSTFLAGS=-C link-arg=-fuse-ld=mold' "$GITHUB_ENV"
        else
            [[ ! -s $GITHUB_ENV ]]
        fi
    }
    fallback Linux ok key=test
    fallback Linux failed ''
    fallback Windows failed key=windows-test
    fallback macOS failed key=macos-test
    touch target/debug/deps/libcached.rmeta
    for os in Linux Windows macOS; do fallback "$os" ok ''; done
)
echo 'Platform reuse checks passed'
