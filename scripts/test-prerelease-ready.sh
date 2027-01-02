#!/usr/bin/env bash
# Exercise the real qualification step with offline Actions responses and a simulated clock.
set -euo pipefail
cd "$(dirname "$0")/.."

fail() {
    echo "$*" >&2
    exit 1
}

# Main pushes must get their own concurrency group and never cancel a running
# build; pull requests keep only their newest run.
assert_concurrency() {
    local file=$1 prefix=$2 block
    block=$(tr -d '\r' < "$file" | sed -n '/^concurrency:/,/^jobs:/p')
    grep -Fxq "  group: ${prefix}-\${{ github.event_name }}-\${{ github.event.pull_request.number || github.sha }}" <<< "$block" ||
        fail "$file must key each push's concurrency group on github.sha"
    grep -Fxq "  cancel-in-progress: \${{ github.event_name == 'pull_request' }}" <<< "$block" ||
        fail "$file must cancel only pull request runs"
}
assert_concurrency .github/workflows/ci.yml ci
assert_concurrency .github/workflows/ci-ready.yml ci-ready
assert_concurrency .github/workflows/codeql.yml codeql

workflow=$(tr -d '\r' < .github/workflows/prerelease.yml)
[[ $(grep -c 'echo "publish=false"' <<< "$workflow") == 1 ]] ||
    fail "Every prerelease skip must use the warning helper"
grep -Fq 'skip() {' <<< "$workflow" || fail "Prerelease qualification must warn when it publishes nothing"
grep -Fq 'git rev-list --first-parent' <<< "$workflow" ||
    fail "Prerelease qualification must choose from main history"

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
export GITHUB_REPOSITORY=example/project GITHUB_REF=refs/heads/main
SHA_A=aaaaaaaabbbbbbbbccccccccddddddddeeeeeeee
SHA_B=bbbbbbbbccccccccddddddddeeeeeeeeffffffff
SHA_C=ccccccccddddddddeeeeeeeeffffffff11111111
export GITHUB_SHA=$SHA_A FIXTURE="$tmp" GITHUB_OUTPUT="$tmp/output"

step=$(awk '
    { sub(/\r$/, "") }
    /^          set -euo pipefail$/ { emit = 1 }
    /^  build:/ { exit }
    emit { sub(/^          /, ""); print }
' .github/workflows/prerelease.yml)
[[ -n $step ]] || fail "Could not extract the prerelease selection step"
step+=$'\nprintf "selected %s %s\\n" "$sha" "$run_number"'
printf '%s\n' "$step" > "$tmp/step.sh"
bash -n "$tmp/step.sh"

set_candidate() { # sha state gate delay pending
    printf '%s\n' "${2:-pass}" "${3:-}" "${4:-0}" "${5:-in_progress}" > "$FIXTURE/state-$1"
}

state_field() { # sha line default
    local file="$FIXTURE/state-$1" value
    if [[ -f $file ]]; then
        value=$(sed -n "${2}p" "$file")
        printf '%s' "${value:-$3}"
    else
        printf '%s' "$3"
    fi
}

candidate_index() {
    local i=0 candidate
    while IFS= read -r candidate; do
        i=$((i + 1))
        if [[ $candidate == "$1" ]]; then
            printf '%s' "$i"
            return 0
        fi
    done < "$FIXTURE/candidates"
    return 1
}

candidate_at() {
    sed -n "${1}p" "$FIXTURE/candidates"
}

git() {
    local sha
    case "$*" in
        'rev-list --first-parent --max-count=50 origin/main')
            cat "$FIXTURE/candidates" ;;
        'fetch --no-tags origin main')
            [[ ${FAIL_FETCH:-false} == false ]] ;;
        'merge-base --is-ancestor '*)
            sha=$3
            [[ $(state_field "$sha" 1 pass) != removed ]] ;;
        'rev-parse origin/main:.github/workflows/ci.yml')
            echo current ;;
        rev-parse\ *':.github/workflows/ci.yml')
            sha=${2%%:*}
            if [[ $(state_field "$sha" 1 pass) == changed ]]; then echo old; else echo current; fi ;;
        show\ *':Cargo.toml')
            printf 'version = "%s"\n' "${VERSION:-1.2.3}" ;;
        ls-remote\ --tags\ origin\ *)
            if [[ -n ${TAG_SHA:-} ]]; then printf '%s\t%s\n' "$TAG_SHA" "$4"; fi ;;
        *) return 2 ;;
    esac
}

sleep() {
    [[ $1 == 60 && ${polls:-0} -lt 56 ]] || exit 2
    polls=$((polls + 1))
    echo tick
}

