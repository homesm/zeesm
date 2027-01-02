# zeesm

**Zigbee system manager**, written in Rust.

A standalone, hardware-independent Zigbee gateway designed to run Zigbee networks on lightweight boards, with reliable device support, a small resource footprint, and consistent integration interfaces.

<p align="center">
  <a href="https://github.com/homesm/zeesm/releases"><img src="https://raw.githubusercontent.com/homesm/.github/main/profile/zeesm.webp" width="100%" alt="zeesm's web interface with a sample home: the devices, two Zigbee networks, the map of a network, the channel analyzer, the batteries, and the dark look on a tablet and a phone"></a>
</p>

<p align="center">
  <a href="https://github.com/homesm/zeesm/releases"><b>Download</b></a> &nbsp;·&nbsp;
  <a href="docs/deployment.md">How to install</a> &nbsp;·&nbsp;
  <a href="https://home-sm.com/">HomeSM</a>, which has zeesm built in
</p>

**Used in [HomeSM](https://home-sm.com/)**, a home automation system, as its Zigbee part.
zeesm also runs on its own, without HomeSM.

**Status: implementation in progress.** The Rust daemon, coordinator emulator, compiled profiles, HTTP/WebSocket API, MQTT mapping, MCP stdio/HTTP transports and web UI have executable coverage. Full product acceptance and physical hardware support are not established; see [Implementation and acceptance status](docs/implementation-status.md).

These documents specify the complete intended product: selected architecture, capabilities, interface contracts, resource targets and operating behavior. They do not prescribe development phases or a reduced prototype. Design requirements are distinguished from measured and implemented support.

The gateway will own Zigbee network management and operate without Home Assistant, a cloud account, or a particular hardware vendor. Native Linux packages and a container image are planned for ordinary servers, single-board computers, and embedded hubs.

## Priorities

These are the product priorities, in this order:

1. Performance: minimize and bound resource consumption while preserving correct behavior.
2. Scalability: support independent connectors and multiple independent Zigbee networks.
3. A modern stack and maintainable, versioned contracts.
4. Security across radio input, management interfaces, device support, and updates.
5. A friendly standalone web interface.

Correctness, basic access control, and protection of network keys are product requirements. They cannot be traded away for a better benchmark.

## Product architecture

Rust radio backends feed a Zigbee engine and device compatibility layer. The application maintains typed resources, components, capabilities, state, commands, and events. MQTT, the HTTP/WebSocket API, Home Assistant integration, MCP, and the web interface consume this common model.

The daemon is one process using Rust, Tokio, Axum and SQLite with bounded tasks and storage. Device support combines shared Rust implementations, TOML profiles compiled into indexed runtime data, and native handlers for complex exceptions. The selected UI is Preact, TypeScript, Vite and static CSS, delivered as optional prebuilt browser assets.

Use the least reasonably achievable RAM and CPU for the complete workload while preserving correctness, reliability, required security and acceptable latency. There is no fixed daemon or connector RAM/CPU acceptance threshold: reaching a particular number does not end optimization. Representative measurements, allocation and execution-profile reviews, and documented tradeoffs establish efficiency; see [Performance](docs/performance.md). Queue, cache and scheduling limits remain explicit overload protections.

The [interface specification](docs/interfaces.md) defines the own HTTP/WebSocket API, MQTT with Z2M interoperability and HA discovery, HA/ZHA remote gateway compatibility, MCP, and the standalone web UI.

Measure and review RAM and CPU with **50, 200 and 1,000 devices** after significant functionality or dependency changes, at least weekly during active development, and before release/acceptance. Retain comparable evidence and assess further reasonable reductions; see the [measurement and review cadence](docs/performance.md#measurement-and-review-cadence).

The default deployment is the Zigbee core plus its API. Web UI serving, MQTT, the ZHA compatibility connector, and MCP are enabled explicitly. These optional components are part of the product and remain uninitialized while disabled.
The selected host-based Zigbee design uses an original reusable Rust library in this repository. It is compiled into the `full` build, the Windows program and the `headless-zhs` release variant, switched off until enabled; the `headless` build excludes it and its exclusive dependencies. The library and its `zhs` backend run on the RCP emulator and were checked on one OpenThread RCP for forming, joining and control; physical validation of its network management protocols is pending. See the [host-stack design](docs/host-stack.md) and [source/standards comparison](docs/host-stack-comparison.md).


## zeesm in HomeSM

HomeSM, a home automation system, uses zeesm as its Zigbee module, and the same program and package serve both uses: `zeesm serve` runs the standalone gateway, and `zeesm module`, which only a HomeSM core starts, speaks HomeSM's module protocol instead of the HTTP API, web UI and MQTT. HomeSM draws every screen itself: zeesm reports its network (radio, channel, devices) and offers its Zigbee functions as HomeSM set-up conversations, among them the network's set-up, the channel after an energy scan, Touchlink, groups, scenes stored in the lights, bindings, a check-up, the map and replacing the radio. See [HomeSM module role](docs/homesm-module.md).

## Documentation

| Document | Purpose |
| --- | --- |
| [Product vision](docs/vision.md) | Users, positioning, product priorities, and boundaries |
| [Comparison](docs/comparison.md) | zeesm, Zigbee2MQTT and ZHA across resources, interfaces, device support, security and usability |
| [Implementation and acceptance](docs/implementation-status.md) | Executable behavior, E2E evidence, remaining requirements and validation commands |
| [Product requirements](docs/requirements.md) | Complete product capabilities and validation criteria |
| [Architecture](docs/architecture.md) | Runtime ownership, processing paths, storage, and selected stack |
| [Original host stack](docs/host-stack.md) | Original Rust library, RCP boundary, dedicated builds, bounded resources and security recovery |
| [Host-stack comparison](docs/host-stack-comparison.md) | Grouped zigbee-on-host, Ziggurat, standard and proposed zeesm capabilities with pinned evidence |
| [Network management](docs/network-management.md) | Networks, devices, groups, bindings, scenes, OTA, backup, and migration |
| [Backup format](docs/backup-format.md) | Local coordinator snapshots, encrypted exports, logical records and restore boundaries |
| [Device model](docs/device-model.md) | Identity, components, capabilities, state, and relationships |
| [Device compatibility](docs/device-compatibility.md) | Profiles, manufacturer behavior, porting, and validation |
| [Profile format](docs/profile-format.md) | Authoring schema, matching, primitives, catalog format, and activation |
| [Interfaces](docs/interfaces.md) | Shared contracts and interface specifications: API, MQTT/Z2M, HA/ZHA, MCP, and web UI |
| [MQTT compatibility](docs/mqtt-compatibility.md) | Implemented Z2M mappings, transaction behavior, protocol fixtures and remaining compatibility |
| [MCP](docs/mcp.md) | Stdio and HTTP operation, OAuth configuration, scoped tools, bounds and verification |
| [Wire contracts](docs/wire-contracts.md) | Public types, endpoints, operation admission, snapshots, errors, and permissions |
| [Performance](docs/performance.md) | Measurement definitions, workloads, and release gates |
| [Resource efficiency](docs/resource-efficiency.md) | Implemented CPU/RAM reductions, diagnostic measurements and limits |
| [Credential administration](docs/credentials.md) | Local bootstrap, scoped issuance, rotation, revocation and UI |
| [Security](docs/security.md) | Trust boundaries, permissions, and protections |
| [Deployment](docs/deployment.md) | Packaging, configuration, optional components, service lifecycle, and recovery |
| [HomeSM module role](docs/homesm-module.md) | `zeesm module` as HomeSM's Zigbee module: the two roles, the network report, the set-up conversations, the radio search, builds and the package |
| [Building](docs/building.md) | Debug, release, static musl and Windows builds; which build to judge RAM on and ship; compiler memory |
| [Decisions](docs/decisions.md) | Selected engineering decisions, rationale, dependency policy, and validation obligations |
| [References](docs/references.md) | Pinned reference repositories and limitations of existing evidence |

## Specification status

The product includes multi-network management, device control and compatibility, groups/bindings/scenes, OTA, backup/restore/migration, profile updates, diagnostics, and the optional UI, MQTT, ZHA, and MCP interfaces. See [Product requirements](docs/requirements.md) for the complete capability map.

The specifications select protocols, data formats, concurrency, queue/storage limits, performance budgets, backend families, credential/update policies, migration rules and deployment behavior. Release manifests record the exact compiled dependency graph and physically tested firmware/compatibility combinations. Linux development and optimized builds and emulator E2E tests are executable. Release packaging, complete-workload performance acceptance and physical hardware validation remain unverified.

Original project material is licensed under [Apache-2.0](LICENSE). Other libraries and projects included in it are under their own licenses, and reused upstream material retains its applicable notices and license obligations; see [Contributing](CONTRIBUTING.md).
