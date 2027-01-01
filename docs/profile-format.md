# Device profile format

Profiles are declarative TOML 1.0 documents. The compiler validates their decoded representation against JSON Schema 2020-12, resolves shared primitives, and emits an indexed CBOR catalog. Runtime uses immutable prepared plans and compact indexes; it does not parse TOML on reports or evaluate arbitrary expressions.

The published [authoring schema](../schemas/profile-v1.schema.json) describes the currently implemented source fields. The fixed schema compiles into Rust validation code during the build. Parsing checks the original decoded document before applying defaults or converting it to typed fields, with a 64 KiB input bound and no runtime schema cache or remote reference lookup. Schema errors identify bounded, escaped instance paths without echoing rejected values. Semantic validation additionally checks UTF-8 byte lengths, referenced component/capability identities, primitive contracts, duplicate wire mappings and predicate relationships. Compiled records receive those semantic checks independently when loaded. Unknown and unimplemented fields are rejected; the complete product fields below remain requirements, with their implementation status tracked separately.

## Schema version 1

| Field | Meaning |
| --- | --- |
| `schema_version` | Integer 1; incompatible versions are rejected |
| `id`, `version` | Namespaced immutable profile ID and semantic version |
| `runtime_api` | Integer primitive ABI major, starting at 1 |
| `vendor`, `model`, `description` | Display metadata with bounded UTF-8 strings |
| `source` | Upstream repository URL, commit, file, license and attribution record; empty for independently authored behavior |
| `matches` | Array of exact manufacturer/model/firmware/endpoint/cluster predicates |
| `components` | Stable keys and capability definitions referencing shared templates |
| `mappings` | Attribute/property and outbound command mappings to named primitives |
| `events` | Bounded inbound cluster-command mappings to shared event primitives |
| `setup` | Bounded ordered read/write/bind/report/command/wait steps |
| `datapoints` | Tuya datapoints described by the profile: wire type, scaling, enumeration names and access ([below](#profile-defined-datapoints-and-attributes)) |
| `attributes` | Manufacturer-specific attributes described by the profile: cluster, attribute, manufacturer code, ZCL type, scaling, enumeration names and access |
| `same_as` | The manufacturer and model of a known device whose table-driven interpretation this device shares ([device aliases](#device-aliases)) |
| `compose` | `true` adds the profile's parts to the device's standard composition instead of replacing it ([composing profiles](#composing-profiles)) |
| `handlers` | Named compiled manufacturer handlers with validated parameters |
| `migration` | Explicit component aliases and compatible prior profile versions |

Unknown keys, duplicate IDs, unresolved primitive references, non-finite numbers and cyclic dependencies are errors. Strings are at most 512 bytes except the 4 KiB description/provenance fields. One source profile is at most 64 KiB, with 32 components, 256 attribute mappings, 64 event mappings, 64 matching alternatives, 32 setup steps, 64 datapoints and 64 attributes.

```toml
schema_version = 1
id = "example.single_switch"
version = "1.0.0"
runtime_api = 1
vendor = "Example"
model = "Single switch"
description = "Illustrative schema example; not a supported physical device."

[[matches]]
manufacturer = "Example"
model = "SW1"
endpoint = 1
input_clusters = [6]

[[components]]
key = "output"
capabilities = ["zeesm.switch@1"]

[[mappings]]
component = "output"
capability = "zeesm.switch@1"
primitive = "zcl.on_off"
endpoint = 1
cluster = 6
attribute = 0
```

## Setup plans

A setup plan is the profile's ordered list of device configuration steps, applied once after interview through ordinary operations. Each step names a component of the same profile. `bind` and `report` address mapped clusters and reportable properties; `read`, `write` and `command` address attributes and commands of the component's generic standard cluster by name (`write` takes a literal `value` or `coordinator_ieee = true`); `wait` pauses the plan for 1–600 `seconds`:

| Kind | Fields | Effect |
| --- | --- | --- |
| `bind` | `component`, `cluster` | `binding.set` from the component's endpoint and cluster to its network coordinator. The cluster must be a mapping or event cluster of that component. Input clusters deliver reports; output (client) clusters deliver commands. |
| `report` | `component`, `property`, `minimum_interval_s`, `maximum_interval_s`, optional `change_raw` | `reporting.configure` for a reportable mapping property, followed by the shared device readback. Analog properties need `change_raw` within the attribute's range; discrete properties reject it. |

```toml
[[setup]]
kind = "bind"
component = "temperature"
cluster = 1026
[[setup]]
kind = "report"
component = "temperature"
property = "temperature"
minimum_interval_s = 10
maximum_interval_s = 3600
change_raw = 10
```

Validation rejects duplicate steps, unknown components, clusters the component does not map, non-reportable properties and inverted intervals. Fallback composition prefixes the component of a non-primary endpoint with `ep<id>.` exactly as it does for mappings.

The daemon applies a plan when a device's profile resolves after interview, when its resolved profile or version changes, and at startup for devices whose current plan was never applied. Steps run sequentially per device; each network has at most one setup operation in flight, and setup admission stops while the operation log is at least half of its retention limit. A confirmed coordinator binding already in the inventory satisfies its `bind` step without radio work. The binding quota is 512 plus three per admitted device (3,512 for 1,000 devices), so the setup bindings of a full inventory of colour lights (On/Off, Level Control and Color Control) leave the general allowance available. A composed fallback profile binds each cluster of an endpoint once, whichever of its profiles asks, and carries the newest version among its profiles, so a setup step a profile gains reaches devices set up before. A failed step is retried after 30 s, 60 s, ... up to `[device_setup].attempts` (default 3, range 1–10); the plan then continues with the next step. The durable per-device outcome records the `profile_id@version` and whether every step succeeded. A completed outcome is never repeated for the same profile version; an incomplete one is retried after the next interview. `[device_setup].enabled = false` disables automatic setup. The operations are owned by the `admin` principal and appear in the operation log with their binding readback and reporting verification evidence. Pending steps are runtime state: a restart re-queues every device whose current plan has no recorded outcome. Outcomes are checkpointed when the setup queue drains and at the 30-second maintenance checkpoint; after a crash before that, the idempotent plan is applied again. A step refused at admission because the network is still starting, at capacity or busy is retried after 2 s without consuming an attempt.

Read, write, command, wait and action steps are implemented; see [Implementation status](implementation-status.md#automatic-device-setup).

## Matching

Match in order: explicit user assignment validated against the interview; full endpoint/cluster fingerprint with manufacturer/model; exact manufacturer plus model; exact model with its required clusters; the same three tiers over [local profiles](#local-profiles) when no catalog profile matched; validated standard fallback. Within a tier, more exact firmware and descriptor predicates outrank less specific matches. Equal-specificity conflicting profiles are ambiguous: expose candidates and require assignment. Catalog order never breaks a tie. No regular expressions or guessed datapoint semantics.

Normalize protocol strings only by removing protocol padding/null terminators; retain original bytes in diagnostics. No case folding unless the profile explicitly declares a tested alternate exact value. Device firmware ranges use numeric tuple comparisons when a profile supplies a parser; otherwise use exact strings. Matching is indexed by model/manufacturer; arbitrary full-catalog scans do not run on ordinary reports.

## Endpoint and firmware predicates

Each match includes its primary `endpoint` and required `input_clusters`. Optional `output_clusters`, `profile_id`, `device_id` and `device_version` further constrain that endpoint. `endpoints` supplies a complete fingerprint: every entry has `id`, `profile_id`, `device_id`, `input_clusters`, `output_clusters`, and an optional `device_version`. The interviewed endpoint set and both cluster sets must match exactly, independent of ordering. Duplicate endpoints/clusters are invalid. An omitted descriptor value is unknown and cannot satisfy an exact predicate.

`firmware` matches the Basic cluster software-build string exactly after protocol padding removal. Alternatively, `firmware_range` has `parser = "dotted_u32"` and inclusive `minimum`/`maximum` integer arrays. This parser accepts one to four decimal components, compares numeric tuples, and pads missing trailing components with zero. It does not remove a leading `v`, infer vendor encodings, or compare lexically. Exact firmware and a firmware range cannot both appear in one alternative.

```toml
[[matches]]
manufacturer = "Example"
model = "SW1"
endpoint = 1
input_clusters = [6]
firmware_range = { parser = "dotted_u32", minimum = [1, 2], maximum = [1, 9, 99] }

[[matches.endpoints]]
id = 1
profile_id = 260
device_id = 256
device_version = 0
input_clusters = [0, 4, 5, 6]
output_clusters = [25]
```

Full fingerprints with manufacturer/model outrank manufacturer/model-only matches. Firmware specificity precedes the count of other exact descriptor predicates within a tier. A selected plan's mappings must be supported by the interview. Standard fallback accepts known Home Automation or Zigbee Light Link profile IDs; it does not infer standard semantics for an unknown application profile solely from a cluster number.

The diagnostic endpoint `GET /api/v1/resources/{id}/interview` returns the retained descriptor, full endpoint list and raw Basic identity bytes. It requires `read` and `diagnostics` scopes plus the applicable resource/network grant. Invalid UTF-8 identity bytes remain diagnostic bytes and do not become a lossy match string.

## Primitive and handler contract

### Interviewed feature predicates

`matches.attributes` constrains static, typed facts obtained during the device interview. Each predicate names `cluster`, `attribute`, `data_type`, `mask`, and `equals` on the match's endpoint; it succeeds only when a recorded value with that exact Zigbee wire type satisfies `(value & mask) == equals`. All predicates must match. An absent fact never satisfies a predicate, including one testing a zero bit. The cluster must also appear in `input_clusters`. At most 32 predicates are allowed per match, with one predicate per cluster/attribute; masks are nonzero, fit the declared unsigned/bitmap/enum type, and include every bit in `equals`.

For example, a standard XY color profile requires the XY bit in the Color Control cluster's `ColorCapabilities` bitmap. Cluster presence alone is insufficient:

```toml
[[matches.attributes]]
cluster = 768
attribute = 16394
data_type = 25
mask = 8
equals = 8
```

Descriptors retain at most 128 `interview_attributes`, each identifying its endpoint, cluster, attribute, wire type and unsigned value of at most 32 bits. Duplicate facts, references outside the descriptor and out-of-type values are invalid. Discovery facts are separate from changing observations and cannot activate new commands in response to an ordinary report. A fresh interview and profile resolution establish the next definition. The diagnostic API and UI expose the retained facts. Color Control discovery reads the mode bitmap and physical color-temperature bounds; unsupported or wrongly typed replies never establish a mode.

### Standard primitives

#### Command events

An `events` entry requires `component`, `primitive`, `endpoint` and a nonempty unique `actions` list. The component must declare `zeesm.button@1`. `zcl.on_off_commands` uses output cluster 6 and accepts `off`, `on`, `toggle`. `zcl.level_commands` uses output cluster 8 and accepts `brightness_move_to_level`, `brightness_move_up`, `brightness_move_down`, `brightness_step_up`, `brightness_step_down`, `brightness_stop`. A mapping may select a subset of its primitive's actions. At most one mapping owns each endpoint/cluster; mappings sharing a component must use the same endpoint. Interviewed output clusters establish applicability. A matcher may have no input clusters when it declares at least one output cluster; an entirely unconstrained cluster match remains invalid. The Basic cluster is not required on a remote's secondary endpoint. Standard fallback composition remaps event endpoints and stable keys alongside attribute mappings.

Only standard client-to-server cluster commands match these primitives. Manufacturer-specific frames, unsupported commands, invalid modes, wrong endpoints and malformed payload lengths produce no action. Level Control accepts its required fields with either no options or the complete two-byte mask/override pair. Parameters retain level, rate or step size where applicable, `with_on_off`, and transition time in milliseconds; the reserved default transition is represented by `default_transition: true`. Event decoding has no timer, per-device accumulator or deduplication cache. Prepared plans share an immutable endpoint/cluster index. Empty `events` fields are omitted from serialized older profiles so their content identities remain unchanged.

#### Other primitives and handlers

The standard primitive set includes ZDO interview/descriptor handling; ZCL attribute reads/writes/reports and command responses; on/off, level, color, measurements, metering, power/battery, IAS, closures, thermostat/fan, groups/scenes and OTA mappings. Capability presence still follows device interview and profile evidence.

Declarative transforms are identity, fixed rational scaling, signed/unsigned conversion, finite enum lookup, bounded bit extraction, fixed-offset binary fields, unit conversion and explicit calibration with range checking. Overflow, unknown enums and malformed binary lengths produce typed decoding errors. There are no loops, recursion, dynamic evaluation or unbounded matching expressions.

Shared native handler families include Tuya datapoints/initialization, Aqara manufacturer structures, multi-endpoint remapping, report/configuration quirks, and bounded chunked transfers such as Zosung. A handler declares input clusters/commands, output capabilities/events, maximum state bytes, timeouts and required setup actions. It receives bounded frames and emits typed effects through shared services; it receives no filesystem/network/secret API. This is an API discipline, not a sandbox for native code.

### Device aliases

`same_as = { manufacturer = "...", model = "..." }` makes the gateway interpret a matched device as it interprets the named known device. It applies the standard clusters, Tuya datapoint table, manufacturer attributes, Lumi reports, button layouts, cover kinds and battery curves that identity selects to the device's own interviewed endpoints. Table entries that also require application or hardware versions or particular endpoints are checked against this device's own interview.

A profile with `same_as` declares `components = []` and `mappings = []`, and no events, setup, datapoints, attributes or migration. Validation rejects an identity that selects no Tuya or manufacturer table entry. The resolved plan carries the alias profile's own ID and version, so setup outcomes and assignments name it. Time synchronization answers and the interview's extra Basic reads still follow the identity the device itself reports.

```toml
schema_version = 1
id = "local.example.rebadged_thermostat"
version = "1.0.0"
runtime_api = 1
vendor = "Example"
model = "Rebadged thermostat"
same_as = { manufacturer = "_TZE200_known", model = "TS0601" }
components = []
mappings = []

[[matches]]
manufacturer = "_TZE204_rebadge"
model = "TS0601"
endpoint = 1
input_clusters = [0, 4, 5, 61184]
```

### Composing profiles

A profile with `compose = true` adds its components, mappings, events, setup, datapoints and attributes to the standard composition the device would get without it: fallback profiles, generic standard clusters and the table-driven handlers its identity selects. A cluster the profile maps or takes events from on an endpoint replaces the composed interpretation of that cluster on that endpoint. Profile datapoints replace composed Tuya datapoint mappings, and a profile attribute replaces a composed mapping of the same cluster and attribute. Composed components left without mappings or events are dropped together with their setup steps. A component key that the composition also uses is refused. A composing profile may declare no components, but the combination must have at least one. It cannot also use `same_as`. Drafts from [device support](device-compatibility.md#adding-support-for-a-device) compose, so what already works keeps working.

### Profile-defined datapoints and attributes

A profile can describe Tuya datapoints and manufacturer-specific attributes itself, without a compiled table entry. A component holding them declares `zeesm.datapoints@1` or `zeesm.attributes@1`. Its capability description is built from the profile: each property has its type, unit, range, enumeration names and access, and the commands list the writable properties. Writes and reads use the shared `tuya.set`, `tuya.query`, `vendor.set` and `vendor.read` actions and the same encoded exchanges as table-driven devices. MQTT, Home Assistant discovery and the web UI present these properties like any other.

```toml
[[components]]
key = "device"
capabilities = ["zeesm.datapoints@1"]

[[datapoints]]
component = "device"
endpoint = 1
dp = 2
property = "temperature"
type = "value"
access = "read"
numerator = 1
denominator = 10
unit = "°C"

[[datapoints]]
component = "device"
endpoint = 1
dp = 4
property = "mode"
type = "enum"
access = "read_write"
values = [{ name = "auto", value = 0 }, { name = "manual", value = 1 }]
```

| Datapoint field | Meaning |
| --- | --- |
| `component` | A component of this profile that declares `zeesm.datapoints@1` |
| `endpoint` | The endpoint that lists the Tuya cluster (0xEF00) as an input cluster |
| `dp` | Datapoint number 1–255, unique in the profile |
| `property` | Property key, 1–64 bytes of lowercase letters, digits and `_`, unique in the component |
| `type` | The Tuya wire type: `bool`, `value` (signed 32-bit), `enum` (8-bit), `bitmap` (unsigned 8, 16 or 32-bit, read-only), `string` or `raw` (hexadecimal) |
| `access` | `read`, `read_write` or `write` |
| `numerator`, `denominator` | `value` only: reading = raw × numerator ÷ denominator, with a nonzero numerator and a positive denominator; a write divides back and must give an integer |
| `minimum`, `maximum` | `value` only: the accepted range of raw device values, before scaling; the capability states it in reading units |
| `unit` | Display unit, at most 16 bytes |
| `values` | Required for `enum`, otherwise absent: 1–32 `name`/`value` pairs with unique property-key names and unique values 0–255 |

A report decodes by the declared type. A value that does not fit it, such as text for a `bool` or an enumeration number without a name, produces no observation. `tuya.set` writes named writable properties with a data request (command 0x00). `tuya.query` asks the device for every datapoint and is a valid setup `action`.

```toml
[[components]]
key = "settings"
capabilities = ["zeesm.attributes@1"]

[[attributes]]
component = "settings"
endpoint = 1
cluster = 0xFCC0
attribute = 0x0009
manufacturer_code = 0x115F
data_type = 0x20
property = "operation_mode"
access = "read_write"
values = [{ name = "command", value = 0 }, { name = "event", value = 1 }]
```

| Attribute field | Meaning |
| --- | --- |
| `component` | A component of this profile that declares `zeesm.attributes@1` |
| `endpoint` | The endpoint the attribute belongs to. A standard cluster must be listed as an input cluster there; a manufacturer-specific cluster need not be advertised |
| `cluster`, `attribute` | A manufacturer-specific cluster (0xFC00 and above), an attribute identifier the standard cluster does not define, or any attribute together with `manufacturer_code`. A standard attribute uses the standard primitives instead. Each endpoint/cluster/attribute appears once |
| `manufacturer_code` | Optional; sent with every read and write of the attribute |
| `data_type` | ZCL type: `0x10` boolean, `0x18`–`0x1b` bitmaps, `0x20`–`0x23` unsigned and `0x28`–`0x2b` signed integers of 1–4 bytes, `0x30`/`0x31` enumerations, `0x39` single-precision float, `0x42` character string |
| `property`, `unit`, `values` | As for datapoints; `values` applies to the enumeration types and is optional there |
| `access` | `read` or `read_write` |
| `numerator`, `denominator`, `minimum`, `maximum` | Integer and float types only, as for `value` datapoints |

`vendor.read` reads every attribute of the component, grouped by endpoint, cluster and manufacturer code, and is a valid setup `action`. `vendor.set` writes one writable property and checks the Write Attributes Response. A report whose value does not fit the declared type produces no observation. Reporting configuration (`report` steps) does not apply to these attributes.

Setup has at most two retries per safe step, explicit per-step deadlines and a 120-second active execution budget. A sleeping device can pause waiting for wakeup under a separate job deadline; it cannot cause a busy loop or unlimited queued retries. Non-idempotent steps never retry automatically after uncertain delivery.

## Catalog and activation

Each catalog contains a schema/versioned manifest, a string table, exact-match index, individually sized CBOR profile records and provenance/license files. Use deterministic CBOR encoding and validate offsets, lengths and decoded records before use; do not reinterpret untrusted bytes as Rust structures. Keep matching metadata small, load plans on demand, and share plans across identical profile instances. [Performance](performance.md) defines cache and catalog limits.

Distribute the catalog as a `.tar.zst` package that a [package list](wire-contracts.md#package-lists) names ([update trust](security.md#update-and-catalog-trust)). Reject absolute paths, parent traversal, links, duplicate files and decompression beyond manifest/installation quotas. Cap the Zstandard decoding window at 8 MiB for catalogs and backup imports; reject packages requiring a larger window. Downloads and verification are streamed. Parsing and compression run on bounded workers.

Activation validates the whole catalog and affected active plans, prepares compatible replacements, then commits catalog identity and assignments atomically. Preserve component IDs through unchanged stable keys or explicit one-to-one migration aliases. Ambiguous merges/splits require an explicit user migration; never silently reassign identities. Retain the prior catalog and assignments as the rollback point. In-flight operations keep their old prepared plan until completion or cancellation; new work uses the activated generation.

A catalog package is installed only when the configured package list names it. An administrator may explicitly configure a local development catalog; mark it `unsigned-development`, preserve provenance, and never silently promote it to an installed catalog. This choice does not permit executable scripts. A profile requiring absent primitives or another ABI major is rejected without disturbing the active catalog.

Managed installation retains verified catalog, provenance, declared notices and a local verification receipt under a private generation UUID. Installation consumes the shared artifact/catalog disk quota and commits its record with the operation outcome. `catalog.activate` selects installed content through the shared service; `catalog.rollback`, a [dangerous action](administration.md), restores the previous selection and saved assignments. Both preserve a durable rollback point independently of the original development file. See [Catalog installation and activation](wire-contracts.md#catalog-installation).

### Component identity migration

A profile declares explicit renames with `[[migration]]`, an exact `from_profile`, one to 32 exact `from_versions`, and one to 32 `aliases` containing `from` and `to` component keys. At most eight migration rules are allowed. An origin profile/version pair must select exactly one rule. Each source and destination occurs once; destinations must exist in the new profile, and sources must no longer be current component keys. Cycles, merges, splits and collisions are rejected.

```toml
[[migration]]
from_profile = "example.single_switch"
from_versions = ["1.0.0", "1.1.0"]
aliases = [{ from = "output", to = "relay" }]
```

Managed activation applies a rule only to the declared previous resolved profile and version. Every source must exist on that device and every destination must be new to it. The destination retains the source component UUID. An unchanged key retains its existing UUID, including an identity inherited from an earlier alias. Group, binding and scene dependencies remain valid only when the same component ID, endpoint and capability definitions survive; a rename alone does not break them. Synthesized standard-profile combinations have no declared version history: the resolver does not infer cross-profile migrations. An explicit matching profile declares any required migration.

Rollback saves profile assignments and only the component IDs that differ from their deterministic key-derived defaults. It restores these identities independently of later assignment changes. The selection record is bounded to 1 MiB, with at most 1,000 device assignments and 32 saved identity exceptions per device; exceeding the combined encoded limit rejects activation before commitment. Devices added since the saved selection retain their current explicit assignments and must still resolve under the restored catalog.

## Compiled catalog storage

The indexed runtime file starts with the eight bytes `ZEESMCT2`, a little-endian 32-bit index length and a 32-byte SHA-256 of that index. The CBOR index contains stable profile identity/version/description, exact model keys, fallback eligibility, record-relative offsets, lengths and SHA-256 hashes. Independently encoded CBOR profile records follow contiguously. Hashes detect corruption and bind records to the validated index; remote authenticity still requires the separate signed distribution policy.

Limits are 64 MiB per file, 2 MiB encoded index, 64 KiB per record and 10,000 profiles, subject also to the 4 MiB resident index budget. An allocation-free structural pass bounds nesting to 16 levels, individual strings to 4 KiB, record containers to 256 entries and total decoded-node work before general deserialization. Profile validation applies the tighter field-specific bounds. Reject duplicate identities, malformed records, invalid offsets, hash mismatches and trailing bytes. Validate every record one at a time before exposing a catalog; retained RAM contains the index and active plans, not all decoded records.

Matching and explicit assignment read bounded records on a blocking worker. Ordinary reports and profile metadata pages perform no catalog-file reads. The actor awaits at most one catalog job at a time. Identical execution plans share allocations. Account catalog metadata, the weak sharing index allowance, device plan references and distinct active plans against 8 MiB compact/16 MiB standard. Reject an explicit assignment with `resource_limit` before inventory mutation when its replacement plan cannot fit. New discoveries remain visible and unresolved when capacity is exhausted; an existing active interpretation survives a failed replacement. Composite fallback construction additionally permits at most 32 selected records and 2 MiB of decoded input before the final component/mapping validation.

The compiler writes private temporary files, validates the complete candidate, then atomically replaces the destination and syncs its parent directory. A failed candidate preserves the previous output. Existing readers retain their prior open file generation after replacement. This file operation does not itself activate a signed update or replace in-flight device plans.

Legacy whole-catalog CBOR remains readable only up to 1 MiB encoded and 4 MiB decoded ownership. Larger legacy artifacts must be recompiled from profile sources; loading never rewrites the source file. The compiler limits each source to 64 KiB, the source set to 64 MiB and the source directory to 10,000 entries. See [implementation status](implementation-status.md) for signed-package, provenance and activation evidence and remaining validation.

Configuration application implements candidate-generation validation for the bundled and explicitly configured development catalogs. It prepares all current device plans before commitment, rejects lost support or excess ownership and checks component dependencies against the current inventory. Old and candidate generations coexist only during this bounded preparation. A durable content fingerprint detects replacement at an unchanged path and binds restart recovery to the generation that was checked. Recovery repeats plan validation before inventory persistence or radio startup. Unchanged stable keys preserve component IDs; component changes used by groups, bindings or scenes require those dependencies to be reconciled first. Signed catalog changes use the separate managed activation operation. Once a managed catalog is selected, configuration cannot replace its interpretation through `development_catalog`; changing that path is rejected by review and application. The managed rollback snapshot owns the original bytes. Before a managed selection exists, administrators replacing a development file must retain any generation needed for configuration recovery; configuration history alone cannot restore its bytes.

## Signed package wire format

The local verifier implements a strict version-1 distribution manifest as the first regular archive member, `manifest.json`, at most 64 KiB. Its fields are `schema_version = 1`, `kind = "zeesm-profile-catalog"`, `package_version`, `runtime_api = 1`, `catalog_format = 2` and `files`. The package version is a nonempty ASCII identifier of at most 64 bytes using letters, digits, `.`, `-` and `+`. Each file record contains exactly `path`, positive `length` and a lowercase 64-character SHA-256. Unknown manifest/record fields are rejected.

There are at most 255 declared files plus the manifest. Required members are `catalog.cbor` and `provenance.json`; other members are license notices under `licenses/`. Every declared member must occur exactly once and match its size/hash. Paths have at most 192 ASCII bytes and four segments, using letters, digits, `.`, `_` and `-`; segments cannot be empty, start with a dot or end with a dot. Absolute/traversing paths, links, directories, special files, PAX/GNU extensions, undeclared or duplicate members, nonzero trailing TAR data and extra compressed frames are rejected. Extraction creates its own private files and ignores archive permissions.

The compressed target and indexed catalog each have a 64 MiB ceiling; provenance is at most 1 MiB, each license notice 4 MiB, declared content 72 MiB and the complete decoded TAR stream 80 MiB. The Zstandard window is at most 8 MiB. Manifest quotas are operational safeguards, not RAM targets. The catalog must have the `ZEESMCT2` header and pass full record/index validation; legacy CBOR is not accepted inside a format-2 package. Files are streamed through a reusable 16 KiB buffer; no full decoded archive is retained.

`provenance.json` contains exactly `schema_version = 1`, `sources` and `profiles`. Each of the 1–1,024 source records has a unique nonempty ASCII `id` (at most 64 letters/digits/`_`/`-`), `repository`, `revision`, `paths`, `license` and `license_file`. A repository is an HTTPS reference without credentials/query/fragment, at most 2,048 bytes, or `urn:zeesm:original` for original project material without a published remote. The revision is a complete lowercase 40- or 64-character hexadecimal Git identifier. Source paths contain 1–64 unique relative paths using the package path bounds. These references are recorded, never fetched or executed by the verifier.

The selected notice policy accepts `GPL-3.0-or-later` (zeesm's own profiles), `Apache-2.0`, `MIT`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib` and `CC0-1.0`; `license_file` must reference a declared member under `licenses/`. Additional license policies require an explicit reviewed change. Every catalog profile has exactly one attribution record with `profile_id` and 1–16 unique `source_ids`; missing, unknown, duplicate and unused sources are rejected. These checks establish what the publisher asserted. They do not independently prove source attribution or license compatibility; source review and preserved notices remain publication obligations.

[`zeesm catalog-verify`](security.md#checking-a-catalog-package) checks this package contract and unpacks the files, provenance and notices into a new private directory. [Managed installation and activation](wire-contracts.md#catalog-installation) add shared disk quotas, transactional selection, assignment/identity rollback and protected generation collection. The optional Profiles screen exposes installation, activation, status and confirmed rollback. Physical power-loss validation and the remaining profile/setup/handler requirements are tracked in [Implementation status](implementation-status.md).

## Explicit device assignments

The device interview endpoint includes the saved assignment and up to 64 compatible catalog candidates. Candidate selection uses the model index and validates the recorded endpoints and firmware without preparing unused execution plans. An administrator can submit `profile.assign` on a resource with `{"profile_id":"catalog.profile.id"}`, or `profile.clear` with an empty arguments object to restore automatic matching. Both require `profiles.manage`, a resource grant and the current resource `expected_revision`.

An assignment must match the interview; it cannot force an incompatible cluster mapping. The assignment and operation result commit together before the daemon changes its execution plan. Component identities remain stable for unchanged component keys. Changes to components referenced by groups, bindings, scenes or pending operations are rejected until those dependencies are reconciled. Previous observations become unknown until fresh reports arrive. An unavailable or incompatible assigned profile leaves the device unresolved and preserves the assignment for inspection; automatic matching never silently replaces it. The optional web UI exposes these choices in device details.

## Local profiles

An administrator can install profile source on one gateway with `profile.local.install`, typically a draft from [device support](device-compatibility.md#adding-support-for-a-device). Local profiles form a separate layer next to the selected catalog ([wire contract](wire-contracts.md#local-profiles)):

- **Identity and matching.** IDs start with `local.`, a prefix catalogs may not use. Every matcher names a `model`.
- **Automatic matching.** A device that a selected-catalog profile matches (fingerprint, manufacturer/model or model tier) keeps that profile. Otherwise local profiles are matched by the same tiers before standard fallback. Local profiles of equal specificity are ambiguous, and the device stays unresolved until one is assigned.
- **Assignment.** Explicit assignment accepts local profile IDs, and the interview's candidates include compatible local profiles.
- **Storage.** At most 64 local profiles, each at most 64 KiB of source, are stored in the gateway database with the source, its SHA-256, the installation time and the installing principal. Their prepared plans count against the loaded-plan budget.
- **Replacement.** Installing a new version of an installed ID replaces it. The same ID and version with different source is refused (`profile_version_exists`); identical source changes nothing.
- **Re-resolution.** Installation and removal re-resolve the affected devices of loaded networks with the same component-identity, dependency and budget checks as an assignment, and commit the profile set and the inventory changes together. Devices of networks saved on disk are interpreted with the local profiles in place when their network loads, as after a catalog activation.
- **Removal.** Removal is refused while a device is explicitly assigned to the profile (`profile_in_use`). Devices matched automatically return to automatic matching without it.
- **Catalog changes.** Local profiles are unaffected by catalog activation and rollback. Catalog preflight resolves devices with the local layer in place.
- **Archives.** Local profiles are gateway state outside network archives. An archive keeps each device's explicit assignment. A device restored onto a gateway that lacks its assigned local profile stays unresolved, with the assignment kept, until that profile is installed. A device matched automatically resolves as it would without the profile.
- **Trust.** Local profiles report trust `local`. They are never published or promoted into a catalog.
