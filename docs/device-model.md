# Device model

The canonical application model describes resources, components, capabilities, properties, commands, and events independently of MQTT topics, HA entity IDs, and UI widget names.

## Composition

```text
Resource: four-channel relay
  Component: output-1
    Capability: switch
      Property: observed on/off state
      Command: set_on
  Component: output-2
    Capability: switch
  Component: output-3
    Capability: switch
  Component: output-4
    Capability: switch
  Component: system
    Capability: firmware
    Capability: diagnostics
```

A component represents an independently meaningful part of a resource. Profiles map endpoints, clusters, attributes, datapoints, and manufacturer messages into these components. Component identity must survive harmless profile reorganization; it is not necessarily identical to a Zigbee endpoint number.

A single HA entity may combine several capabilities. Conversely, several entities may present one resource. Connector mappings determine that representation without changing the canonical identity.

## Stable identity

- Persist UUIDv4 IDs for networks/resources and UUIDv5 component IDs derived from resource ID plus immutable profile component key.
- Record protocol identifiers, including IEEE addresses, as external identifiers with a scope.
- Treat a Zigbee short address as routing information, never the sole stable identity.
- Keep user names and display labels mutable without changing command addresses.
- Preserve these IDs on rejoin and compatible profile/network migration. Import an explicit old-to-new mapping when identities originate in another gateway; never derive identity solely from mutable names.
- Do not automatically merge resources across unrelated networks based only on a matching label.

## Device settings

`device.settings` updates a resource's display `name` and/or `ha_exposure` using the current resource revision and `configuration.manage` permission; `device.exposure` changes only `ha_exposure` with `network.manage`, as `device.rename` changes only the name. Names are trimmed, contain visible text and no control characters, and are limited to 128 characters. The inventory and operation result commit together before an update is published. Renaming preserves resource/component IDs, observations and protocol addresses.

Every resource reports `interview`. `complete` means the stored descriptor came from a full interview. `incomplete` means endpoints were read but the Basic manufacturer/model read did not finish, so the device carries the `Unknown` / `Unidentified Zigbee device` placeholder identity. `failed` means a device joined but no endpoint description was read: the gateway still records it, without components or control, so it can be listed, removed or interviewed again. `device.interview` takes `keep` (default `true`). With `keep: false` the device starts over: its profile assignment, custom name and `ha_exposure` are reset to the automatic defaults, and every binding, group membership and scene target that uses any of its components is detached and listed. MQTT `device/interview` keeps them.

