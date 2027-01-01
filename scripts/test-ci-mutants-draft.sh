#!/usr/bin/env bash
# Exercise the draft selector and the required job from the workflow, offline.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
export GITHUB_REPOSITORY=example/project GITHUB_SERVER_URL=https://github.com
export GITHUB_OUTPUT="$tmp/out" GITHUB_STEP_SUMMARY="$tmp/summary"
export BASE_SHA=1111111122222222333333334444444455555555
export HEAD_SHA=aaaaaaaabbbbbbbbccccccccddddddddeeeeeeee
export PR_NUMBER=42 EVENT_BASE="$BASE_SHA" DESKTOP=true EMPTY=false
blob=ffffffffeeeeeeeeddddddddccccccccbbbbbbbb
installer=0000000011111111222222223333333344444444
export TIP="$HEAD_SHA"
git() {
    case "$*" in
        'rev-parse --verify HEAD') echo "$TIP" ;;
        "merge-base --is-ancestor $EVENT_BASE $BASE_SHA") [[ ${ADVANCED:-} == true ]] ;;
        "merge-base --all $EVENT_BASE $HEAD_SHA") echo "${EVENT_START-$EVENT_BASE}" ;;
        'merge-base --all '*) echo "${MERGE_BASE-$BASE_SHA}" ;;
        'rev-parse --verify '*:scripts/ci-install-build-deps.sh) echo "$INSTALLER_BLOB" ;;
        "cat-file -t $INSTALLER_BLOB") echo blob ;;
        *) return 1 ;;
    esac
}
gh() {
    case "$*" in
        "api repos/$GITHUB_REPOSITORY/actions/workflows/mutants.yml/runs?event=pull_request&head_sha=$HEAD_SHA&status=success&per_page=10") echo "$RUNS" ;;
        "api repos/$GITHUB_REPOSITORY/actions/runs/99/jobs?per_page=100") echo "$JOBS" ;;
        "api repos/$GITHUB_REPOSITORY/contents/.github/workflows/mutants.yml?ref="*" --jq .sha") echo "$blob" ;;
        "api repos/$GITHUB_REPOSITORY/actions/workflows/mutants.yml/runs?event=workflow_dispatch&status=success&per_page=100") echo "$MANUAL" ;;
        *) exit 1 ;;
    esac
}
export -f git gh
select_run() {
    : > "$GITHUB_OUTPUT"
    IS_DRAFT=$1 bash scripts/ci-mutants-draft.sh "$blob" "$installer" 2>"$tmp/errors"
    if [[ -s $tmp/errors ]]; then cat "$tmp/errors" >&2; exit 1; fi
    cat "$GITHUB_OUTPUT"
}
key="$PR_NUMBER-$BASE_SHA-$HEAD_SHA-$blob-$installer-$EMPTY-$DESKTOP"
want="url=$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/99"
[[ $(select_run true) == "draft_key=$key" ]]
RUNS=$(jq -cn '{workflow_runs:[{id:99,event:"pull_request",path:".github/workflows/mutants.yml",
    status:"completed",conclusion:"success",run_attempt:1,head_repository:{full_name:env.GITHUB_REPOSITORY},
    head_sha:env.HEAD_SHA,pull_requests:[{number:42,base:{sha:env.BASE_SHA},head:{sha:env.HEAD_SHA}}]}]}')
