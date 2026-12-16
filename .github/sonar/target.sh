#!/usr/bin/env bash
# Use the GitHub API, never a PR-authored artifact, to choose what to analyse.
set -euo pipefail
[[ $RUN_ID =~ ^[0-9]+$ && $MODE =~ ^(verify|live)$ ]]
repo="repos/$GITHUB_REPOSITORY"
run=$(gh api "$repo/actions/runs/$RUN_ID" | jq -c '{
  id, event, path, head_sha, head_branch, conclusion,
  bases: [.pull_requests[]? | {number, sha: .base.sha}],
  repository: (.repository | {id, full_name}),
  head_repository: {id: .head_repository.id, owner: .head_repository.owner.login}
}')
jq -e --arg repo "$GITHUB_REPOSITORY" --arg id "$RUN_ID" '
  (.id | tostring) == $id and .repository.full_name == $repo and .conclusion == "success" and
  (.repository.id | type) == "number" and (.head_repository.id | type) == "number" and
  (.path == ".github/workflows/ci-ready.yml" or .path == ".github/workflows/sonar-pr.yml")
' <<< "$run" >/dev/null
sha=$(jq -r .head_sha <<< "$run")
[[ $sha =~ ^[0-9a-f]{40}$ ]]
case $(jq -r .event <<< "$run") in
  push)
    jq -e '.path == ".github/workflows/ci-ready.yml" and .head_branch == "main" and
      .head_repository.id == .repository.id' <<< "$run" >/dev/null
    current=$(gh api "$repo/branches/main" --jq .commit.sha)
    [[ $current =~ ^[0-9a-f]{40}$ ]]
    if [[ $current != "$sha" ]]; then
      echo "Superseded main run"
      exit 0
    fi
    ;;
  pull_request)
    # GitHub can omit workflow_run.pull_requests for fork builds.
    ref=$(jq -er '.head_repository.owner + ":" + .head_branch' <<< "$run")
    prs=$(gh api --method GET "$repo/pulls" -f state=all -f "head=$ref" -F per_page=100 --paginate --slurp)
    pr=$(jq -c --argjson run "$run" --arg mode "$MODE" '
      [ .[][] | select(.head.sha == $run.head_sha and .head.ref == $run.head_branch and
          .head.repo.id == $run.head_repository.id and .base.repo.id == $run.repository.id and
          (.state == "open" or $mode == "verify")) ]
      | if length > 1 then error("ambiguous PR") else .[0] // empty end' <<< "$prs")
    if [[ -z $pr ]]; then
      echo "No current pull request for the verified head"
      [[ $MODE == live ]] && exit 0
      exit 1
    fi
    number=$(jq -r .number <<< "$pr")
    path=$(jq -r .path <<< "$run")
    # Drafts and forks always measure the PR head. For local ready builds,
    # reuse CI's merge coverage only if the base was already in the head.
    producer=.github/workflows/sonar-pr.yml
    base_sha=
    if [[ $MODE == verify && ${GITHUB_EVENT_NAME:-} == workflow_dispatch ]]; then
      # Historical PRs may have been promoted or merged since the build.
      if [[ $path == .github/workflows/ci-ready.yml ]]; then
        base_sha=$(jq -er .base.sha <<< "$pr")
      fi
    elif jq -e '(.draft | not) and .head.repo.id == .base.repo.id' <<< "$pr" >/dev/null; then
      base_sha=$(jq -er --argjson n "$number" '.bases[] | select(.number == $n) | .sha' <<< "$run")
    fi
    if [[ -n $base_sha ]]; then
      [[ $base_sha =~ ^[0-9a-f]{40}$ ]]
      behind=$(gh api "$repo/compare/$base_sha...$sha" --jq .behind_by)
      [[ $behind =~ ^[0-9]+$ ]]
      if [[ $behind == 0 ]]; then producer=.github/workflows/ci-ready.yml; fi
    fi
    [[ $path == "$producer" ]] || exit 0
    branch=$(jq -r .head.ref <<< "$pr")
    base=$(jq -r .base.ref <<< "$pr")
    comparison=$(jq -er .base.sha <<< "$pr")
    [[ $comparison =~ ^[0-9a-f]{40}$ ]]
    [[ $number =~ ^[0-9]+$ && $branch =~ ^[a-zA-Z0-9_./-]+$ && $base =~ ^[a-zA-Z0-9_./-]+$ ]]
    printf 'number=%s\nbranch=%s\nbase=%s\ncomparison=%s\n' "$number" "$branch" "$base" "$comparison" >> "$GITHUB_OUTPUT"
    ;;
  workflow_dispatch) echo "Manual CI builds have no automatic analysis target"; exit 0 ;;
  *) exit 1 ;;
esac
echo "sha=$sha" >> "$GITHUB_OUTPUT"
