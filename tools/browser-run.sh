#!/bin/sh
# Browser tests (Playwright, Chromium) in the development image against the binaries of a target
# directory. Arguments go to `playwright test` (a spec file, --grep, ...).
#
#   tools/browser-run.sh                                  every spec, in ZEESM_SHARDS containers at once
#   tools/browser-run.sh tests/power-on.spec.ts           one spec
#   ZEESM_TARGET=/target/feature tools/browser-run.sh     the binaries of another target directory
#
# The specs run in ZEESM_SHARDS containers at once (default 24; with spec arguments, at most one per
# spec), each a 2 GiB container with its own network namespace, so the fixed ports the specs use cannot
# collide; each container runs one share of the specs (`--shard`), one test at a time. ZEESM_SHARDS=1
# runs everything in one container. ZEESM_TARGET names the target directory whose `debug` binaries the
# specs start (default /target). The web UI's Linux dependencies live in the zeesm-ui-linux-deps volume;
# they are installed there once, before the shares start, when that volume holds none yet. The previous
# run's ui/test-results is deleted first, as test results are not kept; each share writes its log,
# report and traces under ui/test-results/shards/, and tools/browser_summary.py reports the whole run. ESPZB_NCP
# names the pinned ESPZB simulator checkout that the network runtime spec starts (default: espzb-ncp in
# the folder ZEESM_REFERENCES names, or in zigbee_repos beside this checkout); it is mounted when it exists.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
src=$(pwd -W 2>/dev/null || pwd)
espzb=${ESPZB_NCP:-"${ZEESM_REFERENCES:-"$(dirname "$src")/zigbee_repos"}/espzb-ncp"}
[ -d "$espzb" ] || espzb=
target=${ZEESM_TARGET:-/target}
memory=${ZEESM_BROWSER_MEMORY:-2g}
specs=0
for argument in "$@"; do case "$argument" in *.spec.ts) specs=$((specs + 1)) ;; esac; done
shards=${ZEESM_SHARDS:-24}
if [ "$specs" -gt 0 ] && [ "$specs" -lt "$shards" ]; then shards=$specs; fi
case "$target" in
  /target) mount_target='-v zeesm-target:/buildsrc/target' ;;
  /target/*) mount_target="--mount type=volume,source=zeesm-target,target=/buildsrc/target,volume-subpath=${target#/target/}" ;;
  *) echo "ZEESM_TARGET must be /target or a directory under it" >&2; exit 2 ;;
esac
rm -rf ui/test-results
mkdir -p ui/test-results/shards
export MSYS_NO_PATHCONV=1
# Dependencies once, before several containers could start installing them at the same time.
docker run --rm --label zeesm.ephemeral=1 -v "$src:/buildsrc" -v zeesm-ui-linux-deps:/buildsrc/ui/node_modules \
  -w /buildsrc/ui zeesm-dev:local sh -c '[ -x node_modules/.bin/playwright ] || npm ci --no-audit --no-fund'
run="$(date -u +%Y%m%dT%H%M%SZ)-$$"
stop() { docker ps -q --filter "label=zeesm.browser-run=$run" | xargs -r docker stop >/dev/null 2>&1 || true; }
trap stop EXIT INT TERM
started=$(date +%s)
pids=''
shard=1
while [ "$shard" -le "$shards" ]; do
  # shellcheck disable=SC2086
  docker run --rm --label zeesm.ephemeral=1 --label "zeesm.browser-run=$run" --memory="$memory" --memory-swap="$memory" \
    --shm-size=1g -e ZEESM_UPDATES= -e ZEESM_RESULTS="test-results/shards/$shard.json" ${espzb:+-e ESPZB_REFERENCE=/espzb -v "$espzb:/espzb:ro"} \
    -v "$src:/buildsrc" $mount_target -v zeesm-ui-linux-deps:/buildsrc/ui/node_modules -w /buildsrc/ui zeesm-dev:local \
    npx playwright test --workers=1 --pass-with-no-tests --shard="$shard/$shards" --output="test-results/shards/$shard" "$@" \
    > "ui/test-results/shards/$shard.log" 2>&1 &
  pids="$pids $!"
  shard=$((shard + 1))
done
failed=0
for pid in $pids; do wait "$pid" || failed=1; done
trap - EXIT INT TERM
python tools/browser_summary.py ui/test-results/shards "$shards" "$(( $(date +%s) - started ))" || failed=1
exit "$failed"
