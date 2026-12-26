#!/usr/bin/env bash
# Exercise sonar.yml's target resolution and duplicate-analysis skip logic.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
workflow=.github/workflows/sonar.yml
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

awk '
    { sub(/\r$/, "") }
    /^        id: target$/ { step = 1 }
    step && /^        run: \|$/ { body = 1; next }
    body && NF && !/^          / { exit }
    body { sub(/^          /, ""); print }
' "$workflow" > "$tmp/target_step"
test -s "$tmp/target_step"
bash -n "$tmp/target_step"

# Stub rustc so the step writes a mock reader binary that echoes MOCK_TARGET.
rustc() {
    local out=""
    while (( $# )); do
        if [[ "$1" == "-o" ]]; then
            out="$2"
            shift 2
        else
            shift
        fi
    done
    cat > "$out" <<'EOF'
#!/usr/bin/env bash
printf '%s' "$MOCK_TARGET"
EOF
    chmod +x "$out"
}
export -f rustc

gh() {
    [[ "$1" == api ]] || { echo "expected gh api: $*" >&2; return 1; }
    local url="$2"
    case "$url" in
        "repos/yungSNAT/reformed-agent/actions/runs/999")
            [[ "$3" == --jq && "$4" == .path ]] || { echo "bad runs jq: $*" >&2; return 1; }
            printf '%s\n' "$MOCK_PRODUCER"
            ;;
        "repos/yungSNAT/reformed-agent/actions/workflows/sonar-pr.yml/runs?head_sha=${EXPECT_SHA}&event=pull_request&status=success&per_page=100")
            [[ "$MOCK_PR_API" != fail ]] || return 1
            printf '%s\n' "$MOCK_PR_API"
            ;;
        "repos/yungSNAT/reformed-agent/commits/${EXPECT_SHA}/check-runs?check_name=SonarCloud%20Code%20Analysis&status=completed&per_page=100")
            [[ "$MOCK_CHECK_API" != fail ]] || return 1
            printf '%s\n' "$MOCK_CHECK_API"
            ;;
        *)
            echo "unexpected gh api call: $*" >&2
            return 1
            ;;
    esac
}
export -f gh

SHA="0123456789abcdef0123456789abcdef01234567"
OTHER_SHA="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
COMP="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
OTHER_COMP="cccccccccccccccccccccccccccccccccccccccc"
export EXPECT_SHA="$SHA"
TARGET_PAYLOAD="number=1771
branch=ryan/test
base=main
comparison=$COMP
sha=$SHA
"
PR_OK='{"workflow_runs":[{"pull_requests":[{"number":1771,"head":{"sha":"'"$SHA"'"},"base":{"ref":"main","sha":"'"$COMP"'"}}]}]}'
CHECK_OK='{"check_runs":[{"id":10,"completed_at":"2026-12-26T10:00:00Z","app":{"slug":"sonarqubecloud"},"conclusion":"success","details_url":"https://sonarcloud.io/dashboard?id=yungSNAT_reformed-agent&pullRequest=1771"}]}'

check() {
    local name=$1 want_sha=$2
    export RUNNER_TEMP="$tmp/run_$name"
    mkdir -p "$RUNNER_TEMP"
    export GITHUB_OUTPUT="$RUNNER_TEMP/out"
    export GITHUB_STEP_SUMMARY="$RUNNER_TEMP/summary"
    : > "$GITHUB_OUTPUT"
    : > "$GITHUB_STEP_SUMMARY"
    RUN_ID=999 bash -eo pipefail "$tmp/target_step"
    local got_sha
    got_sha=$(sed -n 's/^sha=//p' "$GITHUB_OUTPUT")
    if [[ "$got_sha" != "$want_sha" ]]; then
        echo "Case $name failed: got sha='$got_sha', want '$want_sha'" >&2
        cat "$GITHUB_OUTPUT" >&2
        exit 1
    fi
}

export MOCK_TARGET="$TARGET_PAYLOAD"
export MOCK_PRODUCER=".github/workflows/ci-ready.yml"
export MOCK_PR_API="$PR_OK"
export MOCK_CHECK_API="$CHECK_OK"
export GITHUB_EVENT_NAME="workflow_run"
export MODE="live"

# Exact draft->ready duplicate: skips analysis (empty sha output).
check dup-skipped ""

