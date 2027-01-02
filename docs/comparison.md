# zeesm, Zigbee2MQTT and ZHA comparison

zeesm is a small, independent Zigbee system manager with several optional interfaces. Zigbee2MQTT (Z2M) provides a standalone gateway and an established device ecosystem. ZHA provides Zigbee management integrated into Home Assistant (HA).

**Status: zeesm is under implementation; Z2M and ZHA are established products.** The zeesm column compares the complete intended design. [Implementation and acceptance status](implementation-status.md) records executable coverage; the comparison does not establish product completeness or measured advantages. ZHA means its normal deployment inside Home Assistant; its underlying Python libraries can also be used by other applications.

Comparison reviewed against the project specification and upstream documentation on 2026-10-02. [References](references.md) records the inspected repository snapshots and their limitations. Upstream documentation is live and may change. [Decisions](decisions.md) and the linked product specifications remain authoritative for zeesm's selected design.

## Resource efficiency and deployment

| Perspective | zeesm - planned | Zigbee2MQTT | ZHA |
| --- | --- | --- | --- |
| Main implementation | Rust | TypeScript/JavaScript on Node.js | Python, using ZHA, zigpy and radio libraries |
| Basic deployment | One daemon containing Zigbee core, persistence and API | Z2M service plus an MQTT broker | Zigbee integration within HA's process |
| Mandatory external application | None | MQTT broker; HA is optional | Home Assistant in the normal deployment |
| Memory management | Ownership-based; no language garbage collector | V8 heap and garbage collection | Python object management and garbage collection |
| RAM footprint | Least reasonably achievable RAM, supported by equivalent-work measurements and allocation review; no fixed RSS acceptance threshold | Requires equivalent measurement, including the broker where applicable | Requires measurement of ZHA's incremental cost within HA |
| CPU consumption | Least reasonably achievable use, supported by workload measurements and execution profiling; prepared mappings and bounded background work | Depends on device traffic, converters, logging and enabled features | Depends on Zigbee workload and other activity in HA |
| Faster physical device response | Possible reduction in host overhead; must be measured | Radio, firmware and device behavior remain major factors | Same physical constraints |
| Optional web UI | No UI tasks, routes or subscriptions when disabled; headless package omits assets | Frontend can be disabled; static UI serving can also be disabled independently of its WebSocket | Uses HA's shared frontend |
| Failure boundary | Networks and built-in connectors share one daemon process | Z2M runs separately from HA; broker is another service | ZHA shares HA's process and lifecycle |
| Native deployment target | Linux 6.18+, x86-64, AArch64 and ARMv7 hard-float; a Windows x86-64 console build outside the support matrix | Broader platform options, including Linux, Windows and macOS | Follows supported HA deployments |

