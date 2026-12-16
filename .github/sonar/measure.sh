#!/usr/bin/env bash
# A passing quality gate alone does not prove that the scanner imported LCOV.
set -euo pipefail
api='https://sonarcloud.io/api'
key=yungSNAT_reformed-agent
fetch() { curl -fsS --retry 3 --max-time 30 "$api/$1"; }
expected="$RUNNER_TEMP/expected"
if [[ -n $PR ]]; then
  target="pullRequest=$PR"
  prefix=new_
else
  target=branch=main
  prefix=
fi
if [[ -n $PR ]]; then
  # A PR with no executable lines is different from a report Sonar failed to import.
  git -C source diff --no-ext-diff --no-renames -U0 "$COMPARISON...HEAD" -- 'crates/*.rs' > "$RUNNER_TEMP/changes"
  awk '
    FILENAME == ARGV[1] {
      if (/^\+\+\+ b\//) file = substr($0, 7)
      if (/^@@ /) {
        n = split(substr($3, 2), h, ",")
        for (i = 0; i < (n == 1 ? 1 : h[2]); i++) changed[file, h[1] + i] = 1
      }
      next
    }
    /^SF:/ { file = substr($0, 4) }
    /^DA:/ { split(substr($0, 4), d, ","); if ((file, d[1]) in changed) lines[file]++ }
    END { for (path in lines) print path }
  ' "$RUNNER_TEMP/changes" "$RUNNER_TEMP/rust.lcov" > "$expected"
else
  awk '/^SF:/ { file = substr($0, 4) } /^DA:.*,[1-9]/ { files[file] = 1 }
       END { for (path in files) print path }' "$RUNNER_TEMP/rust.lcov" > "$expected"
  test -s "$expected"
fi
echo "Measured $(wc -l < "$expected") Rust files with relevant lines at $SHA" | tee -a "$GITHUB_STEP_SUMMARY"
if [[ $MODE == verify ]]; then exit 0; fi
if [[ -n $PR ]]; then
  fetch "project_pull_requests/list?project=$key" |
    jq -e --arg pr "$PR" --arg sha "$SHA" 'any(.pullRequests[]; .key == $pr and .commit.sha == $sha)' >/dev/null
else
  fetch "project_analyses/search?project=$key&ps=1" |
    jq -e --arg sha "$SHA" '.analyses[0].revision == $sha' >/dev/null
fi
metrics="$target&metricKeys=${prefix}lines_to_cover,${prefix}coverage"
fetch "measures/component?component=$key&$metrics" |
  jq -er --arg p "$prefix" --argjson expected "$(wc -l < "$expected")" '
    .component.measures | map({key: .metric, value: (.value // .periods[0].value | tonumber)}) | from_entries |
    if .[$p + "lines_to_cover"] == 0 and $expected == 0 then "No new coverable lines"
    elif .[$p + "lines_to_cover"] > 0 and .[$p + "coverage"] > 0 then "Coverage: \(.[$p + "coverage"])%"
    else error("missing or empty coverage for \($expected) measured Rust files") end' | tee -a "$GITHUB_STEP_SUMMARY"
if [[ ! -s "$expected" ]]; then exit 0; fi
# A positive aggregate can come entirely from another language.
page=1
while true; do
  data=$(fetch "measures/component_tree?component=$key&$metrics&qualifiers=FIL&ps=500&p=$page")
  jq -r --arg p "$prefix" '.components[] | select(.language == "rust" and
    any(.measures[]; .metric == ($p + "coverage") and ((.value // .periods[0].value) | tonumber) > 0)) |
    .path' <<< "$data" > "$RUNNER_TEMP/imported"
  if grep -Fxqf "$expected" "$RUNNER_TEMP/imported"; then
    echo "Confirmed measured Rust coverage for $SHA" >> "$GITHUB_STEP_SUMMARY"
    exit 0
  fi
  total=$(jq -er '.paging.total | numbers' <<< "$data")
  if ((page * 500 >= total)); then break; fi
  ((page += 1))
done
echo "::error::No covered Rust file matched the LCOV report"
exit 1
