#!/usr/bin/env bash
# The workflow checks out the PR head and diffs against the live base. A lookup
# miss must leave the ordinary mutation plan intact.
set -euo pipefail
[[ $PR_NUMBER =~ ^[1-9][0-9]*$ && $EVENT_BASE =~ ^[0-9a-f]{40}$ &&
   $BASE_SHA =~ ^[0-9a-f]{40}$ && $HEAD_SHA =~ ^[0-9a-f]{40}$ &&
   $1 =~ ^[0-9a-f]{40}$ && $2 =~ ^[0-9a-f]{40}$ &&
   $DESKTOP =~ ^(true|false)$ && $EMPTY =~ ^(true|false)$ ]] || exit 0
[[ $(git rev-parse --verify HEAD) == "$HEAD_SHA" ]] || exit 0
key="$PR_NUMBER-$BASE_SHA-$HEAD_SHA-$1-$2-$EMPTY-$DESKTOP"
# The branch can predate both tips. Require main to have advanced without
# changing where the diff starts, then bind both tips to the proof.
if [[ $EVENT_BASE != "$BASE_SHA" ]]; then
    [[ ${3:-} =~ ^[0-9a-f]{40}$ ]] || exit 0
    git merge-base --is-ancestor "$EVENT_BASE" "$BASE_SHA" || exit 0
    start=$(git merge-base --all "$EVENT_BASE" "$HEAD_SHA") || exit 0
    [[ $start == "$3" ]] || exit 0
    key+="-$EVENT_BASE"
fi
if [[ $IS_DRAFT == true ]]; then
    echo "draft_key=$key" >> "$GITHUB_OUTPUT"
    exit 0
fi

api="repos/$GITHUB_REPOSITORY/actions"
runs=$(gh api "$api/workflows/mutants.yml/runs?event=pull_request&head_sha=$HEAD_SHA&status=success&per_page=10") || exit 0
run=$(jq -er --arg repo "$GITHUB_REPOSITORY" --arg head "$HEAD_SHA" --arg base "$EVENT_BASE" --argjson pr "$PR_NUMBER" '
    first(.workflow_runs[]? |
        select(.event == "pull_request" and .path == ".github/workflows/mutants.yml" and
            .status == "completed" and .conclusion == "success" and .run_attempt == 1 and
            .head_repository.full_name == $repo and .head_sha == $head and
            any(.pull_requests[]?; .number == $pr and .base.sha == $base and .head.sha == $head)) | .id)
' <<< "$runs") || exit 0
[[ $run =~ ^[1-9][0-9]*$ ]] || exit 0
jobs=$(gh api "$api/runs/$run/jobs?per_page=100") || exit 0
jq -e --argjson run "$run" --arg key "Verified draft $key " --argjson empty "$EMPTY" --argjson desktop "$DESKTOP" '
    def passed($job; $step):
        any(.jobs[]; .name == $job and .conclusion == "success" and
            any(.steps[]; .name == $step and .conclusion == "success"));
    [.jobs[]? | select(.name == "mutants" and .conclusion == "success") |
        .steps[] | select(.conclusion == "success" and (.name | startswith($key))) |
        .name | ltrimstr($key)] as $proof |
    select(.total_count == (.jobs | length) and ($proof | length) == 1 and
        all(.jobs[]; .run_id == $run and .run_attempt == 1 and .head_sha == env.HEAD_SHA)) |
    ($proof[0] | select(test("^(0|[1-9][0-9]?)$")) | tonumber) as $count |
    $count <= 32 and passed("mutants"; "Check the shards") and
    (if $empty then $count == 0 else passed("diff"; "Count the mutants and plan the shards") end) and
    (if $desktop then passed("desktop"; "Mutate the changed desktop lines") else true end) and
    ([.jobs[] | select(.name | startswith("shard ("))] | length) == $count and
    ([range($count) as $i | passed("shard (\($i))"; "Mutate the changed lines")] | all)
' <<< "$jobs" >/dev/null || exit 0
echo "url=$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$run" >> "$GITHUB_OUTPUT"
