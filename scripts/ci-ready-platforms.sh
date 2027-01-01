#!/usr/bin/env bash
# A lookup miss leaves every platform enabled. Run before installing Rust.
set -euo pipefail

[[ $PR_NUMBER =~ ^[1-9][0-9]*$ && $HEAD_SHA =~ ^[0-9a-f]{40}$ && $BASE_SHA =~ ^[0-9a-f]{40}$ ]] || exit 0
[[ $(git rev-parse --verify HEAD) == "$GITHUB_SHA" &&
   $(git rev-parse --verify HEAD^2) == "$HEAD_SHA" ]] || exit 0
merge_base=$(git rev-parse --verify HEAD^1) || exit 0
[[ $merge_base =~ ^[0-9a-f]{40}$ ]] || exit 0
tree=$(git rev-parse --verify 'HEAD^{tree}') || exit 0
[[ $tree =~ ^[0-9a-f]{40}$ ]] || exit 0
suffix="-draft-$PR_NUMBER-$merge_base-$HEAD_SHA-$tree"
workflow=${1:-ci-ready}
case "$workflow" in
    ci-ready)
        # A failed classifier can request more targets than the draft built.
        [[ ${BUILD_MODE:-} =~ ^(true|false)-(true|false)$ ]] || exit 0
        suffix+="-$BUILD_MODE"
        ;;
    ci-arm64) ;;
    *) exit 1 ;;
esac
if [[ $IS_DRAFT == true ]]; then
    echo "early=$suffix" >> "$GITHUB_OUTPUT"
    # Let Sonar measure changed Rust on the same tree. Otherwise cover
    # the merge now. Reader changes add extra records to the Sonar report.
    if [[ $workflow == ci-arm64 ]]; then exit 0; fi
    if ! git diff --quiet HEAD^2 HEAD ||
        ! git diff --quiet HEAD^1 HEAD -- '.github/sonar/*.rs' ||
        git diff --quiet HEAD^1 HEAD -- 'crates/*.rs' scripts/ci-linux-coverage.sh; then
        echo 'workspace=true' >> "$GITHUB_OUTPUT"
    fi
    exit 0
fi

