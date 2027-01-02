# Architecture

This is the selected complete product architecture. [Implementation and acceptance status](implementation-status.md) distinguishes executable behavior from remaining requirements. It uses Rust, bounded resource consumption, standalone operation, hardware independence and optional consumers. [Decisions](decisions.md) records the choices; [Performance](performance.md) defines acceptance targets.

## Runtime structure

The deployment model is one service process with internal Rust modules. Optional built-in connectors share a bounded runtime. Disabled connectors open no sockets and run no background tasks. Headless and other supported build combinations have explicit feature manifests and validation requirements.

By default, start the Zigbee core and API only. Web UI serving, MQTT, ZHA compatibility, and other optional connectors require explicit enablement. Disabled functionality must not initialize its state, caches, timers, or subscriptions. A headless package/build can omit UI assets and UI-only code; runtime disablement alone does not prove a literal zero-byte difference in the binary or mapped code. Shared API infrastructure remains active for enabled consumers.

Host-based Zigbee uses the [original `zigbee-host-stack` Rust library](host-stack.md) in the same source tree and shared application services, with a compile-time boundary at the radio backend. Neither reference stack is a dependency or fork base. Ordinary headless/full binaries omit it; dedicated builds include it through the optional `radio-zhs` feature and initialize it only for selected networks. The library runs inside the existing daemon with per-network ownership, bounded work and durable security-state contracts. It supplies NWK/APS/Trust Center processing above an RCP; ZCL, device interpretation and connectors remain shared. [Deployment](deployment.md#host-stack-build-variants) specifies the build variants; the library and `zhs` backend are implemented and validated on the RCP emulator; physical validation remains pending.

```mermaid
flowchart TB
  R[Coordinator or RCP firmware] <--> T[Serial or network transport]
  T <--> B[NCP backend or optional host stack]
  B <--> Z[Zigbee engine and scheduling]
  P[Validated device profiles] --> D[Device compatibility]
  Z <--> D
  D <--> M[Typed model and state]
  M <--> C[Commands events subscriptions and authorization]
  M <--> S[Persistence worker]
  C <--> A[HTTP and WebSocket API]
  C <--> Q[MQTT connector]
  C <--> X[MCP connector]
  A <--> U[Static web application]
  C <--> H[Optional ZHA compatibility RPC]
  H <-->|WebSocket RPC| HP[Remote gateway proxy inside HA]
  HP <--> HC[HA ZHA integration and entities]
```

The diagrams describe logical boundaries; they do not imply one OS process, thread, database, or queue per box. Persistence also serves network and operation state directly where required.

The shared application command service is the routing boundary for product behavior. HTTP/WebSocket, MQTT and MCP adapters submit the same typed operations and consume the same state and outcome events. HTTP middleware handles its transport's authentication and request limits; it does not own network lifecycle or device behavior. The web UI is an API client. Future consumers, including a possible webhook adapter, must reuse these contracts and declare their own bounded delivery behavior.

A change to one coordinator preserves unaffected networks, accepted commands, API/WebSocket sessions and enabled connector state. Connection-specific tasks are reconciled only when their own inputs change or a new network requires them. Saving coordinator settings must not rebuild all consumers. Consumer-specific wire mappings and interoperability tests remain necessary; a shared core does not imply that every external protocol already exposes every operation.


ZHA remote gateway compatibility and Z2M interoperability are product requirements. zeesm replaces the Zigbee backend behind HA's ZHA integration through a remote RPC adapter. HA-side patches/proxies translate gateway, device/entity, event, and command expectations into an explicit wire contract. The contract, patch scope, and version matrix require validation. See [HA/ZHA compatibility](interfaces.md#hazha-compatibility) in the interface specification.

Keep this mapping at the compatibility boundary. The Rust core retains its own device model and owns the radio; it does not embed the Python Zigbee backend. All RPC operations use the shared authorization and command services. Measure the enabled adapter on both the zeesm host and the HA host.

## Ownership and concurrency

- One coordinator actor owns the mutable backend state, request correlation, and radio scheduling for one network. An actor means an owning task plus bounded message handling, not a required actor framework.
- Network-scoped identities prevent address collisions between coordinators. Devices on distinct networks remain separate even if names coincide.
- The radio/backend defines its allowed concurrency. The host cannot create radio capacity merely by scheduling more tasks.
- One application-model task owns typed observed state, identities, operation views and global change sequencing. Network actors own protocol state and submit bounded typed effects. This gives snapshots a single ordering boundary without locking every property.
- Subscribers receive filtered deltas or immutable snapshots. They do not retain mutable internal model objects.
- Blocking storage, compression, and other expensive operations run outside the radio loop, with bounded submitted work.

Tokio uses two I/O threads. SQLite owns one dedicated worker thread; file/compression/catalog/crypto work uses a separately bounded two-worker pool. Limit a task's work batch to 64 messages before yielding, and admit network effects fairly across per-network quotas. Queue items have explicit size limits. Capacity growth changes validated limits, not a thread-per-device architecture.

## Module responsibilities

| Module | Owned state and responsibilities |
| --- | --- |
| Service lifecycle and configuration | Validated configuration, component activation, readiness, graceful shutdown, and upgrade compatibility |
| Transport and radio backend | Framing, backend protocol state, firmware capabilities, request correlation, and connection recovery |
| Network actor and scheduler | Exclusive coordinator ownership, network lifecycle, per-network quotas, command ordering, deadlines, and fair radio access |
| Zigbee operations | Interviews, reads/writes/commands, reporting, groups, bindings, scenes, OTA, and backend-aware backup/restore |
| Profile catalog and handlers | Validated definitions, deterministic matching, compiled mappings, native manufacturer behavior, updates, and rollback |
| Resource model and operations | One owner for stable identities, capabilities, observed state, global event sequencing, command/job views, and relationships |
| Application services | Shared validation, authorization, command admission, filtered snapshots/subscriptions, and error contracts |
| Persistence | Durable network/configuration state, identities, protected keys, operation recovery, schema migration, and retention |
| Interfaces and consumers | Own API, MQTT/Z2M mapping, ZHA RPC, MCP, and optional static UI serving |
| Diagnostics | Bounded health, logs, metrics, operation tracing, and redacted support exports |

Long-running network management uses the same operation service as ordinary commands. OTA and firmware/profile files use bounded streaming storage; they do not become unbounded in-memory payloads. See [Network management](network-management.md) for operation semantics and [Deployment](deployment.md) for service lifecycle and recovery.

## Incoming reports

1. Bound and decode the transport frame; validate its length and correlation fields.
2. Decode backend and Zigbee messages.
3. Resolve the device and its prepared profile mapping.
4. Apply the shared decoder or bounded native handler.
5. Update typed observed state or emit a distinct event.
6. Route only relevant changes to subscribed connectors and persistence policy.

Profile resolution and expensive description building happen during setup or profile changes. Ordinary reports should not traverse a general relationship graph or reconstruct complete device descriptions.

## Commands

All connectors call the same application command service. It authenticates the caller, checks permissions and capability support, validates input, assigns an operation ID, applies queue limits, and schedules device work. The profile maps the command to the correct protocol operation.

Accepted, queued, transmitted, acknowledged, and observed are separate evidence. A backend acknowledgement does not always prove a physical state change. A command can end with unknown outcome if connection loss prevents confirmation. See [Device model](device-model.md).

Retries are operation-specific. Expired commands must not execute later simply because a sleeping device or disconnected radio becomes reachable. Repeating a toggle or another non-idempotent operation requires particular care.

## Overload and reconnects

Every queue has a capacity and an overflow policy. Reject or time out new commands when their budget is exhausted. Never silently report success for dropped work.

Latest-value state updates may coalesce. Button events and command outcomes never silently coalesce. The model owner establishes snapshot barriers, with process-epoch cursors, bounded shared replay and explicit gaps as specified in [Wire contracts](wire-contracts.md#websocket-and-snapshot-contract). Exactly-once event delivery is not promised. Incoming radio events that exceed admission capacity increment loss counters and mark the relevant stream incomplete; they never masquerade as successfully processed events.

On radio reconnect, restore and reconcile known network state before issuing work. On client reconnect, supply a snapshot and explicitly state any unavailable event history. Client availability does not determine whether the Zigbee network operates.

## Persistence

SQLite is the local store, accessed through rusqlite with bundled SQLite and one dedicated connection/worker. Persist configuration, stable identities, profile assignments, critical network/security metadata, recoverable operation records and the battery planner's bounded daily samples. Secret-bearing fields never enter general API-readable representations.

Use WAL and FULL synchronization. Durably admit operations and deduplication records before side effects; commit network/configuration changes and security reservations immediately. Checkpoint replaceable observed values every 2 minutes or 500 changed values, with NORMAL synchronization for these commits alone; restore them as stale. History is disabled by default. [Deployment](deployment.md#lifecycle-and-persistence) defines cache, WAL, recovery and migration policy.

Database and radio security transitions use explicit recovery records: durable intent, backend action, durable result. A crash between these steps triggers backend reconciliation; it does not assume the two systems committed atomically. Catalog changes prepare a new generation before committing assignments. Unsafe database downgrade requires restoring the compatible data snapshot.

## Selected stack

| Responsibility | Selection | Validation needed |
| --- | --- | --- |
| Host implementation | Rust 2024, MSRV 1.99 | Selected target/toolchain matrix and reproducible builds |
| Async I/O | Tokio | Thread count, wakeups, task/queue bounds |
| HTTP and WebSocket | Axum | Baseline memory, connection limits, authentication integration |
| Persistence | rusqlite, bundled SQLite, one worker | Power-loss recovery, writes, migration/rollback |
| Web interface | Preact, TypeScript, Vite, static CSS assets | Browser bundle size, API behavior, accessibility; all build tools remain outside the gateway runtime |
| MQTT | rumqttc | Reconnect, queue, protocol and footprint conformance |
| MCP | rmcp, optional HTTP connector/stdio helper | Version negotiation, scopes and bounded result handling |
| TLS, updates, backups | rustls/ring, SHA-512 package lists over HTTPS, age | Shared crypto configuration and recovery |

The intended production service does not require a Python or Node.js runtime. Reference test tools may use them during development. An MQTT broker is external to the core; deployments may supply an existing broker or an optional separately packaged one.

## Extension boundary

Executable handlers are trusted Rust code compiled with the service. Device profiles use a constrained schema and authenticated update packages. The extension contract consists of profiles, compiled handlers, and external API consumers; it does not provide unrestricted runtime scripting or native plugin loading.

The product supports multiple independent networks through separate coordinator actors, identities, quotas, and recovery state. Each coordinator has one active owner. This architecture provides independent-network isolation rather than distributed ownership or transparent failover of one radio.
