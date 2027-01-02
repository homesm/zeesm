# Instructions for work in zeesm

This is the zeesm (Zigbee system manager) Rust project under active implementation. Read README.md and docs/decisions.md before making changes. Documentation describes intended behavior unless explicitly marked as implemented and verified.

## Product constraints

- Preserve the priority order: resource efficiency; scalability/connectors; modern maintainable stack; security; standalone UI usability.
- Keep the gateway independent of HA, cloud accounts, SMHUB, and any single hardware vendor.
- Preserve correctness and basic security while reducing resource use.
- Use shared device interpretation and application command contracts across connectors.
- Include ZHA remote gateway compatibility and documented Z2M interoperability as product requirements. Replace the ZHA/zigpy backend through remote RPC while retaining HA's ZHA integration with the required patches. Validate each compatibility path independently.
- Default to the Zigbee core plus its API. Initialize optional UI serving and connectors only when enabled; keep HA-specific compatibility outside the canonical device model.
- Bound queues, caches, subscriptions, retries, retained data, and expensive work. Define overload behavior.
- Distinguish desired state, observed state, events, and command outcome evidence.
- Treat device data, profile inputs, labels, and diagnostics as untrusted input.

## Development expectations

Honor the user's requested scope. Do not introduce an executable scaffold, runtime dependencies, remote repository, or publication when the task is documentation only.

Keep documentation focused on current requirements, design, implementation status, evidence, and open decisions. Update it in place when the design changes. Exclude conversation history, personal attribution of decisions, clarification notes, superseded terminology, and abandoned approaches.

Document the complete intended product and its operating behavior. Do not introduce prototype scope, development phases, implementation milestones, staged feature deferrals, or release-priority carve-outs into the product specification. Product priorities guide design tradeoffs; optional components are deployment choices. Keep actual protocol/platform limits, implementation status, and unresolved technical decisions explicit.

Maintain selected design decisions and their technical rationale in docs/decisions.md. Follow the interface, wire, profile, deployment and resource specifications. Label acceptance targets as targets and measured results as measurements. Change a selected decision explicitly with rationale; do not replace it with an unresolved placeholder. Do not invent benchmark results, supported hardware, migration guarantees, or automatic converter coverage.

Use the tests and measurements appropriate to the changed behavior. For documentation, verify links and consistency. Validate completed features together at their delivery-batch boundary: execute the affected end-to-end tests against the daemon and coordinator emulator, and browser E2E for affected UI behavior. Keep docs/implementation-status.md accurate and retain all full-product requirements. For protocol changes, use representative fixtures and physical validation where needed. Follow the performance plan before claiming improvements.

## Test setups

Every network, coordinator, radio and zeesm instance used in this project's development and validation holds test data only. Delete, erase, reflash or overwrite their data and radio contents without taking a backup first. This applies to every thread and every development task.

The SLZB-Ultima3 hardware test adapter is described in `hardware/slzb-ultima3/README.md`: its radios, the flashing tools in `hardware/slzb-ultima3/tools/`, the firmware images (kept locally in `hardware/slzb-ultima3/firmware/`, not in git; the README lists their sources and checksums), the hardware daemon setup and measured firmware behavior. Read it before any hardware work.

## Local version control

Commit authorized work directly to local `main`. Do not create a feature branch or request confirmation for routine local commits. Preserve unrelated working-tree changes and keep remote pushes/publication outside this authorization unless explicitly requested.

## Implementation and validation cadence

Report meaningful progress in chat at least once per minute while working, including current work, findings and the next verification step.

For every UI change, capture the affected rendered screen and send its screenshot inline in this chat. Include relevant ready, empty, progress or failure states when they changed; inspect the images before reporting them.

- Work in cohesive batches that complete user-visible behavior across the shared service, persistence, interfaces and recovery paths. Keep the batch's completion criteria explicit. Supporting helpers are part of that work, not a substitute for delivering the feature. These are workflow boundaries, not reduced product scope or development stages in the product specification.
- During implementation, finish coherent groups of edits before compiling; do not build or test after each helper, file or small feature. Use focused checks early when resolving a known failure or changing persistence, command execution, authorization or another boundary where later work would depend on an unverified assumption. Low-risk edits can wait for the batch check.
- At a delivery-batch boundary, run the affected features' daemon/emulator E2E, affected browser workflows, cross-component regression, formatting and strict Clippy together. Several related features share this boundary. Reuse successful evidence while the behavior and dependencies remain unchanged. After a failure, rerun its focused checks; repeat broader checks only if the fix affects their coverage. Documentation, evidence metadata and unrelated edits alone do not trigger another test cycle.
- Run the full non-HA regression before release/acceptance. Run it earlier only for a specific shared-core change or observed failure whose impact cannot be covered confidently by affected tests; state that reason before starting it. Retain failure, corruption and permission coverage for the affected boundaries. Larger batches reduce repeated builds and fixture setup without reducing release acceptance requirements.
- Reuse Cargo/dependency caches and a stable feature configuration across related checks. Avoid redundant optimized builds and overlapping compilations contending for the same target directory. Reserve optimized builds for measurements, packaging and release validation; keep ordinary feature iteration incremental.
- Run test, build and measurement containers with `--rm` and the `zeesm.ephemeral=1` label, and remove them when the run ends, including after a failure or timeout (`tools/docker_cleanup.py`; harnesses call it in a `finally` step). Do not keep stopped containers from earlier runs; cache volumes are kept.
- Run one resource review for the completed significant delivery batch, sharing its optimized build across related features and dependency changes. Do not run a separate matrix for each feature, helper or documentation commit within it. Follow the resource cadence below and retain uncontended conditions for comparative or acceptance claims.
- Consolidate documentation, acceptance-ledger and measurement summaries at the feature/batch boundary. Keep status truthful while work is in progress. Reopen settled architecture only when requirements, implementation evidence or measured costs justify it; use profiling to choose further optimizations rather than repeatedly expanding speculative refinements.