# Look up this workflow, never an artifact by itself. A rerun can mix attempts.
# GitHub's pull_requests[].base.sha can lag behind the merge parent HEAD^1 when
# main advances; $suffix binds the PR, HEAD^1, HEAD^2 and tree to the draft run.
api="repos/$GITHUB_REPOSITORY/actions"
runs=$(gh api "$api/workflows/$workflow.yml/runs?event=pull_request&status=success&head_sha=$HEAD_SHA&per_page=10") || exit 0
run_ids=$(jq -r --arg path ".github/workflows/$workflow.yml" --arg repo "$GITHUB_REPOSITORY" --arg head "$HEAD_SHA" --argjson pr "$PR_NUMBER" '
    .workflow_runs[]? |
    select(.path == $path and .event == "pull_request" and .conclusion == "success" and .status == "completed" and
        .run_attempt == 1 and .head_repository.full_name == $repo and .head_sha == $head and
        any(.pull_requests[]?; .number == $pr and .head.sha == $head and
            (.base.sha | type == "string" and test("^[0-9a-f]{40}$")))) | .id' <<< "$runs") || exit 0
[[ -n $run_ids ]] || exit 0

while IFS= read -r run; do
    [[ $run =~ ^[1-9][0-9]*$ ]] || continue
    jobs=$(gh api "$api/runs/$run/jobs?per_page=100") || continue
    # An apparently successful matrix job can have run just the placeholder.
    # Check the steps selected by this plan and reject jobs from a later attempt.
    evidence=$(jq -er --argjson run "$run" --arg workflow "$workflow" --arg arm "Tests$suffix" '
        .jobs as $jobs |
        def passed($job; $step):
            any($jobs[]; .name == $job and .conclusion == "success" and
                any(.steps[]?; .name == $step and .conclusion == "success"));
        def gateway($os):
            all("Desktop gateway tests", "Desktop gateway clippy", "TUI starts the desktop gateway";
                passed("desktop-gateway (\($os))"; .));
        select(.total_count == ($jobs | length) and .total_count == ($jobs | map(.name) | unique | length) and
            all($jobs[]; .run_id == $run and .run_attempt == 1 and .head_sha == env.HEAD_SHA)) |
        select(if $workflow == "ci-arm64" then passed("test-linux-arm64"; $arm)
        else
            (env.BUILD_MODE | split("-")) as [$cross, $release] |
            (if $cross == "true" then "Cross build hermes" else "Pass the required check without a build" end) as $build |
            (if $release == "true" then "Build hermes" else "Pass the required check without a Mac" end) as $arm_mac |
            passed("windows-test"; "Require both Windows halves") and
            all("cli", "libraries";
                passed("windows-half (\(.))"; "Native tests with line coverage") and
                passed("windows-half (\(.))"; "Keep the Windows coverage report")) and
            passed("windows-half (libraries)"; "Native documentation tests") and
            passed("windows-half (libraries)"; "Token store key in Credential Manager by default") and
            all("Webhook launchd lifecycle", "Write guard, update, home selection, backup and linked-home tests",
                "Reply recovery and media cache tests with line coverage", "Native tests with line coverage",
                "Native documentation tests", "Token store key in Keychain", "Keep the macOS coverage reports",
                "Plugin provenance tests"; passed("macos-test"; .)) and
            passed("macos-build (macos-latest, aarch64-apple-darwin)"; $arm_mac) and
            passed("macos-build (macos-latest, x86_64-apple-darwin)"; "Check hermes") and
            all("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "x86_64-unknown-linux-musl", "x86_64-pc-windows-gnu";
                passed("cross-build (\(.))"; $build)) and
            (env.GATEWAY == "false" or (gateway("ubuntu-latest") and gateway("windows-latest"))) and
            (env.MAC_GATEWAY == "false" or gateway("macos-latest"))
        end) |
        (passed("coverage"; "Join the halves") and
            passed("coverage"; "Keep the coverage report for Codecov and SonarCloud") and
            all(1, 2; passed("coverage-half (\(.))"; "Keep this half\u0027s coverage report"))) as $workspace |
        ($workspace and passed("upload coverage to Codecov"; "Upload core coverage to Codecov")) as $codecov |
        ($workspace and passed("upload macOS coverage to Codecov"; "Upload macOS coverage to Codecov")) as $codecov_macos |
        "\($workspace) \($codecov) \($codecov_macos)"
    ' <<< "$jobs") || continue
    if [[ $workflow == ci-arm64 ]]; then
        echo "Verified Arm test run $run for PR #$PR_NUMBER at $HEAD_SHA on $merge_base." >> "$GITHUB_STEP_SUMMARY"
        echo "run=$run" >> "$GITHUB_OUTPUT"
        exit 0
    fi

    read -r has_workspace has_codecov has_codecov_macos <<< "$evidence"
    [[ -n ${RUNNER_TEMP:-} && -d $RUNNER_TEMP ]] || exit 0
    dir="$RUNNER_TEMP/draft-platforms"
    rm -rf -- "$dir"
    mkdir "$dir" || exit 0
    ok=true
    for os in windows-cli windows-libraries macos; do
        if ! gh run download "$run" --repo "$GITHUB_REPOSITORY" --name "coverage-rust-$os$suffix" --dir "$dir/$os"; then
            ok=false
            break
        fi
    done
    if [[ $ok == true ]]; then
        for file in "$dir"/windows-{cli,libraries}/coverage-rust-windows.lcov "$dir/macos/coverage-rust-macos"{,-reply}.lcov; do
            if [[ ! -f $file || -L $file ]] ||
                ! grep -q '^SF:.' "$file" ||
                ! grep -qE '^DA:[0-9]+,[0-9]+' "$file" ||
                [[ $(tail -n 1 "$file" | tr -d '\r') != end_of_record ]]; then
                ok=false
                break
            fi
        done
    fi
    if [[ $ok != true ]]; then
        rm -rf -- "$dir"
        continue
    fi
    # Codecov reads the 2 Windows reports by directory and both macOS files by name.
    if ! cp "$dir/macos/coverage-rust-macos"{,-reply}.lcov "$dir/"; then
        rm -rf -- "$dir"
        exit 0
    fi
    echo "Verified draft platform run $run for PR #$PR_NUMBER at $HEAD_SHA on $merge_base." >> "$GITHUB_STEP_SUMMARY"
    echo "run=$run" >> "$GITHUB_OUTPUT"
    if [[ $has_workspace == true ]]; then
        echo "workspace_run=$run" >> "$GITHUB_OUTPUT"
    fi
    if [[ $has_codecov == true ]]; then
        echo "codecov_uploaded=true" >> "$GITHUB_OUTPUT"
    fi
    if [[ $has_codecov_macos == true ]]; then
        echo "codecov_macos_uploaded=true" >> "$GITHUB_OUTPUT"
    fi
    exit 0
done <<< "$run_ids"