JOBS=$(jq -cn --arg stamp "Verified draft $key 2" '
    def job($name; $steps): {name:$name,conclusion:"success",run_id:99,run_attempt:1,head_sha:env.HEAD_SHA,
        steps:[$steps[]|{name:.,conclusion:"success"}]};
    {total_count:5, jobs:[
        job("diff";["Count the mutants and plan the shards"]),
        job("mutants";["Check the shards",$stamp]),
        job("desktop";["Mutate the changed desktop lines"]),
        job("shard (0)";["Mutate the changed lines"]),
        job("shard (1)";["Mutate the changed lines"])]}')
export RUNS JOBS
[[ $(select_run false) == "$want" ]]
miss() {
    local actual
    actual=$(select_run false)
    [[ -z $actual ]] || { echo "unexpected reuse: $1" >&2; exit 1; }
}
TIP="$blob" miss checkout
EVENT_BASE="$installer" miss stale
PR_NUMBER=43 miss number
blob="$BASE_SHA" miss workflow
installer="$HEAD_SHA" miss installer
DESKTOP=false miss desktop
EMPTY=true miss crates
RUNS='{}' miss no-run
JOBS='{}' miss no-jobs
for edit in '.event="workflow_dispatch"' '.run_attempt=2' '.path="other"' '.head_sha="other"' \
    '.head_repository.full_name="fork"' '.pull_requests[0].base.sha="old"' \
    '.pull_requests[0].head.sha="old"' '.pull_requests[0].number=41' '.conclusion="cancelled"' \
    '.status="queued"' '.id="fake"' 'del(.pull_requests)'; do
    RUNS=$(jq -c ".workflow_runs[0] |= ($edit)" <<< "$RUNS") miss "$edit"
done
for edit in '.total_count=6' '.jobs[0].conclusion="skipped"' '.jobs[1].steps[1].conclusion="skipped"' \
    '.jobs[0].run_attempt=2' '.jobs[1].head_sha="other"' '.jobs[2].run_id=100' \
    '.jobs[1].steps[1].name="other"' '.jobs[1].steps[1].name+="1"' '.jobs[1].steps+=.jobs[1].steps' \
    '.jobs[2].steps[0].conclusion="skipped"' '.jobs[3].name="shard (1)"' \
    '.jobs[4].conclusion="failure"' '.jobs[4].steps[0].conclusion="cancelled"'; do
    JOBS=$(jq -c "$edit" <<< "$JOBS") miss "$edit"
done
desktop_only=$(jq -c --arg stamp "Verified draft $PR_NUMBER-$BASE_SHA-$HEAD_SHA-$blob-$installer-true-true 0" \
    '.jobs |= .[:3] | .total_count=3 | .jobs[0].steps=[] | .jobs[1].steps[1].name=$stamp' <<< "$JOBS")
[[ $(EMPTY=true JOBS="$desktop_only" select_run false) == "$want" ]]

# Execute the workflow step too. Only an exact pre-check may replace a missing draft.
sed -n '/^      - name: Reuse a verified draft/,/^      - name: Install the pinned Rust toolchain/p' .github/workflows/mutants.yml |
    sed -n '/^        run: |$/,$ {s/^          //p;}' > "$tmp/reuse"
test -s "$tmp/reuse"
export GITHUB_WORKFLOW_SHA="$HEAD_SHA" IS_DRAFT=false PARALLEL=true blob INSTALLER_BLOB="$installer"
manual_url="$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/98"
manual() {
    jq -cn --arg name "$1" --arg url "$manual_url" '{workflow_runs:[{
        display_title:$name, head_sha:env.BASE_SHA, html_url:$url, status:"completed",
        conclusion:"success", run_attempt:1, event:"workflow_dispatch", path:".github/workflows/mutants.yml"}]}'
}
reuse() {
    : > "$GITHUB_OUTPUT"
    bash -euo pipefail "$tmp/reuse"
    [[ $(cat "$GITHUB_OUTPUT") == "$1" ]] || { echo "unexpected reuse: $2" >&2; exit 1; }
}
name="Mutants $BASE_SHA...$HEAD_SHA"
MANUAL=$(manual "$name PR $PR_NUMBER")
export MANUAL
reuse "$want" prefer-draft
# Both runs fetched the same newer main. The event still names the merge base.
(
    export EVENT_BASE=9999999988888888777777776666666655555555
    export MERGE_BASE="$EVENT_BASE" ADVANCED=true
    IS_DRAFT=true reuse "draft_key=$key-$EVENT_BASE" exact-bases
    RUNS=$(jq '.workflow_runs[0].pull_requests[0].base.sha=env.EVENT_BASE' <<< "$RUNS")
    reuse '' missing-live-proof
    JOBS=$(jq --arg stamp "Verified draft $key-$EVENT_BASE 2" '.jobs[1].steps[1].name=$stamp' <<< "$JOBS")
    reuse "$want" same-live-base
    BASE_SHA="$installer" reuse '' changed-live-base
    MERGE_BASE="$installer" reuse '' unrelated-event
    MERGE_BASE="$EVENT_BASE"$'\n'"$BASE_SHA" reuse '' ambiguous-ancestry
    MERGE_BASE='' reuse '' no-ancestry
    RUNS='{}' reuse '' no-manual-fallback
    RUNS=$(jq '.workflow_runs[0].pull_requests[0].base.sha=env.BASE_SHA' <<< "$RUNS") reuse '' changed-event
    JOBS=$(jq '.jobs[4].conclusion="failure"' <<< "$JOBS") reuse '' failed-shard
    # The branch can predate both tips. Both comparisons must start at the same commit.
    export MERGE_BASE="$blob" EVENT_START="$blob"
    IS_DRAFT=true reuse "draft_key=$key-$EVENT_BASE" older-fork-point
    reuse "$want" same-fork-point
    ADVANCED=false reuse '' unrelated-main
    EVENT_START="$installer" reuse '' changed-fork-point
    EVENT_START="$blob"$'\n'"$installer" reuse '' ambiguous-event-base
    EVENT_START='' reuse '' missing-event-base
)
JOBS='{}' reuse "url=$manual_url" manual
RUNS='{}' IS_DRAFT=true reuse "draft_key=$key"$'\n'"url=$manual_url" early
RUNS='{}' EVENT_BASE="$blob" reuse '' stale-base
RUNS='{}' MANUAL=$(manual "$name PR 43") reuse '' wrong-pr
RUNS='{}' MANUAL=$(manual "Mutants $blob...$HEAD_SHA PR 42") reuse '' wrong-base
RUNS='{}' MANUAL=$(manual "Mutants $BASE_SHA...$blob PR 42") reuse '' wrong-head
RUNS='{}' MANUAL=$(manual "$name") reuse '' no-pr
RUNS='{}' MANUAL=$(jq '.workflow_runs[0].conclusion="failure"' <<< "$MANUAL") reuse '' failed
RUNS='{}' MANUAL=$(jq '.workflow_runs[0].run_attempt=2' <<< "$MANUAL") reuse '' retry
PARALLEL=false MANUAL=$(manual "$name") reuse "url=$manual_url" ordinary