run() { # file id run_number sha
    local file=$1 id=$2 run_number=$3 sha=$4
    local state gate delay pending status=completed result='"success"'
    state=$(state_field "$sha" 1 pass)
    gate=$(state_field "$sha" 2 '')
    delay=$(state_field "$sha" 3 0)
    pending=$(state_field "$sha" 4 in_progress)
    local out_sha=$sha out_event=push out_branch=main out_path=".github/workflows/${file}.yml"
    local out_id=$id out_number=$run_number
    if [[ -n $gate && $file == "$gate" ]]; then
        case $state in
            failed|cancelled|unknown)
                if ((polls < delay)); then
                    status=$pending
                    result=null
                else
                    case $state in
                        failed) result='"failure"' ;;
                        cancelled) result='"cancelled"' ;;
                        unknown) status=unknown; result=null ;;
                    esac
                fi ;;
            pass)
                if ((delay > 0 && polls < delay)); then
                    status=$pending
                    result=null
                fi ;;
            wrong-sha) out_sha=bad ;;
            wrong-event) out_event=pull_request ;;
            wrong-branch) out_branch=other ;;
            wrong-path) out_path=.github/workflows/other.yml ;;
            bad-id) out_id=0 ;;
            bad-number) out_number=0 ;;
        esac
    fi
    printf '{"id":%s,"run_number":%s,"head_sha":"%s","head_branch":"%s","event":"%s","path":"%s","status":"%s","conclusion":%s}' \
        "$out_id" "$out_number" "$out_sha" "$out_branch" "$out_event" "$out_path" "$status" "$result"
}

