# Device compatibility

Broad and reliable compatibility is a primary product deliverable. Supporting nonstandard devices still requires manufacturer knowledge and tested exceptions. The resource model makes results consistent across connectors; it cannot infer undocumented wire behavior.

## Three implementation layers

| Layer | Responsibility |
| --- | --- |
| Standard implementations | Shared Rust support for ordinary ZDO/ZCL behavior, interviews, attributes, commands, and reporting |
| Device profiles | Fingerprints, endpoint mapping, datapoint mapping, units, scaling, enums, limits, feature selection, and bounded setup sequences |
| Native handlers | Shared manufacturer drivers and exceptional stateful/binary behavior implemented in Rust |

Standard implementations include a generic typed capability for every defined standard input cluster that no semantic mapping claims; its read, write and command actions use the generated cluster definitions. A friendly semantic capability replaces the generic one when a mapping claims the cluster. Executable coverage is recorded in [Implementation status](implementation-status.md#generic-standard-clusters).

Manufacturer-specific attributes (Aqara, SONOFF and others) and the Aqara heartbeat use one shared handler with an imported, unverified attribute table ([status](implementation-status.md#manufacturer-attributes-and-aqara-heartbeats)). Tuya datapoint devices use one shared native handler and an imported, unverified datapoint table; coverage and evidence are in [Implementation status](implementation-status.md#tuya-datapoint-devices). Presses that specific remotes send outside the standard commands (Tuya scene switches, IKEA dots, SYMFONISK media and BILRESA buttons, Hue remotes and others) share one decoder ([status](implementation-status.md#device-specific-button-commands)), and appliances whose state lives in a manufacturer cluster (the IKEA STARKVIND air purifier) use the manufacturer-attribute handler with the conversions their source definitions give. Settings a definition scopes to named endpoints keep the upstream endpoint name, so a multi-output device's settings say which output they belong to.

Reuse a manufacturer mechanism across profiles. Do not create one custom driver for every product when their wire behavior differs only in a small mapping. Tuya's on/off and light settings follow this rule: one transcription of upstream's converters, with options that depend on the manufacturer name resolved per fingerprint at import, feeds the shared manufacturer-attribute handler for every switch, plug, dimmer and light that uses them ([status](implementation-status.md#tuya-onoff-and-light-settings)). Tuya datapoint converters that upstream writes as code are transcribed into the same table kinds when their shape is shared (arithmetic, bitmaps, byte fields, encoded text, actions); converter code of a single device stays partial rather than becoming device code ([status](implementation-status.md#tuya-datapoint-devices)). Legacy Tuya converters and modern datapoint extends feed the same datapoint tables ([status](implementation-status.md#legacy-tuya-datapoint-converters)), and a setting upstream only writes is a write-only setting whose observed value stays unknown ([status](implementation-status.md#manufacturer-attributes-and-aqara-heartbeats)). Device families whose wire form differs in one rule get one table field or shared primitive rather than a handler per product: a dimmer's level command and level attribute (TS110E), an outlet bitmap or a channel command (SONOFF), a scene number that remotes of several vendors write into Basic.

The supported-device index counts a definition as fully covered only when every converter it lists is implemented; a definition whose import left out a datapoint or setting, or that uses a vendor converter zeesm lacks, is partly supported with the missing converters named ([status](implementation-status.md#supported-device-index)).

## Evidence from the reference scan

The converter checkout at fff5ded58ab9ac32551193ef2918e7456ee26129 contained 398 TypeScript files under src/devices. A textual scan found modernExtend imports in 302 files, explicit configure fields in 195, fingerprint fields in 159, Tuya library imports in 80, and tuyaDatapoints fields in 41.

These are overlapping source-pattern counts. They are not device counts, measurements of nonstandard coverage, or a verified proportion that can be ported automatically. Shared libraries can add behavior not visible in per-device fields.

Examples inspected:

- Novato ZSN-03P: manufacturer/model matching and Tuya mappings for temperature, humidity, battery state, units, and calibration.
- Aqara detection range: manufacturer-specific buffer/bitmask decoding and reverse encoding.
- Tuya initialization: attribute reads and queries required by some devices before reporting.
- Zosung infrared: sequence tracking, message chunks, checksums, and transfer state.

The first category is suitable for compact profile data plus a shared transport. The last requires a bounded stateful handler. See [References](references.md) for pinned sources.

## Profile lifecycle

1. Match a device using a deterministic specificity/precedence rule. Identify ambiguous matches explicitly.
2. Validate the profile schema, runtime compatibility, sizes, supported operations, and references.
3. Resolve the selected profile into a compact per-device execution plan.
4. Apply only the setup operations valid for this device and its state.
5. Map inbound data to typed state/events and commands to outbound protocol operations.
6. Record the profile version and provide a diagnostic explanation of the match.

Profile activation is transactional and preserves the previous generation for rollback. The selected format is TOML source compiled into indexed CBOR, packaged as a `.tar.zst` file that a package list names with its SHA-512. [Profile format](profile-format.md) defines matching, primitives, migration and activation; [Security](security.md#update-and-catalog-trust) defines how updates are trusted.

## Constrained data format

TOML 1.0 profiles use schema version 1 and primitive ABI 1. Validate their decoded structure against JSON Schema 2020-12. The finite primitive set covers mappings, enum lookup, rational scaling, bounded binary fields and setup steps. Reports use prepared plans, never source parsing or expression evaluation.

Avoid turning the profile format into an unrestricted scripting language. Complex stateful behavior stays in a named native handler with an explicit input/output contract and resource bounds. A profile-only update can add devices only when the installed runtime already implements its required behavior.

Unknown devices may receive conservative standard-cluster support where validated. Never guess Tuya datapoint meanings from IDs alone. Never silently classify a partially supported device as fully supported.

## Porting workflow

- Identify the upstream definition, helper dependencies, relevant firmware variants, and source commit.
- Extract behavior, including initialization, event processing, reporting, and command direction.
- Classify each part as an existing primitive, a needed shared primitive, or a native exception.
- Preserve source provenance and applicable attribution before reusing source material.
- Add sanitized input/output fixtures and expected command sequences.
- Compare behavior with the pinned reference implementation where practical, and validate on real hardware before marking physical-device support verified.

Do not promise automatic conversion of arbitrary TypeScript or Python. Import tools may cover explicitly supported patterns, report unsupported constructs, and generate candidates for review.

## Adding support for a device

A device without a profile still works through its standard clusters. Its device page's **Device support** view, available for devices the gateway does not support yet and for devices with a local profile, records what the device does, packages that evidence as a support file and turns it into a profile that applies at once on this gateway. The [wire contract](wire-contracts.md#device-support-recording) defines the actions, bounds and file format.

1. **Record.** `device.support.start` records one device for up to 30 minutes. On native backends it keeps every frame the gateway exchanges with the device. On every backend it keeps the readings and cluster commands the application receives, with whether a profile interpreted each one, and the gateway's own operations on it. The page suggests steps that fit the device's clusters (press the button once, twice, hold it, open the contact, change a setting on the device, wait for a regular report). The user marks each with `device.support.step`, and every record carries the step it happened in.
2. **Discover.** `device.support.discover` asks each server cluster for its attributes and commands. It uses ZCL Discover Attributes Extended, falling back to Discover Attributes, then Discover Commands Received and Generated, and reads the attributes it found. Manufacturer-specific clusters are asked with the node descriptor's manufacturer code. A sleeping device answers only while awake, so the page asks the user to wake it first.
3. **Support file.** The recording, interview descriptor, discovery results, current interpretation and a draft profile download as one JSON file for whoever adds the device to a catalog. Its records become sanitized fixtures.
4. **Draft profile.** The gateway turns the recording into a draft profile. The draft contains:
   - the device's exact fingerprint;
   - `compose = true`, so what already works keeps working ([composing profiles](profile-format.md#composing-profiles));
   - one `[[datapoints]]` or `[[attributes]]` entry for every Tuya datapoint and manufacturer attribute the device reported that nothing interpreted.

   Each entry lists the steps in which it changed and the values seen. Names are placeholders such as `dp_2` or `attribute_fcc0_0009`: a datapoint's meaning comes from the step the user performed when it changed, never from its number. Once the recording has seen at least three datapoints, the draft names up to three known Tuya definitions of the same model as `same_as` candidates. Each candidate reports every datapoint seen, written with the type seen wherever its table states one.
5. **Local profile.** An administrator reviews and edits the draft in the page, validates it and installs it as a [local profile](profile-format.md#local-profiles). The device uses it immediately, through every interface.

A local profile is limited to what the profile format can express. Behavior that needs a native handler, such as stateful transfers or binary structures beyond the primitives, still needs a code change, and the support file is the developer's starting point. A local profile is gateway-local, unsigned and never published. A catalog profile that matches the device always takes precedence over it.

## Validation corpus

The validation corpus covers lights, sensors, multi-output actuators, controls, climate devices, and every published supported class, including standard behavior, Tuya mappings, manufacturer attributes, setup quirks, stateful transfers and differing groups/scenes/OTA support. The selected source-backed fixtures include:

| Device/source identifier | Required coverage |
| --- | --- |
| IKEA LED1624G9 | Light state/control, groups, scenes and supported OTA behavior |
| Philips LCT015, converter family 9290012573A | Color/temperature conversion and command evidence |
| IKEA E1743 | Repeated button events and bindings |
| Aqara MCCGQ11LM / `lumi.sensor_magnet.aq2` | Sleeping-device availability, contact and manufacturer battery data |
| Aqara ZNQBKG31LM / `lumi.switch.acn040` | Multiple outputs, endpoint mapping and independent identity |
| Novato ZSN-03P / TS0601 / `_TZE284_rjjsib2d` | Tuya initialization, datapoints and calibration |
| Zosung transfer fixtures from the pinned shared library | Chunk sequence, checksums, bounded state and interrupted transfer |

Use the pinned converter sources in [References](references.md), including `ikea.ts`, `philips.ts`, `lumi.ts`, `tuya.ts` and `lib/zosung.ts`. These are selected validation targets, not owned hardware or verified zeesm support. A physical result records the exact observed device and coordinator firmware, profile hash and tested functions; never invent unavailable firmware identifiers. Add every contributed profile's fixtures to this matrix and require hardware evidence for physical support claims.

Test valid and malformed reports, command encoding, repeated events, calibration boundaries, interview failures, reconnects, firmware-specific behavior, and partial support. Include command outcomes and storage/restart behavior where relevant.

Reference executions may use Python/Node.js in development. The production runtime remains Rust. Textual inspection and fixture tests do not establish RF reliability or whole-catalog compatibility.

## Published support levels

Use evidence-based statuses: profile candidate, fixture validated, hardware validated, and release supported. A local profile is at most a profile candidate. Record the tested functions, known omissions, coordinator/firmware combination, and profile version. Read support and write support can differ.

A claim of Z2M-equivalent device support must document feature gaps rather than merely count recognized model names.
