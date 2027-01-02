# Home Assistant ZHA remote gateway

This directory contains the Python gateway/device/entity facades and the exact-source patch bundle for retaining Home Assistant's `zha` integration while zeesm owns Zigbee execution. The complete product contract is in [Interfaces](../docs/interfaces.md#hazha-compatibility). Implemented coverage and remaining requirements are recorded in [Acceptance status](../docs/implementation-status.md).

## Daemon connection

Build with `--features zha` or `--all-features`, then enable `[zha] enabled = true` in the daemon configuration. No ZHA route, task or compatibility cache is initialized when disabled. Connect to `/api/v1/zha/ws` with subprotocol `zeesm.zha.v1` and an ordinary scoped bearer credential. Use verified WSS for remote hosts. HA uses its shared aiohttp session; credentials stay in HA's configuration storage.

The first RPC is `zha.hello` with `{"rpc_major":1,"entity_schema":1}` within ten seconds. Methods are `zha.inventory.page`, `zha.state.get`, `zha.actions.list`, `zha.command`, `zha.manage`, `zha.operations.get`, `zha.operations.cancel`, `zha.subscribe` and `zha.unsubscribe`. Command and management methods take the canonical operation envelope. The daemon repeats permissions and admission checks; the connector does not provide arbitrary Python calls or radio access.

Resource pages and stream upserts add a `zha` projection with stable entity roles/IDs, component/property references, domain, units and supported commands. Current mappings cover switch, temperature, humidity, illuminance, occupancy, battery percentage and level. Existing HA unique IDs can be supplied through an explicit `{resource_uuid}/{component_key}:{property}` identity map. Unmatched entities retain their generated IDs; importing and reconciling an existing HA registry remains a migration requirement.

The notifications `zha.snapshot.begin`, `zha.snapshot.page`, `zha.snapshot.end`, `zha.change` and `zha.gap` use the shared snapshot barrier and bounded replay. `zha.checkpoint` identifies a fully delivered cursor after snapshot/replay delivery. The client applies snapshots atomically, marks entities unavailable on disconnect, and reconnects with its last cursor. Gaps require a fresh snapshot. Commands interrupted after admission remain uncertain and are never automatically replayed.

The client limits in-flight RPCs/commands to 32 each, queued event messages to eight, frames to 256 KiB, resources to the selected daemon capacity (at most 1,000), entities to 32,768 and observations to 131,072. Event delivery backpressure has a two-second deadline. State updates use an index by property path; the client does not rebuild the inventory for each reading or poll it in the background.

## HA exposure and coexistence

Select `ha_exposure = "zha"` through device settings. The `zha.exposed` flag remains false while owned MQTT discovery records await cleanup. Ownership includes the resource ID, so changing profiles or removing components cannot bypass this gate. Earlier ledger records without an owner conservatively block that network until cleanup. Re-enabling MQTT resumes retained-record deletion; confirmed cleanup emits an inventory update to the ZHA stream. Non-HA MQTT control remains independent.

## Source bundle and validation

The bundle pins HA Core `4d4dc48acb1f4f8f36b4b66fdb75e3fb0adceb52`, `zha==2.3.0`, RPC major 1 and entity schema 1. [Its manifest](bundles/4d4dc48/manifest.json) contains original/result source hashes and the patch hash. The bundle modifies ZHA setup, configuration, unloading and dispatch and adds the remote facades. It preserves the integration domain and existing entity wrapper classes. Original HA source is Apache-2.0; see [the retained license](../licenses/home-assistant-Apache-2.0.txt) and [attribution](NOTICE).

`build_bundle.py` refuses a different commit or modified target source, generates the patch deterministically, parses the Python files, applies the patch to a disposable source copy and compares every resulting file. It does not change the reference checkout or a running HA installation. A reproducible patched HA production image, additional supported monthly lines and full management/migration coverage remain required.

From the repository root, after building the full daemon:

```sh
docker build -f ha/Dockerfile.test -t zeesm-ha-test:local .
docker run --rm -v "$PWD:/src" -v /path/to/pinned/home-assistant-core:/reference:ro \
  zeesm-ha-test:local python ha/build_bundle.py --core /reference --output /src/ha/bundles/4d4dc48
docker run --rm -e HA_CORE_ROOT=/reference -v "$PWD:/src" \
  -v /path/to/pinned/home-assistant-core:/reference:ro -v zeesm-target:/src/target \
  zeesm-ha-test:local
```

Tests launch the real Rust daemon and coordinator emulator, exercise the Python client, and validate negotiation, JSON schemas, control/readback, exposure, restart, identity preservation and uncertain commands. A separate test executes the pinned, unmodified HA switch/sensor/binary-sensor/number classes with host-service doubles against these facades. This verifies that boundary; it does not test a running Home Assistant installation.

The generated [API comparison](bundles/4d4dc48/api-comparison.json) enumerates 28 upstream ZHA WebSocket routes. Device listing/lookup and ordinary pairing have mappings; group inspection is partial. Other HA management calls return an explicit unsupported error until their mappings are implemented. Ordinary HA entity services use the shared zeesm command service. Remaining management routes, triggers, all entity domains, native registry migration and full HA lifecycle behavior must meet the product contract before claiming complete ZHA compatibility.
