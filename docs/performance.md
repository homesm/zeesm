# Performance, resource efficiency and operating limits

Use the least reasonably achievable RAM and CPU for the complete declared workload. Resource-efficiency acceptance has no fixed daemon, connector or helper RSS, CPU-utilization or wakeup threshold. Latency, startup and package-size targets are specified separately below; runtime limits define bounded operating behavior. None of these values is a measurement or a supported-device claim. Measure with authentication, correctness and persistence enabled. CPU percentages use one logical core as 100%; daemon RSS includes native libraries, stacks and mapped catalog pages. Report OS cache and external consumers separately.

## Memory acceptance

Evaluate memory efficiency through reproducible evidence and engineering review:

- Measure idle, sustained, burst and long-running use, startup and background-operation peaks, growth with devices and retained history, and each connector disabled, enabled-idle and active. Report both incremental and combined costs, including external helpers.
- Profile the dominant allocations and their lifetimes. Identify avoidable duplication, eager loading, excess capacity, repeated decoding and unnecessary retention; implement reasonable reductions and verify their effect under equivalent workloads.
- Record the remaining major costs and the alternatives evaluated, with measured or otherwise explicit reasons for retaining them. Preserve correctness, reliability, required security and documented CPU/latency behavior; explain material CPU, I/O, compatibility and maintenance tradeoffs.
- Show that caches, queues and retained history reach their bounded operating state and release ownership when no longer needed. Explain allocator-retained pages separately from live allocations. Investigate continuing unexplained growth and reproducible regressions.
- Keep worthwhile optimization opportunities open at every measured footprint. A low RSS result does not establish acceptance when reasonable reductions remain unaddressed, and a higher result does not fail merely for exceeding an arbitrary number.

Acceptance requires the representative measurements, allocation review and rationale above, with reasonable identified reductions implemented or explicitly justified. It does not assert a provable global minimum. Changes to dependencies, features or workload reopen the affected review. Queue/cache byte limits below remain operational safeguards; unused allowance is not permission to waste memory.

## CPU acceptance

Evaluate CPU efficiency through reproducible evidence and engineering review:

- Measure process CPU time, utilization normalized to one logical core, wakeups and useful work completed during idle, sustained, burst and long-running workloads. Include startup, recovery and background operations, and each connector disabled, enabled-idle and active. Report incremental and combined costs, including external helpers.
- Profile the dominant execution paths. Identify avoidable polling, repeated scans, parsing, encoding, copying, redundant work and unnecessary wakeups; implement reasonable reductions and verify their effect under equivalent workloads.
- Record the remaining major costs and alternatives evaluated. Justify material RAM, I/O, latency, correctness, reliability, security and maintenance tradeoffs. A lower CPU result achieved by losing events, delaying work beyond its contract or omitting required functionality is not an improvement.
- Verify fair scheduling and progress under load. Investigate continuing unexplained CPU growth, busy loops, wakeup storms and reproducible regressions, including those below an arbitrary percentage change.
- Keep worthwhile optimization opportunities open at every measured utilization. A low CPU percentage does not establish acceptance when reasonable reductions remain unaddressed, and a higher result does not fail merely for exceeding an arbitrary number.

Acceptance requires the representative measurements, execution-profile review and rationale above, with reasonable identified reductions implemented or explicitly justified. It does not assert a provable global minimum. CPU percentages depend on the host and workload; record both with the results. Changes to dependencies, features or workload reopen the affected review. Scheduling, concurrency, rate and background-job limits remain operational safeguards, not desired CPU usage levels.

## Deployment profiles

These name the reference hosts measurements run on; zeesm itself has no resource-profile setting.

| Profile | Reference host | Host workload |
| --- | --- | --- |
| Compact | Raspberry Pi Zero 2 W, 512 MiB RAM, AArch64 Linux, CPU fixed at 1 GHz | Separate 50-device and 200-device workloads on one network; rates below |
| Standard | Raspberry Pi 4, 2 GiB RAM, AArch64 Linux, CPU fixed at 1.5 GHz | Four independent networks, 1,000 devices total, 12 properties/device, 200 reports/s and 10 commands/s |

