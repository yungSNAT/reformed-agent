#!/usr/bin/env bash
# Exercise the tag step offline with the same push checks as a release.
set -euo pipefail
cd "$(dirname "$0")/.."

export GITHUB_REPOSITORY=example/project GITHUB_SHA=aaaaaaaabbbbbbbbccccccccddddddddeeeeeeee
export VERSION=v1.2.3 TAG=v1.2.3
step=$(awk '
    {sub(/\r$/, "")}
    /^      - name: Qualify the tag$/ {tag=1}
    tag && /^        run: [|]$/ {emit=1; next}
    emit && /^  [^ ]/ {exit}
    emit {print}' .github/workflows/release.yml)
[[ $step == *'git merge-base'* && $step == *'gh api'* ]]

git() {
    case "$*" in
        'fetch --no-tags origin main') ;;
        "merge-base --is-ancestor $GITHUB_SHA origin/main") [[ $scenario != removed ]] ;;
        *) return 2 ;;
    esac
}

gh() {
    [[ $* == "api --paginate repos/$GITHUB_REPOSITORY/actions/runs?event=push&branch=main&head_sha=$GITHUB_SHA&per_page=100" ]] || return 2
    printf '%s\n' "$reply"
    [[ $scenario != api-error ]]
}
export -f gh git

runs=$(jq -cn '
    ["ci", "ci-ready", "desktop-tauri", "audit", "secrets", "docs"] | to_entries |
    map({id: (.key+1), path: (".github/workflows/" + .value + ".yml"), head_sha: env.GITHUB_SHA,
         head_branch: "main", event: "push", status: "completed", conclusion: "success"})')

check() {
    local expected=$1 status=0 output
    export scenario=$2 reply
    reply=$(jq -c "$3" <<< "$runs")
    output=$(bash -e -c "$step" 2>&1) || status=$?
    if [[ $expected == pass && $status != 0 || $expected == fail && $status == 0 ]]; then
        echo "Unexpected $scenario result ($status): $output" >&2
        exit 1
    fi
}

page='{total_count: length, workflow_runs: .}'
check pass ready "$page"
check pass paged '.[0:3], .[3:] | {total_count: 6, workflow_runs: .}'
check fail api-error "$page"
check fail empty 'empty'
check fail no-id "del(.[2].id) | $page"
check fail wrong-path ".[2].path = \".github/workflows/other.yml\" | $page"
check fail bad-id ".[2].id = 1.5 | $page"
check fail no-count '{workflow_runs: .}'
check fail late-page '{total_count: 6, workflow_runs: .[0:3]}, {total_count: 3, workflow_runs: .[3:]}'
check fail truncated '.[:-1] | {total_count: 6, workflow_runs: .}'
check fail duplicate ". + [.[2]] | $page"
check fail removed "$page"
TAG=v1.2.4 check fail wrong-version "$page"
for index in {0..4}; do
    check fail "missing-$index" "del(.[$index]) | $page"
    check fail "failed-$index" ".[$index].conclusion = \"failure\" | $page"
done
for edit in 'head_sha="other"' 'event="pull_request"' 'head_branch="other"' 'status="queued"' 'status="in_progress"' \
    'conclusion="cancelled"' 'conclusion=null'; do
    check fail "$edit" ".[2].$edit | $page"
done
echo 'Release readiness checks passed.'
