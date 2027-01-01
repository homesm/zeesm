# Product vision

The product is zeesm, an independent Zigbee system manager designed to run Zigbee networks on lightweight boards. It should support users' devices reliably, integrate with their existing systems, and consume measurably fewer host resources for equivalent work.

The product targets standard coordinator firmware and supported adapters from multiple vendors. Radio firmware remains responsible for its network-coprocessor functions; zeesm implements the host service.

## Intended users

- Home users connecting Zigbee devices to Home Assistant or another MQTT consumer.
- Users who want a complete standalone pairing, management, and control interface.
- Operators running multiple independent Zigbee networks on one host.
- Appliance makers and embedded users with limited memory, CPU, and storage.
- Developers integrating through an API or MCP without implementing Zigbee behavior themselves.

## Ordered priorities

| Rank | Priority | Consequence |
| --- | --- | --- |
| 1 | Performance and resource efficiency | Use the least reasonably achievable RAM and CPU; measure idle cost, growth with devices, connector overhead, peaks, wakeups, and writes. Continue worthwhile optimization at any measured footprint or utilization, without fixed RAM/CPU thresholds. Bound storage, buffering and work. |
| 2 | Scalability | Add connectors without duplicating device logic. Separate coordinator ownership and network state. Slow consumers must not stall radios. |
| 3 | Modern stack and future maintainability | Use Rust and explicit, versioned contracts. Maintain schema migrations, stable identities, and reproducible builds. |
| 4 | Security | Enforce authorization consistently, protect secrets, constrain untrusted inputs, and authenticate updates. |
| 5 | User friendliness | Provide understandable installation, pairing, control, diagnostics, and recovery through a standalone UI. |

Correct behavior and required security protections apply across the product. The ranking guides design tradeoffs, not implementation order.

## Differentiation to establish

The product must demonstrate:

- Lower measured resource consumption at a documented compatibility level.
- Predictable operation when clients disconnect, devices misbehave, or reports arrive in bursts.
- One consistent device model and command lifecycle across interfaces.
- Device-support updates with validation, provenance, and rollback.
- Clear progress and actionable diagnostics for ordinary users.

## Product boundaries

The product includes multi-network and coordinator management, device discovery and interviews, configuration, reporting and control, persistent state, groups, bindings, scenes, OTA, backup/restore/migration, profile updates, diagnostics, and standalone management through the API and optional UI. ZHA remote gateway compatibility, Z2M interoperability, HA discovery, and MCP are product capabilities. The default deployment starts only the Zigbee core and API; UI serving and other connectors are optional to enable. See [Product requirements](requirements.md).

Replace the ZHA/zigpy Zigbee backend with standalone zeesm, connected through remote RPC to HA's ZHA gateway boundary with the required HA-side changes. Preserve the HA-side ZHA integration experience for supported functions. Specify and validate the contract and patch/version matrix; see [HA/ZHA compatibility](interfaces.md#hazha-compatibility) in the interface specification.

zeesm is a Zigbee gateway. General home automation execution, other radio protocols, application hosting, and large historical analytics belong to external consumers. The product boundary keeps the core focused on Zigbee operation and efficient integration.

## Deployment direction

Target Linux x86-64, AArch64 and ARMv7 hard-float with native service packages and OCI images. A platform enters the verified support matrix after build, installation, transport, upgrade and hardware tests pass. A Windows x86-64 console build runs the daemon on a PC; Windows and macOS are outside the native service target matrix. [Deployment](deployment.md) defines packaging, configuration and optional features.

Local operation is independent of cloud accounts and Home Assistant. Supported hardware must operate without vendor-specific management services or identity systems.

## Release claims

Publish an explicit device/feature and coordinator/firmware matrix. State the tested subset of Z2M interoperability. A compatible MQTT payload does not establish network migration compatibility. A profile that loads successfully does not establish that all physical device functions work.

Resource-efficiency acceptance requires evidence that the complete workload uses the least reasonably achievable RAM and CPU, with allocation and execution-profile reviews, representative measurements and justified tradeoffs as specified in [Performance](performance.md). No fixed RSS, CPU-utilization or wakeup number establishes success or ends optimization. There is no measured speedup, verified physical-device maximum, or unqualified drop-in replacement claim. Requirements and demonstrated support are distinct.