Reference measurements use a pinned 64-bit Debian-based minimal image, Linux 6.18, ext4 and a named endurance SD card; image, kernel configuration, storage model and firmware hashes accompany results. The [Zero 2 W](https://www.raspberrypi.com/products/raspberry-pi-zero-2-w/) and [Pi 4](https://www.raspberrypi.com/products/raspberry-pi-4-model-b/specifications/) are reference hardware; clock values in the table are controlled benchmark settings. x86-64 and ARMv7 builds run the same correctness suite and publish their own measurements. Host RAM sizes identify benchmark machines, not zeesm's consumption or a promise that every OS image fits.

Device mix: 25% lights, 30% sensors, 15% relays/plugs, 10% remotes, 10% climate/covers and 10% complex manufacturer handlers. At least half use explicit manufacturer profiles. Reports update two properties on average; 10% of messages are distinct events. Replay establishes host-processing capacity independently of firmware and mesh capacity.

All-connectors measurements include one MQTT connection, one ZHA proxy, one active UI and one MCP HTTP client using TLS. Broker, HA, browser and MCP stdio helper costs are additional and reported separately. Apply the memory and CPU acceptance reviews to incremental and combined costs; verify the stated latency targets in both cases. A disabled connector starts no tasks, connections, queues or caches of its own. Compiled-in code can still affect executable mappings; report that separately. UI serving has no background work while idle; disabled connectors run no keepalives. Active protocol keepalives count toward incremental cost.

## Standard measurement matrix

Measure **50, 200 and 1,000 devices** separately. Small installations expose fixed overhead; 200 devices represent a substantial single network; 1,000 devices test growth and isolation across four networks. These are measurement workloads, not changes to provisioning or concurrent-operation limits.

| Devices | Networks / devices per network | Observed properties per device | Normal reports/s, total | Normal commands/s, total |
| --- | --- | --- | --- | --- |
| 50 | 1 / 50 | 12 | 10 | 1 |
| 200 | 1 / 200 | 12 | 40 | 2 |
| 1,000 | 4 / 250 | 12 | 200 | 10 |

Use the device/event mix above, rounding fractional device counts deterministically and recording the resulting counts and trace seed. Idle windows send no synthetic telemetry or commands; sustained windows use the table's rates. Exercise each connector disabled, enabled-idle and active, then the combined configuration. Compare revisions at the same matrix row, build settings, hardware, connector configuration and trace. Historical 250-device measurements remain valid for their recorded workload; do not relabel them or compare their totals directly with 200-device results. Capacity-boundary and overload tests remain additional correctness checks.

## Measurement and review cadence

Resource efficiency is priority one throughout implementation and maintenance, not just at release. Measure both RAM and CPU after each significant functionality or dependency change and at least weekly during active development. If work was inactive when a review became due, perform it when work resumes. Also review before release or an acceptance claim. This is a development workflow; it adds no periodic measurement task to the shipped daemon.

A significant change affects retained state, the device/report/command path, serialization, persistence, scheduling, queues, catalog loading, startup, a connector, UI delivery or a substantial dependency. Record a comparable baseline before the change where practical, then run the three standard workloads sequentially after it. If no equivalent baseline exists, establish one and label improvement claims unverified. Repeat affected connector and background-operation workloads, including their idle and peak costs; a core-only measurement cannot validate a connector change.

Treat a coherent delivery batch as the review unit. Several related features and dependency changes share one final optimized build and measurement job; individual helpers, small features, documentation and evidence-only edits do not trigger separate builds or matrices. During implementation, compile after coherent groups of edits and use early focused checks for known failures or risky persistence, command-execution and authorization changes. Complete affected E2E/browser workflows and integration checks together at the batch boundary before recording its resource review. A later change to measured behavior invalidates the relevant evidence and requires an affected rerun. The weekly and release/acceptance obligations still apply. Consolidate the review record when the job finishes, then continue implementation without repeating unchanged successful checks.

Routine reviews use repeated diagnostic runs to find regressions promptly. Run them as background jobs while independent development continues; do not spend their sampling windows waiting when useful implementation or review work is available. First retain an immutable copy of the measured binaries, fixture inputs and harness with their hashes and source revision. Never run a background measurement from binaries that an ongoing build can replace. Keep the matrix cases and feature-specific probes sequential within one measurement job; do not run competing benchmark jobs on the same host.

Record the live process/container handle, raw-output location, start/end times and overlapping development activity. The load and catalog-installation harnesses accept `--execution-context concurrent-development` for these runs. This label is a disclosure, not host isolation or automatic contention detection. Compilation and heavy E2E tests may overlap a diagnostic when needed for development, but its CPU/latency observations cannot establish comparative improvements, regressions or acceptance. Prefer editing/review work during sampling where practical. Run comparisons and acceptance workloads without competing builds/tests, record unavoidable host contention and repeat noisy results before drawing conclusions; this requirement does not prevent the agent from doing independent light work.

Shortened runs identify their durations, repetitions and missing coverage; they do not replace the full validation protocol below. Inspect the existing job handle for completion/failure and validate raw results before recording a measurement as complete. Preserve interrupted results and failure logs; an unexecuted or interrupted measurement stays pending rather than passing on source inspection alone.

Every review records:

- Elapsed wall time for each device-count/workload case and repetition, including setup, warmup, sampling, verification and teardown; record monotonic elapsed seconds and UTC start/end timestamps. Every RAM/CPU summary, including chat updates, includes per-size elapsed time, repetition count and sampling/warmup durations. When aggregating repeats, label their summed elapsed time and per-repeat duration explicitly. Shared compilation time is separate. CPU time and configured sampling windows are not elapsed test time; historical evidence without full case timing must say it is unavailable.

- Exact revision or source snapshot, binary hashes, feature flags, compiler/build settings, hardware/kernel/storage and workload/connector configuration, plus raw samples and repeat count.
- Median and peak sampled RAM, growth over time, process CPU time and utilization per logical core, useful reports/commands completed, and latency. Include startup and background-operation peaks; collect allocation and execution profiles and wakeups when supported, recording unavailable measurements explicitly.
- The largest retained allocations and busiest execution paths, avoidable duplication/polling/decoding/retention, and changes in idle or per-device cost. Assess both resources even when the feature targets only one.
- Candidate improvements, the reductions implemented and rerun under equivalent conditions, and reasons for retaining remaining costs. Record RAM/CPU/I/O/latency, correctness, security and maintenance tradeoffs. Investigate reproducible regressions at any measured usage; no fixed consumption threshold ends worthwhile optimization.

Summarize the review and unresolved findings in [Resource efficiency](resource-efficiency.md); raw result files are not kept. Keep [implementation status](implementation-status.md) and the acceptance ledger consistent with the evidence. A completed feature E2E check does not by itself complete its resource review.

The Linux [load harness](../tools/measure_load.py) defaults to this 50/200/1,000-device matrix and records reports-only and reports-plus-command windows. It currently uses simplified standard-profile fixtures and disabled consumers; its output is explicitly diagnostic. `--devices 250` is available for reproducing historical load runs. The separate [idle harness](../tools/measure.py) takes `--devices 50`, `--devices 200` or `--devices 1000`; its one-property, single-network fixtures are also diagnostics, not equivalent full-workload evidence. Run these cases sequentially.

The [build-comparison harness](../tools/measure_compare.py) runs the same load cases against retained `--before-dir` and `--after-dir` binaries with their source revisions. It alternates build order between repetitions and saves executable and harness hashes. Linux process samples include anonymous, file-backed and shared-memory RSS from the existing status read. Missing counters remain unknown. This breakdown helps investigate regressions but does not identify live allocations or replace allocation/execution profiling.

## Latency, startup and size

| Measure | Compact target | Standard target |
| --- | --- | --- |
| Report receipt to queued subscriber delta | p95 at most 5 ms; p99 at most 20 ms | Same |
| Durable command admission, excluding RF | p99 at most 50 ms on declared storage | Same |
| Warm start to authenticated API ready / inventory loaded | 2 s / 3 s | 2 s / 5 s |
| Stripped headless / full daemon binary | At most 20 / 30 MiB, excluding catalog/assets | Same |
| Compressed UI entry JS+CSS / whole package | At most 150 KiB / 1 MiB, excluding source maps | Same |

Measure network readiness separately. Sleeping devices, radio negotiation and RF interference have no fabricated fixed completion guarantee.

## Runtime limits

Allocate lazily, never reserve every queue upfront. Enforce both item and byte limits. Per-client buffers share the global outbound cap. These limits prevent uncontrolled allocation and work and define overload behavior; they are not desired usage levels or fixed RAM/CPU acceptance targets. Choose and revalidate them against workload and failure behavior while continuing to reduce actual resource use.

| Limit | Default | Saturation behavior |
| --- | --- | --- |
| Running networks / registered devices | Not limited: each running network needs its own radio, and at most 16 networks are loaded at once / 1,000 devices in total | Refuse loading a saved network beyond the device limit; retain inventory |
| Saved networks (stopped, on disk) | 1,000 | Refuse saving more; the network stays loaded and stopped |
| Tokio I/O / file+CPU worker threads | 2 / 2 | Bounded admission; SQLite has one additional worker |
| Radio queue per network | 128 operations, 512 KiB | Busy response; preserve deadlines |
| Inbound transport queue per network / frame | 256 frames or 512 KiB / 8 KiB maximum frame | Mark loss, expose degraded health and resynchronize framing; never report lost events as delivered |
| Pending / in-flight per device | 16 / at most 1 | Apply lower device limits |
| In-flight backend transactions/network | At most 8 (EmberZNet, Z-Stack 3.x.0, host stack); 2 on earlier Z-Stack; 1 on deCONZ, XBee and ESPZB. On Z-Stack the same number bounds AF data requests from the request to its confirmation, across commands, interviews, setup, replies, reads and Green Power broadcasts | Negotiate lower firmware limits; later commands wait in the queue, one device's behind its own; a Z-Stack AF data request waits for a free slot within its deadline, and a buffer shortage the coordinator answers is retried within it ([Z-Stack MT link](decisions.md#selected-decisions)) |
| Host-stack protocol tables per network | 16 route discoveries with 4 waiting frames each, 32 relayed route requests, a 128-entry broadcast transaction table kept 9 s, 32 relays waiting for their jitter, 8 outgoing and 8 incoming APS transfers of at most 1,024 bytes, 16 announced address conflicts, 16 PAN identifiers of other networks; the rest in [Resource contracts](host-stack.md#resource-contracts) | Refuse the new discovery, transfer or relay, or drop the new broadcast, rather than evict a live entry; the oldest foreign PAN identifier is forgotten first |
| Total accepted outstanding operations | 1,024 | Reject before side effects |
| HTTP connections / live WS or MCP streams | 16 / 8 per unit, up to 64 / 32 | Resource-limit error |
| Output queue per stream | 128 messages or 256 KiB | Coalesce replaceable state; otherwise gap and disconnect |
| Shared replay ring | 8,192 records or 8 MiB, at most 60 s old; kept only while a client follows the stream or read it within 60 s | Expire oldest; stale cursor needs snapshot, or a live subscription resumes with a gap |
| Recent daemon log lines (memory) | 1,024 lines or 256 KiB, the largest line buffer charged up front; 1 KiB per line | Evict oldest; a reader behind them receives `gap`; longer text is cut and marked `truncated` |
| Log page / follower delivery | 250 lines and 240 KiB per HTTP page, a text download at most the retained lines; 128 lines and 240 KiB per WebSocket notification, at most four deliveries a second, one follower per connection within its eight subscriptions | Continue with `next_after`; a follower that falls behind the memory log receives `gap` |
| Total outbound buffered bytes | 4 MiB per unit, up to 16 MiB | Disconnect slow consumers |
| Active UI server buffers, within total outbound limit | 4 MiB | Reject or close slow transfers; release reservations |
| UI activation manifest / members / total stored bytes | 64 KiB / 256 files, at most 4 MiB each / 16 MiB total; 16 KiB hashing buffer | Reject before core activation; retain only public filenames, no asset-content cache |
| JSON request / WS message / nesting | 256 KiB / 256 KiB / 32 levels | Reject excessive input |
| MCP HTTP application result / wire response / temporary reservation | 256 KiB / 512 KiB (stdio: 256 KiB per message) / 1 MiB within shared outbound pool | Listing pages continue after the items that fit; another oversized result answers `resource_limit`; reject overload; retain actual response-byte ownership through slow-client writes |
| MCP HTTP JWT / JWKS / verification jobs | 8 KiB / 64 KiB and 16 public keys / 2 jobs | Reject oversized input; no expired-key fallback; bounded on-demand refresh |
| MCP retained response / socket write stall | 5 s / 5 s without write progress | Close the connection and release retained owners; socket enforcement is below HTTP/TLS buffering |
| Host-stack Green Power proxy per network | 64 Proxy Table entries (2 lightweight-unicast sinks and 2 groups each), a 512 KiB table file, 64 recently forwarded frames for duplicate filtering (2 s), 64 GPDs marked in range, 16 frames waiting for their delay (at most Dmax, 100 ms), each sent within 2 s; the sink remembers at most 64 commissioning replies owed to a forwarding proxy, for 2 s | Refuse a new GPD or sink with INSUFFICIENT_SPACE (unicast pairing) or drop the pairing (broadcast); a full delay queue drops the new frame (GPDs repeat, other proxies forward); the oldest owed reply or in-range mark is forgotten first |
| Touchlink per network | One operation at a time, six starts per 60 s; 500 ms listen per channel; 32 devices per scan; 16 serial numbers per Hue reset; returning to the network's channel: 3 attempts of 5 s each; on the host stack each channel move is confirmed within 2 s and the network's own transmissions wait meanwhile | 409 `touchlink_in_progress`, 429 `rate_limited`; further answers counted as `truncated`; `channel_not_restored` reported as `unknown` |
| Explicit topology scan / retained observations per network | 1,001 nodes, 4,096 links; 1 MiB ownership, 4,096 pages | One scan per network; 120 s operation and 3 s request deadlines; flag partial/truncated observations, retain prior snapshot on failure |
| Inventory page | 100 default, 250 maximum; 256 KiB | Continuation cursor; oversized single item is schema error |
| Loaded profile plans and matching index | 16 MiB | Evict unused plans; reject activation if active set cannot fit |
| Device support recording | One device on the gateway; 1,024 records or 256 KiB of record data, 128 payload bytes per frame, 32 steps, discovery of 32 clusters; 60–1800 s, kept 1 h after it ends | Stop the recording as `full`; refuse a second recording with 409; a support file is at most 2 MiB |
| Local profiles | 64 profiles of at most 64 KiB source each | Refuse installation with `local_profile_limit`; plans share the loaded-plan budget |
| Private recovery payloads | Two checkpoints plus one unresolved intent per network, for every network the gateway holds; each 4 MiB payload + 4 KiB metadata | Charge shared retained-storage quota; refuse commitment without evicting recovery material |
| SQLite cache / WAL checkpoint threshold / WAL pressure limit | 512 KiB after the startup load / 8 / 32 MiB | Checkpoint; pause noncritical writes; fail unsafe durable admission |
| Battery planner history | One sample per battery device and UTC day; 90 days per device, 90,000 rows in total | Prune the oldest day of that device on write; skip a new device's sample while the total is full; one estimate prepared at a time (429 otherwise), 32 devices per storage job |
| Completed operations and dedup records | 1 h (successful backup receipts through artifact expiry), 50,000 entries, 128 MiB | Reject admission if promised retention cannot be maintained |
| Catalog on disk / source profile | 64 MiB / 64 KiB | Reject oversized packages/definitions |
| Firmware / profile / import artifact / file I/O chunk | 32 MiB / 64 MiB / 128 MiB / 64 KiB | Stream bounded chunks; reject oversize |
| Artifact transfers / staged records / reserved disk bytes | 4 / 256 / 512 MiB | Reject new transfers with 429; preserve valid content and reclaim expired records |
| Installed/pending catalog generations / verification disk reservation / persistent trust allowance | 3 / 160 MiB / 8 MiB | Share artifact/download disk quota; keep interrupted work charged until durable cleanup; installed members add a 256 KiB receipt/record allowance |
| Artifact transfer buffers, within shared retained-byte pool | Upload: 256 KiB input plus 64 KiB file buffer; download: 4 KiB metadata plus owned chunks of at most 64 KiB | Keep reservations through cancelled I/O and payload clones; abort on exhaustion |
| Download+backup space / application storage | 512 MiB / 1 GiB | Clear expired caches; never evict critical state |
| Diagnostics | 64 MiB logs; 50,000 audit entries | Rotate; audit counts toward application quota |
| MQTT connector work per network | 8 retained-topic removals in flight; owned availability and retained-state topics: 8,192 per plan, 32,768 awaiting removal; 64 queued group `set` messages; 64 steps per management request; 256 waiting management requests, including replies kept across a lost connection; 128 inbound messages and 1 MiB waiting; 64 explicit interviews followed for `bridge/event` and `bridge/devices`; `bridge/devices` republished at most once per 5 seconds for binding, group and scene changes, its endpoint data read for each publication and not kept; `networkmap` replies from at most 10,000 saved links within the 4 MiB inventory packet; no outbound queue across a lost connection | Further removals wait their turn; refuse a plan over quota and keep the previous ownership; refuse a further group message with a `bridge/event` notice; answer a request that needs more steps with `resource_limit` after its first 64, repeating it resumes; refuse a 257th waiting request with an error reply; drop inbound messages beyond the queue with a warning at most every 5 s; announce further interviews only when they finish; answer an oversized map with `resource_limit`; after a lost connection publish the current state once instead of the changes made meanwhile |

A *unit* is one running network, or 250 loaded devices when that is more, up to four units; more than four running networks share them. Pools marked "per unit", together with the 2 MiB-per-unit actor request budget, grow when a network starts or devices join and shrink when it stops, without a restart; shrinking forgets free permits only. Unused permits allocate nothing, so units change the bound under load, not idle memory. Saved networks keep no records in memory and count toward no unit. The memory effect of units and saved networks has not been measured.

Larger deployments explicitly raise operating limits and repeat the memory and CPU reviews and other performance checks. Resource limits include 32 components and 256 properties/device, with an 8 KiB cap per value/event. Check catalog/configuration working-set bounds before activation. No thread per device. Quota exhaustion is visible health state.

Checkpoint current values every 2 minutes or 500 changed values, whichever comes first; coalesce repeated changes per property. Each checkpoint writes most pages of the values' table again, however few values changed, so the interval decides what a home's readings cost the flash. The telemetry checkpoint-write target is 64 MiB/hour, measured separately from critical commands, configuration, audit and firmware traffic. Critical durability always takes precedence over write targets. Optional history has a separate 64 MiB quota and 24-hour retention; it is disabled by default. The battery planner's daily samples are separate from it: each device's first battery reading of the day joins the next periodic checkpoint (every 30 s), so a device writes at most one sample a day. Estimated cost (an estimate, not a measurement): about 26 bytes of row content and 30–40 bytes on disk per sample with 4 KiB B-tree pages, so about 2.6–3.4 MiB for a full history of 1,000 devices, and roughly one changed 4 KiB page per device per day.

## Validation workloads

Run each row of the standard measurement matrix through 15 minutes idle, 60 minutes normal load, a ten-second burst at ten times normal rate, and a 72-hour soak. Account for warmup, bounded cache/history retention and allocator behavior when interpreting RSS. Demonstrate stable use after the bounded working set fills, and investigate continuing unexplained growth. Five repetitions report median and worst case, tail latency and raw artifacts. Investigate reproducible memory and CPU regressions and latency regressions over 5%. Incomplete memory/CPU review evidence or failures of the other stated acceptance criteria prevent the relevant support claim.

Test each connector disabled, enabled-idle and active, plus all together. Cover slow consumers, reconnect storms, broker outages, repeated events, sleeping devices, unknown profiles, multi-network recovery, interviews, explicit topology scans and saved-map pagination, coordinator assignment/configuration, groups/bindings/scenes, OTA, backups/migration, catalog changes, full storage and interrupted upgrades. Measure and minimize background-job peaks, enforce operating limits and leave fair control/reporting access.

Compare pristine pinned Z2M/ZHA baselines with equivalent responsibilities, hardware and traces. Count broker/proxy/helper costs consistently; preserve reference checkouts. Replay does not establish RF reliability or physical network size. Publish targets as targets and results as measured evidence.