# A required leg which disappears must never qualify for this proof.
sed -n '/^      - name: Check the shards$/,/^      # Put the tested inputs/p' .github/workflows/mutants.yml |
    sed -n '/^        run: |$/,$ {s/^          //p;}' > "$tmp/check"
test -s "$tmp/check"
export DIFF=success SHARD=success DESKTOP=success COUNT=2 NEEDS_DESKTOP=true REUSED_RUN=''
check() { bash -euo pipefail "$tmp/check"; }
reject() { if check; then echo "unexpected pass: $1" >&2; exit 1; fi; }
check
DIFF=failure reject diff
EMPTY='' reject missing-diff
NEEDS_DESKTOP='' reject missing-desktop
COUNT=33 reject invalid-plan
COUNT=32 check
SHARD=skipped reject shard
DESKTOP=skipped reject desktop
DESKTOP=cancelled reject cancelled
COUNT='' reject unplanned
SHARD=skipped COUNT=0 check
EMPTY=true reject inconsistent-plan
EMPTY=true SHARD=skipped COUNT='' check
NEEDS_DESKTOP=false DESKTOP=skipped check
REUSED_RUN=url SHARD=skipped DESKTOP=skipped COUNT='' check
REUSED_RUN=url reject unexpected
echo 'Mutation draft reuse and required job checks passed'

