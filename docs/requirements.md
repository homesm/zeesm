# Product requirements

This specification describes the complete intended zeesm product. Requirements are organized by responsibility, not by development order. Implementation status is in the [README](../README.md); engineering choices and rationale are in [Product design decisions](decisions.md).

## Product composition

zeesm is an independent Rust Zigbee system manager that runs as a daemon. The default deployment runs the Zigbee core, persistent state, authorization, and HTTP/WebSocket API. The web UI, MQTT/Z2M connector, ZHA remote gateway connector, and MCP connector are optional product components. An optional component is available to enable and must remain uninitialized while disabled.

The product operates without HA, a broker, a browser, or a cloud service connected. Each configured Zigbee network has one coordinator owner. Multiple independent networks share the host while retaining separate identities, scheduling, credentials, and failure state.

## Functional requirements

| Area | Required product behavior | Specification |
| --- | --- | --- |
| Coordinators and transports | Discover/configure TI ZNP, Silicon Labs Ember/EZSP, Espressif ESPZB, deCONZ and Digi XBee adapters, negotiate firmware capabilities, maintain exclusive ownership, and recover transport connections | [Network management](network-management.md) |
| Zigbee versions | Support Zigbee 3.0 and 4.0 within shared backend implementations, with runtime capability checks and no separate Zigbee 4.0 build option | [Network management](network-management.md#zigbee-30-and-40) |
| Network lifecycle | Independently start/stop/restart logical networks with separate coordinator assignment, configurable automatic startup and blank-radio recovery, settings and progress; create/attach/remove networks, measure channel energy and advise a channel, scan, identify and factory reset Touchlink devices (and Philips Hue lights by serial number), manage channel/transmit power and per-network logging, open bounded pairing windows, interview devices, let a compatible new device take over a failed device's setup, and process rejoins/removal | [Network management](network-management.md) |
| Device compatibility | Interpret standard and manufacturer behavior using validated profiles, shared primitives, and native handlers; record an unsupported device's behavior with user-marked steps, export a sanitized support file, and apply a reviewed local profile on one gateway | [Device compatibility](device-compatibility.md) |
| Device control and reporting | Read/write supported properties, execute commands, configure reporting, retain observed state, deliver distinct events, and estimate when batteries need replacing from bounded daily battery readings | [Architecture](architecture.md), [Device model](device-model.md), [Battery planner](wire-contracts.md#battery-planner) |
| Groups, bindings, and scenes | Manage memberships and endpoint relationships, configure bindings, and store/recall/remove supported scenes with per-device outcomes | [Network management](network-management.md) |
| Device firmware updates | Identify compatible OTA images, authorize and schedule transfers, track progress, and handle failure without monopolizing radio capacity | [Network management](network-management.md) |
| Backup, restore, and migration | Export protected network/configuration data, validate compatibility, preserve security state, reconcile restored devices, and identify migration limits | [Network management](network-management.md), [Deployment](deployment.md) |
| Device catalog | Match deterministic profiles, validate packages, update supported device definitions, and roll back failed activation | [Device compatibility](device-compatibility.md) |
| Own API | Provide versioned inventory, capabilities, observed state, commands, management operations, and bounded subscriptions | [Interfaces: own API](interfaces.md#own-api) |
| Z2M interoperability | Expose the documented MQTT contract for devices, availability, discovery, and bridge/network management; publish operation-level compatibility | [Interfaces: MQTT](interfaces.md#mqtt) |
| Home Assistant | Replace the Zigbee backend behind HA's ZHA integration using authenticated remote RPC and the required HA-side adapter/changes | [Interfaces: HA/ZHA](interfaces.md#hazha-compatibility) |
| MCP | Expose typed discovery, inspection, diagnostics, control, and authorized management through the shared application services | [Interfaces: MCP](interfaces.md#mcp) |
| Web UI | Provide standalone setup, device control (including an advanced console for typed standard-cluster reads, writes and commands), network management, diagnostics, and recovery through the public API, in English and optional installable languages with locale date and number formats, light and dark appearance that follows the device or a per-browser choice, and selectable CSS styles | [Interfaces: web UI](interfaces.md#standalone-web-interface) |
| Installation and operations | Provide native service and container deployments, headless operation, versioned configuration, upgrades, rollback, health, and bounded diagnostics | [Deployment](deployment.md) |

## Cross-cutting requirements

- Preserve the product priorities: resource efficiency, scalability, modern maintainable contracts, security, and user friendliness. These rank design tradeoffs, not development tasks.
- Use the least reasonably achievable RAM and CPU for the complete workload. Acceptance requires representative measurements, allocation and execution-profile reviews, reasonable reductions and justified tradeoffs; no fixed RSS, CPU-utilization or wakeup threshold ends optimization. Preserve correctness, reliability, required security, useful throughput and latency behavior.
- Measure and review RAM and CPU after significant functionality/dependency changes, at least weekly during active development and before release/acceptance. Use 50-, 200- and 1,000-device workloads, preserve comparable raw evidence and assess further reasonable reductions under the [review protocol](performance.md#measurement-and-review-cadence).
- Bound memory, queues, retained events, logs, subscriptions, payloads, file transfers, retries, and expensive work. Publish measured consumption, operating limits and overload behavior. Queue/cache limits are safeguards, not desired memory usage.
- Preserve stable identities across restarts and supported profile changes. Define identity mapping for HA, MQTT, and migration explicitly.
- Separate requested state, observed state, events, and operation outcomes. Expose uncertainty and partial completion rather than reporting unverified success.
- Use the same validation, permissions, command service, and state semantics across every interface.
- Keep network credentials out of ordinary device state, diagnostics, and logs. Authenticate updates and protect backups.
- Keep radio processing independent of slow or disconnected consumers. A failed network or connector must not stall unrelated work.
- Maintain versioned schemas and documented compatibility for API, RPC, profiles, configuration, storage, and backup formats. Follow the selected [wire contract](wire-contracts.md), [profile format](profile-format.md), [resource budgets](performance.md) and [deployment schema](deployment.md).

## Product validation

Validate the complete product across the declared coordinator/firmware, device/profile, operating system/architecture, and connector matrices. Each published support claim identifies the tested functions and versions. Device-specific protocol limitations and adapter capabilities are explicit product metadata.

Validation covers physical join/report/control, groups/bindings/scenes, firmware updates, backup/restore/migration, profile updates, persistence recovery, multi-network isolation, and connector behavior. Exercise reconnects, malformed input, slow consumers, overload, interrupted operations, and long-running operation. Test optional components disabled, enabled without clients, and in active combinations.

Use the [performance specification](performance.md) for equivalent-work measurements and the [security specification](security.md) for trust-boundary checks. Source inspection or synthetic replay alone does not establish physical device support.

## Product boundary

zeesm manages Zigbee networks and exposes their capabilities to consumers. General home automation execution, other radio protocols, and application hosting belong to external systems. The daemon supports one active controller for each coordinator; distributed ownership of a single radio is outside this architecture.
