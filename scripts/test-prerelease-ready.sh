#!/usr/bin/env bash
# Run the qualification step with offline Actions responses and a simulated clock.
set -euo pipefail
cd "$(dirname "$0")/.."
export GITHUB_REPOSITORY=example/project run_id=11 sha=aaaaaaaabbbbbbbbccccccccddddddddeeeeeeee
step=$(tr -d '\r' < .github/workflows/prerelease.yml |
    sed -n '/^          # P1: verify required CI jobs/,/^          # P1\/P4/p')
[[ -n $step ]]

git() {
    case "$*" in
        'fetch --no-tags origin main') [[ $polls == "$delay" ]] ;;
        "merge-base --is-ancestor $sha origin/main") [[ $scenario != removed ]] ;;
        'rev-parse origin/main:.github/workflows/ci.yml') echo current ;;
        "rev-parse $sha:.github/workflows/ci.yml")
            if [[ $scenario == changed ]]; then echo old; else echo current; fi ;;
        *) return 2 ;;
    esac
}

sleep() {
    [[ $1 == 30 && $polls -lt 51 ]] || exit 2
    polls=$((polls + 1))
    echo tick
}

gh() {
    [[ $1 == api && $2 == --paginate && $3 == --slurp ]] || return 2
    local path="repos/$GITHUB_REPOSITORY/actions" state=completed result='"success"'
    case "$4" in
        "$path/runs/11/jobs") echo '[{"jobs":[{"name":"test","conclusion":"success"}]}]' ;;
        "$path/workflows/ci-ready.yml/runs?head_sha=$sha&"*)
            [[ $4 == *event=push* ]] || return 2
            if ((polls < delay)); then
                state=$pending
                result=null
            fi
            case $scenario in
                api-error) return 1 ;;
                missing) echo '[{"workflow_runs":[]}]'; return ;;
                failed) result='"failure"' ;;
                late-failure) if ((polls == delay)); then result='"failure"'; fi ;;
                cancelled) result='"cancelled"' ;;
                unknown) state=unknown; result=null ;;
            esac
            local run="{\"id\":22,\"head_sha\":\"$sha\",\"head_branch\":\"main\",\"event\":\"push\",\"path\":\".github/workflows/ci-ready.yml\",\"status\":\"$state\",\"conclusion\":$result}"
            case $scenario in
                wrong-sha) run=${run/$sha/bad} ;;
                wrong-event) run=${run/push/pull_request} ;;
                wrong-path) run=${run/ci-ready/other} ;;
                wrong-branch) run=${run/main/other} ;;
                bad-id) run=${run/22/0} ;;
                duplicate) run="$run,$run" ;;
            esac
            if [[ $4 == *status=completed* && $state != completed ]]; then run=; fi
            printf '[{"workflow_runs":[%s]}]\n' "$run"
            ;;
        "$path/runs/22/jobs")
            local job='{"name":"windows-test","conclusion":"success"}'
            case $scenario in
                windows-failed) job=${job/success/failure} ;;
                windows-missing) job= ;;
                windows-duplicate) job="$job,$job" ;;
            esac
            printf '[{"jobs":[%s]}]\n' "$job"
            ;;
        *) return 2 ;;
    esac
}
export -f gh git sleep

check() {
    local output rc=0
    export scenario=$1 delay=$2 pending=${5:-in_progress} polls=0
    output=$(bash -euo pipefail -c "$step" 2>&1) || rc=$?
    if [[ $((rc == 0)) != "$3" || $(grep -c '^tick$' <<< "$output") != "$4" ]]; then
        printf 'Failed %s (delay %s, exit %s): %s\n' "$1" "$2" "$rc" "$output" >&2
        exit 1
    fi
}

# Name, pending polls, expected success, sleeps, optional pending status.
check immediate 0 1 0
check delayed 14 1 14
check boundary 50 1 50
check timeout 51 0 50
for invalid in late-failure removed changed; do check "$invalid" 1 0 1; done
for state in queued requested waiting pending; do check "$state" 1 1 1 "$state"; done
for invalid in api-error missing failed cancelled unknown wrong-sha wrong-event wrong-path wrong-branch \
    bad-id duplicate windows-failed windows-missing windows-duplicate; do
    check "$invalid" 0 0 0
done
echo 'Prerelease readiness checks passed.'