# Older failed check superseded by newer passing check still skips.
MOCK_CHECK_API='{"check_runs":[{"id":1,"completed_at":"2026-12-26T09:00:00Z","app":{"slug":"sonarqubecloud"},"conclusion":"failure","details_url":"https://sonarcloud.io/dashboard?id=yungSNAT_reformed-agent&pullRequest=1771"},{"id":2,"completed_at":"2026-12-26T10:00:00Z","app":{"slug":"sonarqubecloud"},"conclusion":"success","details_url":"https://sonarcloud.io/dashboard?id=yungSNAT_reformed-agent&pullRequest=1771"}]}' \
    check newer-success-skips ""

# Older passing check followed by newer failing check does NOT skip.
MOCK_CHECK_API='{"check_runs":[{"id":1,"completed_at":"2026-12-26T09:00:00Z","app":{"slug":"sonarqubecloud"},"conclusion":"success","details_url":"https://sonarcloud.io/dashboard?id=yungSNAT_reformed-agent&pullRequest=1771"},{"id":2,"completed_at":"2026-12-26T10:00:00Z","app":{"slug":"sonarqubecloud"},"conclusion":"failure","details_url":"https://sonarcloud.io/dashboard?id=yungSNAT_reformed-agent&pullRequest=1771"}]}' \
    check stale-success-newer-failure "$SHA"

# Manual workflow_dispatch and verify mode always run.
GITHUB_EVENT_NAME="workflow_dispatch" check manual-runs "$SHA"
MODE="verify" check verify-runs "$SHA"

# Sonar PR coverage itself is never deduplicated.
MOCK_PRODUCER=".github/workflows/sonar-pr.yml" check sonar-pr-runs "$SHA"

# Missing or mismatched Sonar PR coverage runs fail open and run.
MOCK_PR_API='{"workflow_runs":[]}' check no-pr-run "$SHA"
MOCK_PR_API='{"workflow_runs":[{"pull_requests":[{"number":1771,"head":{"sha":"'"$OTHER_SHA"'"},"base":{"ref":"main","sha":"'"$COMP"'"}}]}]}' check wrong-head "$SHA"
MOCK_PR_API='{"workflow_runs":[{"pull_requests":[{"number":9999,"head":{"sha":"'"$SHA"'"},"base":{"ref":"main","sha":"'"$COMP"'"}}]}]}' check wrong-number "$SHA"
MOCK_PR_API='{"workflow_runs":[{"pull_requests":[{"number":1771,"head":{"sha":"'"$SHA"'"},"base":{"ref":"release","sha":"'"$COMP"'"}}]}]}' check wrong-base "$SHA"
MOCK_PR_API='{"workflow_runs":[{"pull_requests":[{"number":1771,"head":{"sha":"'"$SHA"'"},"base":{"ref":"main","sha":"'"$OTHER_COMP"'"}}]}]}' check wrong-comparison "$SHA"

# Missing, failed, wrong-app or wrong-PR check runs fail open and run.
MOCK_CHECK_API='{"check_runs":[]}' check empty-checks "$SHA"
MOCK_CHECK_API='{"check_runs":[{"id":1,"completed_at":"2026-12-26T10:00:00Z","app":{"slug":"sonarqubecloud"},"conclusion":"failure","details_url":"https://sonarcloud.io/dashboard?id=yungSNAT_reformed-agent&pullRequest=1771"}]}' check failed-check "$SHA"
MOCK_CHECK_API='{"check_runs":[{"id":1,"completed_at":"2026-12-26T10:00:00Z","app":{"slug":"other-app"},"conclusion":"success","details_url":"https://sonarcloud.io/dashboard?id=yungSNAT_reformed-agent&pullRequest=1771"}]}' check wrong-app "$SHA"
MOCK_CHECK_API='{"check_runs":[{"id":1,"completed_at":"2026-12-26T10:00:00Z","app":{"slug":"sonarqubecloud"},"conclusion":"success","details_url":"https://sonarcloud.io/dashboard?id=yungSNAT_reformed-agent&pullRequest=9999"}]}' check wrong-pr-url "$SHA"

# Push targets, empty targets and malformed target fields bypass dedup cleanly.
MOCK_TARGET="sha=$SHA
" check push-target "$SHA"
MOCK_TARGET="" check empty-target ""
MOCK_TARGET="number=0
branch=ryan/test
base=main
comparison=$COMP
sha=$SHA
" check invalid-number "$SHA"
MOCK_TARGET="number=1771
branch=ryan/test
base=main
comparison=$COMP
sha=not-a-sha
" check invalid-sha "not-a-sha"

# API errors fail open and run.
MOCK_PR_API="fail" check pr-api-error "$SHA"
MOCK_CHECK_API="fail" check check-api-error "$SHA"
