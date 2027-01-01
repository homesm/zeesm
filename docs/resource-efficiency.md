# Implemented CPU and memory reductions

This document records resource-efficiency work implemented in the current source. The [performance specification](performance.md) defines RAM and CPU acceptance, other performance targets and operating limits; the [implementation status](implementation-status.md) records unresolved requirements. The RAM and CPU objective is the least reasonably achievable use for the complete workload, without fixed RSS, utilization or wakeup thresholds. An implemented optimization or a low measured footprint or CPU percentage does not, by itself, establish acceptance. Measurements, dominant-allocation and execution-profile reviews, and justified tradeoffs are required for both resources.

## Runtime and optional functionality

- One Rust daemon runs the shared Zigbee/application model. The daemon configures two Tokio I/O workers and two blocking workers. SQLite has one dedicated worker. Networks and devices use asynchronous tasks and bounded scheduling, not a thread per device.
- MQTT, MCP, UI and radio families have Cargo feature gates. The default Cargo feature set is empty. Runtime configuration enables optional services explicitly; disabled MQTT does not start a client or broker connection, and disabled UI does not install an asset-serving route. Compiling a feature in may still affect binary size and shared process overhead; disabled does not mean the whole executable has literally zero related bytes.
- The UI is prebuilt Preact/TypeScript/Vite with static CSS. The Rust server serves external precompressed Brotli/gzip assets. Production needs no Node process, server-side rendering, live asset compression or embedded browser. Browser layout, rendering and caches consume the browser's resources, not the daemon's.
- Release settings select optimization level 3, thin LTO, one code-generation unit, stripped symbols and abort-on-panic. These settings exist; release-build resource acceptance is a separate measurement obligation.

Sources: [runtime](../src/main.rs), [feature/build configuration](../Cargo.toml), [HTTP/UI routes](../src/api.rs).

## Source-validation cost

Configuration startup and API preflight share bounded TOML parsing, with source and normalized output limited to 64 KiB. API parsing uses one on-demand blocking job outside the application task. Its semaphore ownership survives HTTP cancellation, and decoded candidates carry a conservative allocation charge through the existing application queue. Validation creates no idle timer, schema cache, referenced-file reads or network probes. The lazy browser configuration screen fetches settings only when opened, validates only on request, and discards its draft on navigation. These bounds and avoided work are implementation properties; no aggregate CPU/RAM improvement is claimed without the workload measurements.

The fixed profile authoring schema compiles into Rust checks using jsonschema 0.58 with default features disabled. No schema compiler, schema cache, remote reference retrieval or background service is initialized by the daemon. Checks run when source profiles are parsed, including the bundled profiles at startup; ordinary reports use prepared plans. The Rust semantic checks remain necessary for byte lengths, relationships and primitive contracts that the structural schema alone does not establish.

A controlled x86-64 GNU/Linux release build with Rust 1.90 and no optional features measured 10,333,424 bytes before this change at `764abc8` and 10,902,032 bytes with schema validation: an increase of 568,608 bytes. Both use the same release settings and locked dependencies; raw hashes and build context identify the artifacts. This is executable size, not resident RAM or a CPU measurement. Retaining generated validation and field-path diagnostics provides the required source contract without retaining a general schema validator in RAM. Runtime schema compilation would add startup work and a compiled-schema allocation; the generated approach avoids those costs. The broader RAM/CPU review still needs representative measurements and assessment of remaining startup work.

## Device definitions and interpretation

| Implemented change | Work or allocation avoided | Correctness boundary |
| --- | --- | --- |
| Immutable capability definitions share allocations across resources, deserialization and inventory checkpoints | Duplicate capability/property descriptions for each matching device | Full value equality is checked; different per-device limits stay distinct |
| Immutable prepared profiles and decode indexes are shared | A separate copy of every profile/mapping index for every matching device | Device IDs, observations and physical limits remain device-specific; old generations retain their original interpretation |
| Decode indexes reference mappings already held in the shared profile | A second copy of each mapping in the lookup index | Endpoint/cluster/attribute mapping remains explicit |
| Definition and prepared-plan sharing indexes use weak ownership and at most 256 entries each | Unbounded interning caches and definitions kept alive after their last use | An evicted index entry does not invalidate an active definition; collisions require equality before reuse |
| Generated Tuya, manufacturer and ZCL tables store byte and index ranges instead of pointers | Load-time relocation of 1.14 MB of table data into private memory in every process | Accessors return the same `&'static str` and slices; generators reproduce every entry |
| Device reports use prepared mappings | Parsing TOML and searching a complete source catalog for every report | Profile validation and deterministic matching happen before applying reports |