RAM and CPU efficiency remain priority one without fixed consumption thresholds. Measure and review both after every significant functionality or dependency change, at least weekly during active development, and before release/acceptance claims. Use the 50-, 200- and 1,000-device matrix and cadence in docs/performance.md; measure sequentially under comparable conditions, including affected connectors and background operations. Report the measured results; do not keep result or evidence files. Inspect dominant allocations/execution paths, implement reasonable reductions or justify their tradeoffs, and record unmeasured coverage as pending. Do not relabel historical 250-device results or change operational capacity limits to match benchmark sizes. Record reviews in docs/resource-efficiency.md and keep the acceptance status current.

Measure the current build directly; do not create frozen copies of sources, binaries, fixtures or harnesses for measurements. Do not build or run heavy tests while a measurement runs, so the measured binary cannot be overwritten and results stay uncontended. Keep measurement cases sequential and record concurrent activity. Write the review to docs/resource-efficiency.md; after that, remove the measurement's result files, temporary files and containers. Never silently replace an active job after a polling timeout.

Every RAM/CPU report, including chat updates, states elapsed test time for each device-count/workload case (50, 200 and 1,000), repetition count and sampling/warmup durations. Report the sum of case elapsed times when combining repetitions, and distinguish it from the per-repetition duration. Measure case elapsed time with a monotonic clock across setup, warmup, sampling, verification and teardown. Report shared compilation time separately; never substitute configured sampling time or CPU time for elapsed test time. For older evidence without full case timing, identify the available window duration and mark total case elapsed time unavailable.

Keep original reference repositories unchanged. Record source commits and provenance before reusing device knowledge or implementation material. Original project material uses Apache-2.0; preserve third-party notices and establish compatible reuse before importing source. Do not copy GPL-only application implementation into the Apache-licensed core.

Do not expose network keys or credentials in fixtures, logs, examples, or diagnostics. Executable extensions are trusted native code; any isolation claim requires a specified and verified boundary.

<!-- START: anti-slop-code rules -->
## Anti-Slop Code Directives (Zero-Evasion Engineering)
Adhere strictly to the negative-filter constraints in `antislop-code.md` (Rules R-01 to R-16):
- **R-01 (NO_SWALLOWED_ERRORS)**: Never catch and swallow exceptions or return null/empty defaults. Propagate typed errors.
- **R-02 (NO_SPECULATIVE_FALLBACKS)**: Never guess missing configuration or fallback values. Fail fast on missing invariants.
- **R-03 (NO_TYPE_ESCAPES)**: Never bypass type checkers (`any`, `as unknown as T`, `@ts-ignore`, `# type: ignore`, `transmute`).
- **R-04 (NO_TIMING_PATCHES)**: Never resolve race conditions with arbitrary sleeps. Use deterministic synchronization.
- **R-05 (NO_TAUTOLOGICAL_TESTS)**: Tests must fail if business logic is inverted. Never assert mere non-nullity.
- **R-06 (NO_MIRRORED_MOCKS)**: Only mock external I/O boundaries. Never mock internal domain or transformation logic.
- **R-07 (NO_YES_MAN_ASSERTS)**: Fixtures and mocks must exercise real-world edge cases and failure returns.
- **R-08 (NO_ASSERTION_DILUTION)**: Never loosen assertions (`==` to `>=`), skip tests (`@skip`, `xit`), or delete tests.
- **R-09 (NO_ZOMBIE_CODE)**: Never leave commented-out failure blocks, TODO stubs, or empty dummy bodies behind.
- **R-10 (NO_SCOPE_CREEP_PATCHING)**: Keep fixes surgical and localized. Do not reformat unrelated files or configs.
- **R-11 (NO_SPINLOOP_BLINDERS)**: Every polling loop/busy-wait must bound time deterministically and verify status returns.
- **R-12 (NO_ASSERTION_RELOCATION)**: Never move assertions inside unexecuted callbacks or optional branches.
- **R-13 (NO_LIFETIME_LEAK_EVASION)**: Never quiet borrow checkers with `Box::leak`, `.clone()` spam, or omitted `free()`.
- **R-14 (NO_SCHEMA_DILUTION)**: Never make fields optional or allow unvalidated extra keys to stop serializer validation failures.
- **R-15 (NO_TEST_ORDER_COUPLING)**: Tests must remain hermetic and parallelizable. Never force serial runs (`--runInBand`) to hide uncleaned shared state.
- **R-16 (NO_VERIFICATION_BYPASS)**: Never invoke `git commit` with `--no-verify` / `-n`, delete pre-commit hooks, or disable CI workflows.
- **Remediation Loop**: When builds or tests fail, execute the 4-step remediation protocol: (1) state root cause in 1 sentence, (2) verify fix against R-01..R-16, (3) fix production invariant without touching tests, (4) revalidate at full strictness.
- **Audit Directive**: When reviewing code or invoked with `/slop-audit`, inspect line-by-line against R-01..R-16 and emit an explicit REJECT verdict if any violation is found.
<!-- END: anti-slop-code rules -->
