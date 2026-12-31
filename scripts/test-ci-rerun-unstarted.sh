#!/usr/bin/env bash
set -euo pipefail

# Holds ci-rerun-unstarted.sh to rerunning a run only when no runner took its unpassed jobs. A looser
# check would hide real test failures behind reruns. Canned answers stand in for GitHub, so this cannot
# show that GitHub still words its cancellation the same way.

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT

command -v jq >/dev/null || { echo "jq not found; install it to run this test" >&2; exit 1; }

# This fake applies the script's own filters to the canned answers, and records a rerun instead of
# asking for one.
fake_gh="$scratch/gh"
cat >"$fake_gh" <<'FAKE'
#!/usr/bin/env bash
set -euo pipefail
if [[ "$1 $2" == "run rerun" ]]; then
  echo "$*" >>"$FAKE_RERUNS"
  exit "${FAKE_RERUN_STATUS:-0}"
fi
[[ "$1" == api && "$3" == --jq ]] || exit 2
case "$2" in
  repos/example/repo/actions/runs/7) body="$FAKE_RUN" ;;
  repos/example/repo/pulls\?state=open\&per_page=100) body="$FAKE_PULLS" ;;
  repos/example/repo/commits/main) body="$FAKE_BRANCH" ;;
  repos/example/repo/actions/runs/7/attempts/"$RUN_ATTEMPT"/jobs\?per_page=100) body="$FAKE_JOBS" ;;
  repos/example/repo/check-runs/*/annotations) body="$FAKE_NOTES" ;;
  *) exit 2 ;;
esac
[[ "$body" != fail ]] || exit 1
printf '%s' "$body" | jq -r "$4"
FAKE
chmod +x "$fake_gh"

run_json() {
  printf '{"status":"%s","run_attempt":%s,"event":"%s","head_sha":"abc","head_branch":"main"}' "$1" "$2" "$3"
}

job_json() {
  printf '{"id":%s,"name":"%s","conclusion":"%s","runner_id":%s,"steps":%s}' "$1" "$2" "$3" "$4" "$5"
}

run_script() {
  local attempt="$1" run="$2" pulls="$3" branch="$4" jobs="$5" notes="$6"
  : >"$scratch/reruns"
  GITHUB_REPOSITORY=example/repo RUN_ID=7 RUN_ATTEMPT="$attempt" CI_RERUN_GH="$fake_gh" \
    FAKE_RERUNS="$scratch/reruns" FAKE_RUN="$run" FAKE_PULLS="$pulls" FAKE_BRANCH="$branch" \
    FAKE_JOBS="$jobs" FAKE_NOTES="$notes" \
    bash "$root/scripts/ci-rerun-unstarted.sh" >"$scratch/log" 2>&1
}

fail() {
  echo "FAIL: $1" >&2
  cat "$scratch/log" >&2
  exit 1
}

# Arguments: a name, whether a rerun is expected, the attempt, then GitHub's answers for the run, the open
# PRs, the branch, the jobs, and the cancelled job's messages. An answer of "fail" makes that read fail.
expect_rerun() {
  local name="$1" expected="$2" actual=no
  shift 2

  run_script "$@" || fail "$name: the script failed"
  if [[ "$(cat "$scratch/reruns")" == "run rerun 7 --failed --repo example/repo" ]]; then actual=yes; fi
  [[ "$actual" == "$expected" ]] || fail "$name: expected rerun=$expected, got $actual"
  echo "PASS: $name"
}

pr_run="$(run_json completed 1 pull_request)"
push_run="$(run_json completed 1 push)"
open_pr='[{"head":{"sha":"abc"},"number":1}]'
main_head='{"sha":"abc"}'
passed="$(job_json 1 'test (ubuntu-latest)' success 5 '[{}]')"
unstarted="$(job_json 2 'test (macos-latest)' cancelled 0 '[]')"
unstarted_jobs="{\"jobs\":[$passed,$unstarted]}"
no_runner='[{"message":"The job was not acquired by Runner of type hosted even after multiple attempts"},{"message":"Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times."}]'

expect_rerun "a PR's job no runner took is rerun" yes 1 "$pr_run" "$open_pr" fail "$unstarted_jobs" "$no_runner"
expect_rerun "a push to main is rerun" yes 1 "$push_run" fail "$main_head" "$unstarted_jobs" "$no_runner"
expect_rerun "a job no runner took again is rerun again" yes 2 "$(run_json completed 2 pull_request)" "$open_pr" fail \
  "$unstarted_jobs" "$no_runner"

expect_rerun "a real failure beside it is not rerun" no 1 "$pr_run" "$open_pr" fail \
  "{\"jobs\":[$unstarted,$(job_json 3 'test (ubuntu-latest)' failure 9 '[{}]')]}" "$no_runner"
expect_rerun "a job cancelled while it ran is not rerun" no 1 "$pr_run" "$open_pr" fail \
  "{\"jobs\":[$passed,$(job_json 3 'test (macos-latest)' cancelled 9 '[{}]')]}" "$no_runner"
expect_rerun "a queued job a person cancelled is not rerun" no 1 "$pr_run" "$open_pr" fail \
  "$unstarted_jobs" '[{"message":"The run was canceled by @someone."}]'
expect_rerun "a run whose jobs all passed is not rerun" no 1 "$pr_run" "$open_pr" fail "{\"jobs\":[$passed]}" "$no_runner"

expect_rerun "an old head of a PR is not rerun" no 1 "$pr_run" '[{"head":{"sha":"def"},"number":1}]' fail \
  "$unstarted_jobs" "$no_runner"
expect_rerun "a closed PR is not rerun" no 1 "$pr_run" '[]' fail "$unstarted_jobs" "$no_runner"
expect_rerun "an old head of main is not rerun" no 1 "$push_run" fail '{"sha":"def"}' "$unstarted_jobs" "$no_runner"
expect_rerun "a run already rerun is left alone" no 1 "$(run_json queued 2 pull_request)" "$open_pr" fail \
  "$unstarted_jobs" "$no_runner"
expect_rerun "the last allowed attempt is not rerun" no 15 "$(run_json completed 15 pull_request)" "$open_pr" fail \
  "$unstarted_jobs" "$no_runner"

expect_rerun "an unreadable run is not rerun" no 1 fail "$open_pr" fail "$unstarted_jobs" "$no_runner"
expect_rerun "an unreadable PR list is not rerun" no 1 "$pr_run" fail fail "$unstarted_jobs" "$no_runner"
expect_rerun "an unreadable branch is not rerun" no 1 "$push_run" fail fail "$unstarted_jobs" "$no_runner"
expect_rerun "an unreadable job list is not rerun" no 1 "$pr_run" "$open_pr" fail fail "$no_runner"
expect_rerun "an unreadable cancellation is not rerun" no 1 "$pr_run" "$open_pr" fail "$unstarted_jobs" fail

if FAKE_RERUN_STATUS=1 run_script 1 "$pr_run" "$open_pr" fail "$unstarted_jobs" "$no_runner"; then
  fail "a rerun GitHub refuses passes silently"
fi
[[ -s "$scratch/reruns" ]] || fail "a refused rerun was never asked for"
echo "PASS: a rerun GitHub refuses fails the script"
