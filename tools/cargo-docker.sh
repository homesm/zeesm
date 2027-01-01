#!/bin/sh
# Run a command (usually cargo) in the development image.
#
# Eight build jobs and a 16 GiB memory cap per container by default: the Docker VM has 40 GiB, so two
# such builds and a browser container fit at once, and a build that outgrows its cap is killed on its
# own instead of stalling the whole VM. Containers are removed afterwards and carry the ephemeral
# label. The source tree is mounted at /buildsrc; the target and Cargo caches are the shared named
# volumes.
#
#   tools/cargo-docker.sh cargo test --locked --features radio-ezsp --test ezsp_formation
#
# ZEESM_JOBS, ZEESM_MEMORY and ZEESM_TARGET override the defaults. ZEESM_SOURCE_COMMIT, when set,
# is passed in so the binary reports that build commit (web UI footer, runtime summary). Extra `docker run` options
# (for example a read-only reference mount) go in ZEESM_DOCKER_ARGS.
#
# Cargo fingerprints sources by modification time, so a checkout whose files are older than another
# checkout's last build in the same target directory would silently reuse that build's zeesm crate.
# Each target directory therefore records the checkout that last built in it (.zeesm-checkout); when
# another checkout builds there, its Rust sources under src/ and tests/ are touched first, so
# dependencies stay cached and only this crate rebuilds. A checkout that builds in its own target
# again keeps its timestamps and rebuilds only what changed. ZEESM_TOUCH=1 always touches, and
# ZEESM_TOUCH=0 never does (for runs that compile nothing).
#
# ZEESM_LOWMEM=1 builds without debuginfo and keeps incremental state: after the first build in a
# target, a rebuild reuses the saved results of unchanged code, which is faster and peaks lower
# than a build without that state (docs/resource-efficiency.md#build-memory). Switching it on or
# off rebuilds the workspace crates once. ZEESM_DOCKER_ARGS="-e CARGO_INCREMENTAL=0" builds
# without incremental state.
#
# A new target directory is first seeded with the dependencies that Main's target (/target)
# already built (tools/seed_target.py), so only the workspace crates compile from scratch.
# ZEESM_SEED names another seed target; ZEESM_SEED= (empty) builds everything from scratch.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
source_dir=$(cd "$root" && (pwd -W 2>/dev/null || pwd))
memory=${ZEESM_MEMORY:-16g}
lowmem=
if [ "${ZEESM_LOWMEM:-0}" = 1 ]; then
  lowmem="-e CARGO_PROFILE_DEV_DEBUG=0 -e CARGO_PROFILE_TEST_DEBUG=0"
fi
# shellcheck disable=SC2086,SC2016
MSYS_NO_PATHCONV=1 exec docker run --rm --label zeesm.ephemeral=1 \
  --memory="$memory" --memory-swap="$memory" \
  -e CARGO_BUILD_JOBS="${ZEESM_JOBS:-8}" -e CARGO_TARGET_DIR="${ZEESM_TARGET:-/target}" -e ZEESM_SEED="${ZEESM_SEED-/target}" \
  -e ZEESM_UPDATES= -e ZEESM_TOUCH="${ZEESM_TOUCH:-auto}" -e ZEESM_CHECKOUT="$source_dir" \
  -v "$source_dir:/buildsrc" -v zeesm-target:/target -v zeesm-cargo:/usr/local/cargo \
  $lowmem ${ZEESM_SOURCE_COMMIT:+-e ZEESM_SOURCE_COMMIT=$ZEESM_SOURCE_COMMIT} ${ZEESM_DOCKER_ARGS:-} -w /buildsrc zeesm-dev:local \
  sh -c '
    marker="$CARGO_TARGET_DIR/.zeesm-checkout"
    if [ "$ZEESM_TOUCH" = 1 ] || { [ "$ZEESM_TOUCH" = auto ] && [ "$(cat "$marker" 2>/dev/null)" != "$ZEESM_CHECKOUT" ]; }; then
      find src tests -name "*.rs" -exec touch {} +
    fi
    if [ "$ZEESM_TOUCH" != 0 ]; then
      mkdir -p "$CARGO_TARGET_DIR" && echo "$ZEESM_CHECKOUT" > "$marker"
    fi
    python3 -B /buildsrc/tools/seed_target.py
    exec "$@"' sh "$@"