A device that announces it left the network without rejoining (Z-Stack leave indication, Ember trust-center "device left", the host stack's leave), or confirms a `device.leave` request made without `rejoin`, keeps its resource, records and ID with `left_at` set; it is unavailable and cannot be controlled. When the device joins again, an interview that began after it left clears `left_at`, also a join interview that followed its announcement and did not finish: it is back with its previous name, groups and settings, without a notice or a decision. An interview that began before the device left does not, whether it finishes or fails after the leave: the device answered it before it went. A device that leaves again before its return was recorded keeps the time of its latest leave.

Every resource the gateway saw join says when in `joined_at`: the time the join interview that made its record was applied (also when the interview did not finish), or when a device that had left was back. It is stored with the resource, survives restarts, and changes with a revision of the resource like `left_at`. An announcement, a rejoin or a join interview of a device that stayed on its network (a new address, a driver's first contact after the gateway restarted) changes nothing (rejoins are `resource.rejoined` changes). A device the gateway only learned of (from the radio's own table when a network starts, a restored backup, an import, a record kept from before joins were recorded) has no `joined_at` until it joins. Re-interview with `keep: false` starts it over as above on the same resource. There is one resource per device throughout. `device.forget` still removes a device that left.

A device that joins one network (a join interview, also when it fails) is marked left in the same way on every other network that is not running, whether loaded or saved on disk: such a network can no longer reach the device and never hears it leave. Its record keeps its name, groups and settings, is not handed to that network's radio at its next start and is back when the device joins that network again. A running network keeps its record, and Green Power devices, which can be commissioned to several sinks, are never marked left this way. Nothing is sent to the stopped network's coordinator; the entries its firmware keeps for the device are left to the firmware.

A successful explicit `device.interview`, and an interview that follows the device announcing itself (a join or rejoin), set the device up from scratch as if it were newly added: the new descriptor, components, matched profile and automatic name apply, coordinator bindings that automatic setup created are retired, and the setup plan (coordinator bindings, reporting and vendor writes) runs again from its first step. Only choices someone made survive: the resource ID, a custom name, `ha_exposure`, a profile assignment that still matches, observations of unchanged components and history. Records that use a component the new definition drops or moves to another endpoint are detached instead of blocking the interview: their bindings are unbound through ordinary `binding.remove` operations, and a binding record whose unbind the device does not confirm is dropped because its component no longer exists; group members and scene targets are removed locally, and a scene left without targets is removed. People's records removed this way are listed in the interview operation result (`removed`) and in the device's interview diagnostics (`last_outcome`). An interview whose descriptor cannot be applied (for example an operation still uses the previous definition) records `last_outcome` with `applied: false` and the reason; an explicit interview also fails its operation with that reason. Interviews after a daemon restart re-resolve known devices without repeating setup. A failed rejoin interview never discards an earlier valid descriptor.

Bindings record `origin`: `device_setup` for coordinator bindings automatic setup created, `user` for any other `binding.set`. A coordinator binding stored before the field existed counts as automatic when the device's previous or new setup plan binds the same component and cluster to the coordinator.

A new device gets an automatic name: the catalog vendor and description when its interviewed identity matches a known device (for example `Aqara Vibration sensor T1` for `lumi.vibration.agl01`), otherwise its reported model. Renaming through `device.rename`, `device.settings` or MQTT sets `custom_name`, and a custom name is never changed automatically. Until then, an interview or later join that identifies the device replaces an automatic name: the `Unidentified Zigbee device` placeholder, the previous model or the previous automatic name. Stored records still named with the placeholder take the identified name when the daemon loads them.

`ha_exposure` selects `none`, `mqtt`, or `zha`. The default is `mqtt`, preserving automatic discovery when the optional MQTT connector is enabled; this value does not enable a connector. Ordinary API access and non-HA MQTT use remain independent. MQTT rejects ambiguous display-name commands and resolves aliases against the committed inventory at command admission; IEEE addresses remain stable command addresses.

The MQTT connector records owned discovery topics durably before publishing them. Exposure/profile changes remove obsolete retained records, with generation-checked cleanup after the broker echoes each empty publication. Cleanup resumes after reconnect or re-enabling the connector. Topic ownership and pending cleanup are bounded, and unrelated discovery namespaces are untouched. Switching to ZHA requires old MQTT discovery to be cleared before automatic ZHA exposure; a disabled or disconnected MQTT connector can therefore leave a transition pending.

## Capability definitions

Definitions include a namespaced identifier and schema version, supported properties, value types, units, ranges, read/write permissions, commands, events, and presentation hints. Supported optional features are explicit per instance.

Share immutable definitions rather than copying labels, units, and schemas into each state value. Keep protocol-specific behavior in the profile or handler, not in UI controls.

## State and evidence

### Color units and commands

Color support is endpoint-specific. `zeesm.color_xy@1` exposes `color_x` and `color_y` as fractions from zero through `65279/65536`; `color.xy.set` requires both `x` and `y`. `zeesm.color_hs@1` exposes hue in degrees (0–360) and saturation in percent (0–100); `color.hs.set` requires both. `zeesm.color_temperature@1` exposes `color_temperature_mired`; `color.temperature.set` takes integer `mired` within the interviewed physical range. A missing or inconsistent physical range leaves readings available and makes the command unavailable, with the reason exposed by action discovery. `zeesm.color_mode@1` reports `hs`, `xy`, or `temperature` independently of those numeric readings.

Commands accept optional `transition_ms` from zero through 6,553,400 and round up to Zigbee's 100 ms transition unit. XY values quantize to 1/65,536; hue and saturation quantize to their 0–254 wire ranges. Desired-state expectations use those same quantized values. Color commands preserve on/off and use the device's configured Color Control options. They do not guarantee that an off lamp will illuminate or physically complete a transition when the protocol acknowledges the command.

Standard profiles require the corresponding `ColorCapabilities` bit from the interview, using its exact bitmap wire type. Dynamic reports cannot create support for an absent mode. Color primitive units are fixed and reject additional rational profile scaling. Invalid sentinels become unknown; malformed types and out-of-range non-sentinel readings do not replace previous valid state.

MQTT uses endpoint-scoped `color` objects (`x`/`y`, `hue`/`saturation` and Home Assistant's `h`/`s`), `color_temp` in mired, and `color_mode` (`xy`, `hs`, `color_temp`). It appends an endpoint suffix when more than one endpoint has color metadata. Set payloads accept a color (`{x, y}`, `{hue, saturation}` or `{h, s}`), a color temperature, switching and brightness together with an optional `transition` in seconds; common API validation still controls admission. Exposes metadata records available modes and physical temperature limits. The browser presents separate observed readings and entered values, range-constrained controls, transitions and unavailable-range guidance. MCP uses the common actions and discovery schema.

### Observations and operation evidence

Observed values distinguish known, unknown, and unavailable conditions. Carry the relevant observation time, freshness, and source. A stale battery reading is not the same as a fresh reading with the same number.

Track requested values and pending operations separately. Use explicit outcomes such as succeeded with confirmation, failed, cancelled, expired, or unknown. Record what established success: transport acknowledgement, protocol response, or observed state. Do not imply physical confirmation when the protocol cannot supply it.

State-changing operations persist the intended property paths and values at admission. Completion evidence includes only decoded, known observations of those paths from the operation's response. It distinguishes matching, conflicting and partial observations. Reads and toggles record observed values without inferring a requested state from a possibly stale prior reading. Unrelated telemetry, unknown values and undecodable reports cannot establish confirmation. A successful protocol response can coexist with a conflicting observation; the UI presents both explicitly.

A hardware button press is an event. Two identical presses remain two events. Each event gets a process-epoch sequence identity; bounded replay and resynchronization follow [Wire contracts](wire-contracts.md#websocket-and-snapshot-contract).

`zeesm.button@1` declares action events separately from properties and commands. Standard On/Off client commands produce `off`, `on` and `toggle`; Level Control client commands produce move-to-level, move-up/down, step-up/down and stop actions with typed parameters. A received command describes the remote's intent, not an observed change in another device. The eight-bit Zigbee sequence is diagnostic metadata, not an event identity or a deduplication key. Each delivered frame receives its own application cursor; lower-layer duplicate handling remains the coordinator's responsibility.

Native On/Off and Level Control unicast indications receive a ZCL Default Response after the shared device interpretation decision. Success acknowledges interpretation and event acceptance, not delivery to every connector or physical actuation. Disabling default responses suppresses success replies; malformed, unsupported and invalid-field commands still receive the corresponding error. Replies preserve the incoming transaction sequence and manufacturer header and reverse direction. Broadcast/group commands and incoming Default Responses receive no reply through this path. Unknown devices, other destination endpoints and invalid ZCL headers are rejected before application interpretation. Replies leave through the coordinator session's bounded reply queue under the five-second deadline of the frame they answer ([Native command replies](decisions.md)), each taking its device's turn like any exchange with the device, so it never passes the device's exchange in flight or goes out while Touchlink has the radio on another channel; a reply that cannot be delivered or gets no turn in time is counted and logged and never ends the coordinator link, and a reply that finds the queue full is dropped and counted.

Each native observer owns at most one interpretation receipt and response transmission. It reuses the existing bounded radio queue and coordinator transport, with a shared five-second deadline and no extra idle task, retry queue or per-device timer. Queue loss, missing receipts or failed response delivery close the session and produce explicit loss/disconnection evidence; they never fabricate success or replay a physical action. Other cluster families retain their dedicated exchange/response rules.

An `event` change targets the component and carries `resource_id`, `capability`, `event`, `parameters` and `source`. Action evidence also includes the endpoint, cluster, command and Zigbee sequence. Events use the existing bounded replay queue and current resource/network access checks. They never enter current-value checkpoints or a persistent event log. A fresh snapshot cannot reconstruct old presses. Coordinator disconnection or lost input emits a `gap` event for affected online button components; stream history eviction independently requires the normal `stream.gap` recovery.

## Relationships

| Relation | Meaning |
| --- | --- |
| part_of | Composition of a product or resource |
| located_in | Physical installation location |
| controls | A configured or established control relationship |
| member_of_network | Logical network membership |
| connected_via | Management connectivity through another resource |

Keep observed mesh parents/routes separate from stable composition and membership. Observations may become stale. Record the source of a relationship: discovered, configured, or inferred. Do not treat inference as authorization.

A relay installed in a cabinet can control lighting in a different room. Store optional location records as UUID, name, kind (`building`, `floor`, `room`, `zone`, `custom`) and optional parent UUID. `located_in` describes installation location; a separate `serves` relation describes a component's controlled area. Reject hierarchy cycles. No hierarchy is required for Zigbee operation and location inference never grants access.

## Serialization and evolution

Public payloads use stable IDs, explicit types, and versioned schemas. Internally, use compact typed state and prepared indexes. JSON is a boundary format, not a required internal object representation.

The exact wire types, version rules and numeric encodings are in [Wire contracts](wire-contracts.md). Capability schemas use explicit units and finite numeric ranges; unknown capabilities remain typed metadata without guessed semantics. Reject incompatible profile ABIs. Identity-changing updates require the explicit aliases and rollback generation in [Profile format](profile-format.md).

Network keys and sensitive radio credentials must never appear in ordinary resource descriptions, subscriptions, diagnostics, or generated MCP tools.
