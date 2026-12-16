#!/usr/bin/env bash
# Exercise delivery and import checks without an account or a network connection.
set -euo pipefail
cd "$(dirname "$0")"
export GITHUB_REPOSITORY=example/repo RUN_ID=42 MODE=verify
export RUNNER_TEMP
RUNNER_TEMP=$(mktemp -d)
trap 'rm -f "$RUNNER_TEMP"/{changes,output,summary,rust.lcov,expected,imported}; rmdir "$RUNNER_TEMP"' EXIT
export GITHUB_OUTPUT="$RUNNER_TEMP/output" GITHUB_STEP_SUMMARY="$RUNNER_TEMP/summary"
export run prs main_tip behind
export GITHUB_EVENT_NAME=workflow_run
behind=0
sha=0123456789012345678901234567890123456789
main_tip=$sha
run='{"id":42,"event":"pull_request","conclusion":"success","path":".github/workflows/sonar-pr.yml",
  "repository":{"full_name":"example/repo","id":1},"head_repository":{"owner":{"login":"dev"},"id":2},
  "head_sha":"0123456789012345678901234567890123456789","head_branch":"topic"}'
prs='[[{"number":9,"draft":true,"state":"open","base":{"repo":{"id":1},"ref":"main","sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"},
  "head":{"repo":{"id":2},"ref":"topic","sha":"0123456789012345678901234567890123456789"}}]]'
gh() {
  case "$*" in
    *actions/runs/42) echo "$run" ;;
    *pulls*head=dev:topic*) echo "$prs" ;;
    *branches/main*) echo "$main_tip" ;;
    *compare/*) echo "$behind" ;;
    *) return 1 ;;
  esac
}
export -f gh
bash target.sh
grep -qx 'number=9' "$GITHUB_OUTPUT"
grep -qx "sha=$sha" "$GITHUB_OUTPUT"
: > "$GITHUB_OUTPUT"
MODE=live prs=$(jq -c '.[0][0].head.repo.id = 99' <<<"$prs") bash target.sh
test ! -s "$GITHUB_OUTPUT"
MODE=live prs=$(jq -c '.[0][0].head.sha = "old"' <<<"$prs") bash target.sh
test ! -s "$GITHUB_OUTPUT"
if run=$(jq -c '.path = "other.yml"' <<<"$run") bash target.sh; then exit 1; fi
if run=$(jq -c '.id = 41' <<<"$run") bash target.sh; then exit 1; fi
if run=$(jq -c '.conclusion = "failure"' <<<"$run") bash target.sh; then exit 1; fi
if run=$(jq -c '.repository.full_name = "other/repo"' <<<"$run") bash target.sh; then exit 1; fi
# Ready forks still use the head. Local PRs whose base moved must do the same.
MODE=live prs=$(jq -c '.[0][0].draft = false' <<<"$prs") bash target.sh
grep -qx "sha=$sha" "$GITHUB_OUTPUT"
: > "$GITHUB_OUTPUT"
ready=$(jq -c '.head_repository.id=1 | .path=".github/workflows/ci-ready.yml" |
  .pull_requests=[{"number":9,"base":{"sha":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}]' <<< "$run")
local_pr=$(jq -c '.[0][0].draft=false | .[0][0].head.repo.id=1' <<< "$prs")
MODE=live behind=1 prs="$local_pr" run="$ready" bash target.sh
test ! -s "$GITHUB_OUTPUT"
MODE=live behind=1 prs="$local_pr" run=$(jq -c '.path=".github/workflows/sonar-pr.yml"' <<<"$ready") bash target.sh
grep -qx "sha=$sha" "$GITHUB_OUTPUT"
: > "$GITHUB_OUTPUT"
MODE=live prs="$local_pr" run="$ready" bash target.sh
grep -qx "sha=$sha" "$GITHUB_OUTPUT"
: > "$GITHUB_OUTPUT"
run=$(jq -c '.event="push" | .head_repository.id=1 | .head_branch="main" | .path=".github/workflows/ci-ready.yml"' <<<"$run")
if main_tip='' bash target.sh; then exit 1; fi
main_tip=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa bash target.sh
test ! -s "$GITHUB_OUTPUT"
bash target.sh
grep -qx "sha=$sha" "$GITHUB_OUTPUT"

# The Matrix incident returned zero eligible lines despite a covered change.
curl() {
  case "$*" in
    *project_pull_requests*) printf '{"pullRequests":[{"key":"9","commit":{"sha":"%s"}}]}' "$published" ;;
    *project_analyses*) printf '{"analyses":[{"revision":"%s"}]}' "$published" ;;
    *component_tree*) printf '{"paging":{"total":1},"components":[{"language":"%s","path":"crates/a.rs","measures":[{"metric":"%scoverage","value":"100"}]}]}' "$language" "${PR:+new_}" ;;
    *component*) echo "$response" ;;
    *) return 1 ;;
  esac
}
git() { printf '%s\n' '+++ b/crates/a.rs' '@@ -1 +1,2 @@'; }
export -f curl git
export PR=9 COMPARISON=main response SHA="$sha" published="$sha" language=rust
printf 'SF:crates/a.rs\nDA:2,1\nend_of_record\n' > "$RUNNER_TEMP/rust.lcov"
bash measure.sh
grep -qx 'crates/a.rs' "$RUNNER_TEMP/expected"
export MODE=live
response='{"component":{"measures":[{"metric":"new_lines_to_cover","periods":[{"value":"0"}]}]}}'
if bash measure.sh 2>"$GITHUB_OUTPUT"; then exit 1; fi
grep -q 'missing or empty coverage for 1 measured' "$GITHUB_OUTPUT"
response='{"component":{"measures":[{"metric":"new_lines_to_cover","periods":[{"value":"1"}]},{"metric":"new_coverage","periods":[{"value":"100"}]}]}}'
bash measure.sh
if published=old bash measure.sh; then exit 1; fi
if language=js bash measure.sh > "$GITHUB_OUTPUT"; then exit 1; fi
grep -q 'No covered Rust file matched' "$GITHUB_OUTPUT"
if PR='' response='{"component":{"measures":[]}}' bash measure.sh 2>"$GITHUB_OUTPUT"; then exit 1; fi
response='{"component":{"measures":[{"metric":"lines_to_cover","value":"5"},{"metric":"coverage","value":"80"}]}}'
PR='' bash measure.sh
if PR='' published=old bash measure.sh; then exit 1; fi