Z2M documents both its broker dependency and optional frontend behavior. Its browser UI already serves static assets, so browser-side rendering alone does not distinguish zeesm. See [Z2M deployment prerequisites](https://www.zigbee2mqtt.io/guide/getting-started/) and [frontend configuration](https://www.zigbee2mqtt.io/guide/configuration/frontend.html).

zeesm measures the compact 250-device and standard 1,000-device workloads on the reference hardware defined in [Performance](performance.md). Memory efficiency is evaluated for the core/API, each optional connector and their combined workload. Broker, HA, browser and external helper costs are reported separately. Disabled UI functionality performs no UI-specific work, but disabling a feature in a full binary does not prove a literal zero-byte difference in mapped code; [Architecture](architecture.md) defines this boundary.

There is no measured RAM or CPU advantage yet. Benchmark both complete standalone deployments and the incremental cost of adding Zigbee to an existing HA system. Charging the whole HA installation to ZHA would be misleading when HA is already required. A different implementation language does not change Zigbee radio bandwidth, device sleep behavior or coordinator firmware limits.

## Architecture, interfaces and scalability

| Perspective | zeesm - planned | Zigbee2MQTT | ZHA |
| --- | --- | --- | --- |
| Primary product role | General-purpose Zigbee system manager | Zigbee-to-MQTT gateway | HA's native Zigbee integration |
| Main external interface | Versioned HTTP/WebSocket API | MQTT topics and request/response API; frontend WebSocket | HA APIs, actions and events |
| MQTT | Optional connector | Central integration mechanism | Not required; bridging can be arranged through HA |
| Home Assistant integration | MQTT discovery and remote backend for HA's ZHA integration | MQTT discovery | Direct built-in integration |
| HA maintenance burden | Remote ZHA path requires HA-side patches and version compatibility testing | Uses HA's existing MQTT integration | Maintained within the HA/ZHA ecosystem |
| Consumers outside HA | Direct API, MQTT, MCP and custom clients | Any suitable MQTT consumer; frontend clients | Consumers use HA's interfaces |
| MCP | Optional direct connector with gateway-specific tools | Can be exposed through HA after discovery, or through an external bridge | Available through HA's MCP integration |
| Multiple Zigbee networks | Multiple independent coordinators/networks in one daemon | Separate Z2M instances, normally one coordinator each | One coordinator/network in the standard integration |
| Shared device model | Resources, components, capabilities, properties, commands and events | Devices/endpoints, exposed features and state payloads | Devices/endpoints, cluster handlers and entities |
| Independent service lifecycle | Zigbee service can stay running when HA restarts | Same separation when deployed independently | HA restart interrupts its ZHA backend |
| Extending the interfaces | New connectors reuse shared model, authorization and commands | External MQTT integrations are straightforward; deeper changes use extension code | Additional integrations typically operate through HA |

The multi-network distinction follows the documented limits of [Z2M](https://www.zigbee2mqtt.io/guide/faq/) and [ZHA](https://www.home-assistant.io/integrations/zha/#limitations). Z2M documents its [MQTT API](https://www.zigbee2mqtt.io/guide/usage/mqtt_topics_and_messages.html) and [HA MQTT discovery integration](https://www.zigbee2mqtt.io/guide/usage/integrations/home_assistant.html). HA provides a [WebSocket API](https://developers.home-assistant.io/docs/api/websocket/) and an [MCP server](https://www.home-assistant.io/integrations/mcp_server/). Using the HA MCP server for discovered Z2M entities is an integration route, not a native Z2M MCP connector; entity exposure and supported HA tools govern what is available.

Multiple networks improve deployment flexibility; they do not make one Zigbee mesh unlimited. Each coordinator still owns its own network, with radio and firmware constraints. zeesm's shared process also means that independent network ownership does not provide process-level fault isolation.

The zeesm ZHA compatibility path retains HA's ZHA integration while replacing Zigbee execution with remote RPC. It requires the HA-side adapter and patches described in [Interfaces](interfaces.md#hazha-compatibility); it is not an unmodified HA API compatibility claim. MQTT discovery remains a separate integration path.

## Device support and network operations

| Perspective | zeesm - planned | Zigbee2MQTT | ZHA |
| --- | --- | --- | --- |
| Standard Zigbee behavior | Shared ZDO/ZCL implementations and capability mappings | Standard support in herdsman and reusable converters/extensions | Standard support through zigpy and cluster handlers |
| Unknown standard devices | Conservative, validated standard-cluster fallback | Can discover features and generate a device definition; coverage is incomplete | Can expose supported standard device types from their descriptors/clusters |
| Manufacturer exceptions | Declarative profiles plus shared or exceptional Rust handlers | Device definitions, converters and manufacturer libraries | Quirks and custom cluster/device handling |
| Device metadata | TOML profiles compiled into indexed runtime data | JS/TS definitions with reusable extensions | Python definitions and quirk builders |
| Complex proprietary protocols | Native Rust implementation required when existing primitives cannot express the behavior | Custom JS/TS implementation | Custom Python implementation |
| Updating a mapping without rebuilding the daemon | Supported when existing primitives can express it | External converters can be loaded at runtime | Local/custom quirks are supported |
| Adding an entirely new algorithm | Requires a compiled handler update | Can be implemented in converter code | Can be implemented in quirk code |
| Existing device coverage | No verified catalog yet | Established device catalog and contribution workflow | Established standard support and quirk ecosystem |
| Reusing upstream device knowledge | Port, attribute and validate; no automatic compatibility | Native home of herdsman-converters | Native home of ZHA quirks |
| Groups, bindings, scenes and OTA | Product requirements, subject to backend/device capabilities | Existing capabilities | Existing capabilities |
| Backup and coordinator migration | Specified format, checks and backend-dependent migration rules; unverified | Available with adapter-specific restrictions | Automatic backups and supported migration paths |

Standard-cluster reuse is common to all three designs. Z2M's device-support workflow discovers standard features and composes reusable extensions; converters also handle standard behavior. zeesm selects a restricted declarative format and prepared Rust execution. See the [Z2M device-support workflow](https://www.zigbee2mqtt.io/advanced/support-new-devices/01_support_new_devices.html), [ZHA device handlers](https://github.com/zigpy/zha-device-handlers), and zeesm's [Device compatibility](device-compatibility.md) and [Profile format](profile-format.md).

Profiles remain useful for compliant devices: cluster descriptors alone do not always establish endpoint roles, intended features or reliable reporting settings. Manufacturer-specific handling overrides only the behavior that needs it. Porting a mapping or handler still requires compatible source reuse, provenance and validation with representative devices.

Migration requires separate validation. Neither a shared Zigbee standard nor a shared backup format guarantees every coordinator transition. See [Z2M migration restrictions](https://www.zigbee2mqtt.io/guide/faq/#how-do-i-migrate-from-one-adapter-to-another), [ZHA backups and migration](https://www.home-assistant.io/integrations/zha/#backups-and-migration), and zeesm's [Network management](network-management.md).

## Security, usability and maintenance

| Perspective | zeesm - planned | Zigbee2MQTT | ZHA |
| --- | --- | --- | --- |
| Authentication and permissions | Scoped principals and resource permissions shared across interfaces | MQTT broker authentication/ACLs; frontend authentication | HA authentication and applicable permissions |
| Default network exposure | Authenticated loopback API and protected local socket; remote access configured explicitly | Depends on broker and frontend configuration | Depends on HA configuration |
| Custom device-code trust | Data profiles are restricted; compiled handlers remain trusted native code | External converter code is trusted application code | Custom quirks are trusted Python code |
| Memory safety | Rust prevents many memory errors in safe code; native dependencies still matter | Managed runtime also provides memory safety; native dependencies still matter | Same qualification for Python and native dependencies |
| Security assurance | Requirements with partial implementation; no completed security audit | Existing protections and operational experience | Existing HA/ZHA protections and operational experience |
| Standalone user experience | Dedicated optional UI covering the full gateway | Dedicated operational frontend | Zigbee management within HA |
| UI stack | Preact, TypeScript, Vite and static CSS; no server-side rendering | Browser frontend served by Z2M, with selectable frontend packages | HA's existing frontend |
| User-visible command outcomes | Explicit pending, succeeded, failed and uncertain outcomes across connectors | State updates and API responses; details depend on operation/converter | Entity state, action results and integration diagnostics |
| Contribution effort | Simple profiles should be approachable; new Rust handlers require more expertise | Flexible converter development and established examples | Python quirks and established examples |
| Update compatibility | Own API/catalog versions; additional maintenance for the patched HA/ZHA path | Gateway, converters and consumer compatibility | HA, ZHA, zigpy and quirk compatibility |
| Maturity | Implementation with emulator E2E coverage; full product acceptance outstanding | Operational ecosystem and accumulated device knowledge | Operational ecosystem and accumulated device knowledge |

Z2M's frontend authentication is configurable, and HA exposes authenticated APIs. These mechanisms do not establish a comparative security ranking. Rust also does not prevent authorization mistakes or sandbox compiled handlers. See [Z2M frontend authentication](https://www.zigbee2mqtt.io/guide/configuration/frontend.html), [HA WebSocket authentication](https://developers.home-assistant.io/docs/api/websocket/), and zeesm's [Security](security.md).

The assessment of contribution effort is an engineering expectation, not a contributor study. Actual usability and maintenance costs require implementation and user feedback.

## Assessment against product priorities

| Priority | Potential zeesm advantage | Required evidence |
| --- | --- | --- |
| 1. Resource efficiency | Small native runtime, optional broker, prepared mappings, bounded memory and background work | Lower measured RAM/CPU under equivalent responsibilities and workloads |
| 2. Scalability and connectors | Several independent networks and interfaces sharing one device model | Slow consumers and busy networks do not disrupt unrelated work within the defined resource limits |
| 3. Modern, maintainable stack | Typed contracts, versioned data profiles and a consistent internal architecture | Changes remain manageable without losing device compatibility |
| 4. Security | Shared authorization, restrictive defaults and fewer executable extension mechanisms | Correct implementation, fuzzing, security review and reliable updates |
| 5. User friendliness | Focused gateway UI with clear device support and operation status | Users can pair, diagnose, update and recover devices successfully |

The selected architecture targets predictable resource consumption and integration flexibility. Reliable device coverage, coordinator recovery and maintenance of the HA/ZHA compatibility path are major engineering obligations. Z2M and ZHA's accumulated handling of real devices is an existing advantage; zeesm must establish its compatibility and reliability through the [product validation requirements](requirements.md#product-validation) and [performance measurements](performance.md).
