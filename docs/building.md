# Building zeesm

One source tree produces every zeesm program. The build kinds differ in compiler settings, C library and target system, and those differences change both the memory the running daemon uses and the memory the compiler needs. This page says how to make each build and which build to use for what. Feature sets and packages are specified in [Deployment](deployment.md#platforms-and-packages); compiler memory measurements are in [Resource efficiency](resource-efficiency.md#build-memory).

## Sources

Everything zeesm is built from is in this repository, on crates.io or in HomeSM's repository.

The [HomeSM module role](homesm-module.md) links three of HomeSM's crates (`homesm-modkit`, `homesm-protocol`, `homesm-base`), and the `self-update` feature a fourth, `homesm-lists`, which reads the [update channels](wire-contracts.md#update-channels). They are in [`homesm-kit/`](../homesm-kit/README.md), with HomeSM's builder image, its build of a module and its collector of licence texts. That folder is a copy: a change is made in HomeSM, whose `node tools/module-kit.mjs <this checkout>` writes it anew. HomeSM's crates need Rust 1.99 (their `rust-version`), zeesm's own MSRV, so the development and release images, both on Rust 1.99.1, build every feature.

## Build kinds

| Build | Settings | Typical command | Use it for | Never use it for |
| --- | --- | --- | --- | --- |
| Debug | `dev` profile: no optimization, line tables for zeesm, no debug information for dependencies | `cargo build --locked --features <set> --bins` | Development, E2E tests, emulators | RAM or CPU figures, long-running instances, shipping |
| Low-memory debug | Debug without debug information, keeping incremental state (`ZEESM_LOWMEM=1`) | `ZEESM_LOWMEM=1 tools/cargo-docker.sh cargo build ...` | Builds where compiler memory matters more than debug information | Same as debug |
| Test | Debug test harness binaries | `cargo nextest run --locked --workspace --features <set> ...` | Unit and process E2E tests ([Tests](#tests)) | Same as debug |
| Native release (glibc) | `release` profile, dynamically linked against the build image's glibc | `cargo build --locked --release ...` | Quick release-level checks and A/B diagnostics | Acceptance figures, shipping |
| Check release | Release with four codegen units (`CARGO_PROFILE_RELEASE_CODEGEN_UNITS=4`), glibc or musl | as above with the variable set | Comparing commits when the single-unit build does not fit the available memory | Acceptance figures, shipping |
| Static musl release | `release` profile, static musl, built with cargo-zigbuild in the release builder image | `packaging/build_release.py` or `cargo zigbuild --release --target <musl target> ...` | Shipping, RAM/CPU acceptance, instances people use | — |
| Host-stack variants | Static musl release of the `headless` set plus `radio-zhs` | as above with `radio-zhs` added | A headless artifact with the host stack | The `full` set already includes `radio-zhs` |
| Windows x86-64 | Release with four codegen units, `x86_64-pc-windows-gnu`, built with cargo-zigbuild in the release builder image | see [Windows build](#windows-build) | Running zeesm on a Windows PC | Linux RAM/CPU figures |
| Windows double-click program | The Windows build plus the `desktop` feature and the web UI inside the program, named by build date, build time and short commit | `python3 packaging/build_windows.py` in the release builder image | Starting zeesm on a PC with a double-click | Linux RAM/CPU figures |
| UI assets | Vite production build | `npm run build` in `ui/` | The `zeesm-ui` package and any instance with `[ui] enabled = true` | — |

The `release` profile in `Cargo.toml` is the shipped one: full optimization, thin LTO, one codegen unit, stripped symbols and `panic = "abort"`. Overriding any of these, such as four codegen units, makes a different build that must be named wherever its results are reported.

## Judging and shipping RAM

Judge RAM and CPU only on release builds, and accept them only on the static musl release build that ships.

A debug build runs unoptimized code that is several times larger, and most of it is mapped and touched at startup. The recorded figures show the difference: a debug build idle with one emulated network used 63.8 MiB at `227d3eb`, while release builds used 22.8 MiB (glibc, two emulated devices, 5 October) and 25.0 MiB (static musl, 50 emulated devices, `d0d5bb2`). These come from different commits and loads, so the overhead of roughly 40 MiB is an estimate from them, not a controlled measurement. The hardware instance shows the same pattern: 47.6 MiB on a `b43d680` debug build after an hour of running, and 30.3 MiB on a `301fdf4` release build right after starting the same two networks ([RAM review follow-up](resource-efficiency.md#ram-review-follow-up); profile, code and uptime all differ). Real reductions are measured release against release: the RAM review changes took a four-unit release build from 71.3 to 59.1 MiB at 1,000 devices. The C library matters as well: at the same commit static musl used 28–35% less anonymous memory than glibc and about 3 MiB less file-backed memory, for slightly more CPU ([musl comparison](resource-efficiency.md#musl-release-resource-comparison)).

Rules:

- **Acceptance figures** come from the static musl release build with the unmodified `release` profile and the shipped feature set.
- **Comparisons between commits** may use a check release (four codegen units, or glibc) when both sides use exactly the same build kind, target, features and container limits. Name the build kind beside the figures; never compare across build kinds.
- **Debug and test builds** produce no RAM or CPU figure. A memory number read from one (for example in the web UI) describes the build, not the product.
- **Instances people try or run for long periods**, such as trial and hardware instances, run a release build. When an instance must run a debug build for a specific reason, its memory figures are labeled as debug.
- **Shipping** uses only the artifacts of `packaging/build_release.py`.

A running daemon reports its own build: the web UI shows `debug` or `release` and the target on the Diagnostics page, `GET /api/v1/runtime` returns `app.build.profile` and `app.build.target`, and `GET /api/v1/info` returns `build.profile`. Check this before reading any memory figure.

## Compiler memory

Builds run in the Docker VM, so the compiler's own peak decides how many builds fit at once. Measured peaks are in [Build memory](resource-efficiency.md#build-memory); the rules that follow from them:

- Debug and test builds use `tools/cargo-docker.sh`: eight Cargo jobs in a 16 GiB container by default, in a Docker VM of 40 GiB, so two such builds and a browser container run at once. `ZEESM_JOBS` and `ZEESM_MEMORY` override the defaults. `ZEESM_LOWMEM=1` drops debug information and keeps incremental state for builds that should peak lower.
- With one job, the zeesm crate alone peaks near 2.5 GiB in the first build in a new target (it creates the incremental state) and near 1.7 GiB in a rebuild after a small edit; a build without incremental state peaks almost as high as a first build (2,466 MiB at `0616d08a`). Eight jobs add the dependencies compiling beside it.
- Measured from scratch on 2026-10-20 at `e8b63572` (24-thread host, empty `zeesm-cargo` and `zeesm-target` volumes, eight jobs, 16 GiB containers, non-HA set with `radio-zhs`, elapsed time per container on a monotonic clock, nothing else running): `docker pull rust:1.90-bookworm` 51.4 s and the image build 91.6 s; `cargo fetch` 10.8 s; `cargo build --bins` 82.2 s with a container peak of 5,631 MiB; every test binary (`cargo nextest run --workspace --no-run`) 88.8 s, 10,423 MiB; strict Clippy of the workspace with all targets 60.4 s, 5,347 MiB. A rebuild of the binaries with no change took 1.3 s (15.6 s when every source was touched first) and one after a one-file edit 14.6 s.
- The job count barely changes build time ([build parallelism](resource-efficiency.md#build-parallelism), 2026-10-20 at `0e2b4d72`): the binaries built from an empty target in 82.0 and 87.4 s with eight jobs, 78.7 and 80.0 s with 16 and 78.4 and 78.2 s with 24, all at a container peak near 5.6 GiB, and a rebuild after a one-file edit took a median of 17.1 to 17.2 s with each. More jobs only shorten the dependency phase; the zeesm crate then compiles alone for about a minute, mostly on one core. A seeded target skips the dependency phase.
- Builds do not wait for the disk ([build target in memory](resource-efficiency.md#build-target-in-memory), 2026-10-20 at `f6f87cc3`): with the target on a tmpfs, builds from scratch took the same 82 s and one-file-edit rebuilds a median of 15.9 s against 16.9 s on the volume, inside the spread of either, while the tmpfs kept the 3.3 GiB target in unreclaimable memory. Targets stay on the `zeesm-target` volume.
- Concurrent builds use separate target directories (`ZEESM_TARGET`) so they never wait on one lock or rebuild each other. Each working session builds and tests in its own target directory (`ZEESM_TARGET=/target/<session>`); `tools/browser-run.sh` takes the same variable, so one session's rebuild never replaces the binaries another session's browser tests start.
- A new target directory is seeded from Main's target (`/target`): `tools/seed_target.py` copies the dependency units that Main's workspace crates were built against in its latest day of builds, so the first build compiles only the workspace crates and `vendor/rumqttc` (a path dependency, whose sources are newer in a fresh checkout). It only reads Main's target and leaves out units Main may still be compiling; a missing or stale unit is simply rebuilt. `ZEESM_SEED` names another seed target, and `ZEESM_SEED=` builds everything from scratch.
- A check release with four codegen units needs a 3,584 MiB container; its container peak was 2,854 MiB at `edd676f` and 3,516 MiB for the Windows target at `4dd4459` with the Windows changes (page cache included). The `full` musl build for x86-64 was killed at a 3,328 MiB cap at `1de8592b` (2026-10-13) and finished in a 5,120 MiB container. Run one at a time.
- The shipped single-unit release needs more: it was killed at 3.1 GiB at `9d1c1e6` and at a 3,584 MiB cap for the Windows target at `4dd4459` with the Windows changes; its current peak is not measured. Run it alone in the VM with a larger cap, or build with four codegen units and name that build kind.
- A four-unit x86-64 static musl release of `full` with its dependencies peaked at 3,289 MiB and took 1,103 seconds at `4dd4459`; rebuilding only zeesm in the same target directory peaked at 2,670 MiB.
- Release builds take far longer than debug builds (891 to 1,266 seconds for the recorded four-unit release builds, against about 30 seconds to 2 minutes for a debug rebuild), so feature work iterates on debug builds and makes one release build per measurement or package.

## Making each build

Commands run from the repository root. Feature sets: `headless` is `radio-znp,radio-ezsp,radio-deconz,radio-xbee,radio-espzb`; `full` adds `ui`, `mqtt`, `mcp`, `zha` and `radio-zhs`; the non-HA development set is `ui,mqtt,mcp,radio-znp,radio-ezsp,radio-deconz,radio-xbee,radio-espzb` (plus `radio-zhs` where the host stack is tested).

### Debug and test builds

The development image `zeesm-dev:local` holds every tool that development builds and tests use: Rust 1.99 with rustfmt and Clippy, Mosquitto, Node.js 22, the Go `age` executable, cargo-nextest, Chromium for Playwright and heaptrack. `Dockerfile.test` pins each download by version and checksum:

```sh
docker build -f Dockerfile.test -t zeesm-dev:local .
```

`tools/cargo-docker.sh` runs a command in that image. It mounts the source at `/buildsrc` and the shared `zeesm-target` and `zeesm-cargo` volumes, and removes the container afterwards:

```sh
tools/cargo-docker.sh cargo build --locked --features ui,mqtt,mcp,radio-znp,radio-ezsp,radio-deconz,radio-xbee,radio-espzb,radio-zhs,self-update --bins
ZEESM_TARGET=/target/<branch> tools/cargo-docker.sh cargo nextest run --locked --workspace --features <set> -E 'binary(=e2e)'
```

Binaries land in `<target>/debug/`. Cargo compares source modification times with its last build, so each target directory records the checkout that last built in it (`.zeesm-checkout`). When another checkout builds there, `tools/cargo-docker.sh` first touches that checkout's Rust sources under `src/` and `tests/`, so the zeesm crate rebuilds from them instead of reusing the other checkout's build; a checkout that builds in its own target again rebuilds only what changed. `ZEESM_TOUCH=1` always touches and `ZEESM_TOUCH=0` never does.

### Tests

cargo-nextest runs the tests, each in its own process, 24 at a time (`.config/nextest.toml`): they mostly wait on the daemon and emulator processes they start. Measured on 2026-10-21 on the 1,749-test selection that storage changes select: 24 threads took 190 s; 48 took about 128 s but failed a different test each run on waits starved of CPU, so the count stays at the 24 cores. A failure is never retried into a pass, every failure of a run is reported, and a test is ended after ten minutes. Each run writes `target/nextest/default/junit.xml` in the checkout, with every test's duration.

`--run-ignored all` adds the ignored tests that the development image can run: the ESPZB tests against the pinned simulator (`ESPZB_REFERENCE`), the ESPZB Touchlink test against the Inter-PAN extension clone (a second run, with `ESPZB_REFERENCE` pointing at that clone), the Go `age` interoperability test and the OIDC issuer test (after `npm ci --ignore-scripts` in `tests/fixtures/oidc-issuer`). The profile's default filter leaves out the three ignored tests whose setup their own tool provides (`tools/validate_open_export.py`, `tools/validate_mcp_authelia.py` and the benchmark-input export).

Daemon tests that would otherwise wait out real timers set debug-build hooks, which release builds do not contain: `ZEESM_TEST_AVAILABILITY_SCALE` (availability time runs N times faster, configured timeouts unchanged), `ZEESM_TEST_BACKUP_REFRESH_SECONDS` (the automatic refresh period), `ZEESM_TEST_UPDATE_LOOK_SECONDS` (the wait before each look for an update), `ZEESM_TEST_AUTOSTART_WINDOW_SECONDS` (how long an automatic start inspects a radio), `ZEESM_TEST_SLOW_RECONNECT_SECONDS` (the slow reconnection delay), `ZEESM_TEST_SAVE_AFTER_SECONDS` (when a network is saved to disk) and `ZEESM_TEST_CHECKPOINT_MS` (the periodic checkpoint). Each test keeps what it checks; only the clock it waits on is shorter.

- Between full regressions, `python tools/affected_tests.py` lists the tests that the uncommitted changes (or `--base <revision>`) affect and the commands for them: rustfmt, strict Clippy, the selected nextest run and, for web UI changes, the browser specs. `--run` runs them in order. Its docstring states the selection rules.
- The tools look for the clones of [References](references.md#local-snapshots) in the folder the environment variable `ZEESM_REFERENCES` names, by default `zigbee_repos` beside this checkout; `ESPZB_NCP` and `ESPZB_NCP_TOUCHLINK` name the two simulator checkouts alone.
- Before a push, `tools/run-regression.sh [commit]` runs the full non-HA regression of a commit in the detached worktree `work/regression-src` and the target `/target/regression`. Moving that worktree to the next commit rewrites only the changed files, so the build stays incremental. It writes `work/regression-<commit>.log` and the JUnit reports.
- `tools/browser-run.sh [spec ...]` runs the Playwright specs in the development image against the `debug` binaries of `ZEESM_TARGET` (default `/target`). It installs the `zeesm-ui-linux-deps` volume's dependencies once when it holds none, then runs the specs in `ZEESM_SHARDS` containers at once (default 24, at most one per spec named), each with its own network namespace so the specs' fixed ports cannot collide, each running one share of the specs one test at a time. Each share writes its log, JSON report and traces under `ui/test-results/shards/`; `tools/browser_summary.py` then prints the totals, the elapsed and summed test time, the slowest spec files and every failure with its message. `ZEESM_SHARDS=1` runs everything in one container. Measured on 2026-10-21 (single runs, another session building at times): the full browser suite (193 tests) took 159 s with 24 containers, where one container had run 112 tests in about 13 minutes; the affected Rust selection (1,730 tests) took 208.5 s with 24 test threads against 555.4 s for 1,747 tests with eight.

- `python tools/ha_e2e.py` runs zeesm against a real Home Assistant (`ghcr.io/home-assistant/home-assistant:2026.10.2`, pinned in the script) through MQTT discovery: a gateway container from the development image runs Mosquitto, the coordinator emulator and the `debug` binaries of `ZEESM_TARGET` (default `/target`); a Home Assistant container is onboarded through its API with a throwaway owner and gets the MQTT integration through its config flow. The checks (its docstring lists them) read Home Assistant's REST API: device announcement, the bridge device's coordinator and health sensors, commands, reporting, availability, a Home Assistant restart, device removal and its log. `--keep` leaves both web UIs up (zeesm on http://127.0.0.1:18180 with open access, Home Assistant on http://127.0.0.1:18123 without a password from local addresses) until `--down`. `--real URL` instead points a running zeesm with open access and its physical devices at a test broker and Home Assistant, switching the bulb briefly at a low warm level, and `--down` puts that zeesm's own MQTT settings back from `work/ha-e2e-real-restore.json`; `--press SECONDS` also waits for a button press. Every container carries `zeesm.ephemeral=1` and is removed at the end.

### Native and check release builds

```sh
ZEESM_MEMORY=3584m ZEESM_TARGET=/target/<name> tools/cargo-docker.sh \
  env CARGO_PROFILE_RELEASE_CODEGEN_UNITS=4 cargo build --locked --release --features <set> --bin zeesm --bin zeesm-emulator
```

Binaries land in `<target>/release/`. These are glibc builds, used for diagnostics only.

### Static musl release builds

Build the pinned builder image once from `packaging/Dockerfile.release` (Rust 1.99.1, the toolchain `rust-toolchain.toml` pins, which its `RUSTUP_TOOLCHAIN` selects directly so that no build container adds rustfmt; the three musl release targets, the RISC-V musl target of the [SMHUB package](#smhub-application-package), the Windows target, zig 0.13.0 and cargo-zigbuild 0.24.1). On a pulled `rust:1.99-bookworm` its steps took 62 s on 2026-11-08:

```sh
docker build -f packaging/Dockerfile.release -t zeesm-release-builder:1.99.1 packaging
```

Full release artifacts for all targets and both variants, from a clean tree whose `ui/dist` was built for the same version:

```sh
docker run --rm --label zeesm.ephemeral=1 -e CARGO_BUILD_JOBS=1 -v "$PWD:/buildsrc" \
  -w /buildsrc zeesm-release-builder:1.99.1 \
  python3 packaging/build_release.py --commit "$(git rev-parse HEAD)" --epoch "$(git log -1 --format=%ct)"
```

It builds the shipped single-unit profile, so run it alone in the VM (see [Compiler memory](#compiler-memory)). Every artifact holds `THIRD-PARTY-LICENCES.txt`, the licence texts of the libraries built into it, which `homesm-kit/packaging/licences.py` collects; it needs the web UI's packages in `ui/node_modules` (`npm ci` in `ui/`) and stops when a library has no text. The script writes `dist/<version>/` as described in [Building release artifacts](deployment.md#building-release-artifacts). One target and variant alone, for a measurement, with a memory cap, one job and the shared crate downloads; four codegen units keep it within 3,584 MiB (see [Compiler memory](#compiler-memory)):

```sh
docker run --rm --label zeesm.ephemeral=1 --memory=3584m --memory-swap=3584m -e CARGO_BUILD_JOBS=1 \
  -e CARGO_PROFILE_RELEASE_CODEGEN_UNITS=4 \
  -v "$PWD:/buildsrc" -v zeesm-target:/target \
  --mount type=volume,source=zeesm-cargo,target=/usr/local/cargo/registry,volume-subpath=registry \
  -w /buildsrc zeesm-release-builder:1.99.1 \
  cargo zigbuild --locked --release --target x86_64-unknown-linux-musl --no-default-features --features full \
  --bin zeesm --target-dir /target/<name>
```

The program is `/target/<name>/x86_64-unknown-linux-musl/release/zeesm` in the `zeesm-target` volume. The builder keeps its own Cargo home inside the image, where cargo-zigbuild is installed, so only the registry part of the shared `zeesm-cargo` volume is mounted; mounting the whole volume over `/usr/local/cargo` would hide cargo-zigbuild.

### On GitHub

`.github/workflows/check.yml` checks every pull request and every push to `main` through `.github/check.sh`. After every push to `main` whose check passed, `.github/workflows/release.yml` builds the HomeSM module for every machine HomeSM's packages need and releases the programs under the next number, `0.9.0-dev.1`, a build to try. The same release holds standalone zeesm for each of its [platforms](deployment.md#publishing), built by `.github/app.sh` with the release builder image, and is then offered to installed gateways on its channel. Started by a person, the same workflow makes a beta of a dev build, `0.9.0-beta.1`, or releases the newest beta's commit as `0.9.0`; neither is made unless somebody asks for it. HomeSM takes betas and stable versions, so what is merged after one waits for the next. Nobody types a number: the version in `Cargo.toml` is the one the work is on its way to, and is raised after a release. The build has the number in `MODULE_VERSION`, which `build.rs` makes the program's version, and the UI build and the packaging scripts take it too. Both use the [organisation's shared workflows](https://github.com/homesm/.github/blob/main/docs/workflows.md). The module is built with [`homesm-kit/packaging/module.sh`](homesm-module.md#builds).

### Validating a release

After `build_release.py` (builder image) and `packaging/build_oci.py` (host; `--builder desktop-linux` uses Docker Desktop's own builder with its containerd image store, where the default creates a separate `zeesm-oci` builder container), validate the release:

```sh
python packaging/validate_release.py --release dist/<version>
```

`validate_release.py --only-systemd` repeats only the start of the archive unit and the Debian unit under systemd and writes `validation-systemd.json`. It runs systemd in a privileged container and publishes nothing.

With `--update-to dist/<newer version>` the systemd part also [updates](deployment.md#updates) both installations to that release: `packaging/update_smoke.py` serves its archive and a channel over HTTPS with a certificate of its own inside the container, the gateway installs it through its API, keeps its process, still runs the new version after a restart and goes back with `release rollback`. Build the newer release from the same tree with a higher `MODULE_VERSION`. `windows_smoke.py --desktop <program> --update-to <newer program>` does the same with the Windows programs; it needs `openssl` on the `PATH`.

A gateway looks for updates when it runs, so the test gateways of `tools/cargo-docker.sh`, `tools/browser-run.sh` and `.github/check.sh` run with `ZEESM_UPDATES` empty ([turning it off](deployment.md#updates)).

### SMHUB application package

The release builder image also carries the `riscv64gc-unknown-linux-musl` target, which only this package uses. From a tree whose `ui/dist` was built for the same version:

```sh
docker run --rm --label zeesm.ephemeral=1 -v "$PWD:/buildsrc" -v zeesm-target:/target \
  -v zeesm-cargo-registry:/usr/local/cargo/registry -w /buildsrc zeesm-release-builder:1.99.1 \
  python3 packaging/build_smhub.py --commit "$(git rev-parse HEAD)" --epoch "$(git log -1 --format=%ct)" \
  --target-dir /target/smhub
```

It builds the `smhub` variant: the shipped single-unit `release` profile of the `full` feature set with the HomeSM module role plus `lan-http` ([plain HTTP on a local network](security.md#transport-and-browser-sessions)) and writes `dist/<version>/smhub/` ([SMHUB application package](deployment.md#smhub-application-package)). zig compiles the bundled C code (SQLite, ring, zstd) for RISC-V as it does for the other targets. A first build with its dependencies took 9 minutes 43 seconds with 24 CPUs and no memory cap; the static binary is 35.6 MB and the package about a third of that.

To try the package on a hub, copy the three files of `dist/<version>/smhub/` into a directory on it, name that directory as an opkg source (`src/gz zeesm_local file:///<directory>` in a file under `/etc/opkg/`) and run `opkg update`: the hub's web interface then lists zeesm with its other applications.

### Host-stack variants

The `full` feature set includes `radio-zhs`; add it to the `headless` set for a headless build with the host stack. `packaging/build_release.py --variants headless-zhs` builds that set as the `zeesm-headless-zhs` release artifacts and checks that the binary carries the host stack, as it checks that `headless` does not. In every build it stays switched off until `[host_stack] enabled = true` or a saved radio turns it on.

### UI assets

```sh
cd ui
npm ci
npm run build
```

The output in `ui/dist/` is served by any build with the `ui` feature when `[ui] enabled = true` and `assets_dir` points at it; language packs come from `node scripts/i18n.mjs index` into `ui/dist-languages/`.

## Windows build

`zeesm.exe` is the same daemon built for x86-64 Windows as a console program. It cross-compiles in the release builder image with cargo-zigbuild for the `x86_64-pc-windows-gnu` target, so nothing is installed on a Windows PC to build it. zig compiles the bundled C code (SQLite, ring, zstd) and links its own MinGW runtime; the image also carries MinGW's `dlltool`, which rustc needs for `windows-sys` imports. The program imports only DLLs that Windows includes.

### Making it

```sh
docker run --rm --label zeesm.ephemeral=1 -e CARGO_BUILD_JOBS=16 \
  -e RUSTUP_TOOLCHAIN=1.99.1-x86_64-unknown-linux-gnu -e CARGO_PROFILE_RELEASE_CODEGEN_UNITS=4 \
  -v "$PWD:/buildsrc" -v zeesm-target:/target \
  --mount type=volume,source=zeesm-cargo,target=/usr/local/cargo/registry,volume-subpath=registry \
  -w /buildsrc zeesm-release-builder:1.99.1 \
  cargo zigbuild --locked --release --target x86_64-pc-windows-gnu --no-default-features --features full \
  --bin zeesm --target-dir /target/windows
```

The Windows commands run 16 jobs without a memory cap in the 40 GiB Docker VM: the four-unit build of the double-click program was killed at a 3,584 MiB cap at `7f5da3f0` (2026-10-22), builds with eight or 24 jobs peaked at 4.4 to 4.7 GiB (below), and with one job the crates a change touches compile one after another, so a rebuild took over 8 minutes instead of about 3. `RUSTUP_TOOLCHAIN` keeps rustup from downloading rustfmt on every run. The program is `/target/windows/x86_64-pc-windows-gnu/release/zeesm.exe` in the `zeesm-target` volume; copy it out with any small container that mounts the volume and a host folder. The `headless` feature set builds the same way. Check Windows-only code with `cargo-zigbuild clippy --locked --target x86_64-pc-windows-gnu --features full --bins -- -D warnings` (and once with default features) in the same image; Linux checks do not compile it.

`packaging/windows_smoke.py` checks a build on a Windows PC with Python 3: `python packaging\windows_smoke.py <folder with zeesm.exe, zeesm-emulator.exe and zeesm-ezsp-emulator.exe> <ui\dist>`. Debug builds of the two emulators are enough. Windows 11 Smart App Control can block unsigned programs: on the test PC it blocked the emulators and allowed `zeesm.exe`. The emulators can then run as Linux builds in Docker (they listen on loopback only, so behind a small forwarder whose ports are published on `127.0.0.1`), given to the script with `--emulator HOST:PORT` and `--ezsp HOST:PORT`. zeesm's programs are not code-signed.

### Double-click program

`packaging/build_windows.py` makes the program people start with a double-click. Build `ui/dist` first (`npm run build` in `ui/`), then run, from a committed tree:

```sh
docker run --rm --label zeesm.ephemeral=1 -e CARGO_BUILD_JOBS=16 \
  -e RUSTUP_TOOLCHAIN=1.99.1-x86_64-unknown-linux-gnu -e CARGO_TARGET_DIR=/target/windows \
  -v "$PWD:/buildsrc" -v zeesm-target:/target \
  --mount type=volume,source=zeesm-cargo,target=/usr/local/cargo/registry,volume-subpath=registry \
  -w /buildsrc zeesm-release-builder:1.99.1 python3 packaging/build_windows.py
```

It packs `ui/dist`, `LICENSE` and the licence texts of its libraries (`THIRD-PARTY-LICENCES.txt`) into one deterministic archive, builds `zeesm.exe` with the `full` and `desktop` features and that archive inside (four codegen units by default), and writes `dist/windows/zeesm-<build date>-<build time>-build_<short commit>.exe`, for example `zeesm-20261007-1142-build_c5a58fa6.exe`; uncommitted changes add `-dirty`. The date and time (hours and minutes) are when the build started, in UTC, so two builds of the same commit get different names. The program reports the same time as `build.built_at` in `GET /api/v1/info`, the web UI shows it next to the build in the footer, and the console window names it on start. `--check` runs strict Clippy for the same build instead (2,560 MiB is enough). The built-in UI adds about 0.75 MB; the program was about 38.4 MB at `c5a58fa6` and 46.3 MB at `4b3a8c75`.

Measured at `4b3a8c75` (2026-10-20, 24-core host, 40 GB Docker VM, nothing else building, 32 GiB container, elapsed on a monotonic clock): from an empty target folder, `build_windows.py` built 394 crates in 191.4 s of Cargo time (213 s per container) with 24 jobs and 191.6 s (211 s) with 8, at a container peak of 4.7 and 4.4 GiB, so more jobs do not shorten it. Building the builder image took 62 s and `ui/dist` 10 s with the dependencies already in their volume. Pass `/target/...` arguments from Git Bash with `MSYS_NO_PATHCONV=1`: otherwise they arrive as `C:/Program Files/Git/target/...` and the build writes into a folder of that name inside the checkout.

Started without arguments, the program:

1. writes `%LOCALAPPDATA%\zeesm\zeesm.toml` on the first start (web UI on, `127.0.0.1:8091`, data in `data` beside it) and otherwise uses the existing file as it is;
2. if another start already serves that data folder, opens the browser on it and exits;
3. unpacks the built-in UI to `%LOCALAPPDATA%\zeesm\ui` when the copy there came from another build (`ui.sha256` records which), verifying it like any UI package first, so an unchanged UI is never unpacked or read again;
4. serves like `zeesm.exe serve --config %LOCALAPPDATA%\zeesm\zeesm.toml` and opens the default browser on the UI once the API is ready (`ZEESM_OPEN_BROWSER=0` skips that);
5. keeps its window open with the reason when it stops with an error, until Enter is pressed.

The browser opens from a short-lived `rundll32.exe url.dll,FileProtocolHandler <url>` process taken from the Windows system directory, so the shell and COM libraries that opening a URL loads never enter the gateway; when `rundll32` cannot start or reports a failure, the console shows the address to open by hand.

With arguments it is the ordinary `zeesm.exe`. `python packaging\windows_smoke.py --desktop <program>` checks these steps in a temporary `LOCALAPPDATA` without opening a browser.

### Running it

Keep the program, its configuration and its data directory inside the user profile (for example `%LOCALAPPDATA%\zeesm`): zeesm does not set Windows file permissions itself, so the data directory, which holds network keys, inherits the folder's permissions, and folders such as `C:\ProgramData` are readable by every local user. A minimal configuration with the web UI:

```toml
schema_version = 1
data_dir = 'C:\Users\<you>\AppData\Local\zeesm\data'

[api]
listen = "127.0.0.1:8787"

[ui]
enabled = true
assets_dir = 'C:\Users\<you>\AppData\Local\zeesm\ui'
```

Single-quoted TOML strings keep Windows backslashes literal. `assets_dir` holds the `zeesm-ui` package contents (`ui/dist`). Start it with `zeesm.exe serve --config zeesm.toml` and open `http://127.0.0.1:8787` on the same PC: the first password choice from this PC needs no setup code; the code is also printed in the console and written to `setup-code` in the data directory. Ctrl+C, Ctrl+Break, closing the console window, signing out and shutting Windows down stop the daemon in order; Windows allows a few seconds for that.

Radios:

- **Network-attached** (for example SLZB): `tcp:<address>:<port>` or `tls:`, exactly as on Linux.
- **USB or serial**: `serial:COM3`; other device names, such as virtual ports, use the device form `serial:\\.\NAME` (in TOML, `'serial:\\.\NAME'`). Windows already gives one program exclusive use of a COM port. Scan for coordinators lists COM ports with their USB identifiers next to network coordinators found by multicast DNS.

### Differences from Linux

- No local administration socket: Windows has no Unix sockets, so `zeesm admin` does not exist, the daemon needs the web UI enabled, `[api] token_file` or an existing administrator credential to start, and a lost web UI password cannot be reset with `zeesm admin setup-code`.
- No Windows service, installer or package. After an [update](deployment.md#updates) the started program stays and waits for the installed version it runs, because Windows cannot replace a running program: two `zeesm` processes show, and ending the first ends the second.
- The runtime summary reports the working set as resident memory and the private working set as its private part, which the web UI shows as memory in use. Windows 10 and 11 report the private working set from 22H2 with the September 2023 update; on earlier versions it is unavailable. Windows memory accounting and its allocator differ from the static musl acceptance build, so Windows figures are not used for RAM judgments; the thread count is not reported.
- Binding the API to an address other than loopback needs TLS, as on Linux, and Windows Firewall may ask for permission.

## Code pages

`tools/code_pages.py` is a developer diagnostic that shows which parts of the program own the program code a running zeesm holds in memory: how much of the resident code is tokio, hyper and axum, rustls and ring, SQLite, serde_json or zeesm's own modules. It needs a build that keeps its symbols, which is a different build from the shipped program: name it wherever its figures appear.

- **Windows**: `packaging/build_windows.py --symbols` builds with `CARGO_PROFILE_RELEASE_STRIP=false` and adds `-symbols` to the file name, for example `python3 packaging/build_windows.py --features ui,radio-znp,desktop --symbols` in the container command of [Double-click program](#double-click-program). zig's linker writes the symbols to a PDB instead of the program, so the script copies it beside the program as `<program name>.pdb`; keep the two together. The linker also adds debug sections and a build-id section, so the file is larger than the stripped program.
- **Linux**: add `-e CARGO_PROFILE_RELEASE_STRIP=false` to the container command of [Static musl release builds](#static-musl-release-builds); the program then keeps its ELF symbol table.

Start the program, then run the tool on the same machine as the user that runs zeesm, with Python 3 (64-bit on Windows):

```sh
python tools/code_pages.py --pid <pid>             # by crate
python tools/code_pages.py --pid <pid> --depth 3   # by path, such as zeesm::backends::znp
```

`--json OUT` writes the whole result, with each owner's largest functions. On Windows the tool reads the working set (`QueryWorkingSet`) and counts the resident pages of the code section, the `.text` figure the earlier working-set mapping used, whose range also takes in the first page after the section's end; on Linux it reads `/proc/<pid>/maps`, `/proc/<pid>/pagemap` and the program through `/proc/<pid>/exe`, so for zeesm in a container it runs inside that container. A stripped program has no symbols, and the tool stops with an error.

Reading the figures:

- Resident code pages are file-backed and shared: the system can drop them under memory pressure and read them from the program file again, and every process running the same file shares them. They count in the working set or RSS, but they are not private memory.
- One 4 KiB page can hold code of several owners. The tool splits each resident page by the bytes each function covers, so an owner's figure is the size of its code on resident pages, not pages it alone keeps resident.
- Library code serves every part of zeesm: tokio, std, serde and hashbrown run for the API, the radio drivers and the store alike, so a page's owner is not the service that ran it. Generic code counts toward the crate that defines it (`core::ptr::drop_in_place<zeesm::...>` is `core`), and `<A as B>::f` toward A.
- C code counts toward its library (`sqlite`, `zstd`, `ring (native)`); on Windows the tool takes the library from the object file the PDB names, on Linux from well-known name prefixes, and C names it cannot place go to `(other C)`.
- A Windows PDB names exported functions only. Functions that link-time optimisation made local count toward the crate or library whose object file the linker took them from: the `unnamed` column shows how much of each owner that is, and at depth 2 and 3 they appear as `<crate>::(unnamed)`. The ELF symbol table on Linux names local functions too.
