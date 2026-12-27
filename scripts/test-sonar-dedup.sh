#!/usr/bin/env bash
# Exercise sonar.yml's target resolution and duplicate-analysis skip logic.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
workflow=.github/workflows/sonar.yml
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

for id in target record; do
    awk -v id="$id" '
        { sub(/\r$/, "") }
        $0 == "        id: " id { step = 1 }
        step && /^        run: \|$/ { body = 1; next }
        body && NF && !/^          / { exit }
        body { sub(/^          /, ""); print }
    ' "$workflow" > "$tmp/$id"
    test -s "$tmp/$id"
    bash -n "$tmp/$id"
done

# Stub rustc so the step writes a mock reader that prints MOCK_TARGET.
rustc() {
    local out="${*: -1}"
    cat > "$out" <<'EOF'
#!/usr/bin/env bash
printf '%s' "$MOCK_TARGET"
EOF
    chmod +x "$out"
}
export -f rustc

gh() {
    [[ "$1" == api ]] || { echo "expected gh api: $*" >&2; return 1; }
    case "$2" in
        repos/yungSNAT/reformed-agent/actions/runs/999)
            [[ "$3" == --jq && "$4" == .path ]] || { echo "bad runs jq: $*" >&2; return 1; }
            printf '%s\n' "$MOCK_PRODUCER"
            ;;
        repos/yungSNAT/reformed-agent/actions/runs/888)
            printf '%s\n' "$MOCK_RUN"
            [[ "$MOCK_FAIL" != run ]]
            ;;
        "repos/yungSNAT/reformed-agent/commits/$SHA/check-runs?check_name=SonarCloud%20Code%20Analysis&per_page=100")
            printf '%s\n' "$MOCK_CHECKS"
            [[ "$MOCK_FAIL" != checks ]]
            ;;
        "repos/yungSNAT/reformed-agent/actions/artifacts?name=sonar-analysed-"*)
            printf '%s\n' "$MOCK_ARTIFACTS"
            [[ "$MOCK_FAIL" != artifacts ]]
            ;;
        *)
            echo "unexpected gh api call: $*" >&2
            return 1
            ;;
    esac
}
export -f gh

export SHA=0123456789abcdef0123456789abcdef01234567
base_sha=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb

target() {
    printf 'number=%s\nbranch=ryan/test\nbase=%s\ncomparison=%s\nsha=%s\n' "$1" "$2" "$3" "$4"
}

# A check run: conclusion, time, pull request, app and status.
check_run() {
    jq -nc --arg conclusion "$1" --arg at "2026-12-26T$2Z" --arg app "${4:-sonarqubecloud}" --arg status "${5:-completed}" \
        --arg url "https://sonarcloud.io/dashboard?id=yungSNAT_reformed-agent&pullRequest=${3:-1771}" \
        '{id: 1, $status, $conclusion, completed_at: (if $status == "completed" then $at else null end), app: {slug: $app}, details_url: $url}'
}

checks() {
    printf '%s\n' "$@" | jq -sc '{total_count: length, check_runs: .}'
}

# The record that the workflow's own step names for a target, uploaded by a run.
artifacts() {
    local target=$1 at=$2 branch=${3:-main} head_repo=${4:-1} expired=${5:-false}
    printf '%s' "$target" > "$tmp/current"
    : > "$tmp/name"
    RUNNER_TEMP="$tmp" GITHUB_OUTPUT="$tmp/name" bash -e "$tmp/record"
    jq -nc --arg name "$(sed -n 's/^name=//p' "$tmp/name")" --arg at "2026-12-26T${at}Z" --arg branch "$branch" \
        --argjson head_repo "$head_repo" --argjson expired "$expired" \
        '{total_count: 1, artifacts: [{$name, $expired, created_at: $at,
          workflow_run: {id: 888, head_branch: $branch, head_repository_id: $head_repo, repository_id: 1}}]}'
}

check() {
    local name=$1 want=$2 got
    export RUNNER_TEMP="$tmp/run_$name"
    mkdir -p "$RUNNER_TEMP"
    export GITHUB_OUTPUT="$RUNNER_TEMP/out" GITHUB_STEP_SUMMARY="$RUNNER_TEMP/summary"
    : > "$GITHUB_OUTPUT"
    : > "$GITHUB_STEP_SUMMARY"
    # Actions runs a step that names no shell with bash -e.
    RUN_ID=999 bash -e "$tmp/target"
    got=$(sed -n 's/^sha=//p' "$GITHUB_OUTPUT")
    if [[ "$got" != "$want" ]]; then
        echo "Case $name failed: got sha='$got', want '$want'" >&2
        cat "$GITHUB_OUTPUT" >&2
        exit 1
    fi
}