gh() {
    local path sha state gate idx run_number ci_id ready_id sec_id file id base name
    local parts=() count total=1 job_sha job_run_id conclusion=success job_status=completed jobs_json job_json
    case "$1 $2" in
        'api --paginate')
            path=$3
            case "$path" in
                "repos/$GITHUB_REPOSITORY/actions/runs?event=push&branch=main&head_sha="*'&per_page=100')
                    sha=${path#*head_sha=}
                    sha=${sha%%&*}
                    state=$(state_field "$sha" 1 pass)
                    [[ $state != api-error ]] || return 1
                    gate=$(state_field "$sha" 2 '')
                    idx=$(candidate_index "$sha") || return 2
                    run_number=$((73 + idx - 1))
                    ci_id=$((11 + (idx - 1) * 100))
                    ready_id=$((22 + (idx - 1) * 100))
                    sec_id=$((33 + (idx - 1) * 100))
                    for file in ci ci-ready secrets; do
                        case $file in
                            ci) id=$ci_id ;;
                            ci-ready) id=$ready_id ;;
                            secrets) id=$sec_id ;;
                        esac
                        if [[ $state == missing && $file == "$gate" ]]; then
                            continue
                        fi
                        parts+=("$(run "$file" "$id" "$run_number" "$sha")")
                    done
                    if [[ $state == duplicate ]]; then
                        file=${gate:-ci}
                        case $file in
                            ci) id=$ci_id ;;
                            ci-ready) id=$ready_id ;;
                            secrets) id=$sec_id ;;
                        esac
                        parts+=("$(run "$file" "$((id + 1))" "$run_number" "$sha")")
                    fi
                    count=${#parts[@]}
                    if [[ $state == truncated ]]; then
                        count=$((count + 1))
                    fi
                    printf '{"total_count":%s,"workflow_runs":[%s]}\n' \
                        "$count" "$(IFS=,; printf '%s' "${parts[*]}")" ;;
                "repos/$GITHUB_REPOSITORY/actions/runs/"*'/jobs?per_page=100')
                    id=${path#repos/$GITHUB_REPOSITORY/actions/runs/}
                    id=${id%%/*}
                    idx=$(((id - 1) / 100 + 1))
                    base=$((id - (idx - 1) * 100))
                    case $base in
                        11) name=test; file=ci ;;
                        22) name=windows-test; file=ci-ready ;;
                        33) name=secrets; file=secrets ;;
                        *) return 2 ;;
                    esac
                    sha=$(candidate_at "$idx")
                    state=$(state_field "$sha" 1 pass)
                    gate=$(state_field "$sha" 2 '')
                    job_sha=$sha
                    job_run_id=$id
                    if [[ $gate == "$name" ]]; then
                        case $state in
                            job-failed) conclusion=failure ;;
                            job-skipped) conclusion=skipped ;;
                            job-missing) total=0 ;;
                            job-wrong-run) job_run_id=$((id + 1)) ;;
                            job-wrong-sha) job_sha=bad ;;
                            job-truncated) total=2 ;;
                        esac
                    fi
                    job_json=$(printf '{"run_id":%s,"head_sha":"%s","name":"%s","status":"%s","conclusion":"%s"}' \
                        "$job_run_id" "$job_sha" "$name" "$job_status" "$conclusion")
                    if [[ $state == job-duplicate && $gate == "$name" ]]; then
                        total=2
                        jobs_json="$job_json,$job_json"
                    elif [[ $total == 0 ]]; then
                        jobs_json=""
                    else
                        jobs_json=$job_json
                    fi
                    printf '{"total_count":%s,"jobs":[%s]}\n' "$total" "$jobs_json" ;;
                *) return 2 ;;
            esac ;;
        'release view')
            [[ ${RELEASE_EXISTS:-false} == true ]] ;;
        'api repos/'*'/git/matching-refs/tags/v')
            printf '%s\n' "${LATEST_RUN:-0}" ;;
        *) return 2 ;;
    esac
}
export -f git gh sleep run candidate_index candidate_at state_field

reset_fixture() {
    : > "$GITHUB_OUTPUT"
    rm -f "$FIXTURE"/state-*
    printf '%s\n' "$SHA_A" > "$FIXTURE/candidates"
    export GITHUB_REF=refs/heads/main GITHUB_SHA=$SHA_A
    export RELEASE_EXISTS=false TAG_SHA= LATEST_RUN=0 VERSION=1.2.3 FAIL_FETCH=false
}

run_step() {
    local output rc=0
    export polls=0
    output=$(bash -euo pipefail -c "$step" 2>&1) || rc=$?
    STEP_RC=$rc
    STEP_OUTPUT=$output
    STEP_TICKS=$(grep -c '^tick$' <<< "$output" || true)
    STEP_PUBLISH=$(cat "$GITHUB_OUTPUT")
}

expect_publish() { # name sha run_number ticks
    local name=$1 sha=$2 run_number=$3 ticks=$4
    if [[ $STEP_RC -ne 0 || $STEP_TICKS -ne $ticks ||
          $STEP_OUTPUT != *"selected $sha $run_number"* ||
          $STEP_PUBLISH != *"publish=true"* || $STEP_PUBLISH != *"sha=$sha"* ||
          $STEP_PUBLISH != *"run_number=$run_number"* ||
          $STEP_PUBLISH != *"tag=v1.2.3-main.$run_number"* ]]; then
        fail "Failed publish $name (rc=$STEP_RC ticks=$STEP_TICKS): $STEP_OUTPUT | $STEP_PUBLISH"
    fi
}

expect_warning() { # name ticks
    local name=$1 ticks=$2
    if [[ $STEP_RC -ne 0 || $STEP_TICKS -ne $ticks ||
          $STEP_OUTPUT != *"::warning::"* || $STEP_OUTPUT == *"selected "* ||
          $STEP_PUBLISH != "publish=false" ]]; then
        fail "Failed warning $name (rc=$STEP_RC ticks=$STEP_TICKS): $STEP_OUTPUT | $STEP_PUBLISH"
    fi
}

expect_error() { # name
    local name=$1
    if [[ $STEP_RC -eq 0 || $STEP_PUBLISH == *"publish=true"* || $STEP_PUBLISH == *"publish=false"* ]]; then
        fail "Expected error for $name (rc=$STEP_RC): $STEP_OUTPUT | $STEP_PUBLISH"
    fi
}

# Immediate and pending qualification of the newest commit.
reset_fixture
set_candidate "$SHA_A" pass ci 0
run_step
expect_publish immediate "$SHA_A" 73 0

reset_fixture
set_candidate "$SHA_A" pass ci-ready 55
run_step
expect_publish boundary "$SHA_A" 73 55

reset_fixture
set_candidate "$SHA_A" pass ci-ready 56
run_step
expect_warning timeout 55

for gate in ci ci-ready secrets; do
    reset_fixture
    set_candidate "$SHA_A" pass "$gate" 2
    run_step
    expect_publish "delayed-$gate" "$SHA_A" 73 2

    reset_fixture
    set_candidate "$SHA_A" failed "$gate" 1
    run_step
    expect_warning "failed-$gate" 1

    reset_fixture
    set_candidate "$SHA_A" cancelled "$gate" 0
    run_step
    expect_warning "cancelled-$gate" 0
done
for status in queued requested waiting pending in_progress; do
    reset_fixture
    set_candidate "$SHA_A" pass ci-ready 1 "$status"
    run_step
    expect_publish "pending-$status" "$SHA_A" 73 1
done

# Newest passing commit wins over failed, missing or pending newer commits.
reset_fixture
printf '%s\n' "$SHA_A" "$SHA_B" > "$FIXTURE/candidates"
set_candidate "$SHA_A" failed ci 0
set_candidate "$SHA_B" pass ci 0
run_step
expect_publish newest-failed-older-pass "$SHA_B" 74 0

reset_fixture
printf '%s\n' "$SHA_A" "$SHA_B" "$SHA_C" > "$FIXTURE/candidates"
set_candidate "$SHA_A" failed ci 0
set_candidate "$SHA_B" cancelled ci-ready 0
set_candidate "$SHA_C" pass ci 0
run_step
expect_publish newest-two-failed-third-pass "$SHA_C" 75 0

reset_fixture
printf '%s\n' "$SHA_A" "$SHA_B" > "$FIXTURE/candidates"
set_candidate "$SHA_A" failed ci 2
set_candidate "$SHA_B" pass ci 0
run_step
expect_publish newest-pending-fails-older-pass "$SHA_B" 74 2

reset_fixture
printf '%s\n' "$SHA_A" "$SHA_B" > "$FIXTURE/candidates"
set_candidate "$SHA_A" missing ci-ready 0
set_candidate "$SHA_B" pass ci 0
run_step
expect_publish newest-missing-older-pass "$SHA_B" 74 0

reset_fixture
printf '%s\n' "$SHA_A" "$SHA_B" > "$FIXTURE/candidates"
set_candidate "$SHA_A" wrong-path ci-ready 0
set_candidate "$SHA_B" pass ci 0
run_step
expect_publish newest-wrong-path-older-pass "$SHA_B" 74 0

for state in job-failed job-skipped job-missing; do
    for job in test windows-test secrets; do
        reset_fixture
        printf '%s\n' "$SHA_A" "$SHA_B" > "$FIXTURE/candidates"
        set_candidate "$SHA_A" "$state" "$job" 0
        set_candidate "$SHA_B" pass ci 0
        run_step
        expect_publish "$state-$job-older-pass" "$SHA_B" 74 0
    done
done

reset_fixture
printf '%s\n' "$SHA_A" "$SHA_B" > "$FIXTURE/candidates"
set_candidate "$SHA_A" failed ci 0
set_candidate "$SHA_B" failed ci-ready 0
run_step
expect_warning all-failed 0

# Malformed or ambiguous API data fails closed instead of publishing.
for state in api-error truncated unknown wrong-sha wrong-event wrong-branch bad-id bad-number duplicate; do
    reset_fixture
    set_candidate "$SHA_A" "$state" ci 0
    run_step
    expect_error "$state"
done
for state in job-duplicate job-wrong-run job-wrong-sha job-truncated; do
    reset_fixture
    set_candidate "$SHA_A" "$state" test 0
    run_step
    expect_error "$state"
done

# Missing or mismatched evidence rejects a candidate; nothing left warns.
for state in missing wrong-path; do
    reset_fixture
    set_candidate "$SHA_A" "$state" ci-ready 0
    run_step
    expect_warning "$state" 0
done

# Provenance and integrity failures stay hard errors.
reset_fixture
set_candidate "$SHA_A" removed ci 0
run_step
expect_error removed

reset_fixture
set_candidate "$SHA_A" changed ci 0
run_step
expect_error changed

reset_fixture
set_candidate "$SHA_A" pass ci 0
export GITHUB_REF=refs/heads/other
run_step
expect_error bad-ref

reset_fixture
set_candidate "$SHA_A" pass ci 0
export GITHUB_SHA=bad
run_step
expect_error bad-sha

reset_fixture
set_candidate "$SHA_A" pass ci 0
export VERSION=not-semver
run_step
expect_error bad-version

reset_fixture
set_candidate "$SHA_A" pass ci 0
export FAIL_FETCH=true
run_step
expect_error fetch-failed

# Every skip path warns and publishes nothing.
reset_fixture
set_candidate "$SHA_A" pass ci 0
export TAG_SHA=$SHA_A RELEASE_EXISTS=true
run_step
expect_warning already-published 0

reset_fixture
set_candidate "$SHA_A" pass ci 0
export TAG_SHA=$SHA_B
run_step
expect_error tag-mismatch

reset_fixture
set_candidate "$SHA_A" pass ci 0
export TAG_SHA=$SHA_A LATEST_RUN=74
run_step
expect_warning unpublished-older-tag 0

reset_fixture
set_candidate "$SHA_A" pass ci 0
export TAG_SHA=$SHA_A LATEST_RUN=73
run_step
expect_publish resume-tag "$SHA_A" 73 0

reset_fixture
set_candidate "$SHA_A" pass ci 0
export LATEST_RUN=73
run_step
expect_warning not-newer 0

reset_fixture
set_candidate "$SHA_A" pass ci 0
export LATEST_RUN=72
run_step
expect_publish newer-than-tagged "$SHA_A" 73 0

echo 'Prerelease readiness checks passed.'