# Check the ordinary shard against the cache writer, without contacting Actions.
sed -n '/^  shard:$/,/^  desktop:$/p' .github/workflows/mutants.yml > "$tmp/shard"
sed -n '/^  test-core:$/,/^  [a-z].*:$/p' .github/workflows/ci.yml > "$tmp/writer"
cache_key() {
    sed -n '/link-arg=-fuse-ld=mold/,/^      - name: Install cargo-/s/^          shared-key: //p' "$1"
}
key=$(cache_key "$tmp/writer")
[[ -n $key && $key == "$(cache_key "$tmp/shard")" ]]
grep -Fxq '          save-if: "false"' "$tmp/shard"

# Run the real shard script with a fake cargo and observe what reaches rustc.
sed -n '/^      - name: Mutate the changed lines$/,/^      - name: Keep the mutants output$/s/^          //p' "$tmp/shard" > "$tmp/mutate"
mkdir "$tmp/runner temp"
cat > "$tmp/cargo" <<'CARGO'
#!/usr/bin/env bash
set -euo pipefail
[[ $1 == mutants && $CARGO_INCREMENTAL == 1 ]]
[[ $RUSTFLAGS == '-C link-arg=-fuse-ld=mold' && $CARGO_ENCODED_RUSTFLAGS == "$EXPECTED_FLAGS" ]]
"$RUSTC_WORKSPACE_WRAPPER" printf '<%s>' 'path with spaces' > "$RUNNER_TEMP/args"
env 'CARGO_BIN_EXE_hermes-parity-tools=path with spaces' \
    "$RUSTC_WORKSPACE_WRAPPER" bash -c 'printenv CARGO_BIN_EXE_hermes-parity-tools' |
    grep -Fxq 'path with spaces'
exit "$FAKE_STATUS"
CARGO
chmod +x "$tmp/cargo"
export PATH="$tmp:$PATH" RUNNER_TEMP="$tmp/runner temp" SOFT_LIMIT_MINUTES=1
(
    cd "$tmp"
    export EXPECTED_FLAGS=$'-C\x1flink-arg=-fuse-ld=mold' RUSTFLAGS='-C link-arg=-fuse-ld=mold'
    export CARGO_ENCODED_RUSTFLAGS="$EXPECTED_FLAGS" RUSTC_WORKSPACE_WRAPPER=''
    ASSIGNMENT=round-robin SHARD=0/1 FAKE_STATUS=0 bash -euo pipefail mutate
    [[ $(cat "$RUNNER_TEMP/args") == '<path with spaces><--cfg><coverage>' ]]
    if ASSIGNMENT=round-robin SHARD=0/1 FAKE_STATUS=2 bash -euo pipefail mutate 2>error; then exit 1; fi
    grep -Fq 'Missed or timed-out mutants' error
    if ASSIGNMENT=round-robin SHARD=0/1 RUSTC_WORKSPACE_WRAPPER=occupied FAKE_STATUS=0 bash -euo pipefail mutate 2>error; then exit 1; fi
    grep -Fq 'existing workspace compiler wrapper' error
)
echo 'Mutation cache and coverage flags passed'

# Run the workflow planner offline. Only the first shard also tests the agent.
sed -n '/^      - name: Count the mutants/,/^  shard:$/p' .github/workflows/mutants.yml |
    sed -n '/^        run: |$/,$s/^          //p' > "$tmp/plan"
