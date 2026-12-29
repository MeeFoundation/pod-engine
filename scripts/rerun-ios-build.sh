#!/bin/sh
# Re-runs the iOS build of a CI run in which GitHub never acquired a macOS
# runner for it: GitHub reports that as a cancelled job in a failed run, while
# a run a newer push superseded is cancelled as a whole. Up to two re-runs,
# each awaited, and only while the run is the newest of its branch: a re-run
# joins CI's concurrency group and would cancel the newer run.
#
#   rerun-ios-build.sh <run id> <head branch> <event>
#
# Needs GH_TOKEN with `actions: write` and GITHUB_REPOSITORY.
set -eu
[ $# -eq 3 ] || { echo "usage: rerun-ios-build.sh <run id> <head branch> <event>" >&2; exit 2; }
run=$1; branch=$2; event=$3
repo=$GITHUB_REPOSITORY
reruns=2
# GitHub gives up acquiring a runner after about 15 minutes, and a build that
# starts takes up to 10 more after its wait in the queue.
patience=2400

die() { echo "rerun-ios-build: $*" >&2; exit 1; }

read_run() {  # sets status, conclusion, attempt, workflow
  set -- $(gh api "repos/$repo/actions/runs/$run" --jq '"\(.status) \(.conclusion) \(.run_attempt) \(.workflow_id)"')
  status=$1; conclusion=$2; attempt=$3; workflow=$4
}

tries=0
while :; do
  read_run
  [ "$status" = completed ] || die "run $run is $status"
  job=$(gh api "repos/$repo/actions/runs/$run/jobs?per_page=100" \
    --jq '.jobs[] | select(.name == "iOS build") | "\(.id) \(.conclusion)"')
  [ -n "$job" ] || die "run $run has no job named \"iOS build\""
  id=${job%% *}; ios=${job#* }
  if [ "$conclusion" != failure ] || [ "$ios" != cancelled ]; then
    echo "run $run is $conclusion, its iOS build $ios: nothing to re-run"
    exit 0
  fi
  [ "$tries" -lt "$reruns" ] || die "the iOS build of run $run found no runner in $reruns re-runs"
  newest=$(gh api -X GET "repos/$repo/actions/workflows/$workflow/runs" \
    -f branch="$branch" -f event="$event" -f per_page=1 --jq '.workflow_runs[0].id')
  if [ "$newest" != "$run" ]; then
    echo "run $run is superseded by run $newest: not re-run"
    exit 0
  fi
  tries=$((tries + 1))
  echo "re-running the iOS build of run $run, job $id: re-run $tries of $reruns"
  before=$attempt
  gh api -X POST "repos/$repo/actions/jobs/$id/rerun" >/dev/null
  waited=0
  while :; do
    sleep 30
    waited=$((waited + 30))
    read_run
    [ "$attempt" -gt "$before" ] && [ "$status" = completed ] && break
    [ "$waited" -lt "$patience" ] || die "attempt $attempt of run $run is still $status after $waited s"
  done
done
