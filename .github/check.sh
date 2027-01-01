#!/bin/sh
# The check of .github/workflows/check.yml, on a machine of GitHub's (Ubuntu with rustup and
# Docker; the packages it needs beside them are installed here):
#   sh .github/check.sh lint          formatting and strict Clippy
#   sh .github/check.sh tests         every test of the workspace
#   sh .github/check.sh unit-tests    without the daemon and end-to-end tests, for a pull request
#
# Tests that need Playwright, an external identity provider or an ESPZB reference tree are ignored
# by default and run in the development image (docs/building.md#tests). Every mode also takes the
# HomeSM module with the features of its builds.
set -eu
cd "$(dirname "$0")/.."
# The same feature set as tools/affected_tests.py.
features=ui,mqtt,mcp,radio-znp,radio-ezsp,radio-deconz,radio-xbee,radio-espzb,radio-zhs,self-update
# MODULE_FEATURES: what the HomeSM module is built with.
. tools/module.conf
# The gateways the tests start look for no updates.
export CARGO_TERM_COLOR=always CARGO_INCREMENTAL=0 ZEESM_UPDATES=
# The compiler rust-toolchain.toml names, with its components.
rustup toolchain install

install_nextest() {
    sudo apt-get update
    sudo apt-get install -y --no-install-recommends mosquitto age
    # The daemon tests start brokers of their own.
    sudo systemctl disable --now mosquitto
    # The prebuilt binary Dockerfile.test pins.
    archive=$(mktemp)
    curl -fsSL "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-0.9.146/cargo-nextest-0.9.146-x86_64-unknown-linux-gnu.tar.gz" -o "$archive"
    echo "682c21b777c333e96fd532e114d3a5a894e0729ab88d94c0a9f20f8419695428  $archive" | sha256sum -c -
    sudo tar -xzf "$archive" -C /usr/local/bin
    rm "$archive"
}

nextest() {
    cargo nextest run --profile ci --locked --workspace --features "$features" "$@"
}

module_tests() {
    cargo nextest run --profile ci --locked --no-default-features --features "$MODULE_FEATURES" --test 'homesm*'
}

case "${1:-}" in
    lint)
        cargo fmt --check -p zeesm -p zeesm-held -p zeesm-tables -p zigbee-host-stack
        cargo clippy --locked --workspace --all-targets --features "$features" -- -D warnings
        cargo clippy --locked --lib --bins --test 'homesm*' --no-default-features --features "$MODULE_FEATURES" -- -D warnings
        ;;
    tests)
        install_nextest
        # The search for coordinators puts a web page on port 80 and serial ports into /dev, which
        # the development image's root may do and this machine's user may not.
        as_root='binary(=e2e) & test(/^coordinator_discovery_tests::/)'
        (export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER="sudo -E"; nextest -E "$as_root")
        nextest -E "not ($as_root)"
        module_tests
        ;;
    unit-tests)
        install_nextest
        nextest -E 'not package(=zeesm) | kind(lib) | kind(bin)'
        module_tests
        ;;
    *)
        echo "check.sh: say lint, tests or unit-tests" >&2
        exit 2
        ;;
esac