# $() removes the last newline, which the reader prints.
current=$(target 1771 main "$base_sha" "$SHA")$'\n'
passed=$(check_run success 10:00:00)
export MOCK_TARGET="$current" MOCK_FAIL='' MODE=live GITHUB_EVENT_NAME=workflow_run
export MOCK_PRODUCER=.github/workflows/ci-ready.yml
export MOCK_RUN='{"id":888,"path":".github/workflows/sonar.yml","event":"workflow_run","status":"completed","conclusion":"success"}'
MOCK_CHECKS=$(checks "$passed")
MOCK_ARTIFACTS=$(artifacts "$current" 10:00:09)
export MOCK_CHECKS MOCK_ARTIFACTS

# A draft that passed and was marked ready unchanged is not analysed again.
check same-target ''
MOCK_CHECKS=$(checks "$(check_run failure 09:00:00)" "$passed") check newer-pass ''

# Manual runs, verify mode, the draft workflow and main always go ahead.
GITHUB_EVENT_NAME=workflow_dispatch check manual "$SHA"
MODE=verify check verify "$SHA"
MOCK_PRODUCER=.github/workflows/sonar-pr.yml check draft-workflow "$SHA"
MOCK_TARGET="sha=$SHA"$'\n' check main-push "$SHA"
MOCK_TARGET='' check no-target ''

# The record must be for this exact target.
for old in "1771 release $base_sha $SHA" "1771 main ${base_sha//b/c} $SHA" \
    "9999 main $base_sha $SHA" "1771 main $base_sha ${SHA//0/f}"; do
    read -r number base comparison sha <<< "$old"
    record=$(target "$number" "$base" "$comparison" "$sha")$'\n'
    MOCK_ARTIFACTS=$(artifacts "$record" 10:00:09) check "record-${old// /-}" "$SHA"
done

# It must also be live, come from main and follow the newest check.
MOCK_ARTIFACTS='{"total_count":0,"artifacts":[]}' check no-record "$SHA"
MOCK_ARTIFACTS=$(artifacts "$current" 10:00:09 ryan/test) check branch-record "$SHA"
MOCK_ARTIFACTS=$(artifacts "$current" 10:00:09 main 2) check fork-record "$SHA"
MOCK_ARTIFACTS=$(artifacts "$current" 10:00:09 main 1 true) check expired-record "$SHA"
MOCK_ARTIFACTS=$(artifacts "$current" 09:59:59) check older-record "$SHA"

# Another workflow on main can upload an identically named artifact.
MOCK_RUN=$(jq -c '.path = ".github/workflows/mutants.yml"' <<< "$MOCK_RUN") check other-workflow "$SHA"
MOCK_RUN=$(jq -c '.event = "pull_request"' <<< "$MOCK_RUN") check other-event "$SHA"
MOCK_RUN=$(jq -c '.status = "in_progress"' <<< "$MOCK_RUN") check unfinished-run "$SHA"
MOCK_RUN=$(jq -c '.conclusion = "failure"' <<< "$MOCK_RUN") check failed-run "$SHA"
MOCK_RUN=$(jq -c '.id = 777' <<< "$MOCK_RUN") check mismatched-run "$SHA"
MOCK_ARTIFACTS=$(jq -c 'del(.artifacts[0].workflow_run.id)' <<< "$MOCK_ARTIFACTS") check missing-run "$SHA"
MOCK_ARTIFACTS=$(jq -c '.artifacts[0].workflow_run.id = "888"' <<< "$MOCK_ARTIFACTS") check invalid-run "$SHA"

# The newest SonarCloud check must be a pass for this pull request.
MOCK_CHECKS=$(checks) check no-check "$SHA"
MOCK_CHECKS=$(checks "$passed" "$(check_run failure 10:00:05)") check newer-failure "$SHA"
MOCK_CHECKS=$(checks "$passed" "$(check_run failure 10:00:05 9999)") check newer-failure-elsewhere "$SHA"
MOCK_CHECKS=$(checks "$passed" "$(check_run '' 10:00:05 1771 sonarqubecloud in_progress)") check running "$SHA"
MOCK_CHECKS=$(checks "$(check_run success 10:00:00 9999)") check other-pull-request "$SHA"
MOCK_CHECKS=$(checks "$(check_run success 10:00:00 1771 other-app)") check other-app "$SHA"
MOCK_CHECKS=$(checks "$passed" | jq -c '.total_count = 101') check more-pages "$SHA"

# API errors and unreadable responses run the analysis, even after partial output.
MOCK_FAIL=checks check checks-error "$SHA"
MOCK_FAIL=artifacts check artifacts-error "$SHA"
MOCK_FAIL=run check run-error "$SHA"
MOCK_RUN='{}' check run-malformed "$SHA"
MOCK_CHECKS='{}' check checks-malformed "$SHA"
MOCK_ARTIFACTS='{}' check artifacts-malformed "$SHA"
