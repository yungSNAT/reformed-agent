#!/usr/bin/env bash
# Exercise the real qualification step with offline Actions responses and a simulated clock.
set -euo pipefail
cd "$(dirname "$0")/.."
export GITHUB_REPOSITORY=example/project
export GITHUB_REF=refs/heads/main GITHUB_SHA=aaaaaaaabbbbbbbbccccccccddddddddeeeeeeee
step=$(tr -d '\r' < .github/workflows/prerelease.yml |
    awk '/^          set -euo pipefail$/ {emit=1} /^          version=/ {exit} emit')
[[ $step == *'git merge-base'* ]]
step+=$'\nprintf "selected %s %s\\n" "$sha" "$run_number"'

git() {
    case "$*" in
        'fetch --no-tags origin main') [[ $polls == "$delay" ]] ;;
        "merge-base --is-ancestor $GITHUB_SHA origin/main") [[ $scenario != removed ]] ;;
        'rev-parse origin/main:.github/workflows/ci.yml') echo current ;;
        "rev-parse $GITHUB_SHA:.github/workflows/ci.yml")
            if [[ $scenario == changed ]]; then echo old; else echo current; fi ;;
        *) return 2 ;;
    esac
}

sleep() {
    [[ $1 == 60 && $polls -lt 56 ]] || exit 2
    polls=$((polls + 1))
    echo tick
}

run() {
    local file=$1 id=$2 state=completed result='"success"'
    if [[ $file == "$gate" ]]; then
        if ((polls < delay)); then
            state=$pending
            result=null
        else
            case $scenario in
                failed) result='"failure"' ;;
                cancelled) result='"cancelled"' ;;
                unknown) state=unknown; result=null ;;
            esac
        fi
    fi
    printf '{"id":%d,"run_number":73,"head_sha":"%s","head_branch":"main","event":"push","path":".github/workflows/%s.yml","status":"%s","conclusion":%s}' \
        "$id" "$GITHUB_SHA" "$file" "$state" "$result"
}

gh() {
    [[ $1 == api && $2 == --paginate ]] || return 2
    local path="repos/$GITHUB_REPOSITORY/actions" data count=3 id name
    case "$3" in
        "$path/runs?event=push&branch=main&head_sha=$GITHUB_SHA&per_page=100")
            data="$(run ci 11),$(run ci-ready 22),$(run secrets 33)"
            case $scenario in
                api-error) return 1 ;;
                missing) data=$(run ci 11); count=1 ;;
                truncated) count=4 ;;
                wrong-sha) data=${data/$GITHUB_SHA/bad} ;;
                wrong-event) data=${data/push/pull_request} ;;
                wrong-path) data=${data/ci-ready/other} ;;
                wrong-branch) data=${data/main/other} ;;
                bad-id) data=${data/11/0} ;;
                bad-number) data=${data/73/0} ;;
                duplicate) data="$data,$(run ci 44)"; count=4 ;;
            esac
            printf '{"total_count":%s,"workflow_runs":[%s]}\n' "$count" "$data"
            return ;;
        "$path/runs/11/jobs?per_page=100") id=11; name='test' ;;
        "$path/runs/22/jobs?per_page=100") id=22; name=windows-test ;;
        "$path/runs/33/jobs?per_page=100") id=33; name=secrets ;;
        *) return 2 ;;
    esac
    data="{\"run_id\":$id,\"head_sha\":\"$GITHUB_SHA\",\"name\":\"$name\",\"status\":\"completed\",\"conclusion\":\"success\"}"
    count=1
    if [[ $name == "$gate" ]]; then
        case $scenario in
            job-failed) data=${data/success/failure} ;;
            job-skipped) data=${data/success/skipped} ;;
            job-missing) data=; count=0 ;;
            job-wrong-run) data=${data/$id/44} ;;
            job-wrong-sha) data=${data/$GITHUB_SHA/bad} ;;
            job-truncated) count=2 ;;
            job-duplicate) printf '{"total_count":2,"jobs":[%s]}\n' "$data"; count=2 ;;
        esac
    fi
    printf '{"total_count":%s,"jobs":[%s]}\n' "$count" "$data"
}
export -f gh git sleep run

check() {
    local output rc=0
    export scenario=$1 gate=$2 delay=$3 pending=${6:-in_progress} polls=0
    output=$(bash -euo pipefail -c "$step" 2>&1) || rc=$?
    if [[ $((rc == 0)) != "$4" || $(grep -c '^tick$' <<< "$output") != "$5" ||
          ( $rc == 0 && $output != *"selected $GITHUB_SHA 73" ) ]]; then
        printf 'Failed %s %s (delay %s, exit %s): %s\n' "$1" "$2" "$3" "$rc" "$output" >&2
        exit 1
    fi
}

# Scenario, gate, pending polls, expected success, sleeps, optional pending status.
check immediate ci 0 1 0
check boundary ci-ready 55 1 55
check timeout ci-ready 56 0 55
for gate in ci ci-ready secrets; do
    check delayed "$gate" 2 1 2
    check failed "$gate" 1 0 1
    check cancelled "$gate" 0 0 0
done
for gate in test windows-test secrets; do
    check job-failed "$gate" 0 0 0
    check job-skipped "$gate" 0 0 0
    check job-missing "$gate" 0 0 0
done
for state in queued requested waiting pending; do check delayed ci-ready 1 1 1 "$state"; done
for invalid in removed changed; do check "$invalid" ci-ready 1 0 1; done
for invalid in api-error missing truncated unknown wrong-sha wrong-event wrong-path wrong-branch \
    bad-id bad-number duplicate; do check "$invalid" ci-ready 0 0 0; done
for invalid in job-duplicate job-wrong-run job-wrong-sha job-truncated; do
    check "$invalid" windows-test 0 0 0
done
GITHUB_REF=refs/heads/other check bad-ref ci 0 0 0
GITHUB_SHA=bad check bad-sha ci 0 0 0
echo 'Prerelease readiness checks passed.'
