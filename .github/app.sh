#!/bin/sh
# Builds standalone zeesm for one machine of a release, for .github/workflows/release.yml:
#   MODULE_VERSION=0.9.0-dev.1 sh .github/app.sh <target> <folder>
# <target> is the platform an installed zeesm updates itself for (docs/deployment.md#publishing):
# x86_64-linux-musl, aarch64-linux-musl, armv7-linux-musl, smhub-riscv64-linux-musl or
# x86_64-windows. Leaves zeesm-<version>-<target>.tar.zst, or .exe for Windows, in the folder,
# which must exist. Only Docker and git are needed.
set -eu
src=$(cd "$(dirname "$0")/.." && pwd -W 2>/dev/null || pwd)
target="$1"
out=$(cd "$2" && pwd -W 2>/dev/null || pwd)
version="${MODULE_VERSION:?set it to the number of the release, such as 0.9.0-dev.1}"
case "$target" in
    x86_64-linux-musl) variant=full triple=x86_64-unknown-linux-musl ;;
    aarch64-linux-musl) variant=full triple=aarch64-unknown-linux-musl ;;
    armv7-linux-musl) variant=full triple=armv7-unknown-linux-musleabihf ;;
    smhub-riscv64-linux-musl) variant=smhub triple=riscv64gc-unknown-linux-musl ;;
    x86_64-windows) variant=windows triple= ;;
    *)
        echo "app.sh: no standalone zeesm is built for '$target'" >&2
        exit 2
        ;;
esac
commit=$(git -C "$src" -c "safe.directory=$src" rev-parse HEAD)
epoch=$(git -C "$src" -c "safe.directory=$src" log -1 --format=%ct)
export MSYS_NO_PATHCONV=1

docker build -t zeesm-release-builder:1.99.1 -f "$src/packaging/Dockerfile.release" "$src/packaging"
# The web UI, once for the release's number: every target carries the same one. The packages it is
# built from stay in dist/ui-libraries, for their licence texts.
docker run --rm --label zeesm.ephemeral=1 -e MODULE_VERSION="$version" \
    -v "$src:/buildsrc" -v /buildsrc/ui/node_modules -w /buildsrc/ui node:22.23.3-bookworm-slim \
    sh -c 'npm ci --no-audit --no-fund && npm run build && node scripts/i18n.mjs index &&
        npm prune --omit=dev --no-audit --no-fund && rm -rf ../dist/ui-libraries && mkdir -p ../dist/ui-libraries &&
        cp -r package-lock.json node_modules ../dist/ui-libraries/'

build() {
    docker run --rm --label zeesm.ephemeral=1 -e MODULE_VERSION="$version" \
        -e CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" -e RUSTUP_TOOLCHAIN=1.99.1-x86_64-unknown-linux-gnu \
        -v "$src:/buildsrc" -w /buildsrc zeesm-release-builder:1.99.1 "$@"
}
if [ "$variant" = windows ]; then
    build python3 packaging/build_windows.py
    set -- "$src"/dist/windows/zeesm-*.exe
    end=exe
else
    build python3 packaging/build_release.py --commit "$commit" --epoch "$epoch" \
        --variants "$variant" --targets "$triple"
    set -- "$src/dist/$version/zeesm-$variant-$version-$triple.tar.zst"
    end=tar.zst
fi
if [ $# -ne 1 ] || [ ! -f "$1" ]; then
    echo "app.sh: the build for $target left not one file but: $*" >&2
    exit 1
fi
cp "$1" "$out/zeesm-$version-$target.$end"
