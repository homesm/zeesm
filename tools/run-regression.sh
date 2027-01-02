#!/bin/sh
# Full non-HA regression of a commit (HEAD by default), run before publishing it.
#
#   tools/run-regression.sh [commit [filter]]
#
# A nextest filterset as the second argument narrows both runs to the tests it selects, for example to
# rerun a regression's failures alone in the same worktree.
#
# The commit is checked out in a detached git worktree, work/regression-src, that stays between runs:
# moving it to the next commit rewrites only the files that changed, so the build in /target/regression
# stays incremental while edits in this checkout never reach the run. The worktree's own
# tools/cargo-docker.sh builds and tests it. cargo-nextest runs every test of the workspace with every
# non-HA feature, and every ignored test the development image can run (.config/nextest.toml):
# ESPZB against the pinned simulator, then the ESPZB Touchlink test against the Inter-PAN extension
# clone. Output: work/regression-<commit>.log and work/regression-<commit>-junit*.xml.
#
# ESPZB_NCP and ESPZB_NCP_TOUCHLINK name the two simulator checkouts (default: espzb-ncp and
# espzb-ncp-touchlink in the folder ZEESM_REFERENCES names, or in zigbee_repos beside this checkout);
# their commits are checked first.
# ZEESM_TARGET, ZEESM_JOBS and ZEESM_MEMORY pass through to tools/cargo-docker.sh.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
references=${ZEESM_REFERENCES:-"$(cd .. && (pwd -W 2>/dev/null || pwd))/zigbee_repos"}
espzb=${ESPZB_NCP:-"$references/espzb-ncp"}
touchlink=${ESPZB_NCP_TOUCHLINK:-"$references/espzb-ncp-touchlink"}
# The pins in docs/references.md#ember-and-espzb-reference-snapshots.
for pin in "$espzb a33545c88585e8647cfbdb92b98ab6077e683220" "$touchlink b90d210"; do
  dir=${pin% *}; want=${pin#* }
  have=$(git -C "$dir" rev-parse HEAD)
  case $have in
    "$want"*) ;;
    *) echo "run-regression: $dir is at $have, not the pinned $want" >&2; exit 1 ;;
  esac
done
commit=$(git rev-parse --verify "${1:-HEAD}^{commit}")
short=$(git rev-parse --short "$commit")
src=work/regression-src
if [ -e "$src/.git" ]; then
  git -C "$src" checkout --quiet --force --detach "$commit"
  # Ignored files (the OIDC fixture's node_modules) stay; anything else a run left behind goes.
  git -C "$src" clean -fdq
else
  git worktree add --quiet --detach "$src" "$commit"
fi
log="work/regression-$short.log"
reports="$src/target/nextest"
rm -f "$reports/regression-junit.xml" "$reports/regression-junit-touchlink.xml" "work/regression-$short-junit.xml" \
  "work/regression-$short-junit-touchlink.xml"
started=$(date +%s)
status=0
# nextest keeps its JUnit report in the checkout's target/nextest/default/, so each pass moves its own
# report aside before the next pass writes there.
# shellcheck disable=SC2016
ZEESM_TARGET=${ZEESM_TARGET:-/target/regression} \
ZEESM_DOCKER_ARGS="-e ESPZB_REFERENCE=/espzb -v $espzb:/espzb:ro -v $touchlink:/espzb-touchlink:ro" \
  sh "$src/tools/cargo-docker.sh" sh -c '
    set -u
    features=ui,mqtt,mcp,radio-znp,radio-ezsp,radio-deconz,radio-xbee,radio-espzb,radio-zhs,self-update
    junit=target/nextest/default/junit.xml
    filter=$1
    touchlink="test(~espzb_touchlink_scans_identifies_and_resets)"
    # A narrowing filter may leave out the Touchlink test; the full run must include it.
    if [ "$filter" = "all()" ]; then touchlink_none=fail; else touchlink_none=warn; fi
    (cd tests/fixtures/oidc-issuer && npm ci --ignore-scripts --no-audit --no-fund) || exit 1
    status=0
    rm -f "$junit"
    cargo nextest run --locked --workspace --features "$features" --run-ignored all \
      -E "($filter) & not $touchlink" || status=1
    mv "$junit" target/nextest/regression-junit.xml || status=1
    rm -f "$junit"
    ESPZB_REFERENCE=/espzb-touchlink cargo nextest run --locked --workspace --features "$features" \
      --run-ignored only --no-tests="$touchlink_none" -E "($filter) & $touchlink" || status=1
    if [ -f "$junit" ]; then
      mv "$junit" target/nextest/regression-junit-touchlink.xml || status=1
    elif [ "$touchlink_none" = fail ]; then
      status=1
    fi
    exit $status' sh "${2:-all()}" > "$log" 2>&1 || status=$?
cp "$reports/regression-junit.xml" "work/regression-$short-junit.xml" || status=1
if [ -f "$reports/regression-junit-touchlink.xml" ]; then
  cp "$reports/regression-junit-touchlink.xml" "work/regression-$short-junit-touchlink.xml" || status=1
fi
echo "regression $short: exit $status, elapsed $(( $(date +%s) - started )) s, log $log"
grep -E '^ *Summary|^ *(FAIL|TIMEOUT|SIGSEGV|SIGABRT|LEAK) ' "$log" || true
exit "$status"