(
    cd "$tmp"
    git() { [[ $1 == diff ]]; }
    cargo() { [[ $* == 'mutants --in-diff '*" --list --json" ]]; cat list.json; }
    export -f git cargo
    plan() {
        : > "$GITHUB_OUTPUT"
        bash -euo pipefail plan || return 1
        sed -n 's/^assignment=//p' "$GITHUB_OUTPUT"
    }
    jq -cn '[range(18) | (if . == 0 then "agent" else "tools" end) as $p |
        {package:("hermes-"+$p),file:($p+".rs"),name:("f[0]::f("+tostring+")"),diff:"sample"}]' > list.json
    result=$(plan)
    [[ $result =~ ^[a-f0-9]{64}: ]]
    export MUTANT_PACKAGES
    MUTANT_PACKAGES=$(sed -n 's/^packages=//p' "$GITHUB_OUTPUT")
    [[ $MUTANT_PACKAGES == 'hermes-agent hermes-tools' ]]
    jq -e 'sort_by(length) | .[0] == [0,2,4,6,8,10,12,14] and
        .[1] == [1,3,5,7,9,11,13,15,16,17]' <<< "${result#*:}" >/dev/null
    # Repeats across both shards have a measured cost. Three desktop cases
    # split over two shards are too few to justify a move.
    cp list.json original.json
    sed 's/hermes-tools/hermes-desktop-gateway/g' original.json > list.json
    dense=$(plan)
    [[ $dense =~ ^[a-f0-9]{64}: ]]
    jq -e '.[0] == [0,2,4,6,8,10,12] and .[1] == [1,3,5,7,9,11,13,14,15,16,17]' \
        <<< "${dense#*:}" >/dev/null
    jq 'to_entries | map(if (.key == 1 or .key == 2 or .key == 4)
        then .value + {package:"hermes-desktop-gateway",file:"chat.rs"}
        else .value + {file:(.key | tostring)} end)' original.json > list.json
    [[ $(plan) == round-robin ]]
    cp original.json list.json
    export SHARD=0/2 ASSIGNMENT="$result"
    mkdir mutants.out
    unset -f cargo
    cat > cargo <<'CARGO'
#!/usr/bin/env bash
set -euo pipefail
if [[ $* == *' --list --json'* ]]; then
    if [[ -n ${RUSTC_WORKSPACE_WRAPPER:-} ]]; then
        [[ $* == *' --package=hermes-agent --package=hermes-tools'* ]]
    else
        [[ $* != *' --package='* ]]
    fi
    if [[ -n ${DROP_CASE:-} ]]; then jq '.[1:]' list.json; else cat list.json; fi
    exit
fi
[[ $* == *' --re '* && $* == *' --timeout-multiplier 2'* ]]
[[ $* == *' --package=hermes-agent --package=hermes-tools'* ]]
if [[ -z ${IDS:-} ]]; then
    IDS=$(python3 - "$@" <<'PY'
import json, re, sys

pattern = sys.argv[sys.argv.index("--re") + 1]
assert pattern.startswith(r"\A(?:") and pattern.endswith(r")\z")
with open("list.json", encoding="utf-8") as f:
    print(json.dumps([i for i, m in enumerate(json.load(f)) if re.fullmatch(pattern[:-2], m["name"])]))
PY
    )
fi
jq --argjson ids "$IDS" '{outcomes: ([{scenario:"Baseline",summary:"Success"}] +
    [.[$ids[]] | {scenario:{Mutant:del(.diff)},summary:"CaughtMutant"}])}' \
    list.json > mutants.out/outcomes.json
CARGO
    for shard in 0 1; do
        SHARD="$shard/2" bash -euo pipefail mutate
        jq -ce --argjson plan "${result#*:}" --argjson shard "$shard" \
            '.outcomes[1:] | map(.scenario.Mutant.name) == ($plan[$shard] | map("f[0]::f(\(.))"))' \
            mutants.out/outcomes.json >/dev/null
    done
    for wrong in '[0,2]' '[0,2,4,6,8,10,12,12]' '[0,2,4,6,8,10,12,16]'; do
        if IDS="$wrong" bash -euo pipefail mutate 2>error; then exit 1; fi
        grep -Fq 'Completed mutants differ' error
    done
    if DROP_CASE=1 bash -euo pipefail mutate 2>error; then exit 1; fi
    grep -Fq 'inventory changed' error
    sed -i 's/hermes-agent/hermes-unmeasured/' list.json
    if bash -euo pipefail mutate 2>error; then exit 1; fi
    grep -Fq 'inventory changed' error
    [[ $(plan) == round-robin ]]
)
echo 'Mutation partition checks passed'