Sources: [capability sharing](../src/model_capability.rs), [prepared plans](../src/profiles_plan.rs), [profiles](../src/profiles.rs). Indexed catalogs retain metadata and load individual records when matching or assigning a device. The resident catalog is capped at 4 MiB; catalog metadata, the plan-sharing index allowance, device plan references and distinct active plan allocations share an 8 MiB compact/16 MiB standard budget. Shared plan allocations count once. Reports use the prepared plan without catalog I/O. Optional disk reads/parsing run on a blocking worker, with at most one catalog job awaited by the owning actor; compiled-in profiles need no such job. See [catalog storage](profile-format.md#compiled-catalog-storage) for file and transient construction bounds.

## Persistence and inventory

- A current observation keeps its quality and source as shared constants when they are one of the usual values, its revision as a number and its time as milliseconds, instead of four heap strings; the API, inventory rows and overlay keep the same text.
- After the startup load the SQLite page cache stays at 512 KiB whatever the load; the database file stays in the kernel's reclaimable page cache.
- Observations coalesce by component/property. Current readings checkpoint every 30 seconds or 500 distinct changed properties instead of persisting every incoming sample. A checkpoint writes at most 1,024 bounded CBOR rows into an observation overlay, rather than serializing and rewriting the complete inventory.
- Inventory commits fold those observations and clear the overlay in the same SQLite transaction. Startup restores the overlay and marks recovered readings stale. Critical command admission and management data retain WAL/FULL durability; telemetry savings do not weaken command durability.
- Completed operation bodies remain in SQLite instead of retaining their expanded JSON evidence, results and per-target outcomes in the actor. Running operations retain decoded execution state. Compact metadata (binary request hash, shared principal name, target, status) stays in memory while an operation runs, for 65 seconds after its last change, which covers its admission window and the replay window of its changes, and for a succeeded backup export while its artifact can be downloaded. Every other operation within the one-hour retention keeps a 40-byte entry: a keyed hash of its principal and request ID, its ID, update time and status. Startup validates retained rows one at a time and keeps the finished ones as entries only. See [retained operations](#retained-operations-replay-text-and-shared-descriptions-resource-design) for what is read from SQLite on demand.
- Authorized operation reads load one completed body when requested. History pages read rows in ID order, only the requesting principal's unless an administrator asks, at most 32 records/1 MiB per SQLite worker batch, charge their retained bytes and the sorted ID list to the existing snapshot pool, and preserve the same snapshot/retry/retention contracts. This trades occasional disk reads for lower idle history ownership; it adds no database connection or worker.
- Initial inventory/report loading checkpoints at readiness instead of repeatedly rewriting the inventory during bootstrap. Failed observation writes retain pending data and back off for at least one second.
- Frozen REST inventory pages retain compact encoded JSON. The application serializes typed records directly, and decodes only the page being returned, avoiding an additional expanded JSON tree for the entire inventory. Snapshot count and metadata capacity are acquired before iterating records, and every retained item and vector reservation is charged incrementally. Failure releases the partial snapshot immediately.
- Individual object reads select and authorize the indexed object before materializing its JSON. Conditional reads use strong ETags, with bounded response serialization.
- The emulator transport returns inventory pages that fit the 8 KiB frame limit; workers consume pages incrementally rather than retaining one unbounded transport response.

Sources: [application](../src/app.rs), [observation storage](../src/storage_state.rs), [storage worker](../src/storage.rs), [operation index](../src/operation_log.rs), [authorized history reads](../src/app_operations.rs), [pages](../src/app_pages.rs), [object reads](../src/app_objects.rs), [representations](../src/api_representation.rs).

Crash/restart, failed-transaction rollback, actual filesystem exhaustion, legacy migration and removal-without-resurrection have process coverage. Physical power loss and the reference SD-card write budgets remain unverified.

## Streaming and connector work

| Implemented change | CPU/RAM effect |
| --- | --- |
| Native WebSocket snapshots freeze bounded encoded pages at one actor cursor | Avoids retaining a full expanded inventory tree; outgoing frames reuse encoded pages |
| REST/native WebSocket snapshots and MQTT publications share retained-byte reservations | Bounds combined retained output; reservations follow ownership through pagination, shared payload clones and MQTT retransmission |
| Report changes carry an internal owning-resource hint | Avoids repeated inventory scans during subscriber scope/filter checks; current membership and authorization are still verified |
| Replay uses binary search for the first newer sequence | Skips previously consumed history rather than parsing/traversing the whole retained prefix on every wakeup |
| Replay keeps each change as its encoded wire text, with the kind, a compact target, the owning-resource hint and the operation ID that decide who sees it; the byte budget charges the cost of the change's decoded form (strings, nested values) or its text when larger, plus spare queue storage | Holds no expanded JSON tree per retained change while keeping the history depth the decoded accounting gave; the text is encoded once at emission, its length is the stream budget's size and delivery parses only the changes it sends; oversized/evicted history produces an explicit gap |
| MQTT takes network-scoped snapshots and retains reduced metadata/state projections | Avoids every connector caching and repeatedly walking the entire multi-network application inventory |
| MQTT inventories encode incrementally with shared payload ownership accounting | Avoids a second complete JSON tree and stops queued publications from bypassing the byte budget |
| MQTT management retains bounded typed request context with a shared byte reservation | Avoids retaining arbitrary transaction JSON or complete inbound requests while waiting for operation outcomes; rejects buffer exhaustion before admission |
| MQTT retained-topic cleanup tracks at most eight active removals per network and confirms the echoed ones in one ledger commit | Interleaves acknowledgements, storage retries and commands instead of republishing whole stale-topic sets; retiring 1,000 topics takes 125 commits instead of 1,000; skips unused nonempty discovery/availability input before connector queuing |
| MQTT group projection retains reduced metadata and an incrementally maintained member index | Routes ordinary readings to affected groups, avoids rebuilding every group's membership index on an update, and encodes the complete inventory one group at a time |
| Browser screens load lazily and request management data on demand | Avoids serving and processing unused screens' data |
| Browser uses two replaceable subscriptions, with readings scoped to visible devices | Avoids pushing every device reading to every open page |
| Inventories above 24 devices use a virtual list with bounded browser caches | Limits rendered DOM and browser memory; narrower subscriptions also reduce server encoding and output |

Sources: [stream snapshots](../src/app_stream_snapshot.rs), [stream filtering](../src/stream_filter.rs), [replay](../src/app_replay.rs), [MQTT](../src/mqtt.rs), [MQTT projection](../src/mqtt_model.rs), [publication ownership](../src/mqtt_payload.rs), [browser feed](../ui/src/gateway.ts), [browser inventory](../ui/src/DeviceList.tsx).

Native snapshot pages are at most 240 KiB, with a conservative per-page construction limit. REST pagination, frozen native WebSocket snapshots, MQTT publication ownership and artifact transfer buffers share one lazy reservation pool across networks, 4 MiB per unit up to 16 MiB. Tests using the application actor verify exhaustion caused by shared consumers, partial-failure release, continued authorization, completion of existing pagination and final shared-owner release. A daemon/emulator test with 250 twelve-property devices, reports and a real broker verifies frozen REST consistency, renaming, control and complete MQTT inventory recovery under MQTT 3.1.1 and 5. Replay remains separately bounded to 8,192 records/8 MiB, with 60-second eligibility. MQTT complete inventory packets permit up to 4 MiB; ordinary publications and inbound packets permit 256 KiB. Connector model caches, ordinary HTTP/stream responses, socket buffers and transient encoding allocations still require separate accounting; this pool does not establish the complete global outbound bound or process RAM consumption.

The [MQTT cleanup scheduler](../src/mqtt_cleanup.rs) seeks through the bounded ownership maps in topic order, alternates discovery and availability work, and rotates past a missed echo after five seconds. It adds at most eight flight records and two topic cursors per network, rather than another copy of the pending ledger. Successful broker echoes move to persistence. Echoed removals are confirmed together in one ledger transaction once the eight slots are full and none still awaits its echo, or 100 ms after the first echo, so retiring 1,000 topics takes 125 commits instead of 1,000 (`retired_topics_are_confirmed_eight_per_commit` counts the confirmations); each removal still applies only while its topic is stale in the generation it was planned in. A failed confirmation retries its whole batch after five seconds without publishing another tombstone. The CPU and RAM effect of the batching is unmeasured. Exact availability subscriptions remain within the same eight slots until unsubscribe succeeds. Reconnect restores work from durable ownership; a new plan cancels deletion of topics that become desired again. Failed planning pauses cleanup until reconciliation succeeds.

The [group projection](../src/mqtt_group_projection.rs) caches only fields required for group state, membership and device-scene inventory. A reverse membership index adds memory proportional to the bounded group memberships in exchange for avoiding a scan of all groups for every report. Group changes update only their old/new index entries. Group inventory and device inventory share the same 4 MiB packet ceiling and retained-byte accounting; this permits the complete 256-group, 32-member representation without enlarging command limits. These design choices require the same complete-workload CPU/RAM review as other connector caches; they do not establish measured resource savings.

Cleanup registers a deadline only while work remains. Nonempty availability/discovery publications are discarded before the connector's inbound queue because only tombstone echoes are consumed there. Overload warnings aggregate rejections and emit at most once per five seconds of rejected traffic, without a timer. This removes redundant publications, queue entries and per-packet logging; it is not a measured process CPU/RAM improvement. Representative complete-workload measurements and remaining connector/cache accounting are still required.

## Overload and hostile-input bounds

Artifact transfers reuse the SQLite worker and retained-byte semaphore; they add no idle cleanup loop or dedicated thread. Metadata is stored in bounded rows, and the application actor sees authorization checks rather than file contents. Uploads hash and write incrementally, reserving 256 KiB for transport input plus one 64 KiB file buffer. Downloads read at most 64 KiB per blocking job and attach the reservation to the returned byte owner, so downstream clones cannot release the accounting early. Transfer slots and reservations survive request cancellation while disk I/O still runs. The upload copy into the blocking worker preserves that ownership boundary; it is bounded and does not copy a whole artifact.

Cleanup examines at most 64 compact/256 standard records and removes at most eight per new upload. Startup also clears incomplete records. Expiry is checked on access without a periodic wakeup. File and directory sync before publishing a ready record, and directory sync before releasing a deleted file's reservation, retain crash ordering at the cost of required filesystem work. These are implementation bounds and durability tradeoffs, not measured whole-process RAM/CPU improvements. Full workload measurements must include simultaneous artifacts, control and connectors.

Sources: [artifact streaming](../src/api_artifacts.rs), [owned file I/O](../src/artifacts.rs), [artifact storage](../src/storage_artifacts.rs), [connection deadlines](../src/server.rs).

- The shared application queue permits at most 256 messages and conservatively charges owned allocations against 2 MiB compact/8 MiB standard. Reservations survive cancellation while queued work still owns the memory.
- Each network admits at most **128 radio operations**, across queued, cached and in-flight work, with a 512 KiB command budget. This is a concurrent-operation limit, not a device count. The standard process tests include four networks of 200 devices each.
- Decoded coordinator events have independent network budgets: 64 events/384 KiB, with part reserved for terminal outcomes and connection state. Saturation becomes explicit loss/recovery rather than unbounded buffering.
- Radio scheduling rotates between physical devices, preserving per-device FIFO and ordered network-wide barriers. It avoids speculative parallel actuation to increase a throughput figure.
- HTTP authenticates before collecting a bounded body. HTTP, WebSocket, MQTT and MCP share an allocation-free 32-level JSON nesting check before constructing decoded values. Ordinary parsers still validate syntax and types.
- Credential management reuses the application actor and SQLite worker. Combined credential counts and resource grants are bounded; optional credential UI code is a lazy static bundle with no background server task.
- Queues allocate lazily. Item caps and owned-allocation byte caps complement each other; they do not reserve every configured maximum upfront.

Sources: [application admission](../src/app_admission.rs), [scheduling](../src/app_scheduling.rs), [radio queue](../src/radio_queue.rs), [radio events](../src/radio_events.rs), [JSON preflight](../src/json_input.rs), [MCP framing](../src/mcp_transport.rs).

## Recurring review

Managed catalog installation reuses the configuration executor's one-item queue and the existing SQLite worker. It initializes metadata transport/extraction only for an explicit operation, keeps its source artifact leased through blocking work, and has no idle verifier, resident generation cache or cleanup timer. Installed-generation listing decodes at most three bounded records on demand. The actor receives only bounded installation metadata; package bytes stay in streaming file work. An 8 MiB trust allowance and 160 MiB work reservation are logical disk accounting, not memory allocations. Completed generations replace the work charge only after compressed scratch/cache cleanup. Source paths and verification failures remain outside public diagnostics. These implementation properties need the recurring daemon matrix and managed-operation measurements; they are not a measured CPU/RAM improvement.

Follow the [measurement and review cadence](performance.md#measurement-and-review-cadence): measure RAM and CPU after significant functionality/dependency changes, at least weekly during active development, and before release/acceptance. The standard workloads are 50 and 200 devices on one network and 1,000 devices across four networks. The review covers idle, active and background costs, dominant allocations and execution paths, opportunities for reasonable reductions, and the tradeoffs behind retained costs. Record both measured changes and unmeasured coverage; no fixed RAM/CPU threshold ends this work.

The load harness defaults to 50/200/1,000 devices; the historical 250-device case remains selectable for equivalent-work comparisons. Saved 250-device evidence below retains its original workload and limitations. Changing the standard matrix neither establishes fresh measurements nor changes runtime capacity limits. Feature-specific measurements remain pending wherever the sections below say that whole-process effects have not been measured.

Each new review records the source/build/environment, workload and connector states, durations/repetitions, raw evidence, RAM/CPU/latency observations, allocation/execution findings, candidate improvements, their disposition and outstanding coverage. Keep acceptance pending when required evidence or reasonable unresolved reductions remain.

## Recorded measurements

The diagnostic harness ran Linux debug binaries on the local x86-64 WSL2/Docker host. Each synthetic device has twelve standard observed properties; each emulated network sends 50 reports/second. UI, MQTT and MCP are disabled. Each measurement samples the daemon for 15 seconds after a short warmup and inventory read. CPU is a percentage of one logical core. Emulator process costs are recorded separately in the raw files. The reported RAM is the highest sampled RSS in that window, not a continuously measured lifetime peak.

| Diagnostic snapshot | 250 devices, 1 network: RSS / CPU | 1,000 devices, 4 networks: RSS / CPU |
| --- | --- | --- |
| Earlier baseline (`d04b52b`) | 83.5 MiB / 5.40% | 327.4 MiB / 23.65% |
| Shared capability definitions | 73.2 MiB / 5.20% | 202.2 MiB / 23.38% |
| Observation checkpoints and preceding inventory changes | 48.5 MiB / 3.80% | 108.8 MiB / 9.59% |
| Immediately before prepared-plan sharing | 48.5 MiB / 4.26% | 108.5 MiB / 11.19% |
| Shared prepared plans (`2e8ac70`) | 45.6 MiB / 3.66% | 96.7 MiB / 11.65% |

Raw evidence: baseline, shared definitions, observation checkpoints, before plan sharing, shared plans.

The earlier-to-later sampled RSS difference is approximately 45% at 250 devices and 70% at 1,000 devices. These are descriptive differences between saved diagnostic runs, not controlled release-performance claims. Changes between intermediate snapshots include other work; the files do not attribute every difference to one optimization. Plan sharing lowered sampled RSS in the adjacent runs; CPU at 1,000 devices increased slightly, so those runs do not support a plan-sharing CPU improvement claim. Short CPU samples are sensitive to host contention and checkpoint timing.

The raw files preserve the original limited metadata: they do not include complete host/compiler manifests or five repetitions. The baseline and prepared-plan commit labels come from their recorded development context; intermediate filenames identify diagnostic snapshots rather than complete reproducibility manifests. New acceptance runs must record exact builds and environment alongside results.

## Optimized-build diagnostic

An optimized full-feature build at source `820103d` was exercised with the same simplified twelve-property fixtures on Linux x86-64, kernel `6.6.114.1-microsoft-standard-WSL2`. This host is neither the specified Raspberry Pi reference hardware nor the supported kernel baseline of 6.18. Optional connectors remained disabled.

| Diagnostic workload | Highest sampled RSS | Mean CPU, percent of one core | HTTP command admission p99 |
| --- | --- | --- | --- |
| 250 devices, 1 network, 50 reports/s, 2 commands/s | 24.1 MiB | 1.90% | 10.56 ms |
| 1,000 devices, 4 networks, 200 reports/s, 10 commands/s | 76.0 MiB | 6.40% | 14.48 ms |

These are **ten-second smoke measurements**, with one repetition and two seconds of warmup. Admission latency is not physical execution latency. They demonstrate that the measurement harness operates; they do not establish sustained-load, complete-workload or reference-hardware acceptance. The optimized run is not a controlled before/after comparison against earlier debug builds.

The measurement recorded environment, executable sizes/SHA-256 hashes, per-sample CPU/RSS/write counts and command receipts. The [load harness](../tools/measure_load.py) separates reports-only and reports-plus-command windows, checks sampled durable outcomes and independent emulator actuation counts, and supports repeated longer runs. Remaining acceptance workload differences are explicit in its output.

The current snapshot changes passed 244 non-HA Rust tests, strict Clippy, a core-only build and all 33 browser workflows. This evidence establishes their bounded behavior and regression coverage; the release measurements above precede those changes.

## Sustained optimized-build diagnostic

Source `6a0874d` was measured before the indexed-catalog change on the same x86-64 WSL2 host. Each case used 30 seconds of warmup, a 60-second reports-only window and ten minutes of reports plus commands. Optional consumers were disabled, with twelve standard properties on each emulated device.

| Workload | Median / highest sampled RSS | Mean CPU, percent of one core | Command admission p99 | RSS growth during ten-minute command window |
| --- | --- | --- | --- | --- |
| 250 devices, 1 network, 50 reports/s, 2 commands/s | 24.09 / 26.56 MiB | 1.81% | 16.05 ms | 2.66 MiB |
| 1,000 devices, 4 networks, 200 reports/s, 10 commands/s | 74.53 / 89.16 MiB | 7.52% | 16.39 ms | 14.78 MiB |

The harness checked sampled durable outcomes and independent emulator actuation counts: 1,200 and 6,000 respectively. RSS continued growing during command retention, so these results do not establish steady memory use over the one-hour retention window. At that measured build, the actor kept decoded retained operation records in memory. The current implementation keeps completed bodies in SQLite and retains compact metadata, and the repeated build-level measurement below records its combined effect with catalog changes; the earlier run does not attribute every allocated byte to history. Critical command writes are separate from telemetry-write budgets.

The raw evidence records binary hashes, host, readiness, CPU/RSS/file-descriptor/thread samples, storage writes and latency samples. This is one synthetic repetition, without the complete device/event mix, all connectors, reference hardware, kernel 6.18, five repetitions or a 72-hour soak. It is not a controlled performance comparison with another build or gateway.

## Repeated ten-minute release diagnostic

Source `7bea604` was measured with the same synthetic configuration as `6a0874d`: one repetition per workload, 30 seconds warmup, 60 seconds reports-only and 600 seconds reports plus commands. Both use the local x86-64 WSL2/Docker host and Linux 6.6.114.1. UI, MQTT and MCP remain disabled. The newer build includes lazy indexed catalogs and compact retained-operation metadata; this is a build-level comparison, not an experiment isolating either change.

Each paired value below is earlier / newer. RAM and CPU values are observations, not acceptance thresholds.

| Devices / networks | Highest sampled RSS | RSS growth during command window | Mean CPU, one core | Command admission p99 |
| --- | --- | --- | --- | --- |
| 250 / 1 | 26.56 / 24.61 MiB | 2.66 / 0.21 MiB | 1.81% / 1.74% | 16.05 / 15.39 ms |
| 1,000 / 4 | 89.16 / 73.96 MiB | 14.78 / 0.21 MiB | 7.52% / 6.81% | 16.39 / 16.20 ms |

Both runs independently checked 1,200 and 6,000 emulator actuations and sampled durable operation outcomes. The lower sampled peaks and growth in the newer run support retaining the allocation changes for this workload; they do not establish a leak-free one-hour retention plateau, complete-product memory acceptance, physical radio performance or superiority to another gateway. CPU and latency differences from single runs remain sensitive to host scheduling. Further reasonable reductions remain part of acceptance at any measured footprint.

The new raw result includes build hashes and samples; the earlier raw result remains unchanged. This measurement predates the shared MQTT/API snapshot pool and cannot quantify that connector change.

## Standard-matrix harness diagnostic

The revised harness ran the committed `43d91ec` source with 50, 200 and 1,000 devices, three sequential repetitions per case. Each repetition used five seconds of warmup, ten seconds of reports only and ten seconds of reports plus commands. The rates match the standard matrix; fixtures have twelve standard properties per device, with optional consumers disabled. The build uses Rust 1.90, GNU/Linux x86-64 and the release profile, with UI, MQTT, MCP and all four native radio features compiled in. The host is a desktop PC exposed through four WSL2 logical CPUs, Linux 6.6.114.1, without frequency pinning or host isolation. Compilation finished before measurement; unrelated Docker services remained running.

| Devices / networks | Median RSS / highest sampled RSS | Median mean CPU, one core | Verified emulator actuations across repetitions |
| --- | --- | --- | --- |
| 50 / 1 | 19.57 / 19.65 MiB | 0.60% | 30 |
| 200 / 1 | 24.37 / 24.43 MiB | 1.60% | 60 |
| 1,000 / 4 | 75.41 / 75.70 MiB | 6.50% | 300 |

RSS medians are the median of each command window's sampled median; the peak is the highest sample across its three command windows. CPU is the median of the three command-window means. These short windows verify the new matrix and save diagnostic samples; they cannot establish a retention plateau, transient peaks, full resource efficiency or an improvement over earlier builds. The harness checked sampled durable outcomes and independent emulator actuation counts. Its report rates are configured inputs, not independently verified delivery throughput.

The raw results and build/harness manifest retain exact provenance and limitations. Longer idle/normal/burst/soak measurements, allocation and execution profiles, wakeups, active-connector/background-operation costs and the reference hardware remain pending. This run provides no allocation or execution-path attribution; investigate those costs before making an optimization claim or treating the resource review as complete. Historical 250-device results retain their own workload and cannot be relabeled as 200-device evidence.

## Web UI sign-in resource design

Browser sign-in adds no task, timer or dependency. Idle state is one persisted password record (about 200 bytes in the inventory) and, until a password exists, one 32-byte setup-code hash in the actor. PBKDF2 runs on `sha2`'s block-compression function with fixed stack buffers and no allocation. At most one derivation runs, on the blocking pool, and other attempts wait up to 10 seconds before a `429`. CPU cost is 1.2 million SHA-256 compressions per sign-in, setup or change. Measured: 18.9 seconds of wall time for the two daemon sign-in tests in an unoptimized build with the `sha2` crate optimized, while other jobs shared four CPUs. Release-build derivation time and the RSS effect on the 50-, 200- and 1,000-device matrix were not measured; the change adds no per-device or per-session state beyond the existing session entries. Pending: the next scheduled matrix run.

## Configuration history

Configuration history retains only two documents of at most 64 KiB each on disk. The application actor adds one revision integer and no history cache, task or timer. Previous settings are read and decoded on demand by the existing SQLite worker; startup loads bounded records and discards their temporary representations after validation. An unchanged configuration does not rewrite its history rows. These are allocation and work bounds, not a measured process RAM/CPU improvement.

## Startup and connector preparation

Enabled MQTT reads its password and prepares its TLS configuration once per connector activation. Network connections share the same immutable Rustls configuration instead of independently loading and parsing the same CA and client identity; wire queues, client IDs and protocol state remain separate. Prepared inputs are dropped after connection construction. Disabled MQTT/UI components resolve no file references and create no connector tasks. Task ownership survives cancellation before the owner first runs, preventing detached reconnect workers from consuming resources after cancellation.

API TLS and local listeners are prepared before core activation, and credential/catalog input errors are rejected before storage loading. Regular-file and byte checks reject oversized inputs and Unix FIFOs without waiting for another process. These changes avoid duplicate preparation and failed-startup work; they do not establish a measured whole-process CPU/RAM improvement.

Enabled UI preparation reads a manifest of at most 64 KiB, validates at most 256 files and hashes their bounded contents with one reusable 16 KiB buffer. Digests, parsed metadata and buffers are discarded after verification; only public filenames remain for serving. Disabled UI skips all of this work. Browser requests stream precompressed files without runtime compression, and hash-named assets use immutable caching while the entry requires revalidation. There is no asset-content cache, periodic verifier or background watcher. These operating bounds and code paths do not substitute for measured complete-workload CPU/RAM acceptance.

## Build memory

Development builds run in a 3.83 GiB Docker VM, so the compiler's memory decides how many builds can run at once. Measurements on 2026-10-05 (Rust 1.90, one Cargo job, `CARGO_INCREMENTAL=0`, non-HA feature set with ZigbeeHostStack) sample each rustc process's peak resident set (`VmHWM`) every 0.25 s; a shorter final peak can be missed. Elapsed times are wall time for the whole Cargo command.

| Tree | Command | Largest rustc peak | Container peak | Elapsed |
| --- | --- | --- | --- | --- |
| Tables inside the daemon crate (a26fed8) | `build --bins` | zeesm 2,350 MiB | 2,403 MiB | 110 s |
| Tables inside the daemon crate, incremental | `test` at a 2,560 MiB cap | killed | at the cap | — |
| Tables in `zeesm-tables` | `build --bins` | zeesm 2,109 MiB; zeesm-tables 209 MiB; largest test binary 496 MiB | 2,142 MiB | 117 s |
| Tables in `zeesm-tables`, no debuginfo | `build --lib` | zeesm 1,984 MiB | 2,031 MiB | 71 s |
| Same, 16 or 1,024 codegen units | `build --lib` | zeesm 2,099 / 2,093 MiB | 2,476 / 2,290 MiB | 240 / 260 s (dependencies rebuilt) |
| Main df5f891 (after nine feature merges) | `build --lib` | zeesm 2,292 MiB | 2,351 MiB | 86 s |
| Main 552c5a6 (df5f891 plus the Aqara importer merge) | `build --lib` | zeesm 2,356 MiB; zeesm-tables 226 MiB | 2,352 MiB | 83 s |
| Main dbf42e3 (after the reconnection and Zigbee version merges), default dev profile: incremental with debuginfo, no previous incremental state | `build --lib` | zeesm 2,335 MiB; zeesm-tables 242 MiB | 2,449 MiB | 97 s |
| Same tree, `ZEESM_LOWMEM=1` (non-incremental, no debuginfo) | `build --lib` | zeesm 2,188 MiB | 2,188 MiB | 69 s |
| Same tree plus one edited file, incremental state from the cold build kept, every source touched | `build --lib` | zeesm 1,703 MiB | 1,882 MiB | 28 s |
| Main 0616d08a plus the seeding change, `ZEESM_LOWMEM=1` with incremental state, new target seeded from Main's dependencies, no previous incremental state | `clippy --lib` / `build --lib` | zeesm 1,718 / 2,528 MiB | at the 3,072 MiB cap (page cache from the seed copy) | 62.5 / 133.7 s (zeesm 53.5 / 122.9 s) |
| Same target plus one edited file, incremental, every source touched | `clippy --lib` / `build --lib` | zeesm 1,225 / 1,675 MiB | 1,454 / 2,396 MiB | 26.3 / 28.5 s (zeesm 24.9 / 27.7 s) |
| Same target plus another edited file, without incremental state (`CARGO_INCREMENTAL=0`) | `clippy --lib` / `build --lib` | zeesm 1,684 / 2,466 MiB | 2,550 MiB / at the 3,072 MiB cap (page cache) | 47.7 / 92.9 s (zeesm 40.5 / 84.6 s) |
| Branch edd676f (main caae898 plus saved networks), release profile with four codegen units, dependencies already built | `build --release --bins` | not sampled; killed at a 2,560 MiB cap | 2,854 MiB at a 3,584 MiB cap (cgroup `memory.peak`, includes page cache) | 879 s |
| Windows branch (`4dd4459` plus the Windows changes), `x86_64-pc-windows-gnu` with cargo-zigbuild, debug without incremental state or debuginfo, dependencies included | `zigbuild --bin zeesm --bin zeesm-emulator --bin zeesm-ezsp-emulator` | not sampled | not sampled; completed at a 2,560 MiB cap | 278 s |
| Same tree, Windows target, shipped release profile (one codegen unit), dependencies included | `zigbuild --release --bin zeesm` | not sampled | killed at a 3,584 MiB cap (`memory.peak` at the cap) | 536 s until killed |
| Same tree, Windows target, release with four codegen units, dependencies rebuilt for the unit count | `zigbuild --release --bin zeesm` | not sampled | 3,516 MiB at a 3,584 MiB cap (`memory.peak`, includes page cache) | 927 s |
| Main `4dd4459`, x86-64 static musl, release with four codegen units, dependencies included | `zigbuild --release --bin zeesm` (`full`) | not sampled | 3,289 MiB at a 3,584 MiB cap (`memory.peak`, includes page cache) | 1,103 s |
| The Windows branch head in the same target directory, only zeesm rebuilt | same | not sampled | 2,670 MiB at a 3,584 MiB cap | 669 s |

The full browser suite ran in a separate 1 GiB container during the split measurements. Moving the 2.3 MB of generated tables removed about 240 MiB from the daemon crate's peak; most of the remaining peak is the daemon's own code. Codegen units do not reduce it. One build fits a 2,560 MiB container; two do not fit the VM, and the low-memory profile without incremental state then peaked near 1.95 GiB per build. Splitting the daemon code itself into crates is the remaining lever. Between 52d9e19 and df5f891 the daemon crate's peak grew by 183 MiB with the merged features, and the Aqara importer merge (more generated attribute tables and vendor handling) added 64 MiB, leaving about 200 MiB of headroom in a 2,560 MiB container.

The dbf42e3 rows (2026-10-06, Rust 1.90, one job, 3,000 MiB container, nothing else running in the VM) separate the profiles. A first incremental build with debuginfo leaves only about 110 MiB below a 2,560 MiB cap at container level, so a branch's first build in a fresh target, or one that adds code, is killed there; the low-memory profile leaves about 370 MiB. An incremental rebuild with existing state peaks far lower, because unchanged code reuses its saved results. A run that needs debuginfo needs about 2,600 MiB or more and runs alone. An optimized release build with four codegen units needs a 3,584 MiB container: at edd676f its container peak was 2,854 MiB including page cache (the rustc peak itself was not sampled). The low-memory peak was 1,984 MiB at 52d9e19, so merged features have added about 200 MiB to it; splitting the daemon code into crates remains the lever.

The 0616d08a rows (2026-10-07, Rust 1.90, one job, 3,072 MiB container, non-HA set with ZigbeeHostStack, one 2,560 MiB check of another branch running beside it) measure the current branch profile, in which `ZEESM_LOWMEM=1` drops debuginfo and keeps incremental state. Times in parentheses are the zeesm crate alone from `cargo --timings`. After one edited file, the incremental rebuild takes 28.5 s instead of 92.9 s for `build --lib` and 26.3 s instead of 47.7 s for `clippy --lib`, and the build's compiler peak falls from 2,466 to 1,675 MiB. Without incremental state the build peak at this tree is under 100 MiB below a 2,560 MiB cap, so the earlier non-incremental branch profile had run out of headroom. The first build in a new target has no saved results and peaks at 2,528 MiB, so it runs with `ZEESM_MEMORY=2816m`; a rebuild after a merge that changes much of the crate approaches that peak. The incremental state of the two commands took 870 MiB of disk. The target was seeded from Main's target (`tools/seed_target.py`), and only the workspace crates and one vendored crate were compiled. That seed walked from every workspace build within three days and copied 3,123 dependency units (6,492 MiB) in 248.8 s. From Main's latest day of builds, the window now used, the same seed selects 1,035 units with 1,327 MiB of compiled files; its copy time is not measured.

### Build parallelism

`build-jobs-0e2b4d72` (2026-10-20, with Cargo's timing reports beside it) measures the Cargo job count on the 24-core development host: Rust 1.90, `cargo build --locked --bins --timings` of the non-HA set with ZigbeeHostStack, default dev profile (incremental, debuginfo), one 32 GiB container per build in the 40 GB Docker VM that has all 24 cores. Every case removed its target, built from scratch without seeding and rebuilt after a one-string edit in `src/app_group_rename.rs`, a new string each time. Cores busy are the container's cgroup CPU time divided by the elapsed build time, sampled every 0.5 s; the container peak is cgroup `memory.peak` and includes page cache. **Two** scratch builds and **four** edit rebuilds per job count, one case at a time after a 5.5 s page-cache warmup; each case (setup, scratch build, edit rebuild, checks) took 98.1 to 111.1 s on a monotonic clock, all cases and repetitions 724.6 s. The first 24-job scratch build overlapped a 22 s build from another session; its repeat ran alone and took the same time.

| Jobs | Scratch build | Dependencies done | zeesm library | Average cores busy | CPU time | Container peak | Edit rebuild, median of four |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 8 | 82.0 / 87.4 s | 19.4 / 19.9 s | 56.4 / 61.7 s | 3.1 / 3.0 | 251 / 264 s | 5,683 / 5,634 MiB | 17.2 s |
| 16 | 78.7 / 80.0 s | 15.2 / 15.3 s | 55.5 / 58.8 s | 3.9 / 3.8 | 308 / 307 s | 5,583 / 5,629 MiB | 17.1 s |
| 24 | 78.4 / 78.2 s | 13.7 / 13.0 s | 59.0 / 59.4 s | 3.9 / 3.9 | 307 / 304 s | 5,628 / 5,624 MiB | 17.2 s |

More jobs only shorten the dependency phase, by about 6 s from 8 to 24 jobs. The zeesm library then compiles alone for 55 to 62 s, 45 to 50 s of it before its metadata is written, on one core: the median sample has one core busy at every job count, and 16 or more cores were busy for 2 to 9 % of a build. The edit rebuild compiles the library and relinks seven binaries, at most seven units at once, so its time does not depend on the job count. Memory does not grow with jobs: the peak comes from the zeesm library, not from the parallel dependency crates. Sixteen and 24 jobs spend about 20 % more CPU time than eight for the shorter dependency phase.

### Build target in memory

`build-target-tmpfs-f6f87cc3` (2026-10-20) compares a target directory on a tmpfs inside the build container with one on the ext4 `zeesm-target` volume: the same build, eight jobs, 32 GiB container, scratch build and one-string edit rebuilds as above, but every rebuild in the container that built the target, since a tmpfs ends with its container. The cgroup's `io.pressure` counts the time its tasks waited for I/O. **Two** tmpfs scratch builds, **one** volume scratch build and **four** edit rebuilds per target; five cases took 391.5 s on a monotonic clock including a 6.6 s page-cache warmup (round 1: 97.7 and 99.8 s; round 2: 135.3 s for tmpfs with a scratch build and three rebuilds, 52.1 s for three volume rebuilds). Round 1 overlapped builds of another session, during which these builds waited 0.08 to 0.09 s for CPU; round 2 ran alone.

| Target | Scratch build | Edit rebuilds | Median | Kernel CPU per rebuild (round 2) | User CPU per rebuild (round 2) | I/O wait per build |
| --- | --- | --- | --- | --- | --- | --- |
| tmpfs | 82.8 / 82.5 s | 13.2, 16.3, 15.5, 19.0 s | 15.9 s | 6.9 to 7.4 s | 17.9 to 18.5 s | at most 0.01 s |
| Volume | 81.5 s | 16.8, 17.3, 16.0, 17.0 s | 16.9 s | 7.9 to 8.9 s | 18.5 to 19.4 s | at most 0.01 s |

No build waits for the disk, so a target in memory leaves scratch builds unchanged. The volume costs about 1 to 1.5 s more kernel CPU per edit rebuild, spread over several cores; the 1 s difference of the medians is smaller than the 13.2 to 19.0 s spread of the tmpfs rebuilds themselves. A tmpfs target holds its 3.3 GiB (one scratch build of the binaries) in memory that cannot be reclaimed while it exists, and loses it with the container or VM.

## Acceptance still required

RAM and CPU acceptance require the least reasonably achievable use for the complete workload, supported by representative measurements, dominant-allocation and execution-profile reviews, and justified tradeoffs. There is no fixed RSS, CPU-utilization or wakeup pass/fail number, and reaching any measured footprint or utilization does not end worthwhile optimization. The diagnostic values above remain measurements with their stated limitations. The complete device/manufacturer mix, events, command rates, five repetitions, normal/burst loads, all non-HA connectors, reference Raspberry Pi hardware and 72-hour soak remain outstanding. Continuing unexplained memory or CPU growth, busy loops, wakeup storms and reasonable unaddressed reductions prevent the relevant resource acceptance. Queue, cache, concurrency and scheduling limits remain operational safeguards. Lower resource use must preserve useful throughput and latency behavior as well as correctness, reliability and required security.

No equivalent-work Z2M/ZHA performance comparison has been established. Source architecture, Rust, test counts and a smaller binary are not substitutes for that comparison. Every further optimization must preserve authorization, operation evidence, durability and explicit overload behavior and run the relevant process/browser end-to-end checks.

## Optional MCP HTTP ownership

Disabled HTTP MCP constructs no routes, HTTP client, verifier cache, tool router or background task. Enabled requests invoke the existing application directly. Stateless SDK operation avoids a persistent session map and keepalive timers; requests share one immutable tool router. Signing keys are fetched on demand, with one bounded refresh and at most two signature-verification jobs on the existing blocking executor. The cache retains public verification keys, not tokens, claims, decoded JWKS metadata or HTTP bodies. No polling task refreshes it while idle.

HTTP requests share API admission and outbound byte accounting. A temporary 1 MiB reservation bounds concurrent processing; retained response bytes keep their reservation through transport clones until released. Tool results use a counting serializer for the encoded-size check, avoiding an additional temporary JSON buffer. The optional JWT dependency includes additional cryptographic implementations for common issuers. These ownership choices have process-test evidence; incremental and complete-workload CPU/RAM measurements and dependency-footprint review remain required.

MCP response owners arm an existing connection deadline while their bytes remain retained. A five-second socket write-stall deadline also applies below HTTP/TLS buffers; it creates a timer only when a write blocks and drops it when writing resumes. The connection wrapper forwards vectored writes to capable sockets, avoiding forced flattening of separate buffers. These are bounded ownership and copy-avoidance choices, not measured CPU/RAM improvements. Process E2E verifies a client that stops reading large MCP inventory replies is disconnected over plain HTTP and verified TLS, body reservations recover after disconnect/timeout, and ordinary device control survives saturation. Signing-key timeout backoff begins after the failure, preventing repeated slow retrievals without a cooling interval. The shared rate table reclaims fully refilled idle buckets only when full, with no idle sweep or timer; a 64-subject replacement test verifies recovery without restarting the core.

## Configuration application ownership

Configuration application admits one work item and retains one durable intent on the existing SQLite worker. Preparation runs only on request; there is no file watcher, polling task or configuration history cache. The request and normalized document each remain bounded to 64 KiB. Live route replacement shares API session, connection-admission and rate-limit state and selects the active router for each request. Disabled UI keeps no package state; disabled MQTT owns no connector tasks. Runtime changes replace the old runtime instead of retaining an additional idle executor. The single configuration worker waits at most five seconds for each internal queue/capacity reservation; it cannot accumulate an unbounded waiter pool. Public requests retain immediate overload responses. Consumed request reservations are released before replying so sequential internal commands cannot spuriously overlap their charges.

The browser tracks only the current configuration operation while its screen is open, with a bounded polling period and cancellation on navigation. Shared unresolved command envelopes permit at most eight entries and 1 MiB of conservatively accounted string storage so a full configuration document can use the same retry contract. These are ownership and work bounds, not measured RAM or CPU improvements.


Configuration capacity review runs only on request through the existing SQLite worker. SQL aggregates inspect retained count/byte usage without loading operation, observation or artifact bodies. The current inventory is cloned for worker ownership, then serialized into a byte counter that stops at the selected limit; no additional encoded inventory buffer is retained. Loaded plans reuse shared-allocation accounting. The worker retains one activation boolean to reject new artifact reservations while an intent is committed. No checker thread, periodic scan, new database connection or resident capacity cache is introduced. These are implementation properties, not measured CPU/RAM improvements.

Changed catalog generations prepare at most one candidate set of plans on demand. Preparation copies one device interview at a time, resolves it on a blocking worker and shares identical plan allocations. Candidate catalog/plan ownership fits the selected 8/16 MiB limit; fingerprints and temporary indexing add at most 256 KiB at 1,000 devices. The active generation stays usable during preparation. Device-input fingerprints stream into SHA-256 without retaining an encoded copy. Indexed catalog identity reuses the verified header digest, whose index commits to all record hashes, without another whole-file hashing pass. The candidate set is released after activation or failure; there is no idle catalog watcher. Restart recovery repeats preparation to verify the exact committed generation and persisted device inputs before mutation. These bounds and the responsiveness fixture establish ownership and correctness, not a measured whole-process CPU/RAM improvement.

## Catalog package ownership

A package is read once: it is hashed while it is unpacked into the private directory it stays in, so there is no second copy, no scratch directory to move and no second pass over its bytes. The directory is removed when the length or SHA-512 does not match, and an installation keeps its artifact lease and lock until the generation is recorded or removed. Each manifest has at most 255 content files and at most four path segments, and the required file/directory syncs trade additional I/O for the generation's crash ordering.

The package list is read only on request, and `serve` constructs no HTTP client, decoder, task or polling timer for it. The list is at most 256 KiB. The decoder has an 8 MiB window limit, regular files stream through one 16 KiB buffer, and catalog validation keeps the bounded index rather than the entire decoded catalog.

`tools/measure_catalog.py` measures fresh `catalog-verify` processes for bundled profiles, 1,000 synthetic profiles and an archive exceeding the decompression limit. Its native `wait4` helper avoids an observed measurement artifact: launching directly from Python attributed roughly 19 MiB of inherited peak RSS even to `/bin/echo`; the native parent reduced that control measurement to 1.25 MiB. The helper adds no production dependency. Context-switch counts are recorded separately and must not be labeled as wakeups or execution profiles.

The measurements of managed installation and selection below were taken at sources that checked packages through signed metadata and a second copy of the package. The current sources have not been measured.

## Managed catalog installation resource review

Committed production source `f537ac9` adds daemon-managed signed catalog installation and shared disk accounting. The build manifest records source, Rust 1.90 release settings/features, executable and harness hashes, and CPU/memory/kernel exposure. The full-feature optimized daemon is 25,958,808 bytes, 296,608 bytes larger than `f99ab21`. No production source changed during build or measurement. The host remains the unisolated desktop PC exposed through four WSL2 CPUs, Linux 6.6.114.1, with unrelated Docker services running. Compilation and other test jobs finished before sampling.

The 50/200/1,000-device matrix ran three sequential repetitions per case, with five-second warmup, ten-second reports-only and ten-second reports-plus-command windows. Fixtures have twelve standard properties, the established report/command rates and disabled optional consumers. Median RAM is the median of the three window medians; CPU is the median of their means; peak RAM is the highest command-window sample. All 390 expected emulator actuations were independently checked.

| Devices / networks | Median RSS / highest sampled RSS | Median mean CPU, one core |
| --- | --- | --- |
| 50 / 1 | 20.84 / 20.88 MiB | 0.60% |
| 200 / 1 | 25.51 / 25.57 MiB | 1.50% |
| 1,000 / 4 | 75.96 / 77.18 MiB | 6.10% |

Reports-only median RSS/CPU was 20.42 MiB/0.20%, 25.10 MiB/0.80% and 75.60 MiB/3.30%, respectively. Relative to the preceding short `f99ab21` matrix, median RSS changed by about +0.20/+0.08/−0.18 MiB and CPU by 0.00/−0.10/−0.50 percentage points. Runs were not interleaved or host-isolated, and one 1,000-device run reached 77.18 MiB. These are observations, not causal savings, equivalence or regression conclusions. The earlier CPU/latency attribution question remains open.

The new managed-installation diagnostic measures a fresh daemon with 200 reporting devices on one network, 40 configured reports/s, an enabled repository and no optional consumers. Each of three repetitions per input uses five seconds warmup and a five-second reports-only baseline. It then samples daemon RSS every 10 ms across artifact upload, installation, one concurrent switch command and API completion polling. CPU time comes from process accounting with finite tick resolution (10 ms here). File contents and one emulator actuation per run are checked outside that window, followed by a one-second settling delay and five-second reports-only follow-up. Driver/HTTP fixture/emulator memory and CPU are excluded; this is neither verifier-only CPU attribution nor a complete host footprint.

| Installation input | Highest sampled daemon RSS during operation | Daemon CPU time during window | API-observed window | Follow-up median daemon RSS |
| --- | --- | --- | --- | --- |
| Bundled profiles | 29.42–29.57 MiB | 30.00–30.00 ms | 150.44–369.31 ms | 29.45–29.59 MiB |
| 1,000 synthetic profiles | 30.27–30.70 MiB | 40.00–50.00 ms | 148.15–252.90 ms | 30.27–30.71 MiB |
| Authenticated archive over decompression limit (rejected) | 37.66–38.06 MiB | 80.00–100.00 ms | 250.91–266.74 ms | 29.46–29.89 MiB |

Baseline median RSS ranged from 25.17 to 25.44 MiB. The short follow-up remained above that baseline: file-backed RSS increased by 3.70–4.18 MiB, while anonymous RSS increased by about 0.31–0.32 MiB for bundled profiles/rejected decompression and 1.24 MiB for the 1,000-profile catalog. These counters classify resident pages, not individual live allocations or library ownership. Follow-up report CPU ranged from 0.60% to 1.00% of one core. Baseline samples had three/four threads and follow-up samples four; temporary blocking-worker lifetime and allocator retention therefore remain relevant to a longer review. Five seconds cannot establish a retained-memory plateau or leak freedom.

The retained design streams through one bounded extraction buffer and one decoded profile record, keeps compressed verification bytes private until extraction finishes, releases scratch before reducing its disk charge, and sends only a small public summary into the operation receipt. The database keeps full bounded manifests on disk and reads installed records on demand. These choices preserve authenticity, crash ordering and bounded memory. Whole-package caching, background verification and idle cleanup were not introduced. Potential further reductions include temporary metadata/index allocation reuse and reducing verified-copy work where immutability can be proved; allocation/execution profiles must establish their costs and safe benefits. Do not force allocator trimming or introduce another helper process merely to lower RSS without measuring the CPU/latency/combined-memory tradeoff.

The first managed probe failed before sampling because its harness assumed one inventory page. The corrected harness follows the cursor, checks all 200 twelve-property devices and completed all nine cases; the earlier completed daemon matrix was retained. The manifest records this harness correction and exact hashes. Full connector workloads, HTTPS installation, maximum-size catalogs, repeated-generation/activation/rollback behavior, longer worker/allocator follow-up, reference hardware and the full resource/power-loss acceptance remain unverified. No fixed RAM/CPU threshold waives those obligations.

### One-minute background follow-up

The background diagnostic repeats the same three installation inputs three times on the retained `f537ac9` binaries with a 60-second reports-only follow-up. The job context records the detached container, copied binary/fixture/harness hashes and concurrent development activity. Source inspection/editing continued during measurement; the later Rust build began after the measurement container had exited. The host remained unisolated with unrelated Docker services. This run is classified as a concurrent-development diagnostic, not comparative CPU/latency acceptance. All nine installations/rejections and independent control actuations passed.

| Installation input | Median RSS in final ten seconds, range across runs | Anonymous RSS above baseline | File-backed RSS above baseline | Mean CPU during 60-second follow-up, one core |
| --- | --- | --- | --- | --- |
| Bundled profiles | 29.16–29.80 MiB | 0.27–0.28 MiB | 3.64–4.16 MiB | 0.88–0.93% |
| 1,000 synthetic profiles | 30.30–30.55 MiB | 1.18–1.20 MiB | 3.66–3.99 MiB | 0.87–0.93% |
| Over-limit decompression rejected | 29.16–29.28 MiB | 0.26–0.27 MiB | 3.64–3.71 MiB | 0.88–0.95% |

Every run dropped from four threads to three about nine seconds into the follow-up. Sampled RSS fell only 4–24 KiB across the minute and was flat in its final ten seconds. The worker's retirement therefore does not explain most of the retained resident memory. These process counters still cannot distinguish live allocations from allocator retention or assign file-backed pages to a particular library. Allocation/execution profiling, repeated installations and long retention/soak workloads remain required; a flat minute does not prove long-term stability or eliminate reasonable optimization opportunities. This evidence predates the fresh-authorization expiry changes.

## Fresh-authority background diagnostic

Committed source `492b1cb585a2f6bf3be24fe819d0db0a9130dff3` was archived and built privately; development could not replace the source, harness or measured binaries. The optimized Rust 1.90 full non-HA daemon is 25,970,296 bytes. The build and execution record retains hashes, host details and actual overlap with catalog E2E/unit/Clippy compilation. The job exited successfully on 2026-10-03 at 10:02:13 UTC. These are concurrent-development diagnostics on the unisolated x86 WSL2 host, not comparative or acceptance measurements.

The three-repetition matrix uses five-second warmup, ten-second report-only and ten-second report-plus-command windows; all 390 independent actuations passed. Consumers remain disabled and devices expose twelve standard properties.

| Devices / networks | Median RSS | Peak sampled RSS | Median CPU, one core |
| --- | ---: | ---: | ---: |
| 50 / 1 | 20.79 MiB | 20.83 MiB | 0.60% |
| 200 / 1 | 25.62 MiB | 25.66 MiB | 1.60% |
| 1,000 / 4 | 76.79 MiB | 77.36 MiB | 5.70% |

The nine managed-installation probes each run 200 devices at 40 configured reports/s, with five-second warmup/baseline and sixty-second follow-up. All nine independent concurrent control actuations passed. Upload/install/control window peaks were 29.37–29.71 MiB for builtins, 30.47–30.64 MiB for 1,000 profiles and 37.55–37.76 MiB for rejected excessive decompression. Corresponding process CPU increments were 20–30, 40–50 and 80–90 ms; these include polling/upload/control and have finite accounting resolution.

One 1,000-profile follow-up ended at 16.07 MiB while compilation overlapped: file-backed RSS fell from 18,894,848 to 3,665,920 bytes, while anonymous RSS fell only 40,960 bytes. This is not evidence of a heap optimization. The other two ended at 30.45–30.52 MiB. No allocation attribution or host memory-pressure counters establish the cause. Preserve the outlier, classify the run as contended and use uncontended profiling/comparisons before changing design or claiming a resource improvement. The fresh-authority diagnostic review is complete; complete workloads, attribution, repeated-generation retention and soak remain pending.

Retained-member validation subsequently adds no default task, timer, dependency or catalog-content cache. It streams members with one 16 KiB buffer and retains only the bounded provenance document, manifest-derived path index and lazy catalog index. Execution/resource measurements of actual activation remain pending until that path is implemented.

## Managed catalog selection resource review

Implemented allocation controls: one on-demand management job prepares the candidate; device interviews are loaded one at a time; immutable profile/decoding allocations are shared. Selection metadata is bounded to 1 MiB, and rollback stores only component UUIDs that differ from their deterministic key-derived defaults. Metadata accounting includes the actual owned assignment/identity maps plus fixed manifest/lock overhead. Active/prior disk generations are protected within a three-generation limit; collection is demand-driven and retains charges through interrupted removal. A retired plan generation exists only while previously admitted commands need it and is released on terminal outcomes. No new idle timer, watcher, verifier task or UI polling loop is added.

The optimized background review completed on the fixed source snapshot `570dcbebece2` (base commit `702dc52`, with the catalog-selection changes). The retained binary SHA-256 identifies the measured implementation; this is not a claim that the working tree was committed. The subsequent browser-only status-recovery change and the in-progress device-event implementation are outside this snapshot. `tools/measure_catalog_selection.py` measures separate activation/control, rollback/control and reporting follow-up windows at 50, 200 and 1,000 twelve-property devices, with independent emulator actuation counts and stable-identity checks. It uses a builtins-equivalent signed catalog and synthetic delayed replies; changed manufacturer rules, full connectors, allocation attribution and long-term soak remain separate obligations. The batch shares one optimized build with the normal-load matrix. Operational bounds and implementation inspection are not measured RAM/CPU improvements.

Three sequential repetitions per case used core/API operation with optional consumers disabled. Normal-load windows contained twelve properties per device, configured report rates of 10/40/200 per second, and 1/2/10 commands per second. The 1,000-device case used four independent 250-device networks. Five-second warmup and ten-second reporting/command windows are short diagnostics. The driver verified 390 emulator actuations.

| Devices | Median daemon RSS during reports and commands | Median CPU, one core | Highest sampled RSS in that phase |
| --- | ---: | ---: | ---: |
| 50 | 21.14 MiB | 0.60% | 21.27 MiB |
| 200 | 26.07 MiB | 1.60% | 26.13 MiB |
| 1,000 | 76.88 MiB | 6.10% | 77.39 MiB |

Nine separate signed-selection probes performed installation, activation and confirmed rollback while reports continued. A two-second synthetic command delay kept previously admitted control work pending at every selection commit; all eighteen commands succeeded, with independent emulator actuation counts. Catalog/configuration revisions, stable device/component identities, active files and retained member hashes were verified. Both selection windows include control and API polling; they do not isolate catalog CPU.

| Devices | Median pre-install RSS | Median post-install RSS | Highest activation/control RSS | Highest rollback/control RSS | Median RSS in 15-second post-rollback window |
| --- | ---: | ---: | ---: | ---: | ---: |
| 50 | 20.40 MiB | 24.86 MiB | 25.97 MiB | 26.73 MiB | 26.83 MiB |
| 200 | 25.74 MiB | 30.07 MiB | 33.96 MiB | 35.21 MiB | 34.79 MiB |
| 1,000 | 76.37 MiB | 80.53 MiB | 89.52 MiB | 102.11 MiB | 97.69 MiB |

Activation/control consumed 50–60 / 120–140 / 530–550 ms of process CPU at the three sizes; rollback/control consumed 40 / 110–140 / 490–510 ms. These are short tick-resolution process measurements including ongoing reports and polling. After rollback, median anonymous RSS remained about 1.99 / 4.91 / 17.37 MiB above pre-install baselines, with another 4.05 / 4.04 / 3.86 MiB file-backed. Follow-up windows can have higher RSS than the preceding operation window because reports and checkpoints continue. Sampled peaks can miss shorter transients.

Inspection identifies whole-inventory transaction copies, encoded persistence buffers, retained operation/evidence data, candidate preparation and allocator retention as profiling candidates. The measurements do not attribute those anonymous pages or establish continuing growth. Longer repeated-generation/soak observation and live-allocation/execution profiles remain required before choosing ownership changes. The old-plan lifetime is bounded and tested, but that alone cannot explain total process RSS.

The background run overlapped source/document work and the final catalog browser checks. It is unisolated x86-64 WSL2/Docker evidence, not the reference platform; CPU/latency values cannot establish a comparative improvement or regression. The package contained the built-in rules, not a large changed manufacturer catalog. Complete connector workloads, reference hardware, allocation attribution and full efficiency acceptance remain unverified. An earlier cached-binary attempt is excluded; retained build hashes confirm the replacement binary used by all reported cases.

Raw evidence: build and source hashes, normal-load matrix, and activation/rollback probes.

## Standard command-event resource review

The fixed source snapshot `db0b2e36cefd` completed its optimized background diagnostics on 2026-10-03 at 13:12:19 UTC. The non-HA daemon is 26,415,544 bytes. This measures the receive/API/MQTT/UI event implementation subsequently committed as `3a609cf`, before native Default Response handling. The UI and MCP consumers were disabled during these workloads.

The shared optimized build took 5 minutes 40 seconds. Complete per-case elapsed test time was not recorded by this older harness and is unavailable; the sampling/warmup windows below are not substitutes for setup-through-teardown elapsed time. Updated harnesses record full per-repetition elapsed time for future reports.

One optimized build served all cases. The normal matrix uses three repetitions at each size, five-second warmup, ten-second report-only and ten-second report/control windows; all 390 independent emulator actuations passed. The event matrix adds one remote per network, one API event subscriber and optionally MQTT 3.1.1 with a local Mosquitto broker. Each event case has three-second warmup and a fifteen-second observation window, repeated three times. Fifty raw command frames/s/network deliberately include 50% invalid inputs; reports and switch commands continue at 10/40/200 and 1/2/10 per second across the three sizes. The 1,000-device configuration has four networks.

| Workload | Devices | Median RSS | Highest sampled RSS | Median CPU, one core |
| --- | ---: | ---: | ---: | ---: |
| reports+commands | 50 | 21.37 MiB | 21.37 MiB | 0.60% |
| reports+commands | 200 | 26.09 MiB | 26.20 MiB | 1.50% |
| reports+commands | 1,000 | 77.29 MiB | 77.66 MiB | 5.90% |
| events+API | 50 | 19.05 MiB | 21.49 MiB | 1.68% |
| events+API | 200 | 26.07 MiB | 26.29 MiB | 2.80% |
| events+API | 1,000 | 76.90 MiB | 77.22 MiB | 10.73% |
| events+API+MQTT | 50 | 21.46 MiB | 23.73 MiB | 2.22% |
| events+API+MQTT | 200 | 31.44 MiB | 33.71 MiB | 3.89% |
| events+API+MQTT | 1,000 | 97.07 MiB | 102.20 MiB | 19.03% |

The event driver verified 12,722 distinct, ordered API action events, including repeated wire sequence numbers. Only the first and last control outcome in each event case were checked (36 outcomes total); this is not an independent audit of all admitted commands. MQTT publication correctness is covered separately by real-broker E2E. Broker/emulator resource samples are retained separately and excluded from daemon RSS/CPU. Kernel permission restrictions prevented broker I/O counters; readable broker memory/CPU remained recorded.

The implementation uses the existing bounded radio queue and shared replay, with no new per-device timer, state-history table or event deduplication cache. MQTT publishes each discrete action independently through its existing bounded outbound pool. The browser bounds recent events by both count and conservative byte ownership. These controls are implemented; the short windows do not prove optimal allocation, long-term stability or total product efficiency. The 1,000-device MQTT case warrants execution/allocation profiling to identify the cost of event serialization, publication and report/control interaction before selecting an optimization. Catalog rollback's previously observed anonymous-memory retention remains a separate open profiling obligation.

These measurements ran on the shared x86-64 WSL2/Docker development host (kernel 6.6.114.1), with unrelated services and source/document work allowed concurrently. They are not the Linux 6.18 reference platform and cannot establish comparative CPU/latency savings. No physical radio, manufacturer-handler workload, full UI/MCP load, long soak or native response-transmission workload was measured. Complete resource acceptance remains pending; no fixed RAM/CPU number ends the efficiency review.

## Independent network runtime resource design

Manually stopped networks and `autostart=false` networks retain their device inventory but allocate no coordinator worker, transport, decoded-event semaphores or reconnect timer. Start constructs these owners on demand; Stop drops them after bounded drain. Session-generation UUIDs add a fixed field to queued radio events and workers and prevent callbacks from released workers from being interpreted in a later session. No per-device lifecycle state or polling task is introduced.

The existing application actor owns at most one transition per configured network. A monotonic deadline exists only while a transition is active; failed terminal storage commits retry after one second. Configuration boot preference defaults are omitted from serialized configuration when true, preserving historical fingerprints. Optional UI controls render in the browser and use the existing event subscription. MQTT and MCP reuse shared operations; disabled connectors remain uninitialized.

Stop and restart still copy the inventory for atomic cancellation and final persistence. This bounded but device-count-dependent allocation is a profiling candidate, especially at 1,000 devices. No RAM/CPU improvement is claimed from ownership inspection alone. The consolidated diagnostic matrix is recorded below. Allocation/execution attribution and complete resource acceptance remain pending.


## Independent network runtime measurements

The retained source snapshot `9c1bde2f3938` completed on 2026-10-03 at 15:37:17 UTC, with container exit zero. Its build record, job context, lifecycle matrix, event matrix and timing summary are retained. The shared optimized build took **503.01 seconds**, separate from case times. These binaries precede the typed coordinator editor and configuration changes.

Each case has **three repetitions**. Lifecycle repetitions use five-second warmup, ten-second report sampling and ten-second report/control sampling, followed by Stop, five-second warmup plus ten-second stopped sampling, Start, five-second warmup plus ten-second restarted-report sampling, and Restart with identity checks. Event repetitions use three-second warmup and fifteen-second sampling. Full elapsed times include setup, warmup, sampling, verification and teardown. Elapsed totals below sum the three repetitions; the per-repetition values are shown separately. Rows for reports, stopped and restarted reports share one complete lifecycle case and must not be added together.

| Workload | Devices | Median RAM (MiB) | Peak RAM (MiB) | Median CPU (% one core) | Full elapsed sum (s) | Per repetition (s) |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| reports + commands | 50 | 21.20 | 21.58 | 0.50 | 168.23 | 56.09 / 56.10 / 56.04 |
| reports + commands | 200 | 26.30 | 26.38 | 1.70 | 170.06 | 56.64 / 56.82 / 56.60 |
| reports + commands | 1,000 | 77.68 | 83.43 | 5.60 | 191.57 | 63.50 / 64.84 / 63.23 |
| stopped | 50 | 23.91 | 24.38 | 0.00 | 168.23 | 56.09 / 56.10 / 56.04 |
| stopped | 200 | 42.72 | 42.75 | 0.00 | 170.06 | 56.64 / 56.82 / 56.60 |
| stopped | 1,000 | 96.64 | 97.23 | 0.00 | 191.57 | 63.50 / 64.84 / 63.23 |
| restarted reports | 50 | 23.95 | 24.39 | 0.30 | 168.23 | 56.09 / 56.10 / 56.04 |
| restarted reports | 200 | 42.74 | 42.84 | 0.90 | 170.06 | 56.64 / 56.82 / 56.60 |
| restarted reports | 1,000 | 101.01 | 104.49 | 2.80 | 191.57 | 63.50 / 64.84 / 63.23 |
| events + API | 50 | 21.76 | 21.84 | 1.60 | 54.82 | 18.26 / 18.25 / 18.30 |
| events + API | 200 | 26.50 | 26.59 | 2.59 | 55.69 | 18.55 / 18.55 / 18.60 |
| events + API | 1,000 | 76.57 | 76.70 | 9.33 | 60.18 | 20.03 / 20.15 / 20.00 |
| events + API + MQTT | 50 | 22.05 | 23.85 | 2.22 | 55.23 | 18.41 / 18.41 / 18.42 |
| events + API + MQTT | 200 | 31.12 | 31.43 | 3.48 | 56.27 | 18.82 / 18.74 / 18.70 |
| events + API + MQTT | 1,000 | 93.35 | 102.31 | 16.66 | 60.86 | 20.26 / 20.37 / 20.24 |

All 390 requested radio actuations and 12,744 ordered API events were verified. Event cases audit their first and last control outcome, not every admitted command. The stopped CPU samples rounded to zero at the process-counter resolution; they do not prove literal zero CPU use.

Stopping releases radio workers and descriptors, but RSS rises after the lifecycle transaction and remains elevated after restart. The current stop/cancellation path clones inventory for atomic persistence; allocator retention and SQLite serialization are concrete profiling candidates. These samples do not identify which allocation owns that memory or prove a leak. The next efficiency work must attribute retained memory and execution costs, especially at 200/1,000 devices, before claiming an optimization. Native radio resources, manufacturer workloads, active UI/MCP, complete background operations, long soak and reference hardware remain unmeasured.

The host was shared x86-64 WSL2/Docker, kernel 6.6.114.1, with unrelated services and source work. Coordinator editor UI compilation and a Rust compile check overlapped the later event cases. These are diagnostics, not controlled comparisons or Linux 6.18 reference acceptance. No RAM/CPU improvement or regression is inferred from differences from older runs.

## Availability and inventory allocation review

Availability transitions now insert each resource/state event directly into the bounded replay ring instead of retaining a network-sized temporary JSON event list. Ordering, cursor gaps, resource permissions and stale-state semantics remain covered by the subscription and network-runtime checks. Durable lifecycle and configuration commits return the same owned candidate inventory from the SQLite worker; the actor keeps the prior inventory until the transaction succeeds. This removes an additional deep copy while preserving failed-commit behavior.

A retained-binary heaptrack investigation at 200 devices identified the availability staging as the dominant baseline peak. The trace reported peak allocated heap of **19.85 MB before** and **11.26 MB after** (decimal units, rounded by heaptrack). These are instrumented unoptimized allocation diagnostics, not production RAM figures or a CPU/speed comparison. One repetition per source used one-second warmup intervals and two-second sampling phases for report/control, coordinator-settings and network-lifecycle workloads. Full setup-through-teardown elapsed times were **36.81 seconds before** and **28.10 seconds after**; each sum is also the single-repetition elapsed time. The 50- and 1,000-device cases were not run under this profiler. Both runs reused retained debug binaries; original shared compilation time is unavailable and excluded from case times. The second run overlapped strict Clippy, so elapsed-time and CPU comparisons are not valid.

Raw compressed allocation traces, workload evidence, actual binary hashes and validation manifest are retained. The workload harness fingerprints its preload launcher separately; the manifest supplies hashes of the actual daemon binaries. The focused checks passed 31 unit, nine lifecycle, 34 configuration and four subscription tests plus strict Clippy. Linux perf task-clock access was denied in this environment; execution profiling remains pending. The optimized 50/200/1,000-device coordinator/map review is recorded below. No acceptance score changes follow from the allocation diagnostic alone.

## Device signal resource design

Expected costs, not measurements: the availability entry per device grows from a 16-byte timestamp to 40 bytes (silence-window start, last-heard time and a four-byte LQI/RSSI pair), about 24 more bytes per device or roughly 24 KiB at 1,000 devices plus hash-table overhead. Report and command events carry the same four bytes. Reading `GET /api/v1/resources/{id}/signal` builds one small JSON object from that entry; no task, timer, poll, persistence write, stream change or MQTT publication is added, and Identify uses an ordinary admitted operation. The 50/200/1,000-device matrix for this change is pending.

## Network checkup resource design

Expected costs, not measurements: the availability entry per device gains a two-byte online-to-offline counter, eight bytes with alignment (about 8 KiB at 1,000 devices). A checkup runs only when requested: one pass over the caller's devices of the network and one over the saved map's links, with a temporary address index and three per-device vectors (tens of bytes per device) released when the response is built. Selecting the listed devices is linear; output is bounded to 16 findings of at most 10 devices each. No task, timer, poll, persistence write, stream change or MQTT publication is added. The 50/200/1,000-device matrix for this change is pending.

## Traffic statistics resource design

Expected costs from the data layout; private memory and CPU are not measured. **Off (the default):** no table and no per-device field; each network's settings entry gains one boolean, omitted from the file while false, and the actor one empty map (no heap allocation). Drivers send two small events only when they occur: a delivery failure with a known cause, and a Time cluster read the driver answered; both are offered without waiting and dropped when the event queue is full. With the setting off the actor looks up the network in an empty map and discards them. **On:** one array per network with exactly one 112-byte entry per device (96 bytes of counters, its 16-byte identifier), sorted by device: 1.1 KiB for 10 devices, 11 KiB for 100, 109 KiB for 1,000, plus about 340 bytes for the map of tables while any network counts (a 64-byte table header with its key, in the smallest hash table). A device that joins while counting grows the array by its entry. Each received report or command frame costs one bisection (about 7 comparisons at 100 devices, 10 at 1,000), a few counter updates and, for reports, an FNV-1a fingerprint of the frame's attribute values; the only allocation per frame is a short-lived copy of the device's address for the index lookup. **Read:** the record is computed on request in one pass over the caller's devices; at most 50 devices and 16 findings of 10 devices are serialized. **Switched off, removed or saved:** the array is dropped, the map of tables shrinks, and a blocking task asks the allocator to return free pages (glibc `malloc_trim(0)`, Windows `HeapSetInformation` with `HeapOptimizeResources`; musl unmaps wholly free memory itself). Whether the pages actually return to the operating system on the musl release build and on Windows is not yet measured. **One-hour trend:** kept by the browser, not the gateway. While the Traffic view is open, counting and visible, it reads the record every 30 seconds (one bounded response of at most 50 devices); the page keeps at most 60 minutes of totals and of each listed device's messages, a few tens of KiB at most.

## Network registry and map resource review

The physical coordinator registry contains at most 16 configuration records. An unassigned radio opens no transport, worker or discovery task. Logical network metadata and stable device identities stay independent of the assigned radio. Configuration saves reuse the existing durable executor and preserve unaffected runtimes and consumer sessions.

Map refresh is an explicit operation, with at most one scan per network and no periodic scan timer. Native scans visit the coordinator and observed routers, without waking sleeping end devices solely to draw the map. Node, edge, page and deadline bounds limit RF work and retained data. Pending observations are charged to a 256 KiB compact/1 MiB standard per-network budget, including owned strings and vector capacity. Saved observations share immutable ownership across inventory transactions; API pages use the existing bounded snapshot pool. Terminal persistence retries run only while an outcome needs saving.

The optional map screen fetches compact node metadata and neighbor pages when opened. Its deterministic SVG layout runs in the browser, with a 1,500-node drawing limit, paged link table and no force-layout or polling loop. Opening a map does not start an RF scan. Disabled UI serving and connectors retain their existing lazy-initialization behavior.

Map completion and configuration/lifecycle changes still construct a candidate inventory for atomic persistence. Device-scaled allocations, serialization, replay ownership and allocator retention remain review candidates. The availability-event and inventory-ownership optimization above applies to this build; the resource cases below do not isolate its effect from other changes. No aggregate RAM/CPU improvement is inferred from source inspection or differences between shared-host runs.

The measurement identified source `cbc105c`, exact optimized binary/harness hashes and all nine completed cases. The shared optimized build took **506.35 seconds**, separate from case elapsed times. Each device-count case has **three repetitions** with **two-second warmup** before five-second report, map, typed-name-save, stopped and restarted sampling; report/control sampling is five seconds after the report phase. Actual map sampling extends if needed to visit all networks. Stop/Start/Restart operation windows include outcome polling. Full monotonic elapsed time includes setup, warmup, sampling, verification and teardown.

| Devices | Full case elapsed sum (s) | Per repetition (s) |
| ---: | ---: | --- |
| 50 | 123.32 | 41.10 / 41.20 / 41.02 |
| 200 | 124.84 | 41.55 / 41.71 / 41.58 |
| 1,000 | 145.39 | 48.40 / 48.62 / 48.36 |

All workload rows below share these complete case times; do not add elapsed time once per phase. RAM is the median of the three repetition medians, peak is the highest sampled RSS, and CPU is the median of the three per-repetition averages as a percentage of one core. These short diagnostic windows do not establish long-term stability. A CPU result rounded to zero reflects process-counter resolution, not proof of literally zero CPU use.

| Workload | Devices | Median RAM (MiB) | Peak RAM (MiB) | Median CPU (% one core) |
| --- | ---: | ---: | ---: | ---: |
| reports + commands | 50 | 21.90 | 21.93 | 0.60 |
| reports + commands | 200 | 26.62 | 26.78 | 1.60 |
| reports + commands | 1,000 | 77.70 | 78.50 | 6.60 |
| map refresh/read | 50 | 22.68 | 22.69 | 0.80 |
| map refresh/read | 200 | 30.44 | 30.44 | 2.20 |
| map refresh/read | 1,000 | 83.90 | 85.55 | 8.10 |
| typed name saves | 50 | 23.34 | 23.68 | 2.00 |
| typed name saves | 200 | 30.69 | 30.80 | 4.00 |
| typed name saves | 1,000 | 85.92 | 92.59 | 14.60 |
| stopped | 50 | 23.35 | 23.81 | 0.20 |
| stopped | 200 | 30.79 | 30.89 | 0.20 |
| stopped | 1,000 | 95.02 | 95.11 | 0.00 |
| restarted reports | 50 | 22.26 | 22.27 | 0.20 |
| restarted reports | 200 | 31.79 | 31.89 | 0.80 |
| restarted reports | 1,000 | 97.09 | 97.71 | 3.00 |

Verification confirmed 195 requested radio actuations through independent emulator counters, 30 successful scans with paginated reads, 45 typed name saves preserving the daemon epoch and 54 successful network transitions. Stable device/component identities survived stop/start. Every configured network was included in every completed map case; the 1,000-device workload spans four 250-device networks.

The initial source archive omitted a build-time schema and failed before measurement. After correcting that archive, the first 1,000-device setup failed because fixture ports collided; its elapsed time was 15.33 seconds with no usable RAM/CPU case. The first successful 50/200 repetitions were retained, and only the seven missing cases resumed with distinct-port allocation and complete-network map coverage. All logs and partial results are retained. The failed initial compilation elapsed is unavailable; it is not included in the successful shared build time.

The host was shared x86-64 WSL2/Docker on kernel 6.6.114.1, with source/documentation work and unrelated services. There were no overlapping builds or heavy test jobs during sampling. This is core/API resource evidence for synthetic standard devices; active UI/MQTT/MCP, manufacturer behavior, native RF timing, physical coordinator exchanges, long soak and reference-hardware acceptance remain unmeasured. Typed saves exercised the single-network name path, not registry migration. Prior connector diagnostics remain separate evidence.

Full inventory transactions and allocator retention still warrant attribution, particularly after management operations. The current sharing/bounds avoid duplicating saved maps or adding idle scan work; the diagnostic samples do not prove that all reasonable optimizations are exhausted. Complete allocation and execution profiling, longer realistic workloads and enabled-connector reviews remain required.

## Backup file processing

Backup encryption, archive parsing and key generation are on-demand file operations and initialize no serving task, timer, recipient cache or resident archive state. The streaming encoder counts/hashes each member and serializes it again into compression/encryption, trading a second bounded serialization pass for avoiding a complete encoded inventory copy. Logical application records reuse one buffer capped at 256 KiB. The decoder bounds the encrypted file, expanded content, compression window and record structure; it does not extract a plaintext directory. Portable coordinator inputs are at most 4 MiB, and their temporary plaintext buffer and owned key storage are cleared on drop.

The age 0.12 dependency is built with default features disabled. Its locked transitive graph still includes crypto and localization packages; flags alone do not establish a small linked footprint or zero runtime overhead. The dependency and managed export now have a 50/200/1,000-device diagnostic review below. Restore and complete recovery workloads remain unmeasured. Earlier map/lifecycle measurements do not cover backup processing and are not reused as acceptance evidence for this change.

## Managed backup export review

The export path reuses the existing single management executor, artifact transfer slots, disk quota and SQLite worker. It takes one selected-network logical snapshot and encodes records through the bounded file codec. Compression and encryption stream to a private file; there is no whole encoded inventory/TAR/ciphertext copy. At most one export is admitted. Its 128 MiB reservation is logical disk capacity, not a resident memory buffer. The temporary radio security input is capped at 4 MiB with 1 KiB pages. A single blocking job owns compression/encryption and its file lease through cancellation/timeout.

The inactive path initializes no additional worker or timer. Artifact expiry cleanup is on demand/startup. Downloads use existing bounded streaming buffers and check authority between chunks. The UI screen is lazy and uses operation events plus a browser-managed attachment download; it does not poll the daemon in the background. Retaining export receipts for their 24-hour download lifetime adds bounded existing-operation index/disk entries, capped by artifact and operation quotas, instead of a second metadata store.

The new [backup workload](../tools/measure_backup.py) measures 50/200/1,000 devices with API/MQTT active, repeated stopped-network export/download/verification/restart, and continued neighboring-network reports. Full case time includes setup, warmup, sampling, verification and teardown; compilation is separate. The fixed-snapshot export diagnostic completed at source commit `0a65b6f`; raw samples, logs, binary/source hashes and heaptrack trace are retained. Earlier measurements are separate workloads.

### Managed export measurements at `0a65b6f`

Three sequential repetitions per size used twelve-property synthetic devices, API and MQTT enabled, one network at 50/200 devices and four at 1,000. Each case includes setup, 3 seconds warmup, about 5 seconds baseline sampling, repeated stop/export/download/CLI verification/start cycles for at least 10 seconds, verification and teardown. The optimized build took **718.38 seconds separately**. There were no overlapping zeesm builds/heavy tests during sampling; source/documentation work and unrelated Docker services shared the host.

| Devices | Baseline RAM median / sampled peak MiB | Baseline CPU % of one core | Export-cycle RAM median / sampled peak MiB | Export-cycle CPU % of one core | Full case elapsed seconds, repetitions 1 / 2 / 3 | Sum of case elapsed seconds |
| --- | --- | --- | --- | --- | --- | --- |
| 50 | 23.80 / 23.96 | 0.40 | 27.91 / 28.50 | 17.39 | 18.72 / 18.96 / 19.03 | 56.72 |
| 200 | 32.18 / 34.06 | 2.18 | 44.05 / 45.95 | 35.19 | 18.96 / 19.11 / 18.95 | 57.03 |
| 1,000 | 100.93 / 103.23 | 8.35 | 148.25 / 165.34 | 82.96 | 21.60 / 21.20 / 21.21 | 64.01 |

Medians combine the three case medians/utilization values; peaks are the maximum sampled case peak. Actual baseline/export sampling windows were respectively 5.04/10.27, 5.04/10.52, 5.04/10.47 seconds at 50; 5.04/10.20, 5.05/10.26, 5.03/10.18 at 200; and 5.03/10.77, 5.04/10.37, 5.03/10.73 at 1,000. Baseline sampled roughly every 100 ms and active cycles every 20 ms. The run verified 54/47/28 encrypted exports respectively. CPU covers the full daemon during repeated lifecycle/connector reconciliation and export; it is not encryption-only CPU or ordinary steady-state utilization. Fixture, browser and CLI process costs are excluded.

One separate 200-device instrumented debug run used 1 second warmup, 2 seconds requested baseline and 3 seconds requested export cycles, with **16.73 seconds full case elapsed**, including setup and teardown. It reused retained debug binaries with no new compilation; their original incremental build elapsed is unavailable in this profiling record. Peak requested heap was 21.66 MB (decimal, heaptrack), with approximately 9.99 MB inclusive in Zstandard compression. MQTT cache/projection and SQLite persistence were the next major groups. Instrumented RSS/CPU is not a production estimate. The retained metadata records actual sampled windows. `perf` could not enable task-clock under this Docker host's permissions, so sampled CPU execution attribution remains pending.

The measured 8 MiB encoder window was selected for reduction. The writer now uses level 1 and 512 KiB history; smaller compression history and a lower level can trade larger encrypted files for less working memory/CPU. The new settings pass archive interoperability and managed-export checks; the completed diagnostic comparison is recorded below. Snapshot consistency, one export at a time, bounded pages and current-scope download checks remain required. The measurements use kernel 6.6 WSL2/Docker and emulated radios, so they do not establish Linux 6.18 platform, physical recovery, long-soak or full-product acceptance.


## Backup compression comparison at a7b479a

The writer's level-1/512 KiB history settings were measured using the same retained emulator binary and harness as the preceding level-3/8 MiB review. Raw samples, allocation trace, logs and hashes identify source `a7b479a`. The optimized build took **492.06 seconds**, separately from all case times. Each size has **three sequential repetitions**, with **3 seconds warmup**, **5 seconds requested baseline** and **at least 10 seconds export-cycle sampling**. Actual baseline windows were 5.03–5.04 seconds; export windows were 10.05–10.52 seconds. Baseline sampling is every 100 ms and active sampling every 20 ms. Full case elapsed includes setup, warmup, sampling, verification and teardown.

| Devices | Full elapsed sum (s) | Per repetition (s) | Baseline median RAM (MiB) / CPU (% one core) | Export median RAM (MiB) / CPU (% one core) | Export sampled peak RAM (MiB) |
| ---: | ---: | --- | --- | --- | ---: |
| 50 | 56.52 | 18.54 / 19.01 / 18.97 | 23.77 / 0.40 | 27.52 / 13.68 | 27.96 |
| 200 | 57.25 | 19.03 / 18.95 / 19.27 | 32.58 / 1.79 | 43.30 / 34.16 | 43.83 |
| 1,000 | 63.36 | 21.65 / 21.14 / 20.57 | 105.10 / 9.35 | 145.04 / 73.21 | 158.98 |

The matrix verified 52/48/25 exports at 50/200/1,000 devices, versus 54/47/28 previously. Export-window RAM medians were lower by approximately 0.40/0.75/3.21 MiB in these runs. CPU utilization was also lower, but variable completed cycle counts, random fixture data and shared-host variation prevent attributing the entire difference to compression. Baseline RAM at 1,000 devices rose, reinforcing that whole-daemon measurements vary. Median encrypted artifact sizes increased from 15,349/51,483/63,336.5 to 15,417/51,902.5/64,570 bytes; this is a workload observation, not an identical-input compression ratio.

A separate **200-device, one-repetition** allocation diagnostic reused the retained debug binary: **1 second warmup**, **2 seconds requested baseline**, **at least 3 seconds export sampling**, and **13.02 seconds full case elapsed**. The manifest retains actual sampling windows. No new compilation ran; the original incremental debug build elapsed is unavailable. Heaptrack's peak requested heap changed from **21.66 MB to 17.37 MB** (decimal units); the new peak lies in lifecycle persistence and MQTT projection, with compression no longer the dominant peak group. The original profile's full case elapsed was **16.73 seconds**, with the same requested warmup/sampling and one repetition. These are instrumented allocation diagnostics; they do not compare release speed or production RSS. No 50- or 1,000-device instrumented cases were run.

Keep the smaller encoder settings: interoperability tests pass, allocation evidence supports the memory tradeoff, and observed archive growth is modest. The next significant batch should review persistence serialization and MQTT projection ownership, preserving atomic outcomes and reconciliation. Linux perf task-clock remains unavailable; execution attribution, complete connector workloads, restore workloads, five-repetition reference-hardware measurements and soak remain pending. No build or heavy zeesm test overlapped sampling/profiling; source work and unrelated Docker services continued. These shared-host Linux 6.6 measurements do not establish Linux 6.18 deployment or 9.5/10 product acceptance.


## Restore boundary resource controls

The radio restore client executes on demand through shared coordinator-recovery admission. It adds no default active task, timer or retained security-state cache. On invocation it owns one erased serialized buffer of at most 4 MiB and transfers at most 1 KiB per framed request. The emulator uses one bounded transfer owner, parses that buffer by borrowing rather than duplicating it, and releases it on commit, error, timeout or disconnect. Its private replay history is bounded to 8,008 domain/key fingerprints, with no unsafe eviction; no such history is currently held by the production daemon. Typed device readback comparison uses a borrowed address index instead of repeatedly scanning the whole device list. These are implementation bounds, not measured RAM/CPU savings. Measure actual restore, checkpoint refresh and recovery together with affected connectors when the significant shared-management batch is complete.


## Private recovery retention resource controls

Private checkpoint and restore-intent storage reuse the existing SQLite worker and shared disk quota. There is no additional periodic task or application-level secret cache. SQLite may retain private record pages within its existing bounded page cache. Startup validates bounded payloads one at a time, and the actor retains only small unresolved-intent metadata. Export transfers ownership of the captured security object through persistence and then into archive generation. Before radio startup, checkpoints already marked stale need no further metadata update. Two checkpoint generations and one pinned intent per network are explicit retention limits, not RAM consumption targets. Payload serialization, database cache effects, startup validation and affected connector workloads require measurement in the completed significant recovery-management batch; their RAM/CPU cost is currently unmeasured.

## Shared coordinator recovery resource controls

Recovery reuses the single management executor and existing storage worker. It retains typed source/readback data only during the active operation; queue accounting includes the readback allocation. Durable intent creation reads the private source directly through the storage worker after binding its metadata, avoiding a second large source payload in the application command queue. Completed receipt bodies remain cold and are loaded only when reconciliation needs the original operation. Recovery adds no idle timer or separate connector runtime. These are reviewed bounds and ownership choices; their CPU/RAM costs and possible reductions still require the batch's 50/200/1,000-device measurements and profiling.

## Ember and ESPZB resource controls

Ember reuses the existing EZSP/ASH implementation; selecting its name adds no second protocol engine. ESPZB is native Rust and shares the daemon's Tokio runtime, transport provider, device interpreter, operation contracts and SQLite worker. It has no JavaScript sidecar or added dependency. A configured active ESPZB radio owns one serialized link task, a 32-request queue, a 64-frame notification ring, a 1 KiB read buffer and a decoder bounded to a 2 KiB payload plus framing. Address and interview caches follow the configured device limit. Network operation admission retains the existing 128-operation bound; this is independent of device capacity.

Identical-frame retries stay within the NCP's deduplication window by excluding interleaved requests. Sequence quarantine protects late responses; an exhausted budget rejects work. A stopped/unassigned ESPZB coordinator initializes none of these resources. Active transport is event-driven, with a 30-second network-health check; the link has no idle polling timer. These are reviewed ownership choices and bounds, not measured savings. Shared-core recovery measurements and native ESPZB/Ember sustained-load allocation/CPU attribution must be recorded separately; simulator success does not establish resource acceptance.

## Owned-coordinator recovery resource measurements

Retained raw evidence and source manifest cover a sequential 50/200/1,000-device diagnostic with three repetitions per count. Each case has three seconds of warmup, five seconds of baseline sampling at 100 ms intervals, then at least ten seconds of active sampling at 20 ms intervals (complete recovery cycles may extend the window). The active loop stops a network, exports and independently decrypts/validates its encrypted archive, replaces its emulator with a blank instance, restores and checks security state, then starts it. API and MQTT are enabled; the 1,000-device case spans four networks with neighboring report traffic.

| Devices | Active median RAM, MiB | Active median CPU, % of one core | Peak RAM, MiB | Case elapsed per repetition, s | Sum elapsed, s | Active sample windows, s | Verified recoveries |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 50 | 27.46 | 18.00 | 27.89 | 18.87 / 18.72 / 18.75 | 56.34 | 10.38 / 10.28 / 10.33 | 42 |
| 200 | 44.62 | 41.46 | 45.07 | 19.56 / 19.69 / 19.26 | 58.50 | 10.76 / 10.83 / 10.43 | 39 |
| 1,000 | 151.44 | 87.34 | 167.33 | 21.68 / 21.14 / 21.18 | 64.01 | 11.07 / 10.45 / 10.45 | 24 |

RAM/CPU entries are medians of the three per-case summaries; peak RAM is the largest sample. Full case timing uses a monotonic clock across setup, warmup, sampling, verification and teardown. The shared optimized build took 536.97 seconds, separately. The immutable retained binaries/harnesses were used while documentation and evidence work continued, without concurrent Cargo compilation during sampling. This shared-host WSL diagnostic is not a reference-hardware comparison or acceptance measurement.

Repeated full recovery exercises persistence, snapshot serialization, archive encryption/decryption and inventory restoration. Those operations justify bounded temporary state and durable writes; the result must not be interpreted as ordinary steady-state control CPU. The existing single management executor, per-network isolation, bounded secret buffers, two-checkpoint retention and on-demand worker reuse remain selected. Sampled RSS cannot identify dominant live allocations or attribute CPU to functions. No reduction is claimed from these measurements; allocation/execution profiling, post-recovery settling/soak, native radio loads and the full acceptance workloads remain pending.

## Network creation resource controls

Creation reuses the existing management executor and storage worker; stopped networks initialize no formation timer or radio link. One private plan is at most 4 KiB and metadata at most 4 KiB, with one retained record for each network the gateway holds. Only unresolved public metadata remains in the actor. The admission queue charges the transferred plan; the storage preflight reads the target network plus SQL existence checks instead of decoding another whole inventory. Successful identity/receipt activation retains the existing atomic inventory transaction and its bounded temporary snapshot.

ESPZB secret-bearing request, decoder, response and retransmission owners clear their buffers on release. Encoding reserves the exact escaped length before copying bytes, avoiding growth of an encoded key buffer. This adds bounded clearing and a length scan; key protection justifies that work. No measured efficiency improvement is claimed. The formation resource review samples an empty ESPZB network alongside 50/200/1,000 reporting devices with API/MQTT enabled; results, full timing and limitations are recorded below. Native sustained-device load, allocation/execution attribution and full acceptance workloads remain pending.

## Network creation resource measurements

The diagnostic uses committed source `391b23c` and fixed optimized binaries, harness and independent ESPZB simulator source. The shared optimized build took **528.07 seconds**, separately from case timing. Each count has **three sequential repetitions**, each with **3 seconds warmup**, **5 seconds requested baseline** and **at least 10 seconds creation/settling sampling**. Baseline samples are 100 ms apart and active samples 20 ms apart. Full monotonic case elapsed includes setup, warmup, sampling, verification and teardown.

API and MQTT are enabled. The 50/200 reporting devices occupy one neighboring emulator network; 1,000 occupy three (334/333/333). All cases use the standard resource profile and an additional empty ESPZB network. Each case creates that network once, verifies its retained identity and stopped state, and checks that neighboring networks remain ready. This measures creation beside report traffic, not an ESPZB mesh containing those device counts. Browser rendering, MCP, broker and fixture costs are excluded from daemon RSS/CPU.

RAM is the median of the three repetition medians; peak is the largest sampled RSS. CPU is the median of the three per-repetition averages, as a percentage of one core. Baseline and active columns share one complete case time; do not add the elapsed time per phase.

| Reporting devices | Baseline RAM MiB / CPU % one core | Creation/settling RAM MiB / CPU % one core | Active sampled peak MiB | Full case elapsed per repetition, s | Sum elapsed, s |
| --- | --- | --- | --- | --- | --- |
| 50 | 27.34 / 0.59 | 28.40 / 1.40 | 30.11 | 19.09 / 18.88 / 18.85 | 56.82 |
| 200 | 37.47 / 2.77 | 42.65 / 3.47 | 45.63 | 19.30 / 19.21 / 19.30 | 57.80 |
| 1,000 | 97.46 / 9.33 | 104.13 / 13.89 | 108.50 | 21.05 / 21.00 / 20.72 | 62.77 |

Actual sampled windows (seconds) are retained separately from full case elapsed:

| Reporting devices | Baseline windows, repetitions 1 / 2 / 3 | Creation/settling windows, repetitions 1 / 2 / 3 |
| --- | --- | --- |
| 50 | 5.06 / 5.06 / 5.06 | 10.01 / 10.01 / 10.01 |
| 200 | 5.06 / 5.05 / 5.06 | 10.10 / 10.09 / 10.10 |
| 1,000 | 5.03 / 5.04 / 5.05 | 10.08 / 10.04 / 10.02 |

The first attempt completed seven cases, then a 200-device setup GET hit HTTP 429 before sampling. Its full failed-case elapsed was **0.83 seconds**, separate from the successful case sums. The retained harness revision adds bounded exponential backoff for read-only GET requests; it never retries a write. Only the two missing cases resumed, using the same retained binaries and unchanged sampling/workload settings. Both harness versions, the failure and all raw results are retained.

All nine creations passed. The bounds and ownership reductions in the preceding section remain selected. Formation opens one temporary native link through the existing management executor; it adds no idle formation loop. Atomic inventory/receipt persistence still uses bounded temporary snapshots. Sampled RSS/CPU cannot attribute that cost to individual allocations or functions, and no measured improvement is claimed. Allocation/execution profiling and settling/soak remain required before further optimization or acceptance conclusions.

Documentation/evidence work and unrelated Docker services continued; no other zeesm compilation or heavy test ran during sampling. These are short shared-host Linux 6.6 diagnostics, not Linux 6.18 reference-hardware or 9.5/10 acceptance results. Native sustained-device loads, complete connector workloads, five repetitions, physical radios and full acceptance remain pending.

## Ember backup ownership and resource review

Native Ember capture initializes one temporary radio session only while the shared export job runs. It retains two typed snapshots for consistency checking, with permanent-key/child tables bounded to 256 indexed entries each. Temporary join authorizations are excluded from the durable archive, eliminating two scans of 256 transient slots (512 requests). Permanent indexed tables still include holes and retain both consistency sweeps. Pacing reuses the existing sequence-quarantine window; no background exporter, polling loop or native security cache remains when idle. This source-level reduction establishes fewer requests, not a measured CPU/RAM or elapsed-time improvement. The measurements below predate this change; the completed native restore batch requires its own retained resource review.

Portable and native archive serializers borrow the captured records; they do not build a second complete encoded plaintext backup. Native capture does not write a private recovery checkpoint because NCP counter freshness has not been established. Secret-bearing ASH/EZSP receive, queue and retransmission owners clear their buffers. ASH encoding reserves the exact escaped size before copying, avoiding buffer growth while holding key bytes. This is a bounded ownership/security improvement; no measured RAM or CPU reduction is claimed.

The significant batch's fixed-snapshot review measures one native Ember export beside 50/200/1,000 total devices with API/MQTT active. Only one device belongs to the native wire fixture; the remaining devices report through neighboring emulators. It does not establish native loads at those counts, physical radio behavior, restore cost or full acceptance. The optimized diagnostic matrix and one allocation profile are retained below; CPU attribution, native maximum-table/load profiles and full acceptance remain pending.

## Native Ember export resource measurements

The diagnostic uses source `a56125f`, fixed optimized binaries and a retained harness. The shared optimized build took **579.00 seconds**, separately from case timing. Every count has **three sequential repetitions**, each with **3 seconds warmup**, **5 seconds requested baseline** and **at least 10 seconds requested active export sampling**. Baseline samples are 100 ms apart; active samples are 20 ms apart. Full monotonic case elapsed includes setup, warmup, sampling, artifact verification and teardown.

API and MQTT are enabled in the standard resource profile. Each case has one Ember wire-fixture device and 49/199/999 reporting neighbors. The neighbors occupy one/one/three emulator networks; the native device has its own network. Only that native network is stopped, exported, decrypted/verified and restarted. Every case verifies the complete device count and ready networks. All nine exports passed, without read-rate-limit retries. Daemon RAM/CPU excludes broker, fixture, CLI verification and browser costs. This does not measure a native mesh with 50/200/1,000 devices.

RAM is the median of three repetition medians; CPU is the median of three per-repetition averages, expressed as a percentage of one core. Peak is the largest sampled RSS. Baseline and active phases share one full case time.

| Total devices | Baseline RAM MiB / CPU % one core | Export-cycle RAM MiB / CPU % one core | Active sampled peak MiB | Full elapsed per repetition, s | Sum elapsed, s |
| --- | --- | --- | --- | --- | --- |
| 50 | 29.07 / 0.59 | 30.30 / 2.61 | 33.26 | 19.40 / 19.40 / 19.45 | 58.25 |
| 200 | 45.98 / 2.57 | 49.13 / 5.22 | 52.00 | 20.13 / 20.02 / 19.95 | 60.10 |
| 1,000 | 95.95 / 10.51 | 116.43 / 17.13 | 143.33 | 21.57 / 21.87 / 21.66 | 65.10 |

Actual sampling windows remain separate from full elapsed time:

| Total devices | Baseline windows, repetitions 1 / 2 / 3, s | Active windows, repetitions 1 / 2 / 3, s |
| --- | --- | --- |
| 50 | 5.05 / 5.05 / 5.05 | 10.71 / 10.72 / 10.74 |
| 200 | 5.06 / 5.06 / 5.05 | 10.72 / 10.77 / 10.73 |
| 1,000 | 5.05 / 5.05 / 5.04 | 11.02 / 10.98 / 11.04 |

A separate **200-device allocation profile** used **one repetition**, **1 second warmup**, **2 seconds requested baseline** and **1 second requested active sampling**, extended through one complete export. Full case elapsed was **20.72 seconds**; actual baseline/active windows were **2.02 / 11.90 seconds**. It reused verified debug binaries, with no additional compilation. Peak requested heap was **20,626,181 bytes (20.63 MB decimal)**, with leading stacks in full-inventory persistence/serialization and MQTT snapshot maps/projection. This instrumented peak is not production RSS, and the different workload does not establish an improvement over earlier emulator-export profiles. The retained allocation report, collapsed peak stacks and raw trace support this attribution. Process-exit residual allocations do not establish a continuing leak; settling/soak remains required. Kernel permissions denied `perf` task-clock access, so CPU execution attribution remains unverified.

Retain the current bounded, on-demand security capture and borrowed streaming serializers. The larger identified allocation groups support reviewing duplicated MQTT snapshot decoding/projection and full-inventory persistence ownership next. Their consistency, durable outcomes, topic reconciliation and byte quotas must remain intact; no claim is made that reasonable optimization is exhausted. The native slot scan is deliberately complete and paced; shortening it requires evidence of an equivalent complete-capture contract.

Documentation/evidence and read-only source review continued, without another zeesm build or heavy test during sampling. Unrelated Docker services remained active. Linux **6.6.114.1 WSL2** is below the selected Linux 6.18 deployment target. These are shared-host diagnostics, not reference-hardware or 9.5 acceptance. Complete connector workloads, native maximum-table/device loads, CPU attribution, five repetitions, physical radios and soak remain pending.

## Automatic startup recovery resource ownership

Automatic startup inspection reuses the existing management executor and SQLite worker. The actor keeps at most one small pending record per configured network and one active context; those maps own no secret payloads. Deadlines use the existing actor selection loop and disappear when pending work ends. Intact coordinator inspection adds no durable recovery operation or redundant full-inventory commit. Restoration reuses the existing bounded checkpoint/intent/readback path and records its authority before radio writes. These are implementation ownership decisions, not measured RAM or CPU reductions.

The updated `tools/measure_recovery.py --automatic` workload retains encrypted export, blank replacement, automatic Start/readback, ongoing API/MQTT/report traffic and complete setup-through-teardown case timing. The fixed-source diagnostic matrix and allocation review are retained below. Full native loads, CPU attribution, uncontended comparisons and product acceptance remain separate obligations.

## Automatic startup recovery resource measurements

The diagnostic uses committed source `1d4c450`, immutable optimized/debug binaries and the archived harness. Shared optimized compilation took **535.10 seconds**; the matching debug build took **108.84 seconds**, both separate from case timing. Each device count has **three sequential repetitions**, each with **3 seconds warmup**, **5 seconds requested baseline** and **at least 10 seconds requested active sampling**. Samples are 100 ms apart during baseline and 20 ms apart during active work. Full case elapsed is measured with a monotonic clock through setup, warmup, sampling, verification and teardown.

API and MQTT are enabled, with 12 properties per device and 10/40/200 total reports per second at 50/200/1,000 devices. The 50/200-device cases use one compact-profile network; 1,000 uses four standard-profile networks with 250 devices each. Every active cycle stops a network, exports/downloads/verifies its encrypted archive, replaces its coordinator with a blank emulator, invokes shared Start, verifies automatic recovery/readback and resumes operation. Cycles repeat through the requested window and cover every network. All nine cases passed, verifying **114 recoveries**: 51/39/24 at 50/200/1,000 devices. This is a repeated management workload, not ordinary steady-state operation. Broker, emulator and CLI verification costs are excluded from daemon RAM/CPU.

RAM is the median of three repetition medians; CPU is the median of three per-repetition averages as a percentage of one core. Peak is the largest sampled RSS. Baseline and active phases share one complete case time.

| Devices | Baseline RAM MiB / CPU % one core | Recovery-loop RAM MiB / CPU % one core | Active sampled peak MiB | Full elapsed per repetition, s | Sum elapsed, s |
| --- | --- | --- | --- | --- | --- |
| 50 | 23.75 / 0.59 | 28.01 / 21.66 | 28.41 | 18.72 / 19.08 / 18.96 | 56.76 |
| 200 | 34.04 / 2.18 | 44.25 / 40.99 | 45.32 | 18.98 / 18.94 / 19.21 | 57.13 |
| 1,000 | 100.65 / 13.66 | 152.65 / 90.84 | 160.01 | 21.72 / 21.95 / 21.82 | 65.49 |

Actual sampling windows remain distinct from full elapsed time:

| Devices | Baseline windows, repetitions 1 / 2 / 3, s | Active windows, repetitions 1 / 2 / 3, s |
| --- | --- | --- |
| 50 | 5.05 / 5.05 / 5.05 | 10.29 / 10.57 / 10.38 |
| 200 | 5.05 / 5.04 / 5.06 | 10.20 / 10.14 / 10.46 |
| 1,000 | 5.06 / 5.05 / 5.05 | 11.17 / 11.47 / 11.31 |

The **200-device allocation profile** used **one repetition**, **1 second warmup**, **2 seconds requested baseline** and **1 second requested active sampling**, extended through one full recovery. Full case elapsed was **16.05 seconds**; actual baseline/active windows were **2.02 / 7.71 seconds**. It reused the retained debug binaries, without another compilation. Peak requested heap was **17,309,392 bytes (17.31 MB decimal)**. Collapsed peak stacks attribute **5,681,964 bytes** to full-inventory serialization/persistence and SQLite binding/storage, **5,465,814 bytes** to MQTT snapshot decoding/projection, and **1,331,124 bytes** to automatic-start control during actual restoration. These are allocation groups, not CPU attribution or production RSS. Process-exit residual allocations do not establish a continuing leak. Raw traces, collapsed stacks and profiler output are retained.

Keep the bounded on-demand recovery executor, borrowed security records and existing durable intent/readback path. Intact startup already avoids an extra durable operation and redundant full-inventory commit. Full-inventory snapshots currently preserve atomic inventory/outcome and recovery-journal consistency; MQTT snapshots preserve coherent topic reconciliation. Those requirements justify retaining the verified path during this batch, but do not establish that their current allocation cost is minimal. The profile identifies typed MQTT snapshot decoding/projection and persistence ownership as further optimization work. Do not remove security readback or durable outcomes to reduce the management-loop CPU cost. CPU attribution remains unavailable: the same host denied task-clock access in the preceding retained profile; it was not retried for this allocation run.

Documentation/evidence preparation and source review continued; no other zeesm compilation or heavy test ran during sampling. Unrelated Docker services remained active. Linux **6.6.114.1 WSL2** is below the selected Linux 6.18 target. These short shared-host diagnostics do not establish a resource improvement, native-radio load support or 9.5/10 acceptance. Five repetitions, complete connector/device mixes, CPU attribution, settling/soak, reference hardware and physical recovery remain required.


## Automatic stopped-session checkpoint resource controls

Stop and Restart reuse the existing bounded management executor after releasing the selected transport. The transition owns one small capture outcome; typed checkpoint bytes are charged to the existing application queue budget and persist on the existing SQLite worker. There is no new idle task, recurring capture timer, export artifact or resident key cache. Waiting for a busy management executor uses a bounded 100 ms retry only while the lifecycle operation remains pending. Once capture is dispatched, its own deadline controls completion without polling the actor on an expired deadline.

Eligible capture needs an intermediate durable stopped-state commit before private security retention. Unsupported backends or unknown identities skip that extra inventory write. Private generations remain bounded to two per network, with identical-body deduplication and the shared retained-data quota. Graceful shutdown captures eligible networks sequentially inside its existing ten-second deadline. Configuration restart also checks the candidate retention limit; this does not bypass revision or stopped-identity validation.

These are implementation choices, not measured reductions. The retained-source review below covers 50/200/1,000 devices with API/MQTT and Stop → private capture → blank replacement → automatic Start, without an encrypted export. Allocation profiling distinguishes full-inventory persistence and connector publication at the observed peak. The preceding automatic-recovery diagnostic includes encryption/export and is a different workload, so its figures are not a direct before/after comparison. Native capture/load, CPU attribution and full acceptance remain unmeasured.


## Automatic stopped-session checkpoint resource measurements

Measured source `cc9c404535b9f980a6ec898a5c3cc98017991598` uses a retained source archive, binaries and harnesses. The raw diagnostic evidence records hashes, process samples, commands, job handles, allocation traces and complete monotonic case timings. Three sequential repetitions at each size use twelve properties per device, API/MQTT and repeated Stop/private capture/blank replacement/automatic Start. The 50/200-device cases use one compact network; 1,000 devices use four standard networks. All 111 cycles verify recovery; no manual encrypted export is performed. This differs from the preceding export workload and does not support a before/after efficiency claim.

Each repetition uses **3 seconds warmup**, **5 seconds requested baseline sampling** and **10 seconds requested active sampling**, extended to complete the current cycle and cover every network. Case elapsed includes setup, warmup, sampling, verification and teardown; baseline and active windows share that full case time. Optimized compilation took **339.15 seconds**, and the reused debug build took **16.74 seconds**, separately from all cases.

| Devices | Baseline RAM MiB / CPU % one core | Recovery-loop RAM MiB / CPU % one core | Active sampled peak MiB | Full elapsed per repetition, s | Sum elapsed, s |
| --- | --- | --- | --- | --- | --- |
| 50 | 24.34 / 0.59 | 27.14 / 20.88 | 27.21 | 18.53 / 18.55 / 18.48 | 55.56 |
| 200 | 34.20 / 2.18 | 43.70 / 46.96 | 43.97 | 19.56 / 19.26 / 19.22 | 58.04 |
| 1,000 | 106.07 / 12.08 | 144.84 / 92.77 | 160.82 | 21.03 / 21.13 / 20.81 | 62.97 |

Actual sampling windows, separate from full elapsed time:

| Devices | Baseline windows, repetitions 1 / 2 / 3, s | Active windows, repetitions 1 / 2 / 3, s |
| --- | --- | --- |
| 50 | 5.05 / 5.06 / 5.06 | 10.09 / 10.16 / 10.04 |
| 200 | 5.05 / 5.05 / 5.05 | 10.71 / 10.39 / 10.45 |
| 1,000 | 5.05 / 5.04 / 5.05 | 10.20 / 10.38 / 10.26 |

The **200-device allocation profile** uses **one repetition**, **1 second warmup**, **2 seconds requested baseline** and **1 second requested active sampling**, extended through one complete recovery. Full case elapsed is **15.88 seconds**; actual baseline/active windows are **2.02 / 7.57 seconds**. It reuses the retained debug binaries without further compilation. Peak requested heap is **17,289,083 bytes**. Collapsed peak stacks attribute **5,681,964 bytes** to full-inventory persistence/serialization and SQLite ownership, **5,461,670 bytes** to MQTT snapshot decoding/projection, and **1,325,454 bytes** to automatic-start control. These allocation groups are not production RSS or CPU attribution. Residual allocations at process exit do not establish a continuing leak.

Full-inventory critical commits preserve atomic state/outcome evidence and journal recovery; MQTT snapshots preserve coherent reconciliation. Retain these correctness boundaries while pursuing typed MQTT projection and narrower persistence ownership. The completed batch already avoids a redundant capture-state commit for unsupported/unknown-identity sources, adds no idle capture task or secret cache, and bounds private generations and management waiting. The profile does not establish that further reasonable reductions are exhausted. CPU attribution remains unavailable because this unchanged host denied task-clock access in the preceding retained profile; no CPU-path conclusion is inferred from allocation stacks.

Source/protocol review and evidence preparation continued during the job; no other zeesm compilation or heavy test ran during sampling. Unrelated Docker services remained active. Linux **6.6.114.1 WSL2** is below the selected Linux 6.18 target. Complete connector/device mixes, five repetitions, sustained settling/soak, reference hardware, native security loads and physical recovery remain required. This diagnostic establishes neither full resource acceptance nor 9.5/10 lifecycle or backup/migration acceptance.

## Transmit-power setting resource review

The implementation adds one optional requested scalar per logical network and current-session observed power/capability scalars. It reuses existing bounded configuration, lifecycle and radio workers. There is no idle setting poll or added task. Ember reuses its existing startup parameter response; ESPZB performs one additional read per attach. A differing configured value causes one setter and one readback, while an already matching value avoids writes. Existing configuration persistence and event publication carry the new fields. Signed-integer admission uses bounded scalar arithmetic and the existing JSON traversal.

The measurement recorded commit `c5fc96cfb56747fd45b8b3d82f93a82edfed00a1`, immutable optimized/debug binaries and harness hashes. The workload includes 12 properties per device, API/MQTT, reports, private checkpoint capture, stopped power-setting saves, blank-radio replacement, automatic Start and signed/clamped readback. All 100 cycles pass: 43/33/24 across 50/200/1,000 devices. The largest case uses four networks. This changed workload does not support a before/after performance claim.

| Devices / networks | Median RAM (MiB) | Median CPU (% one core) | Full case elapsed by repetition (s) | Sum (s) |
| --- | ---: | ---: | --- | ---: |
| 50 / 1 | 27.30 | 20.54 | 18.596 / 19.037 / 18.634 | 56.267 |
| 200 / 1 | 43.76 | 45.09 | 19.012 / 19.256 / 19.208 | 57.475 |
| 1000 / 4 | 144.29 | 94.52 | 22.930 / 22.950 / 24.117 | 69.998 |

Each case has three repetitions, 3 s warmup, a requested 5 s baseline and requested 10 s active window. The active window completes its current cycle and, for power testing, two complete passes across all networks. Full monotonic elapsed times include setup, warmup, sampling, verification and teardown. They exclude the shared optimized build of **345.227 s**. No new debug build was required.

- 50 devices: actual baseline windows 5.051 / 5.057 / 5.065 s; active windows 10.168 / 10.633 / 10.226 s.
- 200 devices: actual baseline windows 5.048 / 5.060 / 5.062 s; active windows 10.158 / 10.414 / 10.337 s.
- 1000 devices: actual baseline windows 5.046 / 5.050 / 5.046 s; active windows 12.390 / 12.347 / 13.399 s.

The instrumented debug allocation case uses 200 devices, one repetition, 1 s warmup, requested 2 s baseline and 1 s active sampling, completing both signed/clamped cycles. Actual windows are 2.020 / 14.477 s; full case elapsed is 22.471 s. Peak requested heap is 17,327,100 bytes, distinct from resident RAM. Full inventory persistence accounts for 5,681,988 bytes at that peak, MQTT snapshot creation for 5,462,134, configuration execution for 1,376,157 and automatic-start control for 1,333,778; groups can overlap. The review retains atomic storage and independent consumer snapshots to preserve failure recovery and current observations. These broader persistence/publication paths remain optimization candidates; power control adds no idle polling or periodic writes. No measured reduction is claimed.

CPU execution attribution remains unavailable because task-clock access was denied on this unchanged host; the earlier denial evidence is retained. Sampling ran without another zeesm build or heavy test, although unrelated Docker services may run. The host uses WSL2 Linux 6.6.114.1, below the selected 6.18 target. Complete workloads, reference hardware, five acceptance repetitions, sustained growth/soak, native-radio loads and physical recovery remain required. This diagnostic does not establish 9.5/10 resource, lifecycle or backup/migration acceptance.

## Imported archive validation resource review

Cross-member validation is on demand in the local `backup validate` command and reusable decoder. It adds no daemon task, polling loop, resident cache or dependency. It reuses the streaming encrypted archive reader and logical-record buffer; metadata input is bounded to the existing member limits and cleared after parsing. A single typed application candidate is retained. When portable/native Ember records coexist, two bounded coordinator tables are needed for comparison; the duplicate portable representation is dropped immediately after agreement checks. The public report contains fixed metadata and counts, avoiding a serialized inventory or security-state copy.

This is an ownership/code-path review, not a RAM/CPU measurement or performance-improvement claim. Destination preparation, durable activation and the complete managed restore workload remain unfinished. Measure those completed behaviors together with the prescribed 50/200/1,000-device matrix and allocation/execution review at the restore batch boundary; the existing export measurements do not measure this validator. No additional optimized build or acceptance resource claim is attached to this local-file change.

## Durable Ember backup resource measurements

The diagnostic measures the build inputs committed in `93ee623`. It removes 512 transient join-key requests per capture; permanent key and child tables retain their completeness checks. This is a source-level reduction in radio work. No extra worker, resident cache or recurring task was added. Native-radio restoration remains unfinished.

All nine cases passed, verifying **137 export cycles**: 54/50/33 at 50/200/1,000 devices. Each case has **three sequential repetitions**, **3 seconds warmup**, **5 seconds requested baseline sampling** and **10 seconds requested active sampling**, extended through the current cycle. Samples are 100 ms apart during baseline and 20 ms apart during active work. Complete monotonic case elapsed includes setup, warmup, sampling, verification and teardown. Shared optimized compilation took **344.912 seconds**, separately; existing debug binaries were retained without a new build.

One device uses the independent Ember wire emulator. The other 49/199/999 twelve-property devices report on neighboring emulator networks, with API and MQTT enabled. Only the Ember network runs repeated Stop/export/download/CLI verification/Start. This measures a management loop with two/two/four total networks, not native 50/200/1,000-device meshes or ordinary backup frequency. Broker, emulator and CLI resource use is outside daemon RAM/CPU.

RAM is the median of repetition medians; CPU is the median of repetition averages, as a percentage of one core. Baseline and active phases share the full case time.

| Total devices | Baseline RAM MiB / CPU % | Export-loop RAM MiB / CPU % | Active sampled peak MiB | Full elapsed by repetition, s | Sum elapsed, s | Exports |
| --- | --- | --- | --- | --- | --- | --- |
| 50 | 29.84 / 0.79 | 32.75 / 10.57 | 33.94 | 19.152 / 18.931 / 18.922 | 57.004 | 54 |
| 200 | 45.12 / 3.16 | 51.29 / 21.89 | 53.23 | 19.450 / 19.569 / 19.625 | 58.644 | 50 |
| 1,000 | 96.89 / 13.08 | 144.97 / 56.26 | 149.39 | 21.146 / 21.583 / 21.528 | 64.257 | 33 |

Actual sampling windows remain separate from full case elapsed:

| Total devices | Baseline windows, repetitions 1 / 2 / 3, s | Active windows, repetitions 1 / 2 / 3, s |
| --- | --- | --- |
| 50 | 5.059 / 5.055 / 5.056 | 10.366 / 10.275 / 10.215 |
| 200 | 5.053 / 5.062 / 5.069 | 10.070 / 10.232 / 10.247 |
| 1,000 | 5.052 / 5.046 / 5.045 | 10.523 / 10.799 / 10.784 |

The duration-based harness now performs many more exports than the earlier paced capture. Every additional cycle includes archive encryption, durable operation/inventory writes and connector publication. Raw active CPU/RAM therefore cannot establish a fixed-work improvement or regression against the older diagnostic. Retain the bounded on-demand capture and streaming archive writers. Existing allocation evidence identifies full-inventory persistence and MQTT projection as the major review candidates; their atomicity and reconciliation requirements remain necessary. This change removes requests and keeps those ownership paths, so their retained allocation review is reused rather than repeating instrumentation for unchanged buffers. Further reasonable optimization is not exhausted. CPU execution attribution remains pending after the retained task-clock permission denial.

Source review and documentation continued without another zeesm build or heavy test during sampling; unrelated Docker services may run. Linux 6.6.114.1 WSL2 is below the selected Linux 6.18 target. These are shared-host diagnostics. Native maximum-table/device loads, completed restoration, complete connector mixes, five acceptance repetitions, reference hardware and sustained settling/soak remain unverified; this does not establish 9.5/10 acceptance.

## Native restore writer resource ownership

The Ember writer is an on-demand radio operation sharing the existing ASH/EZSP tasks, indexed-table bounds, 215-byte command payload limit and sequence pacing. It borrows its validated source and constructs only the current command/token buffer; there is no new idle task, background scan, device cache or runtime dependency. Outgoing key buffers are cleared on release. Waiting for transport closure allows immediate reset/readback without fixed sleeps or repeated lease-acquisition retries. The writer requires fresh counter floors supplied by the recovery owner; it does not calculate a guessed safety increment.

Native protocol evidence verifies reconstruction and readback, including the transport handoff. This is an ownership review, not a RAM/CPU measurement. Native checkpoint/counter-freshness and journal integration are still in progress; the writer is not exposed to management consumers. Run one fixed-snapshot 50/200/1,000 recovery matrix and profile review for that connected batch rather than measuring this helper independently. Previous export diagnostics do not establish native-restore consumption or acceptance.

## Native Ember private snapshot resource review

Routine stopped-session capture uses the existing radio, management and SQLite workers. It retains the typed native companion alongside portable state in the bounded current/previous records, without archive encryption, an extra metadata table, a resident secret cache or a polling task. The optional native object is separately allocated only for native snapshots and its owned table capacity is included in queue byte accounting. Export moves the captured object through private retention into the existing streaming writer instead of cloning keys/tables.

A stopped capture uses one reset connection, two bounded security scans and final counter/stopped-state checks, with persisted network parameters replacing a temporary network start. This describes ownership and radio work; it is not a measured speed or memory improvement. Firmware-safe restoration remains unverified. The diagnostic completes all nine cases and verifies 120 export cycles. It measures this capture/retention path alongside the existing export workload.

Each device-count case has **three sequential repetitions**, **3 seconds warmup**, **5 seconds requested baseline sampling** and **10 seconds requested active sampling**, extended through the current cycle. Full monotonic case elapsed includes setup, warmup, sampling, verification and teardown. The shared optimized build took **348.977 seconds**, separately; an earlier isolated build failed because its source snapshot omitted the schema and is retained with its own timing. Existing verified debug binaries were retained without a new compilation.

One device uses the Ember wire fixture; 49/199/999 twelve-property devices report through neighboring emulated networks, with API and MQTT active. Two/two/four total networks run. The active loop repeats Stop, export, download, CLI verification and Start; each cycle now includes automatic private capture as well as explicit encrypted export. RAM is the median of repetition medians, CPU the median of repetition averages as a percentage of one core. Samples are 100 ms apart in baseline and 20 ms during active work. These figures describe the daemon only, excluding broker/emulator/CLI costs.

| Total devices | Baseline RAM MiB / CPU % | Active RAM MiB / CPU % | Active sampled peak MiB | Full elapsed by repetition, s | Sum elapsed, s | Exports |
| --- | --- | --- | --- | --- | --- | --- |
| 50 | 29.73 / 0.79 | 32.88 / 11.50 | 34.30 | 18.705 / 18.702 / 19.295 | 56.703 | 46 |
| 200 | 44.89 / 2.96 | 51.56 / 23.02 | 52.32 | 19.766 / 19.884 / 19.850 | 59.500 | 45 |
| 1,000 | 96.36 / 12.69 | 139.68 / 60.11 | 149.96 | 21.158 / 20.884 / 21.807 | 63.850 | 29 |

Actual windows remain distinct from full case elapsed:

| Total devices | Baseline windows, repetitions 1 / 2 / 3, s | Active windows, repetitions 1 / 2 / 3, s |
| --- | --- | --- |
| 50 | 5.055 / 5.053 / 5.046 | 10.002 / 10.034 / 10.638 |
| 200 | 5.059 / 5.058 / 5.062 | 10.410 / 10.470 / 10.440 |
| 1000 | 5.045 / 5.050 / 5.044 | 10.298 / 10.126 / 10.944 |

The retained earlier allocation profile identifies full-inventory persistence and MQTT projection as dominant allocation groups. Those paths remain unchanged and their review is reused. The new native companion has bounded indexed tables and explicit queue accounting; two temporary scan values exist only during capture. Keep atomic storage and independent connector observations; no improvement claim follows from source inspection or changing cycle counts. Native maximum-table allocation measurement and CPU execution attribution remain pending, including the earlier task-clock permission limitation.

The UI build/browser checks overlapped optimized compilation and completed before sampling. Documentation and source review continued during sampling, with no other zeesm build or heavy test; unrelated Docker services may run. Linux 6.6.114.1 WSL2 is below the selected Linux 6.18 target. This is a management diagnostic, not a fixed-work comparison, normal-frequency backup measurement or reference-hardware acceptance. Native device loads, live capture, managed restore, full connector mixes, five acceptance repetitions and soak/physical validation remain required. No 9.5/10 claim is made.

## Live coordinator snapshot resource review

Routine `network.backup` retains one coordinator snapshot on the existing SQLite worker. It clones only the selected network/settings, borrows the active Ember link and atomically saves the snapshot plus its operation receipt. It does not clone or reserialize the application inventory, create an archive, encrypt data, restart a radio or add an idle task/cache. One small session handle and epoch identify the owning connection. The two bounded security scans are temporary; indexed-table capacities and checkpoint/queue/storage budgets remain enforced.

Foreground requests retain eight queue slots and 32 reusable sequence IDs. Background capture waits only while active and under its deadline; it uses the existing transport queue. Counting reusable IDs samples the monotonic clock once per request rather than once per slot. These are ownership/work reductions in the routine path, not measured improvements over an equivalent earlier workload. The encrypted-export workload includes additional work and cannot establish a direct speed/RAM comparison.

Retained raw samples, source/binary hashes and allocation evidence verify **90 live captures** in three sequential repetitions per 50/200/1,000-device case. One device uses the Ember wire fixture; 49/199/999 twelve-property devices report through neighboring emulator networks, with API and MQTT active. The standard resource profile runs two/two/four networks. All remain ready during each measured capture.

Each repetition uses **3 seconds warmup**, **5 seconds requested baseline sampling** and **10 seconds requested active sampling**, extended through the current capture. Full monotonic case elapsed includes setup, warmup, sampling, verification and teardown. The shared optimized build took **347.747 seconds**, separately. RAM is the median of repetition medians; CPU is the median of repetition averages, as a percentage of one core. Figures describe the daemon, excluding fixture and broker consumption.

| Total devices | Baseline RAM MiB / CPU % | Active RAM MiB / CPU % | Active sampled peak MiB | Full elapsed by repetition, s | Sum elapsed, s | Captures |
| --- | --- | --- | --- | --- | --- | --- |
| 50 | 30.29 / 0.59 | 31.10 / 2.85 | 31.66 | 19.513 / 19.589 / 19.489 | 58.592 | 30 |
| 200 | 45.68 / 2.77 | 47.59 / 4.53 | 49.37 | 20.072 / 20.099 / 20.151 | 60.322 | 30 |
| 1,000 | 100.00 / 13.67 | 100.76 / 15.97 | 102.73 | 21.641 / 21.523 / 21.666 | 64.830 | 30 |

Actual sampling windows are separate from full case elapsed:

| Total devices | Baseline windows, repetitions 1 / 2 / 3, s | Active windows, repetitions 1 / 2 / 3, s |
| --- | --- | --- |
| 50 | 5.047 / 5.050 / 5.058 | 10.854 / 10.962 / 10.871 |
| 200 | 5.060 / 5.052 / 5.055 | 10.835 / 10.811 / 10.865 |
| 1,000 | 5.051 / 5.049 / 5.056 | 10.773 / 10.759 / 10.853 |

A separate **200-device allocation profile**, **one repetition**, uses **1 second warmup**, **2 seconds requested baseline** and **1 second requested active sampling**. Full case elapsed and the single-repetition sum are **9.310 seconds**; actual baseline/active windows are **2.020 / 1.034 seconds**, with two verified captures. It reuses retained debug binaries with no new compilation; earlier incremental build times are in validation evidence. The 50- and 1,000-device allocation profiles were not run.

Peak requested heap is **16,907,764 bytes**, not production RSS. Inclusive collapsed peak stacks attribute **4,151,955 bytes** to MQTT projection and **2,425,357 bytes** to storage/SQLite. Startup is included, so this does not isolate snapshot allocations or establish native maximum-table costs. The routine path removes inventory/archive work from each capture while retaining atomic storage, bounded temporary security records and foreground transport capacity. Existing MQTT/inventory ownership remains a candidate for further measured reduction. CPU execution attribution remains pending after the retained same-host task-clock permission denial; no new CPU-profile result is claimed. Residual allocations at process exit do not establish a continuing leak.

Documentation, source review and the small terminal-outcome fix proceeded during the fixed-source job. The fix only preserves an already terminal operation after a late worker error; the measured successful capture path is unchanged, and focused final-source tests pass separately. No zeesm compilation or heavy test overlapped sampling/profiling. Other host services may run. Linux 6.6.114.1 WSL2 is below the selected Linux 6.18 target. The repeated one-device native capture workload is diagnostic, not normal backup frequency, a comparison against encrypted exports, full native 50/200/1,000-device coverage, reference-hardware acceptance or a 9.5/10 result.

## Automatic refresh resource review

Automatic coordinator refresh reuses the existing actor, management worker, SQLite connection and live Ember transport. Scheduling retains one bounded record per configured supported network and one active cancellation channel. Ordinary reports never mark a backup dirty. The event path checks network state without cloning or locking a radio lease; final capture admission rechecks ownership. Completed outcomes are read from compact operation metadata instead of retaining full operation bodies. Existing snapshot deduplication avoids storing unchanged security payloads twice.

Retained raw samples, source archive, binary hashes and allocation evidence measure committed source `bf7d3e2` (a `git archive`). The first prepared snapshot omitted `schemas/` and failed to compile after 26.7 seconds; that attempt is retained locally and produced no measurement. The matrix runs **three sequential repetitions** of 50/200/1,000 total devices: one Ember wire-fixture device plus 49/199/999 twelve-property devices on neighboring emulator networks, with API and MQTT active. Every network's automatic snapshot was verified in every case. Each repetition uses **3 seconds warmup**, a **15-second requested capture observation window** and **5 seconds requested steady sampling**. Captures can begin during setup/warmup, so the capture window is not isolated capture cost. The shared optimized build took **367.717 seconds**, separately. RAM is the median of repetition medians; CPU is the median of repetition averages as a percentage of one core, for the daemon only.

| Total devices | Steady RAM MiB / CPU % | Capture window RAM MiB / CPU % | Window sampled peak MiB | Full elapsed by repetition, s | Sum elapsed, s |
| --- | --- | --- | --- | --- | --- |
| 50 | 31.12 / 0.59 | 31.12 / 1.79 | 33.01 | 23.827 / 23.708 / 23.719 | 71.254 |
| 200 | 46.98 / 2.97 | 46.80 / 3.91 | 47.44 | 24.419 / 24.442 / 24.340 | 73.200 |
| 1,000 | 101.57 / 11.89 | 101.57 / 13.44 | 111.39 | 25.963 / 25.950 / 26.107 | 78.021 |

Actual windows were 5.037–5.061 seconds steady and 15.008–15.098 seconds capture across all cases; per-case values are in the manifest. Full monotonic case elapsed includes setup, warmup, sampling, verification and teardown.

A separate **200-device heaptrack profile**, **one repetition**, used **1 second warmup**, **2 seconds requested steady** and **10 seconds requested capture** sampling (actual 2.017 / 10.052 seconds), with full case elapsed and single-repetition sum **18.696 seconds** and two verified snapshots. It reused retained debug binaries without compilation. Peak requested heap is **18.92 MB** including startup, not production RSS. Collapsed peak stacks attribute **5,406,981 bytes** to the MQTT inventory snapshot cache, **2,655,902 bytes** to paged inventory encoding, **2,073,968 bytes** to SQLite row writes and **1,540,473 bytes** to MQTT observation payloads. Refresh scheduling and snapshot code account for about **1.2 KB**. The refresh path needs no reduction; the existing MQTT snapshot ownership remains the largest measured candidate.

These are shared-host WSL2 (Linux 6.6.114.1) diagnostics with only source reading and editing concurrent; the heaptrack job ran after the matrix. They are not reference-hardware acceptance. CPU attribution, native multi-device loads and full connector mixes remain pending.

## Managed Ember recovery resource review

Managed Ember recovery adds no task, cache, dependency or table. Stop, Restart and graceful shutdown perform one deadline-bounded two-request counter read on the owning link before releasing it, and the actor keeps one fixed-size reading (about 32 bytes) per stopping network until the next start discards it. Recovery reuses the existing management executor, recovery journal and SQLite worker. Target inspection is one reset session reading two values and a 16-byte token; it now also precedes every Ember start under the default `restore_blank` policy, adding one short NCP session per start. The writer and readback are the existing bounded native procedures.

The measurement used committed source `59299a7` (a `git archive`) with the same workload, repetitions and windows as the automatic-refresh review. The Ember fixture network now starts through native inspection. The shared optimized build took **347.251 seconds**, separately. No Cargo, test or browser job overlapped the build or sampling.

| Total devices | Steady RAM MiB / CPU % | Capture window RAM MiB / CPU % | Window sampled peak MiB | Full elapsed by repetition, s | Sum elapsed, s |
| --- | --- | --- | --- | --- | --- |
| 50 | 30.50 / 0.60 | 30.48 / 1.72 | 30.50 | 23.836 / 23.913 / 23.821 | 71.570 |
| 200 | 47.18 / 2.58 | 47.03 / 3.72 | 47.46 | 24.295 / 24.324 / 24.375 | 72.994 |
| 1,000 | 105.96 / 11.31 | 105.96 / 13.57 | 109.39 | 25.824 / 25.809 / 25.836 | 77.469 |

Actual windows were 5.036–5.058 seconds steady and 15.013–15.081 seconds capture. Results stay within the run-to-run spread of the preceding review; its 1,000-device steady medians ranged from 98.0 to 111.4 MiB across repetitions. No reduction or regression is claimed. The later `c82fa4b` change only adds a pre-intent refusal on the recovery path, which this workload does not exercise. Recovery itself (inspection, blank-radio write and readback) is not part of this steady matrix; it is bounded by the operation deadline and exercised by E2E, and a timed recovery workload with native multi-device tables remains pending. No new allocation profile was run for this batch because it adds no retained ownership beyond the fixed-size reading above.

## Device OTA resource review

A firmware update adds one job task per network with a four-slot request channel, the open staged image (no in-memory copy) and one block read of at most 48 bytes per reply on the blocking pool. Validation streams the file once through SHA-256 in 64 KiB reads. The artifact lease pins the file and holds one transfer slot for the job's lifetime. Block replies are limited to five per second per network. No table, cache or idle timer exists while no update runs.

The measurement used committed source `e32a9b4` (a `git archive`) with `tools/measure_ota.py`: **three sequential repetitions** at 50/200/1,000 total devices, one Ember wire fixture plus 49/199/999 twelve-property devices on neighboring emulator networks, API and MQTT active. Each repetition uses **3 seconds warmup** and **5 seconds requested steady sampling**, then stages, validates and transfers a 4,158-byte OTA file to an emulated device through version confirmation and the follow-up re-interview submission. The shared optimized build took **349.547 seconds**, separately. No Cargo, test or browser job overlapped the build or sampling.

| Total devices | Steady RAM MiB / CPU % | OTA window RAM MiB / CPU % | Window sampled peak MiB | Window growth MiB | OTA windows, s | Full elapsed by repetition, s | Sum elapsed, s |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 50 | 30.31 / 0.59 | 31.20 / 1.26 | 32.62 | 1.75 | 17.452 / 17.437 / 17.447 | 26.076 / 26.090 / 26.128 | 78.293 |
| 200 | 45.20 / 2.57 | 45.97 / 3.32 | 48.35 | 3.15 | 17.470 / 17.488 / 17.464 | 26.786 / 26.863 / 26.811 | 80.460 |
| 1,000 | 112.39 / 9.53 | 113.18 / 13.22 | 125.23 | 12.84 | 17.576 / 17.694 / 17.532 | 28.415 / 28.389 / 28.457 | 85.261 |

Actual steady windows were 5.039–5.057 seconds. A **200-device heaptrack profile**, **one repetition**, used **1 second warmup** and **2 seconds requested steady** sampling (actual 2.016 seconds) and an 18.047-second OTA window, with full case elapsed and single-repetition sum **26.144 seconds**, reusing retained debug binaries without compilation. Peak requested heap is **20.29 MB** including startup. OTA code accounts for about **3.3 KB** at peak. The window's transient comes from the existing re-interview commit: the full inventory clone (1,695,440 bytes), SQLite row writes (3,419,064 bytes) and bounded record encoding (2,359,296 bytes), beside the MQTT inventory snapshot (3,628,561 bytes). The OTA path needs no reduction. Committing only the changed device after an interview, instead of cloning and writing the whole inventory, remains the measured reduction candidate and explains the larger 1,000-device growth. A first 1,000-device heaptrack attempt did not reach readiness within the harness's 30-second limit under instrumentation and produced no measurement; its log is retained.

These are shared-host WSL2 (Linux 6.6.114.1) diagnostics with one OTA client, not physical devices, RF timing or acceptance. CPU attribution remains pending.

## Automatic device setup resource review

Setup jobs are runtime state bounded by the inventory (one small record per pending device); the durable outcome adds one `profile@version` record per device. Each network runs one setup operation at a time, so a bulk setup is a sequence of ordinary `binding.set` and `reporting.configure` operations with their usual durable commits.

`tools/measure_setup.py` runs each device count twice per repetition: setup disabled, and the default enabled setup on default switch/temperature emulator fixtures, 250 devices per emulator network, API and MQTT active. **Three sequential repetitions**, **3 seconds warmup**, a **70-second settle** after readiness or setup completion (beyond the 60-second replay retention) and **5 seconds requested steady sampling**. Optimized shared builds took 369.5 seconds (`712b5c8`) and 361.0 seconds (`79f6dd3`). RAM is the median steady RSS; CPU is percent of one core in the steady window; the setup window spans process start to the last setup operation.

| Commit | Devices | Disabled RAM MiB / CPU % | Enabled RAM MiB / CPU % | Enabled startup peak MiB | Setup windows, s | Case elapsed by repetition, s (disabled ; enabled) | Sum elapsed, s (disabled ; enabled) |
| --- | ---: | --- | --- | --- | --- | --- | --- |
| 712b5c8 | 50 | 21.2 / 0.4 | 24.2 / 0.59 | 23.7 | 3.2 / 3.2 / 3.2 | 78.4 / 78.4 / 78.4 ; 81.4 / 81.4 / 81.4 | 235.1 ; 244.2 |
| 712b5c8 | 200 | 25.2 / 1.98 | 31.6 / 2.37 | 31.6 | 7.2 / 7.3 / 8.4 | 78.4 / 78.4 / 78.4 ; 85.5 / 85.5 / 86.6 | 235.2 ; 257.5 |
| 712b5c8 | 1,000 | 39.1 / 10.88 | 62.3 / 10.28 | 62.3 | 69.2 / 64.7 / 65.6 | 78.6 / 78.6 / 78.6 ; 147.6 / 143.1 / 143.9 | 235.7 ; 434.6 |
| 79f6dd3 | 50 | 21.6 / 0.59 | 24.6 / 0.6 | 23.9 | 4.4 / 3.2 / 4.2 | 78.3 / 78.4 / 78.4 ; 82.7 / 81.4 / 82.4 | 235.1 ; 246.4 |
| 79f6dd3 | 200 | 25.6 / 1.59 | 31.0 / 2.37 | 31.0 | 7.3 / 7.3 / 13.7 | 78.4 / 78.4 / 79.5 ; 85.5 / 85.5 / 92.0 | 236.3 ; 262.9 |
| 79f6dd3 | 1,000 | 40.3 / 12.08 | 56.1 / 10.5 | 57.6 | 60.0 / 61.3 / 64.5 | 78.6 / 78.6 / 78.6 ; 138.3 / 139.6 / 142.8 | 235.8 ; 420.7 |

An earlier `96481e7` matrix without the settle interval found a 30-second start delay (setup admission refused while networks attached consumed retry backoff) that `712b5c8` removed. A **200-device heaptrack profile** of `712b5c8`, **one repetition** per case with the same warmup, settle and steady durations, reused retained debug binaries without compilation: setup raised peak heap from 6.71 MB to 9.16 MB and allocation calls from 0.74 million to 6.32 million. The dominant calls were `serde_json` map clones from whole-inventory copies in binding intent admission and completion, two per durable step. `79f6dd3` hands the committed candidate back from storage instead of cloning it again and calls `malloc_trim` once after a setup burst on glibc builds. At 1,000 devices the retained setup cost fell from 23.2 to 15.8 MiB and the setup window by about 5 seconds; at 50 and 200 devices the change is within run-to-run variation. The remaining full-inventory copy and serialization per durable binding step is the next reduction candidate, and the remaining retained RAM at 1,000 devices is not yet attributed.

The last `79f6dd3` repetition overlapped an incremental test build and a browser run (from the 200-device enabled case onwards), so its timings are diagnostic only. These are shared-host WSL2 (Linux 6.6.114.1) glibc diagnostics, not musl release builds, physical devices or acceptance. Evidence: first matrix, settled matrix and profile, reduced matrix.

## musl release resource comparison

Release builds use static musl. Retained A/B evidence builds commit `3d500b8` with identical features both ways (`cargo build` for glibc, `cargo zigbuild` for x86-64 musl) and runs the automatic-refresh workload with the same glibc emulators. Passes alternate glibc and musl three times; each pass is one repetition of 50/200/1,000 devices with **3 seconds warmup**, **5 seconds requested steady** and **15 seconds requested capture** sampling. The glibc build took **424.6 seconds** and the musl build **468.1 seconds**, separately. No other Cargo, test, browser or measurement job ran.

| Devices | Library | Steady RSS MiB / CPU % | Anonymous / file-backed MiB | Capture RSS MiB / CPU % | Full elapsed by repetition, s | Sum, s |
| --- | --- | --- | --- | --- | --- | --- |
| 50 | glibc | 29.50 / 0.79 | 11.72 / 17.47 | 29.48 / 2.13 | 23.744 / 23.641 / 23.684 | 71.069 |
| 50 | musl | 22.55 / 0.99 | 7.77 / 14.78 | 22.51 / 2.40 | 23.812 / 23.780 / 23.774 | 71.366 |
| 200 | glibc | 46.71 / 3.16 | 29.22 / 17.87 | 46.55 / 4.06 | 24.344 / 24.389 / 24.369 | 73.102 |
| 200 | musl | 33.96 / 3.17 | 19.09 / 14.87 | 33.80 / 4.65 | 24.157 / 24.609 / 24.225 | 72.991 |
| 1,000 | glibc | 100.01 / 14.25 | 82.29 / 17.72 | 100.01 / 15.06 | 25.987 / 25.819 / 26.005 | 77.810 |
| 1,000 | musl | 73.90 / 16.44 | 59.04 / 14.86 | 73.83 / 16.75 | 27.887 / 27.665 / 27.531 | 83.083 |

Actual windows were 5.044–5.079 seconds steady and 15.006–15.093 seconds capture. musl lowers anonymous memory by 34%, 35% and 28% at 50, 200 and 1,000 devices, and file-backed memory by about 3 MiB because no shared libraries are mapped. Steady CPU rises by up to about 2.2 points (15% relative at 1,000 devices) and the 1,000-device case takes about 1.8 seconds longer, consistent with musl's simpler allocator. glibc's per-thread arenas under the multi-threaded runtime are the likely source of its larger heap; this comparison does not isolate that cause. Static musl remains the selected release target. An alternative allocator or glibc arena limits would need their own measurement before any change.

These are shared-host WSL2 diagnostics for x86-64 only; AArch64 and ARMv7 resource use was not measured.

## Battery planner resource design

The planner keeps no history in RAM. Each observation checks whether its property is `battery` on a capability declaring a percentage; only those readings parse the previous reading's timestamp to find the first reading of the UTC day. The day's first readings wait in one queue of 24-byte entries, at most one per device and day and at most twice the device capacity while storage fails, and leave it at the next 30-second checkpoint, a planner request or shutdown. Storage keeps at most 90 rows per device and 90 times the device capacity in total.

A planner request reads the authorized devices' history in storage jobs of 32 devices, so operation admission and checkpoints run between jobs, and the application actor keeps serving reports while it waits. Per device the storage thread holds at most 90 samples and 4,005 pairwise slopes (about 32 KiB) and two linear-time median selections. The estimates (24 bytes per device, about 24 KiB at 1,000 devices) are charged to actor admission, and the frozen listing to the shared snapshot byte pool. One estimate is prepared at a time. The storage cost estimate is in [Performance](performance.md#runtime-limits). No RAM, CPU or disk figure for the planner has been measured; its 50/200/1,000-device review is pending with the next resource review of this batch.

## Runtime summary resource review

`GET /api/v1/runtime` (also MCP `runtime_summary` and the MQTT `runtime` request) is computed per request from state the daemon already holds and from `/proc`; it starts no task or timer. Its retained state is one timestamp per network (when it last became ready), the previous request's CPU reading for the recent-CPU figure and the latest memory parts, which a request more than 30 seconds after the last measurement counts again across the inventory, operation index and replay ring. The data figures come from the `zeesm` program's counting allocator, which adds one atomic update to every allocation, release and resize; SQLite allocates through it with an 8-byte header per allocation. Neither the walk's time at 1,000 devices nor the allocator's CPU cost has been measured.

A targeted diagnostic on the glibc release build (`cargo build --release`, **364 seconds**, separately) used the coordinator emulator with two devices, API only, **one repetition**: **5 seconds warmup**, then the median of **10 seconds** of 100 ms RSS samples, **300 summary requests** over **15.77 seconds**, and another **10-second** median. Full case elapsed was **41.09 seconds**. Idle RSS was **23,380 KiB** before and **23,488 KiB** after the requests (+108 KiB, about 0.5%); peak RSS matched each median. Responses were at most 1,141 bytes. The single repetition does not distinguish allocator retention from growth, and the 50/200/1,000-device matrix for this batch remains pending. Raw result and harness.

## Vendor batch resource review

`vendor-batch-dfde4d4` ran `tools/measure_load.py` on the glibc release build of `dfde4d4` (compilation time not recorded) with the twelve-property standard-profile emulator workload, API only. **Three sequential repetitions** per size, **5 seconds warmup**, then **60 seconds** of reports-only sampling followed by **60 seconds** of reports plus switch commands. No other Cargo, test or measurement job ran. Each case covers setup, warmup, both sampling windows, verification and teardown.

| Devices | Profile | Case elapsed by repetition, s | Sum, s | Reports-only RSS MiB / CPU % / MiB written | Reports + commands RSS MiB / CPU % / MiB written | Verified actuations |
| ---: | --- | --- | ---: | --- | --- | ---: |
| 50 | compact | 125.6 / 125.6 / 125.5 | 376.7 | 29.2 / 3.35 / 233 | 29.4 / 0.72 / 4 | 60 per repetition |
| 200 | compact | 125.9 / 125.9 / 125.9 | 377.6 | 37.3 / 44.05 / 4,625 | 37.8 / 2.18 / 8 | 120 per repetition |
| 1,000 | standard | 130.2 / 130.2 / 130.2 | 390.6 | 98.4 / 81.85 / 10,746 | 100.4 / 72.32 / 9,038 | 600 per repetition |

Values are medians across repetitions; MiB written is the process `write_bytes` difference over the window. The reports-only window is not a reports cost: per-second samples show 50–200 MiB/s of writes and 40–80% CPU starting at readiness, lasting about 4 seconds at 50 devices and about 45 seconds at 200, and still running after two minutes at 1,000. Once it ends, reports and commands cost 0.7–2.2% CPU and a few MiB of writes per minute. A 200-device debug probe (one run each, 30 and 25 seconds after readiness) attributes the burst to automatic device setup: `binding.set` admission and completion each commit the whole inventory as one 1.45 MB row at 200 devices (resources 0.88 MB, state 0.46 MB, descriptors 0.10 MB, bindings 0.02 MB), plus WAL and checkpoint copies, so a burst writes O(devices²) bytes; `reporting.configure` commits only its operation. This is the full-inventory copy per durable setup step identified in the [device setup review](#automatic-device-setup-resource-review); its write volume, gigabytes for a few hundred freshly attached devices, is a flash-wear problem as well as a CPU one. Reducing it is the next resource change. These are shared-host WSL2 glibc diagnostics, not musl release builds, reference hardware or acceptance.

## Inventory entry storage resource review

`entry-storage-9d1c1e6` repeats the [vendor batch](#vendor-batch-resource-review) workload on `9d1c1e6`, where each commit writes only changed inventory entries: `tools/measure_load.py`, twelve-property standard-profile emulator devices, API only, **three sequential repetitions** per size, **5 seconds warmup**, **60 seconds** reports-only and **60 seconds** reports plus commands. The release build took **982 seconds** (separately) and had to use four codegen units instead of one: the single-unit build of the zeesm crate exceeds the 4 GB Docker VM (killed at 3.1 GiB), while four units peaked at 2.4 GiB at `9d1c1e6`. The same four-unit release build no longer fits 2,560 MiB: at edd676f it was killed there and peaked at 2,854 MiB in a 3,584 MiB container ([build memory](#build-memory)). Idle trial and hardware instances ran beside it; no build, test or other measurement did.

| Devices | Case elapsed by repetition, s | Sum, s | Reports-only RSS MiB / CPU % / MiB written | Reports + commands RSS MiB / CPU % / MiB written | Verified actuations |
| ---: | --- | ---: | --- | --- | ---: |
| 50 | 125.6 / 125.6 / 125.6 | 376.8 | 31.2 / 3.88 / 27 | 31.3 / 0.67 / 3 | 60 per repetition |
| 200 | 125.9 / 125.9 / 125.9 | 377.7 | 39.5 / 46.58 / 133 | 39.9 / 2.05 / 8 | 120 per repetition |
| 1,000 | 129.6 / 130.6 / 130.2 | 390.5 | 95.0 / 87.52 / 130 | 96.5 / 84.22 / 189 | 600 per repetition |

Writes during the post-start setup burst fall by 88%, 97% and 99% (233 → 27, 4,625 → 133 and 10,746 → 130 MiB in the first window at 50, 200 and 1,000 devices), from 50–200 MiB/s to 2–8 MiB/s. CPU does not fall: the burst still lasts about 5 seconds at 50 devices and about 41 at 200, and is still running after two minutes at 1,000, at 40–90% of one core. Each durable setup step still clones and serializes the whole inventory before the changed entries are found; the codegen-unit difference may account for a few points. RSS is within 2.2 MiB of the vendor batch (higher at 50 and 200 devices, by the per-entry fingerprints of up to a few hundred kilobytes and allocator variation; 3.4 MiB lower at 1,000). Avoiding the whole-inventory clone and serialization per durable step is the next CPU reduction. These are shared-host WSL2 glibc diagnostics, not musl release builds, reference hardware or acceptance.

## Inventory sections resource review

`inventory-sections-cf53683` repeats the [entry storage](#inventory-entry-storage-resource-review) workload on main `cf53683`, which shares unchanged inventory sections between the live inventory and each commit and skips them when writing, after 247 further commits of features: `tools/measure_load.py`, twelve-property standard-profile emulator devices, API only, **three sequential repetitions** per size, **5 seconds warmup**, **60 seconds** reports-only and **60 seconds** reports plus commands. It reused the release binaries built for the connector review (four codegen units, no build time attributed here). That binary also carries the six radio drivers (41,028,696 bytes against 37,453,848 for `9d1c1e6`), so file-backed RSS is higher for code that never runs; anonymous RSS compares the two runs more fairly. The run used a 1 GiB container with no build, test or other measurement; the hardware instance ran beside it with two networks over a VPN, and a sensor may have been re-interviewed on it meanwhile, so the context is recorded as unclassified rather than uncontended.

| Devices | Case elapsed by repetition, s | Sum, s | Reports-only RSS MiB / anonymous MiB / CPU % / MiB written | Reports + commands RSS MiB / CPU % / MiB written | Verified actuations |
| ---: | --- | ---: | --- | --- | ---: |
| 50 | 125.6 / 125.6 / 125.6 | 376.8 | 33.8 / 7.7 / 2.00 / 24 | 34.0 / 0.65 / 3 | 60 per repetition |
| 200 | 125.9 / 125.9 / 125.9 | 377.7 | 40.4 / 14.3 / 23.73 / 121 | 40.5 / 2.10 / 9 | 120 per repetition |
| 1,000 | 130.4 / 129.6 / 129.4 | 389.4 | 78.7 / 52.5 / 85.48 / 150 | 78.8 / 80.70 / 199 | 600 per repetition |

All nine cases took 1,143.9 seconds. Against `9d1c1e6` (medians, reports-only): anonymous RSS falls by 0.5, 2.5 and 20.0 MiB (8.2 → 7.7, 16.8 → 14.3, 72.5 → 52.5) and total RSS at 1,000 devices by 16.3 MiB (95.0 → 78.7), consistent with commits no longer cloning unchanged sections; total RSS at 50 and 200 devices is 2.6 and 0.9 MiB higher, within the larger binary's file-backed pages. The 200-device setup burst halves its CPU share in the first window (46.6% → 23.7%) and writes stay at the entry-storage level. At 1,000 devices the post-start setup work still runs at 80–85% of one core through both windows; this diagnostic does not attribute that CPU, and an execution profile of the setup burst is the next step before further reductions. Other changes since `9d1c1e6` also affect these numbers, so the difference is not attributed to sections alone. These are shared-host WSL2 glibc diagnostics, not musl release builds, reference hardware or acceptance.

Since then the per-entry write cache is keyed by each entry's stamp, so an unchanged entry costs one lookup and keys are hashed only for changed entries, and bindings are written per entry like observations. Its CPU and RAM effect is unmeasured; no profile or matrix has run on it.

## Connector switching resource review

`connectors-cf53683` measures what the optional connectors cost and what switching them off returns, with `tools/measure_connectors.py` on main `cf53683` release builds (four codegen units, two jobs; built separately by the integration batch, so no build time is attributed here). The full binary (41,028,696 bytes) has `ui`, `mqtt`, `mcp` and the six radio drivers; the headless binary (34,580,408 bytes) has the radio drivers only. Each case starts one emulator network with one-property devices, waits for readiness, then samples once per second: **one repetition**, **10 seconds warmup**, **30 seconds sampling**. Cases: *off* (full binary, all connectors off), *on* (web UI serving, MQTT connected to a local Mosquitto broker, MCP HTTP enabled without clients), *switched off* (started like *on*, then `configuration.connectors.set` turns MQTT and MCP off live after a further 10-second warmup; the web UI stays on), *headless* (headless binary). They ran sequentially in one container capped at 1 GiB; the only other running container was the idle hardware instance with two networks over a VPN.

| Devices | Case elapsed off / on / switched off / headless, s | Sum, s | RSS MiB off / on / switched off / headless | Anonymous RSS MiB off / on / switched off / headless | CPU % off / on / switched off / headless |
| ---: | --- | ---: | --- | --- | --- |
| 50 | 40.2 / 40.9 / 51.8 / 40.2 | 173.1 | 31.2 / 33.4 / 34.0 / 27.5 | 5.2 / 5.6 / 6.0 / 5.0 | 0.00 / 0.00 / 0.00 / 0.00 |
| 200 | 40.2 / 40.9 / 51.8 / 40.2 | 173.1 | 32.5 / 35.6 / 36.5 / 29.2 | 6.9 / 8.3 / 8.6 / 6.6 | 0.07 / 0.00 / 0.00 / 0.03 |
| 1,000 | 40.4 / 40.9 / 51.8 / 40.3 | 173.4 | 45.1 / 53.1 / 53.4 / 41.0 | 19.6 / 25.9 / 25.9 / 19.0 | 15.1 / 20.4 / 5.9 / 17.6 |

All twelve cases took 519.6 seconds. Findings:

- Enabled connectors cost 2.2, 3.1 and 8.0 MiB RSS at 50, 200 and 1,000 devices; the MQTT device projection and broker session account for the growth with device count. Starting with a connector off avoids that cost.
- Switching connectors off while running stops their sessions, routes and CPU work (MQTT sessions drop to zero and the status reads off), but RSS does not fall: memory they already used stays with the process allocator (anonymous RSS is unchanged) until the daemon restarts. The *switched off* sample is also taken 10 seconds later than the others, so its lower CPU at 1,000 devices mostly reflects the finished start-up burst, not the switch; at 1,000 devices every case was still settling start-up work.
- Leaving connectors out of the build saves a further 3.3–4.1 MiB RSS, almost all file-backed program pages (anonymous RSS differs by 0.2–0.6 MiB), and 6.4 MB of executable size.

The [connector memory release review](#connector-memory-release-review) measures the release added afterwards. These cf53683 results are glibc builds. These are single-repetition shared-host WSL2 glibc diagnostics with idle connectors (no MQTT traffic beyond start-up publication, no MCP or UI clients), not reference hardware or acceptance.

## Connector memory release review

`connector-release-d0d5bb2` repeats the [connector switching](#connector-switching-resource-review) cases on `d0d5bb2`, where a live switch-off waits for the stopped MQTT sessions to drop and then trims the glibc allocator once; musl builds only wait. Both release builds use four codegen units and one job: glibc `cargo build` (40,369,368 bytes, **1,230 seconds**) and x86-64 static musl `cargo zigbuild` in `zeesm-release-builder:1.90` (37,379,456 bytes, **1,266 seconds**), built separately. The musl daemon runs beside the glibc emulator. Each case: **one repetition**, **10 seconds warmup**, **30 seconds sampling**; *released* starts with the web UI, MQTT and MCP on, samples once after a further 10 seconds (shown as "before"), switches MQTT and MCP off live, waits 10 seconds and samples. All 18 cases ran sequentially in one 1 GiB container; the only other running container was the idle hardware instance.

| Devices | Library | Case elapsed off / on / released, s | RSS MiB off / on / before / released | Anonymous RSS MiB off / on / released | CPU % off / on / released |
| ---: | --- | --- | --- | --- | --- |
| 50 | glibc | 40.2 / 41.3 / 52.0 | 31.1 / 33.0 / 32.2 / 33.3 | 5.2 / 5.6 / 5.7 | 0.00 / 0.00 / 0.00 |
| 50 | musl | 40.2 / 40.9 / 51.4 | 25.0 / 27.1 / 27.1 / 27.6 | 3.0 / 3.5 / 3.4 | 0.00 / 0.00 / 0.00 |
| 200 | glibc | 40.2 / 40.9 / 51.7 | 32.4 / 35.4 / 35.1 / 36.5 | 6.9 / 8.3 / 8.5 | 0.03 / 0.03 / 0.00 |
| 200 | musl | 40.2 / 40.9 / 51.6 | 26.6 / 29.7 / 29.7 / 29.7 | 4.6 / 6.1 / 5.5 | 0.00 / 0.00 / 0.00 |
| 1,000 | glibc | 40.4 / 40.9 / 52.1 | 44.6 / 52.5 / 49.7 / 50.6 | 19.8 / 25.5 / 23.2 | 16.6 / 20.0 / 2.5 |
| 1,000 | musl | 40.4 / 41.0 / 51.9 | 36.6 / 44.2 / 41.7 / 41.1 | 15.0 / 21.0 / 16.9 | 37.4 / 37.7 / 18.4 |

The glibc cases took 399.6 seconds and the musl cases 398.6 seconds (798.2 in total). Findings:

- The release returns little measurable memory. Resident memory after a live switch-off stays within about 1 MiB of the sample just before it, and above the never-enabled *off* case, on both libraries.
- Most of what enabled connectors add at 50 and 200 devices is file-backed program pages (anonymous RSS differs by 0.4–1.5 MiB). Those clean pages stay resident after a switch-off but the kernel can reclaim them under memory pressure; neither the trim nor a library change returns them.
- At 1,000 devices anonymous memory after a switch-off is lower than in the *on* case (a separate run; no anonymous sample was taken just before the switch): by 2.2 MiB on glibc (25.5 → 23.2, against 19.8 never enabled) and by 4.1 MiB on musl (21.0 → 16.9, against 15.0), where mallocng returns freed memory without a trim. The 1,000-device samples still include start-up work, so their CPU and part of the RSS movement come from timing rather than the switch.
- An already open MCP HTTP connection keeps the replaced router, and the state it references, until that connection closes; the trim does not wait for it.

Restarting with a connector off remains the way to remove its whole cost. The trim is kept because it costs one bounded call per switch-off and returns heap glibc would otherwise retain. musl static release builds use 7–8 MiB less RSS than glibc in every case. These are single-repetition shared-host WSL2 diagnostics, not reference hardware or acceptance.

## Slow reconnection idle review

`slow-reconnect-idle-227d3eb` measures what a network costs while it retries a lost coordinator every 5 minutes, against the same daemon after Stop. The debug build of `227d3eb` (no separate compilation) runs with one Z-Stack emulator network and no devices, a 10-second limit and the test interval shortened to 12 seconds, so the attempts are counted rather than waited for. **One repetition**: 20 seconds warmup, 60 seconds ready, then the emulator is killed, and after the network reports `retrying_slowly` **120 seconds** of slow attempts and, after Stop and 5 seconds, **120 seconds** stopped; the case took **335.9 seconds**. It ran in a 1 GiB container beside the idle hardware instance, with no build, test or other measurement.

Ten slow attempts used 0.04 CPU seconds in total, about 4 ms each, against none while stopped, and RSS stayed at 64.3 MiB (66.5 MiB after Stop; the difference is allocator timing, not retained work). At the real 5-minute interval that is about 0.0013% of one core per waiting network, and nothing is allocated between attempts beyond the worker that a running network already owns. No reduction is warranted. A debug build overstates the per-attempt CPU of a release build; this is a WSL2 diagnostic, not reference hardware or acceptance.



## Resource profile removal review

`idle-profiles-windows.json` compares the two former resource profiles idle on the Windows double-click program `zeesm-20261007-build_63abe50f.exe` (release, four codegen units, `x86_64-pc-windows-gnu`; no separate compilation). Each case started the program on a fresh data folder with the web UI on, no network or device, signed in once, then sampled the working set and private (commit) bytes every 2 seconds. **Two repetitions per profile**, alternating, sequential: **20 seconds warmup and 20 seconds sampling** per case; each case took **40.6 seconds** from start to process exit, **162.4 seconds** for the four cases. The Windows instance under test and Chrome were running idle beside it; no build, test or other measurement ran.

| Profile | Working set median, MiB | Private bytes median, MiB |
| --- | --- | --- |
| Compact | 18.52 / 18.54 | 2.63 / 2.66 |
| Standard | 18.66 / 18.58 | 2.80 / 2.72 |

Compact saved 0.06–0.14 MiB of working set and 0.06–0.17 MiB of private bytes, the second Tokio worker and blocking thread. Its other differences were caps on pools and stores that allocate on use and already follow the load, so they change worst-case bounds, not idle memory. The profile setting was removed: every gateway now runs two of each thread and the former Standard budgets, and the number of running networks is limited only by one radio per network and 16 loaded networks. A gateway that ran Compact with up to 250 devices keeps the same idle footprint plus about 0.1 MiB; its bounds under load are the Standard ones. The 50-, 200- and 1,000-device matrix was not rerun for this change and remains pending, as does any measurement with more than four running networks. This is a Windows diagnostic, not reference hardware or acceptance.

## RAM review follow-up

`ram-review-before-b43d680` and `ram-review-after-301fdf4` measure the five changes picked from the RAM review together: TUF on ring instead of AWS-LC (`a9929ed`), the compact operation index and one-page lists, SQLite's page cache released after the startup load with a lower cap, and inventory sections whose entries are shared between copies and stamped (`301fdf4`). Both runs used release builds of the same features with four codegen units (891 and 928 seconds to build, not part of the case times), `tools/measure_load.py` with twelve-property standard-profile emulator devices, API only, **one repetition** per size, **5 seconds warmup**, **30 seconds** reports-only and a **1-second** command window. They ran one after the other in a 2,560 MiB container with no build, test or other measurement; the hardware instance ran beside them with two networks.

| Devices | Case elapsed before / after, s | RSS MiB before → after | Anonymous MiB | File-backed MiB | CPU % of one core | MiB written |
| ---: | --- | --- | --- | --- | --- | --- |
| 50 | 36.4 / 36.5 | 33.9 → 32.5 | 7.6 → 6.7 | 26.4 → 25.9 | 2.2 → 2.0 | 21 → 21 |
| 200 | 36.8 / 36.7 | 39.8 → 36.6 | 13.5 → 10.4 | 26.3 → 26.2 | 12.2 → 10.3 | 107 → 109 |
| 1,000 | 39.3 / 39.1 | 71.3 → 59.1 | 44.6 → 33.3 | 26.7 → 25.8 | 38.6 → 37.8 | 195 → 263 |

The three cases took 112.6 seconds before and 112.3 after (114 seconds per run with startup). Medians of the reports-only window. Anonymous memory falls by 0.9, 3.1 and 11.3 MiB, the largest share at 1,000 devices, where setup changes one device at a time and a changed section no longer copies every entry. The program shrinks from 42,604,760 to 39,760,624 bytes (2.8 MB, mostly AWS-LC), and file-backed memory by 0.1 to 0.9 MiB. CPU does not change measurably; setup at 1,000 devices still runs throughout the window. Bytes written at 1,000 devices rose from 195 to 263 MiB; with one repetition and setup progress differing between runs, this is not attributed and is to be checked with more repetitions before any claim. The workload starts from an empty database, so the page cache released after the startup load was only 101,280 bytes (9,888 kept); the release of a large inventory's pages at a restart is shown only by a unit test, and the lower cap's share of the difference is not separated from the inventory change. These are shared-host WSL2 glibc diagnostics with one repetition, not musl release builds, reference hardware or acceptance.

The hardware instance moved to a release build of `301fdf4` (RUST_LOG at `info`): right after starting its two networks it held 30.3 MiB (4.2 MiB anonymous, 26.2 MiB file-backed), against 47.6 MiB (8.9 anonymous, 39.9 file-backed) on the `b43d680` debug build after an hour of running. The two figures differ in build profile, code and uptime, so they show what the memory tile reports, not a saving of these changes.

## Windows working set review

`windows-working-set-20261010` breaks down the 32.5 MiB that the runtime summary reported as memory in use for the double-click program `zeesm-20261008-0927-build_f91e2f52.exe` (41,030,144 bytes, four codegen units). One snapshot of the running gateway about 2 hours 18 minutes after it started with the web UI; its networks and device count were not recorded. `QueryWorkingSet` mapped every resident page to its module and the program's PE sections. One repetition and no warmup or sampling window, so no case elapsed time applies; no 50-, 200- or 1,000-device case ran, and Docker was not running.

| Part of the working set | MiB |
| --- | ---: |
| Windows system libraries | 17.4 |
| Program pages (code 10.0, read-only data 2.35, data 0.07) | 12.4 |
| Heap, stacks and other memory (1.95 private) | 2.7 |
| Total working set | 32.5 |

The process held 2.2 MiB of private working set and 6.7 MiB of committed private memory; the rest were shared pages that Windows can drop and read again. The import table named `shell32.dll` for one function, `ShellExecuteW`, which opened the browser. Importing it loaded shell32, user32 and gdi32 at start, and the call loaded COM, Windows.Storage, WinINet, urlmon, the property system and about 25 more libraries for the rest of the run: about 11.4 MiB of the working set. The libraries the gateway still needs (ntdll, kernel32, kernelbase, the C runtime, RPC, Winsock, bcrypt, setupapi and cfgmgr32 for COM-port discovery, psapi) held about 5.9 MiB. Most shell pages are shared with Explorer and other programs, so the physical memory returned to the PC is much smaller than the working-set difference; their private share was not separated.

The program now opens the browser from a short-lived `rundll32 url.dll,FileProtocolHandler` process taken from the system directory and imports neither shell32 nor any other user-interface library. After the change, `zeesm-20261010-2257-build_d508d561.exe` (41,556,480 bytes) was started like a double-click with a temporary data folder and the browser on: Chrome opened the address from that `rundll32` call, and a snapshot 58 seconds after start held 16 system libraries (4.5 MiB shared) and none of the shell, COM, WinINet or user-interface libraries; its total working set was 13.3 MiB with no network or device. That snapshot has a different uptime and workload from the one above, so the totals are not a measured saving; the removed library set is. `packaging/windows_smoke.py --desktop` now checks that the double-click program loads no shell or COM library.

The runtime summary also reports `process.private_resident_bytes` (anonymous resident memory on Linux, the private working set on Windows 10 and 11 22H2 with the September 2023 update), and the Diagnostics tile shows it as memory in use with the resident total, including shared code, and the gateway's data now and at its highest as the details. In the smoke run of `d508d561`, a freshly started Windows gateway without networks reported 1.76 MiB private of a 14.1 MiB working set.

The program's 85,587 pointers in read-only data occupy 917 pages (3.58 MiB) that Windows relocates and keeps shared. A position-independent Linux build relocates the same kind of data at start into private pages, which count as anonymous memory there; that cost has not been measured on the Linux build. These are Windows diagnostics, not reference hardware or acceptance.

### Optional components on Windows

`windows-working-set-20261020` compares two double-click programs built from `71b6ec0f`:
- `zeesm-20261020-2155-build_71b6ec0f.exe` (`full,desktop`, 47,299,072 bytes) has every component.
- `zeesm-20261020-2157-build_71b6ec0f-ui+radio-znp+desktop.exe` (35,282,944 bytes) has only the web UI and the Z-Stack driver. It has no MQTT, MCP, ZHA remote gateway, host stack or other radio driver.

`ws_compare.py` ran each case the same way:
- It started the program like a double-click, with its own temporary folder, a provisioned token and the browser off.
- It waited 60 seconds, then sampled `GetProcessMemoryInfo` every 5 seconds for 60 seconds.
- It mapped the working set at the start and end of that window.
- With a network, it first created a network on the Ultima's Z-Stack coordinator (chip 1, channel 25, over TCP) and started it. No devices joined.

There was one repetition per case, run one after another on Windows 11 Pro. The hardware daemon's container and an idle earlier double-click program were running, and no build ran. Each pair of figures is full / trimmed; working set and private commit are medians of the 12 samples.

| Case | Case elapsed (s) | Working set (MiB) | Program code resident (MiB) | Read-only data resident (MiB) | Private commit (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Idle, no network | 124.2 / 123.6 | 14.68 / 14.36 | 5.29 / 5.07 | 1.81 / 1.74 | 2.38 / 2.31 |
| Running network | 152.3 / 151.7 | 19.84 / 18.99 | 9.38 / 8.67 | 2.29 / 2.17 | 3.43 / 3.38 |

The four cases took 551.8 seconds. The two builds before them took 152.1 and 119.4 seconds of Cargo time with 24 jobs, one after another. An earlier network run left its network stopped after creation, the specified state after `network.create`. It took 150.2 and 150.1 seconds, held 18.61 and 17.94 MiB, and is kept as `results-network-stopped.json`.

**Findings.**
- Switched-off components add 0.3 MiB of working set idle and 0.8 MiB with a running network. Almost all of it is shared program pages that Windows can drop and read again.
- Private commit differs by 0.07 MiB or less, and both programs load the same 19 modules.
- The extra resident code is consistent with the active path's functions sharing 4 KiB pages with more code in the larger program. Separate libraries per component would not remove it.
- Running a network adds 4.1 MiB of resident code to the full program and 3.6 MiB to the trimmed one, much more than the difference between them.
- `setupapi.dll` (0.19 MiB resident, 0.03 MiB private) and `cfgmgr32.dll` (0.07 MiB, 0.02 MiB private) load at start in both programs, for the COM-port listing.
- The 18.5 MiB earlier read from `4b3a8c75` came from a program that had served the web UI for hours, with 7.84 MiB of code resident. A fresh `71b6ec0f` start holds 14.7 MiB, against 14.1 MiB in the `d508d561` smoke run.

These are Windows diagnostics, not reference hardware or acceptance.

### COM port listing on Windows

The coordinator search lists COM ports through cfgmgr32 instead of SetupAPI since `90ae3d86` ([decision](decisions.md)). `results-idle.json` compares the `3e40ead4` double-click program, which lists through SetupAPI, with `zeesm-20261021-1659-build_62663cbf-dirty.exe`, the same code apart from the listing. Each started idle the way a double-click does, with its browser off, warmed up for 60 s and was sampled every 5 s for 60 s, one after the other, with nothing building. Each case was run once and took 122.0 and 121.5 s, 243.5 s together.

| Program | Working set (MiB) | Private commit (MiB) | Peak working set (MiB) | setupapi resident, shared / private (MiB) |
| --- | ---: | ---: | ---: | ---: |
| `3e40ead4`, SetupAPI | 3.54 | 2.36 | 14.36 | 0.01 / 0.02 |
| cfgmgr32 | 3.46 | 2.29 | 14.17 | not loaded |

The idle saving is 0.08 MiB of working set and 0.07 MiB of private commit, in one run of each. After the start-up release, the old program kept 0.03 MiB of setupapi resident. devobj, wintrust, crypt32 and msasn1, which the old program had loaded after a search, had no resident pages at idle. cfgmgr32 held 0.01 MiB in both programs. Memory after a search, when the old program used those libraries, was not measured.

**Possible further saving: cfgmgr32 only during a search.** The program imports cfgmgr32 itself, and no other library in the process needs it. Of the 22 other libraries loaded after a search, only advapi32 names it, as a delay-load through `api-ms-win-devices-config-l1-1-1` for functions zeesm does not call. cfgmgr32's own imports are core API sets and a delayed rpcrt4, which load anyway. Loading it when a search starts would therefore keep it out of a gateway that never searches for COM ports, such as one with a network-attached coordinator. The saving is small: 0.01 MiB resident at idle in the measurement above, and 0.07 MiB (0.02 MiB private) before the start-up release existed, in the [2026-10-20 review](#optional-components-on-windows).

It is not implemented, because each route has a cost:
- zig cannot delay-load it.
- Loading it at run time (`LoadLibraryExW` from the system directory, then `GetProcAddress`) needs pointer-to-function conversions that the compiler cannot check, an exception to code rule R-03. A library such as `libloading` moves the same unchecked conversion into a dependency. The listing would need another test on a USB serial adapter.
- A short-lived PowerShell process could list the ports instead, the way rundll32 opens the browser. Each search would wait for PowerShell to start (not measured) and parse its text output, and some managed PCs block PowerShell.

### Program pages after start-up

The double-click program built from the working tree on top of `07b740fa` (`zeesm-20261021-1042-build_07b740fa-dirty.exe`, `full,desktop`, 48,246,784 bytes) releases its read-only program and library pages once its start-up is over and when a network comes online ([decision](decisions.md)). It ran with an emulator network of two devices reporting five times a second, the browser off. This was its second start from the same file and data folder. The program logged:
- at start-up, 67,346,432 bytes of image ranges released, with the working set at 15.5 MiB before and 3.4 MiB after;
- when the network came online 9 ms later, 8.2 MiB before and 3.6 MiB after.

`GetProcessMemoryInfo` then read the working set at 0, 1, 2, 5, 10, 20, 30, 45 and 60 seconds after the ready file appeared: 5.6, 8.6, 8.6, 8.7, 12.0, 12.2, 12.4, 12.5 and 12.6 MiB. The case took about 62 seconds from start to the last sample, one repetition, with no build running and the hardware daemon's container stopped.

The earlier build without the release, in the same folder and network on its second start, held 21.1 MiB, with 11.0 MiB of program code resident. The runs differ in build and time of day, so the 8.5 MiB difference describes this case, not a measured saving in general.

Opening the web UI brings back code for serving it: with Diagnostics open the working set read 26.4 MiB on the file's first start. The next build (`zeesm-20261021-1124-build_7a62682b-dirty.exe`, 48,386,048 bytes) on its second start, with the same network and the Diagnostics view open, reported 9.3 MiB with shared code and 2.3 MiB in use, within a minute of starting: one reading from the web UI, not a sampled measurement. On the first start of a newly written program file, Windows kept more of its code resident than on later starts: 23.8 MiB of code against 11.0 MiB on the next start of the same file.

The counting allocator's methods are kept out of line. Inlined into every allocation site, they grew the program's code from 37.68 to 40.50 MiB; out of line, the code is 38.60 MiB, 0.94 MiB more than `71b6ec0f`. That remaining growth, from the counting allocator, the derived counting code and the release, has not been split between them.

These are Windows diagnostics, not reference hardware or acceptance.

## Memory by part review

`memory-parts-26bd05d3` ran `tools/measure_load.py` on a glibc x86-64 release of `26bd05d3` with four codegen units and the features `ui,mqtt,mcp,radio-znp,radio-ezsp,radio-deconz,radio-xbee,radio-espzb,radio-zhs`, the same build settings as the [device data review](#device-data-and-page-cache-review). The `zeesm` program was 48,403,920 bytes; the build took 197 seconds, separately.

The workload was twelve-property standard-profile devices, API only:
- 50 devices on one network at 10 reports/s;
- 200 devices on one network at 40/s;
- 1,000 devices on four networks at 200/s.

Each case had **two repetitions**, **5 s warmup**, **30 s** of reports-only sampling and **10 s** of reports and commands. After each window the harness read the runtime summary, timing the request.

Case elapsed times:

| Devices | Repetition 1 (s) | Repetition 2 (s) | Sum (s) |
| ---: | ---: | ---: | ---: |
| 50 | 45.49 | 45.49 | 90.98 |
| 200 | 45.86 | 45.85 | 91.70 |
| 1,000 | 47.83 | 48.42 | 96.25 |

The six cases took 278.9 seconds, sequentially, with nothing else running. This PC's Docker kernel (6.18 WSL2) has no per-process I/O accounting, so bytes written were not recorded.

Medians of the reports-only window and the runtime summary read after it, repetition 1 / 2:

| Devices | RSS (MiB) | Private, RssAnon (MiB) | Gateway data (MiB) | Its highest since start (MiB) | Program file resident (MiB) |
| ---: | --- | --- | --- | --- | --- |
| 50 | 33.2 / 33.1 | 6.6 / 6.5 | 3.56 / 3.55 | 4.93 / 4.94 | 24.6 / 24.6 |
| 200 | 37.6 / 37.8 | 10.8 / 11.0 | 5.96 / 5.95 | 7.36 / 7.36 | 24.7 / 24.9 |
| 1,000 | 53.4 / 52.5 | 26.6 / 26.6 | 13.18 / 11.88 | 15.28 / 15.26 | 24.7 / 24.0 |

The gateway data at 1,000 devices, by part, in KiB, repetition 1 / 2:

| Part | 1,000 devices (KiB) |
| --- | --- |
| Current readings | 2,492 / 2,492 |
| Device records | 2,134 / 2,020 |
| Operations | 2,023 / 1,381 |
| Groups, scenes and bindings | 1,036 / 706 |
| Recent changes kept for clients | 997 / 1,078 |
| Database cache | 635 / 631 |
| Log lines | 1 / 1 |
| Network map | 0 / 0 |
| Other gateway data | 4,175 / 3,856 |

Findings:
- **Allocator (glibc).** At 1,000 devices private memory is 26.6 MiB, of which the counted gateway data is 11.9 to 13.2 MiB. The rest is thread stacks, the relocated program data (about 1.1 MiB on this position-independent build) and heap memory that glibc's allocator kept after the data's highest point, 15.3 MiB during the start-up load. At 50 devices the gap is 3.0 MiB. This is the largest share not attributed to a part.
- **Recent changes kept for clients** hold about 1 MiB at every size, also with 50 devices and no client connected.
- **Groups, scenes and bindings** here are the emulated devices' bindings: no group or scene was created.
- **Counting the parts** took 23 to 35 ms in the request that measured them at 1,000 devices, and 10 to 18 ms when they were reused.
- **Program code.** The program released 51.5 MB of read-only file ranges at start-up, taking resident memory from 27 to 28 MiB down to 5.5 to 6.7 MiB. Its file pages were back at 24 to 25 MiB during the windows, because the kernel reads code back in large readahead chunks. On Linux the release changes the steady state little; the Windows measurement above settled lower.

Compared with `2d9c79ee` (8.6, 14.1 and 26.9 MiB private), private memory is lower at 50 and 200 devices and unchanged at 1,000. The builds differ by ten days of changes, so the difference is not attributed.

The same cases ran on the static musl release: `cargo zigbuild` for `x86_64-unknown-linux-musl` with the same features and four codegen units; the program was 46,443,152 bytes and the build took 202 seconds, separately.

Case elapsed times:

| Devices | Repetition 1 (s) | Repetition 2 (s) | Sum (s) |
| ---: | ---: | ---: | ---: |
| 50 | 45.50 | 45.51 | 91.01 |
| 200 | 45.91 | 45.91 | 91.82 |
| 1,000 | 47.75 | 48.40 | 96.15 |

The six cases took 279.0 seconds, sequentially, with nothing else running. Medians of the reports-only window, repetition 1 / 2:

| Devices | RSS (MiB) | Private, RssAnon (MiB) | Gateway data (MiB) | Private beyond the data (MiB) |
| ---: | --- | --- | --- | --- |
| 50 | 29.9 / 29.8 | 4.6 / 4.6 | 3.56 / 3.54 | 1.0 / 1.0 |
| 200 | 32.8 / 31.1 | 7.5 / 7.0 | 5.96 / 5.97 | 1.6 / 1.0 |
| 1,000 | 38.9 / 38.5 | 14.4 / 13.2 | 12.49 / 11.17 | 1.9 / 2.0 |

The parts matched the glibc run within the variation between repetitions; at 1,000 devices, other gateway data held 4,021 / 3,707 KiB.

musl's allocator returns freed memory after the start-up peak: private memory beyond the counted data stays within 1 to 2 MiB at every size. The 13 MiB found on glibc at 1,000 devices is glibc's retention and does not occur in the shipped Linux build, so no change to the allocator is made. On the musl build, the remaining reductions are in the parts themselves. CPU did not differ in a way two repetitions can establish.

These are WSL2 diagnostics, not reference hardware or acceptance.

**Heap profiles.** `heap-26bd05d3` has a heaptrack profile at 50 devices (10 reports/s) and one at 1,000 devices (200 reports/s), each on one network. They used a glibc release of `26bd05d3` with line tables, built in 230 seconds, separately. Each profile killed the daemon 45 seconds after its inventory was complete and grouped the live heap by its first zeesm source frame. One repetition each: the 50-device case took 46.6 seconds and the 1,000-device case 47.8 seconds.

Live heap: 3.57 MiB at 50 devices and 13.09 MiB at 1,000, matching the runtime summary's gateway data.

| Source | 50 devices (KiB) | 1,000 devices (KiB) |
| --- | ---: | ---: |
| Operation index (`operation_log.rs`): full records of accepted commands, including automatic device setup's, with their B-tree nodes | 352 | 3,047 |
| Current readings (`section.rs` and `app.rs` state inserts) | about 140 | about 2,760 |
| Device records (resources and descriptors) | about 120 | about 1,900 |
| Recent changes kept for clients (`app_replay.rs`) | 1,080 | 974 |
| SQLite, first entered from the inventory write (`storage_inventory.rs:250`) | 419 | 479 |
| Write bookkeeping of the storage thread: key and body hashes and entry stamps (`storage_inventory.rs:249`, `:253`) | 60 | 859 |
| Bindings (`bindings.rs`) | about 85 | about 930 |
| Action definitions built at start (`actions.rs`) | 446 | 446 |
| API state (`api.rs`) | 134 | 135 |

At 50 devices, the recent changes, SQLite, the action definitions and the API state take 2.1 of the 3.6 MiB and do not depend on the number of devices. At 1,000 devices, the operation index is the largest single source. The parts count it at 1.0 to 2.0 MiB because they leave out B-tree nodes; the profile finds 3.0 MiB.

**Fixed costs removed (`269825cc`).** The same matrix ran on the static musl release of `269825cc` (labelled `d251cbe1-dirty`: built from the working tree before it was committed unchanged as `269825cc`; 46,369,264 bytes, built in 161 seconds, separately). The commit changes four things:
- the replay ring keeps changes only while a client follows the stream or read it within 60 seconds;
- action schemas are held as compact text;
- the SQLite page cache after the startup load is 256 KiB;
- automatic setup operations leave the recent operation index once finished.

The harness reads no stream, so the ring held nothing. Case elapsed times were 45.47 / 45.47 s at 50 devices (sum 90.94 s), 45.88 / 45.87 s at 200 (91.75 s) and 48.03 / 47.60 s at 1,000 (95.63 s). The six cases took 278.3 seconds, sequentially, with nothing else running. Medians of the reports-only window, repetition 1 / 2, against the run of `26bd05d3` above:

| Devices | Private before (MiB) | Private after (MiB) | Gateway data before (MiB) | Gateway data after (MiB) | Highest gateway data after (MiB) |
| ---: | --- | --- | --- | --- | --- |
| 50 | 4.59 / 4.57 | 2.16 / 2.15 | 3.56 / 3.54 | 1.48 / 1.48 | 3.76 / 3.76 |
| 200 | 7.52 / 6.96 | 4.11 / 4.11 | 5.96 / 5.97 | 3.03 / 3.04 | 6.11 / 6.12 |
| 1,000 | 14.38 / 13.18 | 10.52 / 10.30 | 12.49 / 11.17 | 8.82 / 8.74 | 13.99 / 13.98 |

The parts moved as intended:
- Recent changes kept for clients fell from about 1,080 KiB to 0 at every size.
- SQLite fell from 634 to 369 KiB.
- Operations fell from 231 to 41 KiB at 50 devices, from 921 to 161 KiB at 200 and from 1,037–1,649 to 364–381 KiB at 1,000.
- Other gateway data fell by 560 to 1,300 KiB, the action definitions' 446 KiB among it.

CPU did not settle. At 1,000 devices the reports-only window used 36.7 / 38.5 % of one core after the change against 27.0 / 24.2 % before, while the window with commands used 18.9 / 25.6 % against 26.7 / 38.1 %. At 50 and 200 devices it stayed within the earlier range. Device setup runs during both windows at 1,000 devices, and two repetitions cannot attribute the difference.

**Page cache A/B.** `sqlite-cache-ab` checked the page cache size at 1,000 devices:
- the committed musl release of `269825cc` (256 KiB);
- a build of the same tree with 512 KiB, a one-line change made only for this build and restored after it (built in 205 seconds, separately).

The cases alternated 256 then 512, four rounds of one repetition each, with the matrix's windows (5 s warmup, 30 s reports only, 10 s with commands). Case elapsed times summed to 191.89 s for 256 KiB and 192.10 s for 512 KiB.

| Page cache | CPU of one core over both windows: mean (range) | Reports-only window | Private (MiB) | SQLite (KiB) |
| --- | --- | --- | --- | --- |
| 256 KiB | 30.1 % (25.6–33.7) | 34.0 % (27.4–37.2) | 10.50 (10.21–10.80) | 366 |
| 512 KiB | 33.2 % (31.0–35.9) | 38.8 % (38.0–39.4) | 10.83 (10.75–10.96) | 631–635 |

The smaller cache costs no measurable CPU and saves about 0.3 MiB at 1,000 devices; it stays.

Over both windows, the six 1,000-device runs of `269825cc` (two in the matrix, four here) used 31.3 % on average (25.6–35.3 %). The two runs of `26bd05d3` before the batch used 26.9 and 27.7 %, inside that range. Whether the batch's other changes add CPU is not established by these runs.

**Before and after A/B.** `batch-ab` then ran the musl releases of `26bd05d3` and `269825cc` alternately at 1,000 devices, four rounds of one repetition, with the same windows. The `26bd05d3` program was built from a temporary worktree, in 203 seconds, separately; the worktree and its build directory were removed afterwards. Case elapsed times summed to 191.36 s before and 191.63 s after.

| Build | CPU of one core over both windows: mean (range) | Reports-only window | With commands | Private (MiB) | Gateway data (MiB) |
| --- | --- | --- | --- | --- | --- |
| `26bd05d3` | 28.7 % (27.3–31.0) | 34.6 % (33.2–37.7) | 10.9 % (7.0–14.0) | 14.56 (14.16–14.84) | 13.23 |
| `269825cc` | 31.6 % (25.1–35.6) | 36.8 % (31.2–39.5) | 15.9 % (7.1–24.5) | 10.50 (10.27–10.77) | 8.88 |

Private memory at 1,000 devices fell by 4.1 MiB, consistently across the rounds. CPU averaged 2.9 points more after the batch, but the ranges overlap: the lowest run after the batch used less than any run before it, and the runs after it vary more. Four rounds do not establish a CPU cost. A CPU profile of the 1,000-device case would show whether one of the changes takes time. No zeesm program was running on the Windows host when the rounds ended; whether the Windows program built for review ran during them was not recorded.

These are WSL2 diagnostics, not reference hardware or acceptance.

## Device data and page cache review

`ram-diet-20261011` records where zeesm's private memory went and what three changes in `6104b640` and `2d9c79ee` took from it. All builds are glibc x86-64 releases with four codegen units and the same features (the static musl build was not measured here).

**Attribution.** The release binary was position-independent with 88,457 pointer relocations: its 2.16 MiB relocated read-only segment (GNU_RELRO) became private memory at every start, two thirds of the 3.2 MiB the idle daemon held. A release build without LTO attributes 1.14 MB of it to `zeesm-tables`, then about 250 KB to the regex Unicode tables, 120 KB to `mime_guess` and smaller amounts to other crates. heaptrack on a symbolized build of main 82ac3d82 (the code of d508d561), killed 45 seconds after the inventory was complete, gives the live heap by owner (one repetition each; case elapsed 49.2 s with 200 devices at 40 reports/s and 51.0 s with 1,000 devices at 200 reports/s): at 1,000 devices about 4.3 MiB SQLite page cache, 3.3 MiB current observations, 1.1 MiB per-entry write tracking on the storage thread, 1.0 MiB completed-operation index (setup operations within the one-hour retention), 1.0 MiB replay ring, 0.6 MiB `external_ids` objects and 0.3 MiB bindings.

**Changes.** The generated tables hold no pointers (see [Decisions](decisions.md)); the SQLite page cache stays at 512 KiB after the startup load instead of 1–4 MiB by load; each current observation keeps its quality and source as shared constants when usual, its revision as a number and its time as milliseconds instead of four heap strings, with the same serialized text. The relocated segment fell to 1,123,416 bytes (60,992 relocations) and the program from 41,448,080 to 41,019,760 bytes; the idle daemon without networks held 2,096 kB private dirty memory instead of 3,240 kB (one run each, 12 s after start).

**Emulated devices.** `tools/measure_load.py` with twelve-property standard-profile devices, API only; 50 devices on one network at 10 reports/s, 200 on one at 40/s, 1,000 on four at 200/s; **two repetitions** per size, **5 s warmup**, **30 s** reports-only sampling, **10 s** reports and commands, sequential with nothing else running. Case elapsed times were 45.5 / 45.5 s (50), 45.8 / 45.8 s (200) and 48.1 / 48.0 s (1,000) before, sum 278.7 s, and 45.5 / 45.5, 45.9 / 45.9 and 48.1 / 48.1 s after, sum 279.0 s. The after build took 775 s to compile (not part of the case times).

| Devices | Private (RssAnon) MiB, before → after | RSS MiB, before → after | CPU % of one core, reports only, before → after |
| ---: | --- | --- | --- |
| 50 | 12.7 / 12.2 → 8.6 / 8.6 | 39.9 / 39.3 → 35.7 / 35.8 | 3.8 / 2.4 → 2.8 / 2.5 |
| 200 | 17.2 / 16.6 → 14.7 / 13.4 | 43.2 / 43.4 → 40.6 / 39.7 | 17.1 / 17.1 → 18.0 / 15.2 |
| 1,000 | 33.5 / 33.3 → 26.7 / 27.1 | 60.5 / 59.7 → 53.2 / 53.7 | 35.3 / 33.2 → 35.9 / 33.4 |

Private memory fell by 3.8, 2.8 and 6.5 MiB (31%, 17% and 19%); file-backed pages and written bytes did not change measurably, and CPU stayed within the spread between repetitions (with commands at 1,000 devices 36.4 / 32.5 % before and 37.2 / 35.2 % after).

**Real radio, idle.** On the SLZB-Ultima3 EFR32MG24 (Ember over TCP, channel 15) with the web UI and MQTT on and no devices, each build ran twice: ready, **30 s warmup**, **60 s** of 1 s samples from a sidecar. Private memory fell from 4.28 / 4.16 MiB to 3.21 / 3.05 MiB and RSS from 31.5 / 30.8 MiB to 30.5 / 30.1 MiB; CPU stayed at 0.00–0.03 % of one core. Case elapsed 124.0 / 108.6 s before (sum 232.6 s) and 124.4 / 108.7 s after (sum 233.1 s); the first run of each build includes erasing the radio's earlier network and creating its own.

The completed-operation index, write tracking, replay entries, `external_ids` and the copies of device descriptions from this attribution are reduced in the [next design](#retained-operations-replay-text-and-shared-descriptions-resource-design), which also records why descriptions, removed devices, network maps and interview outcomes stay in memory for now. These are WSL2 Docker diagnostics, not reference hardware or acceptance.

## Retained operations, replay text and shared descriptions resource design

This design takes the owners the [device data and page cache review](#device-data-and-page-cache-review) attributed at 1,000 devices. RAM keeps what running work needs and what is read on every report, command or admission; data that only answers a later read stays in SQLite. Effects are expected, not measured: the 50-, 200- and 1,000-device matrix of this change is pending, and the description sharing needs real radios to show.

| Owner at 1,000 devices (profile) | Change | Expected effect |
| --- | --- | --- |
| Completed-operation index, 1.0 MiB | Full metadata only while an operation runs, for 65 seconds after its last change and for a succeeded backup export's download lifetime; a 40-byte entry for every other operation of the one-hour retention, sorted by a per-process keyed hash of principal and request ID | About 0.9 MiB less at this workload; at the 50,000-operation quota at most 2 MB of entries instead of about 17 MB of metadata |
| Storage-thread write tracking, 1.1 MiB | A stamped entry's slot holds its size and a commit parity (16 bytes instead of 32; debug builds also keep the key hash to check that forgotten rows take their stamps with them), and the table returns to its usual size after a commit that restamped most entries | About 0.8 MiB less |
| Replay ring, about 2 MiB of buffer, state-change and operation-change JSON trees | Each change is kept as its encoded wire text with its kind, a compact target, the owning-resource hint and the operation ID. The 8,192-record/8 MiB budget still charges what the decoded change would own (its text when that is larger), so the ring keeps the same depth of history | Roughly half at this workload; more for operation changes, whose trees were largest. Charging the smaller text instead would let the ring keep up to four times more small changes in the same budget, which at 200 reports a second would have raised its memory rather than lowered it |
| `external_ids`, 0.6 MiB | A typed record (address text, protocol, scope) inline in the device record, written as the JSON object was, with its members in the same order | About 0.55 MiB less |
| Device descriptions on real radios, up to three copies | One shared allocation for the inventory, the driver's known devices and its session; a holder that changes a description gets its own copy first | Two of three copies less per device on real radios; none in the emulator matrix, whose driver keeps no copy |

**Read on demand.** An operation older than the recent window is read from its SQLite row when someone asks for it by ID, lists history, retries it after its admission window, or reuses its request ID with other content; the `(principal, request_id)` index answers the last two. A firmware check older than the recent window is read when an update names it, and an original creation, restore or radio-switch receipt when its journal completes. Admission of a new request reads SQLite only when its keyed hash matches a retired entry. Reports, commands, availability and stream delivery read nothing from SQLite. Each read is one indexed row on the existing storage worker.

**CPU.** An admission adds a binary search over the retired entries. A history page now selects rows by ID order in SQLite instead of an in-memory list. A change is encoded once when it is emitted, about a microsecond of serialization; a subscriber no longer encodes each visible change to measure it and clone it into a reply, but parses the text it sends. Without subscribers that is one serialization per change more than before, with subscribers less work per delivery. The write tracker reallocates its table only after a commit that restamped most entries.

**Bounds.** Retired entries are bounded by the 50,000-operation retention quota and leave with their rows; holds that keep removed groups, bindings and scenes while an operation names them are bounded by those records. The replay ring keeps its 8,192 records, 8 MiB and 60-second bounds and, through its charge, the depth of history a reconnecting client can resume from.

**Kept in memory, with reasons.**

- *Device descriptions in SQLite.* After sharing, one description per device remains (about 1–1.5 KB on real radios, small for emulated devices). Moving it out needs a compact routing summary (endpoints and clusters) in every driver session, which uses it per command, and on-demand reads where descriptions are matched or rebuilt: plan rebuilding when a network comes online, profile candidates, OTA, device support, MQTT `bridge/devices`, direct control, backups and saved networks. It changes all six drivers' attach and interview paths and needs real radios to validate; it stays open.
- *Removed device records and network maps.* Both are empty until used: a removed record exists after a removal (at most the device limit), a map after an explicit scan (at most 1 MiB of observations per network). Their readers are synchronous request paths (runtime summary, pairing through a router, checkup, MQTT `bridge/devices` and `networkmap`, stream and policy scope checks of removed components), and both are part of the saved-network and backup records, so moving them needs a schema version and format changes. They stay open, to be measured with maps and removals on real networks.
- *Interview outcomes.* They exist only for devices whose last interview warned or failed, as one small JSON value each, and are not persisted. A table would add persistence and a schema version for no measurable memory; they stay in memory.

## Connector, logs, Touchlink and host-stack batch resource review

`six-features-3961db89` measures main `3961db89` after the recent daemon log ring and live feed, per-entity Home Assistant discovery and the Zigbee2MQTT MQTT API, the removal of confirmation tickets, Touchlink on every Inter-PAN driver and the completed host stack (channel change, energy scan, backups, key updates, APS fragmentation, routing, conflicts, Green Power proxy, Zigbee Direct admission). It is compared with `ram-diet-after-2d9c79ee`, the morning's build after the [device data and page cache review](#device-data-and-page-cache-review). Both are glibc x86-64 release builds with four codegen units and the same features (`ui,mqtt,mcp,radio-znp,radio-ezsp,radio-deconz,radio-xbee,radio-espzb,radio-zhs`); the static musl build was not measured here.

**Workload and timing.** `tools/measure_load.py`, API only: 50 devices on one network at 10 reports/s, 200 on one at 40/s, 1,000 on four at 200/s; **two repetitions** per size, **5 s warmup**, **30 s** reports-only sampling and **10 s** reports and commands, sequential and uncontended (no other build, test or container ran). Case elapsed time, measured with a monotonic clock over setup, warmup, sampling, verification and teardown: 50 devices 45.6 s and 45.5 s, 200 devices 45.8 s and 45.9 s, 1,000 devices 48.1 s and 48.1 s; **279.0 s** summed over the six cases. The shared release compilation took 763 s and is not part of any case.

| Devices | Private (RssAnon) MiB, `2d9c79ee` → `3961db89` | RSS MiB, before → after | CPU % of one core, reports only, before → after | With commands, before → after |
| ---: | --- | --- | --- | --- |
| 50 | 8.6 / 8.6 → 8.8 / 8.6 | 35.7 / 35.8 → 35.9 / 36.2 | 2.8 / 2.5 → 2.2 / 2.0 | 0.7 / 0.8 → 0.8 / 0.8 |
| 200 | 14.7 / 13.4 → 16.0 / 13.5 | 40.6 / 39.7 → 43.4 / 40.5 | 18.0 / 15.2 → 14.5 / 14.7 | 1.9 / 2.2 → 2.5 / 2.3 |
| 1,000 | 26.7 / 27.1 → 27.1 / 27.2 | 53.2 / 53.7 → 54.1 / 54.8 | 35.9 / 33.4 → 35.3 / 34.7 | 37.2 / 35.2 → 36.8 / 36.8 |

Medians moved by +0.1, +0.7 and +0.2 MiB of private memory; the 200-device change lies within the spread between repetitions of either build (13.4 to 16.0 MiB), and CPU stayed within that spread or below it at every size. The executable grew from 41,019,760 to 42,653,328 bytes (+1.6 MB, 4.0%), mostly host-stack and Touchlink code that stays in clean file-backed pages until used. No reduction was needed for this batch, and no heap profile was taken because the increases are within measurement spread.

Not covered by this workload: MQTT with per-entity discovery and the bridge topics, the memory log ring at debug level with a follower, the live feed open on 1,000 devices, Touchlink operations and host-stack networks on real radios. Their costs stay as designed bounds ([runtime limits](performance.md#runtime-limits)) and are unmeasured.

## Merged batches resource review

`batches-4a14743c` measures main `4a14743c` after network lifecycle settings and rejoins, firmware index sources and schedules, backup import and radio exchange, the MQTT management requests and outage handling, reconciliation of groups, bindings and scenes, the remaining device families, the API, MCP and web UI batches, the Z-Stack restore writer, and device support recording with local profiles.

**Workload and timing.** The same workload as the [previous review](#connector-logs-touchlink-and-host-stack-batch-resource-review): `tools/measure_load.py`, API only; 50 devices on one network at 10 reports/s, 200 on one at 40/s, 1,000 on four at 200/s. **Two repetitions** per size, **5 s warmup**, **30 s** reports-only sampling and **10 s** reports and commands, run one after another. The run was uncontended: two worker sessions waited on the coordinator lock, and no build, test or other zeesm container ran. Case elapsed time (monotonic, over setup, warmup, sampling, verification and teardown) per repetition: 50 devices 45.6 and 45.6 s, 200 devices 45.9 and 45.9 s, 1,000 devices 48.0 and 48.0 s; the sum of case elapsed times is **279.0 s**. The shared optimized build (`--release --features ui,mqtt,mcp`, four codegen units) took 745 s and is not part of case time.

| Devices | Private (RssAnon) MiB, `3961db89` → `4a14743c` | RSS MiB, before → after | CPU % of one core, reports only, before → after | With commands, before → after |
| ---: | --- | --- | --- | --- |
| 50 | 8.8 / 8.6 → 8.9 / 8.8 | 35.9 / 36.2 → 35.3 / 35.3 | 2.2 / 2.0 → 3.2 / 3.4 | 0.8 / 0.8 → 0.6 / 0.7 |
| 200 | 16.0 / 13.5 → 15.1 / 14.0 | 43.4 / 40.5 → 41.7 / 40.5 | 14.5 / 14.7 → 20.4 / 20.2 | 2.5 / 2.3 → 2.3 / 2.3 |
| 1,000 | 27.1 / 27.2 → 27.2 / 27.2 | 54.1 / 54.8 → 53.8 / 53.9 | 35.3 / 34.7 → 31.9 / 34.9 | 36.8 / 36.8 → 34.8 / 35.5 |

Private memory and RSS stayed within the spread between repetitions at every size. The executable shrank from 42,653,328 to 38,615,216 bytes.

CPU in the reports-only phase rose at 50 and 200 devices in both repetitions, above every earlier repetition of this workload (at most 2.8 % and 18.0 %). It did not rise at 1,000 devices. **Attribution:** every repetition starts from an empty gateway, so its sampling window falls inside the first device setup of the newly joined emulated devices. At 200 devices that setup ran 2,200 `reporting.configure` and 1,600 `binding.set` operations. A `perf` profile of that window (a release build with line tables, 499 Hz, 30 s from 7 s after the API answered) spends its time in SQLite:
- statement execution: `sqlite3_step` 24 % inclusive;
- `Connection::execute_batch` 19 %: mostly the `BEGIN` and `COMMIT` of one transaction per small operation write (the commit phase alone about 14 %), with the WAL guard's truncating checkpoints about 1.3 %;
- preparing and parsing statements again on every write: about 14 %.

Device-setup code itself did not change between the two builds; the per-operation storage work did. The fix (cached statements on the hot write paths, fewer commits per operation where the durability rules allow, and less storage work per operation) belongs to the storage changes of the RAM batch, and this matrix is repeated after it. Steady report handling is not what rose: CPU with commands, sampled after the setup work, stayed level or fell.

Not covered by this workload: the MQTT connector with discovery, reconciliation after a rejoin, scheduled firmware windows, backup import and device support recording; their costs remain design bounds.

## Operation write cost design

This follows the attribution of the [merged batches review](#merged-batches-resource-review). The matrix was repeated after the change in the [coverage and identity batches review](#coverage-and-identity-batches-resource-review): reports-only CPU at 200 devices fell from 20.3 % to 15.2 %.

**Cause.** A coordinator command's operation was written four times, each in its own transaction with a full fsync: at admission, when the radio took it (`running`), when it was transmitted and when it ended. Each write also prepared its statements again: the stored-size check and the insert of the operation, the formation journal's existence check and its query of open creations, and the clearing of the observation overlay after an inventory write. That matches the profile: transaction commits about 14 % and statement preparation about 14 % of the setup window. The setup work in that window also grew: the twelve-property emulated device carries Color Control (hue and saturation, colour temperature), and since the colour profiles bind it and configure its reporting, each device's setup has more steps; this was not measured separately.

**Change.**

- The start of a command is no longer committed on its own. A restart turns a queued and a running operation alike into `unknown` without retransmission, so the stored `running` status changed nothing a restart does; the status is committed with the transmission evidence or the outcome that follows, like progress already was. A command now takes three commits instead of four. Admission before any radio work, transmission evidence before the outcome and the outcome before it is reported keep their durability.
- The statements every operation write, inventory write and retention prune runs are prepared once and kept (`prepare_cached`), and the worker keeps 32 prepared statements instead of rusqlite's default 16, which was fewer than the worker uses in a setup burst. A statement takes memory only once used.
- The WAL guard and its truncating checkpoints are unchanged (about 1.3 % in the profile); the WAL stays within its 32 MiB bound.

**Expected effect.** About a quarter fewer commits and no statement parsing per operation write in setup bursts and command traffic, so less CPU in the storage worker; the transmission of each command no longer waits for a commit after the radio takes it. Grouping several operations' writes into one transaction was not done: the actor awaits each write, so there is never a second write to group with, and delaying outcomes or transmission evidence to group them would weaken what a restart can report.

## Coverage and identity batches resource review

`batches-8d9ae32b` measures main `8d9ae32b`. It includes the [operation write cost](#operation-write-cost-design) change (`8d126b12`) and the batches merged after `4a14743c`:
- packaging;
- backup and migration;
- the Zigbee2MQTT installation import;
- management reconciliation;
- API and MCP attach and reset;
- web UI accessibility;
- OTA sleepy clients and Inovelli lists;
- Home Assistant identity import;
- the device coverage tables (Tuya converters written as code, TS110E, SONOFF inching).

**Workload and timing.** The workload is the same as in the [merged batches review](#merged-batches-resource-review): `tools/measure_load.py`, API only.
- Sizes: 50 devices on one network at 10 reports/s, 200 on one at 40/s, and 1,000 on four at 200/s.
- Windows: **two repetitions** per size, **5 s warmup**, **30 s** reports-only sampling and **10 s** reports and commands, run one after another.
- Case elapsed time, per repetition (monotonic, over setup, warmup, sampling, verification and teardown): 50 devices 45.7 and 45.5 s, 200 devices 45.7 and 45.8 s, 1,000 devices 48.6 and 48.0 s. The sum of case elapsed times is **279.3 s**.
- Build: the shared optimized build (`--release --features ui,mqtt,mcp`, four codegen units) took 784 s and is not part of case time.
- Concurrent activity: two worker sessions waited on the coordinator lock, and no build or test ran. Two idle hardware gateway containers kept running: the host stack on the SLZB-Ultima3 with five devices, and a second host stack with one.

| Devices | Private (RssAnon) MiB, `4a14743c` → `8d9ae32b` | RSS MiB, before → after | CPU % of one core, reports only, before → after | With commands, before → after |
| ---: | --- | --- | --- | --- |
| 50 | 8.9 / 8.8 → 6.4 / 6.3 | 35.3 / 35.3 → 33.9 / 33.0 | 3.2 / 3.4 → 4.4 / 2.2 | 0.6 / 0.7 → 0.6 / 0.7 |
| 200 | 15.1 / 14.0 → 10.8 / 12.7 | 41.7 / 40.5 → 37.5 / 39.6 | 20.4 / 20.2 → 15.2 / 15.1 | 2.3 / 2.3 → 1.6 / 1.9 |
| 1,000 | 27.2 / 27.2 → 25.3 / 26.1 | 53.8 / 53.9 → 52.7 / 53.4 | 31.9 / 34.9 → 27.3 / 34.0 | 34.8 / 35.5 → 16.4 / 36.0 |

**CPU.** The reports-only CPU at 200 devices fell from 20.3 % to 15.2 %, close to the 14.5–14.7 % measured before `4a14743c`. That window falls inside the first device setup, which the previous review attributed to transaction commits and statement preparation. This matches the expected effect of the operation write cost change. At 50 devices the two repetitions straddle the earlier values (4.4 % and 2.2 %). At 1,000 devices one repetition is lower in both phases and the other matches the earlier values; that spread is not attributed.

**Memory.** Private memory is lower in every repetition: by about 2.5 MiB at 50 devices, about 2.8 MiB at 200 and about 1.5 MiB at 1,000. RSS is lower by up to 4.2 MiB. No profile was taken, so this drop is not attributed. The one memory-related change in the range is the storage worker keeping 32 prepared statements instead of 16, which adds memory rather than saving it. The executable grew from 38,615,216 to 39,961,872 bytes (+1.35 MB), mainly from the larger generated device tables. They are mapped from the file and are not counted as private memory.

**Latency.** The command admission p95 was 11.5–25.3 ms in every case except one 1,000-device repetition, which had 91.3 ms; with 10 commands per window, that is one slow admission. The other repetition at that size had 20.6 ms, the same as before. The outlier is noted and checked again in the next review.

Not covered by this workload: the MQTT connector with discovery, reconciliation after a rejoin, scheduled firmware windows, backup and identity imports, local firmware folders and device support recording. Their costs remain design bounds.

## Audit fixes and later batches resource review

`batches-c0c9b40b` measures the code of main `1afef09f`; `c0c9b40b` adds only documentation. Since the [previous review](#coverage-and-identity-batches-resource-review) (`8d9ae32b`), the code gained:
- the ASH/EZSP audit fixes: the bounded reply queue on every native backend, the ASH timer, the read buffer and the unicast addressing;
- per-device reply ordering;
- zigpy-ota and local firmware folders;
- restores by other applications;
- device coverage rounds 3 and 4 (90.1 %);
- the Z-Stack move fixes;
- firmware updates for sleepy devices, with OTA and Time advertised on the coordinator endpoint;
- the older-copy rule.

**Workload and timing.** The workload is the same as before: `tools/measure_load.py`, API only.
- Sizes: 50 devices on one network at 10 reports/s, 200 on one at 40/s, 1,000 on four at 200/s.
- Windows: **two repetitions** per size, **5 s warmup**, **30 s** reports-only sampling and **10 s** reports and commands, run one after another.
- Case elapsed time, per repetition (monotonic, over setup, warmup, sampling, verification and teardown): 50 devices 45.5 and 45.4 s, 200 devices 45.7 and 45.7 s, 1,000 devices 47.9 and 48.0 s. The sum of case elapsed times is **278.3 s**.
- Build: the shared optimized build (`--release --features ui,mqtt,mcp`, four codegen units) took 747 s and is not part of case time.
- Concurrent activity: one worker session waited on the coordinator lock, and no build or test ran. The idle hardware gateway container kept running: Z-Stack on the SLZB-Ultima3 with five device records.

| Devices | Private (RssAnon) MiB, `8d9ae32b` → `c0c9b40b` | RSS MiB, before → after | CPU % of one core, reports only, before → after | With commands, before → after | Admission p95 ms, after |
| ---: | --- | --- | --- | --- | --- |
| 50 | 6.4 / 6.3 → 6.4 / 6.5 | 33.9 / 33.0 → 33.9 / 34.2 | 4.4 / 2.2 → 2.0 / 2.2 | 0.6 / 0.7 → 0.7 / 0.6 | 11.4 / 11.2 |
| 200 | 10.8 / 12.7 → 11.0 / 14.0 | 37.5 / 39.6 → 38.2 / 40.7 | 15.2 / 15.1 → 16.5 / 16.4 | 1.6 / 1.9 → 1.8 / 2.1 | 10.2 / 12.5 |
| 1,000 | 25.3 / 26.1 → 26.1 / 26.4 | 52.7 / 53.4 → 53.6 / 53.6 | 27.3 / 34.0 → 36.0 / 35.5 | 16.4 / 36.0 → 36.2 / 36.8 | 23.9 / 19.3 |

**Memory.** Private memory and RSS stayed within the spread of earlier repetitions at every size. At 200 devices, 14.0 MiB is above the previous review's 12.7 MiB but below the 15.1 MiB of `4a14743c`. The executable grew from 39,961,872 to 40,277,968 bytes (+316 KB), mainly from the generated device tables of coverage rounds 3 and 4. Those tables are mapped from the file, not private memory.

**CPU.**
- At 200 devices, the reports-only CPU rose by 1.3 points in both repetitions (16.5 % and 16.4 %, against 15.2 % and 15.1 %). That is still below the 20.3 % of `4a14743c`. It is not attributed: no profile was taken.
- At 1,000 devices, both repetitions now sit at the level `4a14743c` measured (31.9 % and 34.9 %). The previous review's low repetition (27.3 %, and 16.4 % with commands) is not repeated, so it was the outlier.
- The 91.3 ms admission p95 noted in the previous review did not recur (23.9 and 19.3 ms).

The changes since then add, per running native network:
- one reply task, with a queue of 16 and at most 4 replies in flight, serialized per device;
- a 256-byte ASH read buffer, instead of one read per byte;
- one fast-poll target and a few counters per firmware update.

The workload exercises none of their worst cases (reply floods, sleepy firmware updates), so their costs remain design bounds. The pending ASH/EZSP round-2 fixes are measured again with this matrix after they merge.

## ASH and EZSP round-2 fixes resource review

`batches-2caddcce` measures main `2caddcce` after the round-2 fixes:
- the full ACK budget;
- replies under the device turns;
- invalidCommand handling;
- the 60 s address-confirmation window;
- the buffered read half;
- the Green Power broadcast queue;
- the serial-link counters;
- compile-time CRC and LFSR tables;
- stack-encoded control frames.

**Workload and timing.** The workload is the same as in the [previous review](#audit-fixes-and-later-batches-resource-review): two repetitions per size, 5 s warmup, 30 s reports-only and 10 s reports and commands. Case elapsed time per repetition: 50 devices 45.4 and 45.5 s, 200 devices 45.7 and 45.8 s, 1,000 devices 48.0 and 48.0 s; the sum is **278.4 s**. The shared optimized build took 749 s. The run was uncontended: no worker ran, and the idle hardware gateway container kept running.

| Devices | Private (RssAnon) MiB, `c0c9b40b` → `2caddcce` | RSS MiB, before → after | CPU % of one core, reports only, before → after | With commands, before → after | Admission p95 ms, after |
| ---: | --- | --- | --- | --- | --- |
| 50 | 6.4 / 6.5 → 6.5 / 6.5 | 33.9 / 34.2 → 33.5 / 33.6 | 2.0 / 2.2 → 2.3 / 2.2 | 0.7 / 0.6 → 0.7 / 0.8 | 12.4 / 12.2 |
| 200 | 11.0 / 14.0 → 10.9 / 10.8 | 38.2 / 40.7 → 37.9 / 38.2 | 16.5 / 16.4 → 15.9 / 16.0 | 1.8 / 2.1 → 2.2 / 2.3 | 12.8 / 12.5 |
| 1,000 | 26.1 / 26.4 → 26.4 / 25.6 | 53.6 / 53.6 → 53.8 / 52.9 | 36.0 / 35.5 → 35.6 / 34.9 | 36.2 / 36.8 → 36.7 / 36.9 | 17.2 / 17.8 |

Memory, CPU and latency stayed within the spread between repetitions at every size, and the executable shrank by 16,992 bytes. This API-only workload sends no unicast through the EmberZNet backend, so the round trips saved by the address-confirmation window are not visible in it. Its E2E test counts them instead: five commands send no lookup.

## Z-Stack MT audit fixes resource review

`batches-5fc51de8` measures main `5fc51de8` after the Z-Stack MT audit fixes.

The matrix's build (features `ui,mqtt,mcp`) is byte-identical to `2caddcce`'s (SHA-256 `94e82a4f…`, 40,260,976 bytes). The fixes changed only code compiled with `radio-znp` and `radio-ezsp`, plus the emulators. This run therefore repeats the same executable three hours later and records the spread between runs; it measures nothing of the fixes.

**Workload and timing.** The workload is the same as in the [previous review](#ash-and-ezsp-round-2-fixes-resource-review). Case elapsed time per repetition: 50 devices 45.5 and 45.5 s, 200 devices 45.7 and 45.7 s, 1,000 devices 48.1 and 48.0 s; the sum is **278.5 s**. The shared optimized build took 760 s.

The run was uncontended: no build or test ran. The hardware gateway container kept running with its network ready on the host stack, three devices online and debug logging.

| Devices | Private (RssAnon) MiB, `2caddcce` → `5fc51de8` | RSS MiB, before → after | CPU % of one core, reports only, before → after | With commands, before → after | Admission p95 ms, before → after |
| ---: | --- | --- | --- | --- | --- |
| 50 | 6.5 / 6.5 → 6.4 / 6.4 | 33.5 / 33.6 → 34.0 / 34.2 | 2.3 / 2.2 → 2.6 / 2.1 | 0.7 / 0.8 → 0.6 / 0.8 | 12.4 / 12.2 → 26.4 / 22.7 |
| 200 | 10.9 / 10.8 → 12.5 / 10.9 | 37.9 / 38.2 → 39.6 / 37.9 | 15.9 / 16.0 → 16.3 / 15.5 | 2.2 / 2.3 → 1.9 / 2.2 | 12.8 / 12.5 → 11.0 / 15.1 |
| 1,000 | 26.4 / 25.6 → 26.1 / 23.0 | 53.8 / 52.9 → 53.6 / 50.4 | 35.6 / 34.9 → 35.1 / 35.9 | 36.7 / 36.9 → 37.2 / 37.1 | 17.2 / 17.8 → 23.2 / 17.4 |

The same executable spreads by up to 1.7 MiB private memory at 200 devices and 3.4 MiB at 1,000. CPU spreads by about one point. The admission p95 at 50 devices rose from 12 to 23–26 ms; with ten commands per case, p95 is close to the slowest single admission. Differences of this size between two builds are not attributable without more repetitions.

**The fixes' own costs** are a design estimate, not measured:
- Each Z-Stack link holds one 512-byte read buffer, which replaces one read call per byte.
- Each session holds one semaphore for the in-flight bound.
- A device deferred on a full interview queue costs a counter increment; no list is kept.

The matrix runs no radio backend, so Z-Stack and EmberZNet RAM and CPU stay unmeasured. That needs a workload driving a radio backend's emulator.

## Recent logs and activity resource design

This is a design estimate. The API-only 50-, 200- and 1,000-device matrix with the ring at the default level is measured in the [batch review](#connector-logs-touchlink-and-host-stack-batch-resource-review); the costs below with the ring full, a follower or the live feed open remain estimates.

**Memory log.** The ring is a static mutex around an empty queue: nothing is allocated before the first line. Each line costs one slot (`size_of::<Line>()`, under 100 bytes on 64-bit targets) plus its text, at most 1 KiB. The bound charges the largest slot buffer (1,024 slots) up front against 256 KiB, so the slots and text together never exceed it. At the default `zeesm=info` level a daemon logs a handful of lines at startup and few afterwards, so the ring stays at a few KiB; with debug or trace logging, for the daemon or one network, it fills to the bound within seconds and stays there. Each admitted event is formatted a second time for the ring (one allocation, shrunk to its length) and takes one short mutex section; events the filter drops, including those over the 200-per-second per-network verbose limit, cost nothing more than before. Expected effect: idle unchanged within noise; under verbose logging up to 256 KiB more private memory and one more formatting per logged line.

**Log readers.** A JSON page copies at most 250 lines (240 KiB estimated) while holding the mutex and serializes after releasing it; a text download copies every retained line (at most 256 KiB of text plus about 80 bytes of prefix per line) and exists only for the request. A follower holds a cursor, its filters and a watch receiver, under 200 bytes, buffers no lines, wakes at most four times a second and re-checks access once per wake.

**Activity.** A live subscription keeps a cursor and its filter like any subscription and never builds or holds a frozen snapshot or a snapshot slot. Its changes use the existing delivery path and its per-connection budgets. State changes gained no fields, so the replay ring holds the same bytes per report; the browser resolves device names from the inventory the shell already loads.

**Browser.** The live feed keeps at most 500 entries or 512 KiB and the Logs view 1,000 lines or 1 MiB (conservative serialization estimates), both rendered as fixed-height list windows. The views are lazy chunks: Activity 5,164 bytes (1,938 with Brotli), Logs 4,797 bytes (1,948), and the shared list window 641 bytes; the main chunk is 66,652 bytes after this change (its size before was not measured in this batch).

Pending measurement: idle private memory and RSS with the ring empty; private memory, RSS and CPU at 50, 200 and 1,000 devices with network debug logging (ring full) and with a follower attached; and the Activity view open on 1,000 devices at 200 reports a second.

## Dangerous actions resource design

[Dangerous actions](administration.md) are admitted like every other operation and keep no state of their own. The in-memory confirmation ticket store, with its per-request payload hashing, expiry and per-principal quota, is no longer part of the daemon, and operation records carry no approval audit. Action discovery adds one Boolean per entry from a static list. Expected effect: slightly less code, private memory and per-request work for management operations. This is not measured; the 50-, 200- and 1,000-device review is pending with the next resource review.

## Network lifecycle resource design

Expected costs, not measurements. Rejoins: the runtime availability entry per device gains its latest rejoin (a monotonic timestamp and a one-byte kind, about 24 bytes with alignment, about 24 KiB at 1,000 devices); a rejoin adds one change-stream record and, for a device that left and announced itself again, one interview operation. Per-device availability settings: at most three optional fields on a device record (absent for devices that follow the gateway), stored with the existing inventory rows, and one policy computation per online device per 30-second tick instead of one shared setting. Security state: one record of about 100 bytes per network, set from checkpoints the gateway already captures, with no radio traffic or timer. Per-network log drops: one map entry (16 bytes plus the key) per configured network that dropped a verbose event, written only on a drop. Network settings: computed per request from the configuration entry and the network record; `network.settings.set` reuses the configuration executor. No background task, timer or radio request was added. The 50-, 200- and 1,000-device review is pending with the next resource review.

## MQTT health reports resource review

`health-ec7afd5d` measures what [health reports](mqtt-compatibility.md#health-reports) cost, with `tools/measure_connectors.py` cases *ha* (MQTT with Home Assistant discovery, reports off) and *ha_health* (the same with `health_interval_minutes = 1`) on main `ec7afd5d`. One glibc release build of `zeesm` and `zeesm-emulator` with `ui`, `mqtt`, `mcp` and the six radio drivers, four codegen units and eight jobs: **168 seconds** of shared compilation, 48,969,968 bytes. Each case starts one emulator network with one-property devices and a local Mosquitto broker, waits until the network is ready and MQTT is live, then samples once per second: **10 seconds warmup**, **70 seconds sampling**, so the sampling spans the first report and the next one a minute later. The cases ran sequentially in one 16 GiB container; also running were the idle Home Assistant and Mosquitto containers of the kept real-device Home Assistant setup and a Windows zeesm on the host, outside Docker.

| Devices | Repetitions | Case elapsed off / on, s | Sum, s | Anonymous RSS MiB off / on (per repetition) | CPU % off / on |
| ---: | ---: | --- | ---: | --- | --- |
| 50 | 4 | 80.3, 80.3, 80.3, 80.3 / 80.5, 80.4, 80.4, 80.4 | 642.8 | 5.10, 4.91, 4.86, 5.06 / 4.86, 4.85, 4.92, 5.02 | 0.00–0.01 / 0.00–0.01 |
| 200 | 1 | 81.6 / 80.3 | 161.9 | 9.46 / 9.75 | 0.01 / 0.00 |
| 1,000 | 1 | 80.5 / 80.6 | 161.1 | 30.48 / 30.96 | 0.26 / 0.24 |

All 12 cases took 965.8 seconds of case time (one repetition of all six took 483.7 s, three more 50-device pairs 482.1 s). Findings:

- At 50 devices the four repetitions do not separate: anonymous RSS averaged 4.98 MiB off and 4.91 MiB on, while repetitions of one case differ by up to 0.24 MiB. At 200 and 1,000 devices the single repetitions differ by +0.29 and +0.48 MiB, within the same variation and not repeated. Reports add no measurable memory or CPU at these sizes; what they hold by design is small: eleven more discovery topics in the session's plan and the ledger and one ledger row per network, a timer and a CPU reading per session, and a report built and dropped every interval.
- Total RSS varied between 20.8 and 33.2 MiB for the same 50-device case: the start-up release of program pages returns a varying share of them, so file-backed pages, not the reports, explain the spread; anonymous RSS is the comparable figure.
- The setting stays off by default ([decision](decisions.md)): the cost is below what these runs resolve, not zero, and the reports add broker traffic every interval.

These are shared-host WSL2 glibc diagnostics with idle MQTT (no Home Assistant subscribed in the measured cases), not reference hardware or acceptance.

## First networks on Linux and Windows memory diagnostic

On 2026-10-22 one daemon per platform, from `d3101d95`, measured with a fresh data folder, the web UI served and the host stack enabled, at three points: the gateway with no network running, then after Network 1 (Z-Stack emulator, `network.create` on channel 20, pairing opened for its one device and closed) and after Network 2 (host stack on the OpenThread RCP emulator, channel 15, a light and a sensor). Both platforms used the same emulators, configuration and steps; each point waited 30 s, then sampled once a second for 30 s. Shared compilation, both builds at once with 16 jobs and four codegen units: the Linux `x86_64-unknown-linux-musl` `full` release took **202 s**, the Windows program (`full` and `desktop`) **174 s**, 48,600,064 bytes. One repetition per platform: Linux case **192.5 s** (ready after 0.8 s, Network 1 created, started and joined in 2.4 s, Network 2 in 9.0 s), Windows case **195.5 s** (3.2, 3.1 and 8.8 s), each from daemon start through teardown on a monotonic clock. A Windows desktop program ran idle with its two networks throughout, and two idle Home Assistant test containers ran.

| Point | Linux resident | Linux program file pages | Linux anonymous | Windows working set | Windows private working set | Windows private commit |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Gateway, no network | 8.3 MiB | 7.3 MiB | 1.0 MiB | 19.4 MiB | 1.7 MiB | 2.3 MiB |
| Network 1 (Z-Stack, 1 device) | 28.8 MiB | 27.5 MiB | 1.4 MiB | 11.6 MiB | 2.2 MiB | 3.0 MiB |
| Networks 1 and 2 (+ host stack, 2 devices) | 30.7 MiB | 29.1 MiB | 1.6 MiB | 13.8 MiB | 2.4 MiB | 3.2 MiB |

Linux ran in a Docker container on WSL2 kernel 6.18 (24 CPUs); its figures are medians of `/proc` status (resident, anonymous) and per-mapping resident sizes, and resident equalled private and proportional size because no other process mapped the program. Windows ran the program as a second instance on Windows 11 (`serve --config`, its own folder and port), with the emulators reached through published container ports; its figures are medians of `GetProcessMemoryInfo` and of the unshared pages `QueryWorkingSet` reports. Every point varied by at most 0.2 MiB over its samples. Findings:

- The gateway's own data is small on both platforms: 1.0 to 1.6 MiB of anonymous memory on Linux, 1.7 to 2.4 MiB private working set on Windows, which adds thread stacks and the system libraries' private pages. Each started network added 0.2 to 0.5 MiB of it with these few devices.
- Program pages make up the rest and differ by design ([program pages after start-up](#program-pages-after-start-up)). Windows releases them after start-up and after each network start, so its working set fell from 19.4 MiB idle to 11.6 MiB with Network 1; Linux releases them only after start-up, so the code and read-only data the first network start and interview touched stay resident (27.5 MiB of the program file). Those pages are clean and the kernel takes them back under memory pressure; they are not the gateway's data.
- The desktop program on the same build, started with two physical networks (Z-Stack on the SLZB-Ultima3 over the network, six device records; the host stack on its EFR32MG24, two devices): API ready after 0.4 s, both networks ready by 3.0 s, and after 30 s warmup 31 samples gave a 16.2 MiB working set, 3.9 MiB private working set and 4.9 MiB private commit, with a 16.2 MiB peak; that run took 63.7 s from program start to its last sample.

These are shared-host diagnostics, not reference hardware or acceptance.

### Linux release after network starts

The [decision](decisions.md) changed after this diagnostic: Linux now releases the program file's clean read-only pages with `MADV_DONTNEED`, which leaves them in the page cache, and repeats it after each network start as Windows does. The same Linux case on the working tree on top of `0c722a67` (one repetition, case **192.9 s**, ready after 1.4 s, Network 1 in 2.3 s, Network 2 in 8.9 s; the Linux release build took **175 s**; nothing else ran but an idle desktop program and two idle Home Assistant test containers):

| Point | Resident before / after | Program file pages before / after | Anonymous before / after |
| --- | ---: | ---: | ---: |
| Gateway, no network | 8.3 / 8.4 MiB | 7.3 / 7.4 MiB | 1.0 / 1.0 MiB |
| Network 1 (Z-Stack, 1 device) | 28.8 / 26.1 MiB | 27.5 / 24.7 MiB | 1.4 / 1.4 MiB |
| Networks 1 and 2 (+ host stack, 2 devices) | 30.7 / 28.5 MiB | 29.1 / 27.0 MiB | 1.6 / 1.6 MiB |

- Each release worked: the daemon logged 46.6 MB of ranges released at start-up (21.1 to 2.6 MiB resident), after Network 1 (26.1 to 7.3 MiB) and after Network 2 (28.7 to 3.2 MiB).
- Within the 30 s warmup the resident size came back to within 2.2 to 2.7 MiB of the earlier figures. The kernel maps file pages back with fault-around: on this kernel (WSL2 6.18), touching one page of a mapped file whose pages are in the page cache mapped 64 KiB, with no advice, `MADV_RANDOM` or `MADV_SEQUENTIAL` alike. Fault-around is a system-wide setting (`fault_around_bytes` in debugfs), so the program cannot turn it off for itself, and the code a running network uses comes back in 64 KiB blocks. Windows maps the pages that run, which is why the same code is about 9 to 11 MiB of its working set.
- The lasting difference is the code that only starting and attaching networks used, about 2.2 to 2.7 MiB here, and released pages no longer leave the page cache, so code that runs again is not read from storage.

These are shared-host diagnostics, not reference hardware or acceptance.

## HomeSM module role in the release binaries

Measured on 2026-11-08 at `c3534d6f`: the stripped SMHUB package binary (`riscv64gc-unknown-linux-musl`, the shipped release profile: opt-level 3, thin LTO, one codegen unit) with and without `homesm-module`, each built alone in `zeesm-release-builder:1.95` (Rust 1.95.0, zig 0.13.0) with 24 jobs and a 16 GiB cap in a new target directory, one after another, nothing else running; one build each, elapsed time on a monotonic clock with dependencies included.

| Build | Bytes | Build elapsed |
|---|---|---|
| `full,lan-http` | 34,599,936 | 578 s |
| `full,lan-http,homesm-module` (`build_smhub.py`) | 38,994,280 | 701 s |

The module role adds 4,394,344 bytes (+12.7 %): the module's own code, HomeSM's protocol and kit, and the WebSocket and YAML code only they use. The package with it is 14,906,948 bytes. The added code runs only under `zeesm module`; `zeesm serve` maps more program bytes but runs the same paths, and of the dependencies it shares with HomeSM's crates only `nix` gains features. Not measured yet: the x86-64, AArch64 and ARMv7 release variants with and without the role, the module builds HomeSM ships, and RAM and CPU of `zeesm serve` with the larger binary on the 50-, 200- and 1,000-device matrix.


## HomeSM module with several networks

Measured on 2026-11-08 at `be77ba64`, the `x86_64-unknown-linux-musl` module build (`--profile module`) serving a test acting as the HomeSM core over the generic emulator, one emulator per network, one repetition per case, nothing else building or testing ([HomeSM module memory](homesm-module.md#memory)): one network of 200 devices peaked at 22,788 kB resident with 7,200 kB anonymous (6.0 s case elapsed); two networks of 100 devices at 22,880 kB with 7,292 kB anonymous (6.4 s); two networks of 200 devices at 27,692 kB with 11,480 kB anonymous (6.7 s). The cases took 19.1 s together, after a 361 s build. A second network costs about 92 kB with the device count unchanged; memory follows the device count. Not measured: the 50- and 1,000-device cases, CPU, repetitions and the riscv64 build on an SMHUB.
