# Testing with an SLZB-Ultima3

How to use an SMLIGHT SLZB-Ultima3 as zeesm's hardware test adapter: which radio is which, how to flash it, the firmware images, the tools, and the behaviour measured on it.

- [`flashing.md`](flashing.md): a standalone guide to flashing the adapter's radios.
- `tools/`: flashing and test helpers (Python standard library, run from the repository root).
- `firmware/`: put the firmware images here. They are **not in git** (`.gitignore`); the table below lists each image with its source and SHA-256.

## Rules

- Use an adapter whose radios and networks hold **test data only**: the tools erase, reflash and overwrite them without a backup.
- The adapter's web interface and API ask for no password in their default setting. Keep it in a network you trust.

## Adapter

Every tool that talks to the adapter takes its address from the environment variable `ULTIMA_HOST` and stops when it is not set:

```
export ULTIMA_HOST=192.168.1.20
```

The adapter is an ESP32-S3 with SLZB-OS. Its web UI answers on port 80, and each radio has its own TCP port while the adapter is in LAN mode. In USB mode (`coordMode` 2) the radio ports refuse connections; `POST /settings/saveParams` with `pageId=1&coordMode=0`, then `GET /api2?action=4&cmd=3` (reboot), restores LAN mode. Its device ID in SMLIGHT's firmware catalog is 27, here with hardware revision 104. The API is described by [pysmlight](https://github.com/smlight-tech/pysmlight) and the adapter's own `/js/functions.js` (gzip-compressed).

| chip | radio | TCP port | role in tests | image family |
|---|---|---|---|---|
| 0 | EFR32MG24 | 6638 | host stack (OpenThread RCP) or EmberZNet | `slzb06Mg24`, `.gbl` |
| 1 | CC2674P10 | 7638 | Z-Stack (ZNP) | `slzb06p10`, `.bin` |
| 2 | EFR32ZG23 (Z-Wave) | 9638 | unused | — |

Always read the state fresh before flashing (`python hardware/slzb-ultima3/tools/catalog.py`, or `GET /ha_info` → `Info.radios[]`): radios, recorded type (`zb_type` 0 coordinator, 1 router, 2 Thread RCP, 3 multi-protocol, 4 SLZB-OS's own Zigbee Hub, 5–7 Z-Wave EU/US/ANZ, 8 Thread border router, 9 remote router), firmware revision, and each port's baud (`GET /api2?action=0&page=1`, header `respValuesArr`: `port`/`baud`, `port2`/`baud2`). Page 0's `zbConn`/`zbConn2` shows whether a client holds a port (`[NC]` = none).

## Firmware images

Put them under `firmware/<chip family>/`. Sizes in bytes.

| file (`firmware/…`) | radio | what it is | baud, flow | source | size | SHA-256 |
|---|---|---|---|---|---|---|
| `efr32mg24/smlight_slzb06Mg24_openthread_rcp_2026.6.1_3.1.1_460800_sw_flow.gbl` | chip 0 | OpenThread RCP 3.1.1 (Spinel) for the host stack | 460800, software | Nerivec/silabs-firmware-builder 2026.6.1 (GitHub releases); local upload only | 124912 | `18961c903ae0860e19514c181e1ea33c1aafb002802b6ddb3ff03c8669ec9fda` |
| `efr32mg24/smlight_slzb06Mg24_zigbee_ncp_2026.6.1_9.1.1_460800_sw_flow.gbl` | chip 0 | EmberZNet 9.1.1 NCP (EZSP 19); key table of 1 entry | 460800, software | Nerivec/silabs-firmware-builder 2026.6.1; local upload only | 269412 | `a2ce60ef593c826496198789620c7c16c3309f306f578b4388c00a9b60b63868` |
| `efr32mg24/smlight_slzb06Mg24u_zigbee_ncp_2026.6.1_9.1.1_460800_hw_flow.gbl` | chip 0 (Mg24u build) | EmberZNet 9.1.1 NCP, hardware flow control; not tried on the Ultima | 460800, hardware | Nerivec/silabs-firmware-builder 2026.6.1 | 269476 | `8fe8c30ad7a38e7e9e018f68ab2c000c5ea29b27eed8cc30dc93433fe8acd30c` |
| `efr32mg24/slzb06Mg24_zigbee_router_8.0.2.0_115200_20250212.gbl` | chip 0 | EmberZNet 8.0.2 router | 115200 | SMLIGHT catalog (type 1, rev 20250212) | 298612 | `e807b5a32139cce666da1dee72f4e3dc227e6c33e26ffcefd0ea7d160e6b8f54` |
| `cc2674p10/znp-SLZB-06P10-115200-20260310.bin` | chip 1 | Z-Stack 3.x.0 coordinator (ZNP), build 20260310 | 115200 | SMLIGHT catalog (type 0, rev 20260311, dev channel) | 278134 | `63af04ded64441bb355aa1ee874549f381c16dfb0e3f3954a00f475af9a5c94a` |
| `cc2674p10/ot-rcp-SLZB-06P10-20260304.bin` | chip 1 | OpenThread RCP | 460800 | SMLIGHT catalog (type 2, rev 20260304, release) | 278126 | `9cdb6abb77c983dda5a2871f5d40787930a13f074673fa99a3c545f5dc286a22` |
| `cc2674p10/zr-ZR_SLZB-06P10-20240716.bin` | chip 1 | Z-Stack router | — | SMLIGHT catalog (type 1, rev 20240716, release) | 217912 | `dacd4ca28a9b15d8c52e215775be0582b926e0c6df69381fbc25097bfc32a457` |

Catalog images need no local file: `tools/catalog_flash.py` has the adapter download them itself. The one used most is EmberZNet 8.0.2.0 NCP for chip 0, `slzb06Mg24_zigbee_ncp_8.0.2.0_115200_20250212.gbl` (EZSP 14, 115200; `https://updates.smlight.tech/firmware/slzb06x/zigbee/slzb06Mg24/20250212/slzb06Mg24_zigbee_ncp_8.0.2.0_115200_20250212.gbl`). `tools/catalog.py` lists the whole catalog for both radios (`https://updates.smlight.tech/services/api/slzb-06x-ota.php?type=ZB&format=slzb&device=27&idx=<chip>&hw=104`).

Some measurements in `docs/` were also made with vendor test builds that are not public; they are named there as such.

## Flashing

Stop the zeesm network on a radio before flashing it: flashing takes the radio off its port. The other radio's port also stalls while one radio is flashed (a network running there reconnects).

**From the catalog (preferred).** The adapter downloads the image, sets the port's baud to the image's and records the radio type:

```
python hardware/slzb-ultima3/tools/catalog_flash.py 0 slzb06Mg24_zigbee_ncp_8.0.2.0_115200_20250212.gbl --erase-nvm
python hardware/slzb-ultima3/tools/catalog_flash.py 0 slzb06Mg24_zigbee_ncp_8.0.2.0_115200_20250212.gbl --erase-nvm --flash
```

Without `--flash` it only checks the catalog entry and the port. `--erase-nvm` (EFR32 only) wipes the radio's stored network and custom IEEE address.

**A local image with its baud.** Uploads the file and flashes it with the image type and baud, which the adapter then applies to the port (type 0 coordinator, 1 router, 2 Thread RCP):

```
python hardware/slzb-ultima3/tools/local_flash_baud.py 0 hardware/slzb-ultima3/firmware/efr32mg24/smlight_slzb06Mg24_openthread_rcp_2026.6.1_3.1.1_460800_sw_flow.gbl 2 460800 --erase-nvm
```

A local flash records `zb_version` as the `fwVer` it sends (-1), so `/ha_info` cannot confirm the image afterwards; zeesm's radio check or the network's firmware field reads the version from the radio. Every local flash of another coordinator firmware onto chip 1 (five flashes of 15–28 s) left the radio without its network: zeesm reported `blank_radio`, Zigbee2MQTT `not configured / not commissioned`, and Zigbee2MQTT then restored its own backup in about 145 s.

On chip 1 a local flash does not apply the baud it passes (SLZB-OS 3.4.2): `local_flash_baud.py 1 …/ot-rcp-SLZB-06P10-20260304.bin 2 460800` left port 7638 at 115200 and the RCP silent; the catalog flash of the same image set 460800, and the RCP answered Spinel 4.3 ("OPENTHREAD/1.4.0.0; CC13XX_CC26XX thread-v1.4-ti-1.0-ea-1.0; SLZB-06P10 20260304"). Check the port's baud on the Mode page after a local flash, and prefer the catalog for chip 1.

**SLZB-OS 3.4.5 and later** refuse the upload above (`/fileUpload` answers 404). Use the v3 API through `tools/v3_flash.py`, which checks the image family, the mode and the port's clients, and is a dry run without `--flash`:

```
python hardware/slzb-ultima3/tools/v3_flash.py 1 hardware/slzb-ultima3/firmware/cc2674p10/znp-SLZB-06P10-115200-20260310.bin coordinator --flash
```

v3 paths number the radios from 1: `/api/v3/radios/1` is chip 0, while `GET /api/v3/radios` and the flash state number them from 0. An image sent to the wrong number starts a flash of the other chip: a CC2674 image sent to `/api/v3/radios/1/flash/upload` was refused by chip 0's bootloader ("CANCEL by target") before anything was written, and chip 0 kept running. A request with a body that is not JSON needs the header `X-SLZB-UI: 1` (otherwise 403 `cross_site`). The flash reports its progress at `GET /api/v3/radioflash` (`downloading`, `bootloader`, `flashing`, `done` or `error`); a local flash of chip 1 took 23 s and kept the port's baud. `GET /api/v3/radios/<chip+1>/crash-dump` returns a TI radio's crash dump (about 328 bytes, `TICD`) once and then erases it, and takes the radio's UART for several seconds, so give it a long client timeout; without one the dump is lost (`no_dump` with telemetry afterwards).

**`tools/slzb_flash.py`** (the original helper) checks an image against the chip (`.gbl` vs `.bin`, Mg24 vs P10, image vs port baud, free storage, a connected client) and is a dry run without `--flash`. `--via-catalog` flashes the catalog copy of a local file; a plain local flash sends baud 0, which keeps the port's baud. `--pair` sends Router Reconnect to a radio recorded as router. `--host` names an adapter other than `ULTIMA_HOST`.

The adapter API underneath, and how to recover from a failed flash, are in [`flashing.md`](flashing.md#the-api).

## Running zeesm against the adapter

The hardware daemon runs in the container `zhs-hw`, with its data in the Docker volume `zhs-hw-data`:

```
python hardware/slzb-ultima3/tools/zhs_api.py start
```

It needs the development image `zeesm-dev:local` (from `Dockerfile.test`, see `docs/building.md`), a debug build with every non-HA feature in the `zeesm-target` volume at `/target/regression/debug/zeesm` (`ZEESM_TARGET=/target/regression tools/cargo-docker.sh cargo build --locked --features ui,mqtt,mcp,radio-znp,radio-ezsp,radio-deconz,radio-xbee,radio-espzb,radio-zhs --bins`), and `ui/dist` for the web UI. The API answers on `127.0.0.1:18951` through `tools/ram-forward.py`; the token and generated configuration are in `tools/zhs-cfg/` (git-ignored, created on first start). The daemon's network has the id `00000000-0000-4000-8000-000000000001`; set `ZHS_NETWORK` when the volume already holds a network with another id. The container ends itself after 36 hours.

- `tools/restart_writable.sh`: restart the daemon on its writable configuration copy (`/data/zeesm.toml`), for example after a new build.
- `tools/hw_ops.py`: `configure(backend, port)` switches the network to another radio (`zhs` 6638, `ember` 6638, `znp` 7638) through `configuration.apply`; `net(action, args)` runs a network operation and waits; `network()`, `devices()`.
- `tools/bulb_check.py MODEL SWITCH_COMPONENT`: waits for the bulb of that model to be heard, switches it on for about 2 s and off again.
- `tools/ember_counter_token.py HOST PORT [BLOCK]`: reads, or raises, EmberZNet's stored outgoing-counter tokens over ASH/EZSP while no network uses the port. Only for repairing a test radio (see [Measured behaviour](#measured-behaviour)).
- `tools/ash_probe.py [TRIALS]`: times ASH RST to RSTACK on chip 0's port while no network uses it.
- `tools/kill_mid_restore.py SECONDS RESETS DELAY`: runs inside `zhs-hw` and kills the daemon during a restore once its first radio write is authorized (usage in the file).
- `tools/tl_snapshot.py`: starts the stopped network, submits a Touchlink scan at once and reports how the automatic snapshot due during the scan was timed.
- `tools/state_probe.py [NETWORK]`: runs inside `zhs-hw` and prints the host-stack state's security bookkeeping (own link key, whether it changed since the previous probe, accepted frame counters) without any key value.
- `tools/plug_cycle.py SWITCH_COMPONENT CYCLES [ON_S] [OFF_S]`: runs inside `zhs-hw` and power-cycles a light on a smart plug through the plug's switch, timing each phase, and leaves the plug on.
- `tools/pair_watch.py MINUTES EXPECTED`: keeps pairing open (254 s windows) and reports devices as they join and are interviewed, then closes pairing.
- `tools/log_watch.py SHORT MINUTES`: polls the daemon log and reports joins, leaves and every frame of the child at network address SHORT (hex) left unanswered for 3 s (`tail -F` through `docker exec` does not reach a monitor; polling does).
- `tools/tl_ops.py NETWORK IEEE STEP...`: Touchlink scan, identify and reset of one device through one network.
- `tools/znp_touchlink_probe.py CHANNEL TRIES`: raw MT Touchlink scan requests on chip 1 that print every frame Z-Stack returns; only while no network uses port 7638.
- `tools/read_burst.py COMPONENT READS WORKERS SECONDS`: runs inside `zhs-hw` and sends a burst of reads, reporting outcomes, latencies and the EmberZNet serial-link counters before and after (usage in the file).

Moving the network to another radio: stop it, `configure(backend, port)`, start (it reports `blank_radio`), `network.recover` without arguments (the review: `radio_type_changed` with what is left out; nothing is written), then `network.recover` with `accept_firmware_change: {from, to}` from that review, then start.

## Measured behaviour

- **EmberZNet 8.0.2** (catalog NCP, EZSP 14): `getValue` refuses both outgoing frame counters; `setValue` changes only the running counter, and after a reset the stack resumes from NVM3 tokens 0x1E563 (NWK) and 0x1E123 (APS), which count blocks of 4,096 frames; formation stores the channel mask 0x07FFF800 whatever it was given; the initial security state clears the extended security bitmask, and leave-request refusal (0x0100) is dropped at reset. zeesm handles all of this.
- **Frame counters**: a restore that failed half-way once ran the coordinator at NWK counter 1,021,423,617; the routers kept that across a power cycle and dropped the coordinator's frames until the counter tokens were raised with `ember_counter_token.py`. Retries start above failed attempts' counters.
- **A vendor test build of EmberZNet 9.1.1 for Zigbee 4.0**, not public, did not answer an ASH reset at the port's 460800 baud (garbage bytes): it probably runs at 115200. Nerivec's 9.1.1 build answers at 460800 but has a 1-entry key table, too small for networks whose devices hold their own link keys.
- **Z-Stack** answers StartupFromApp only after it has restored and started its network, more than 5 s after a restore; zeesm waits up to 40 s.
- **Moves**: EmberZNet and Z-Stack find routers again after a start by address requests. EmberZNet checkpoints record addresses for children only; a move onto the host stack holds the other devices with their link keys and learns each address when the device is next heard. A router that had reached EmberZNet by a move from the host stack was held and learned this way, readable 17.6 s after the start. A router that joined a network formed on EmberZNet has no key-table entry (hashed trust-center link key), so the checkpoint does not name it; a move onto the host stack holds it from the network's record (without a link key of its own), and it answered 11.7 s after the start without pairing. The host stack keeps its network in `/data/zhs/<network>.json`, not on the RCP: erasing the RCP leaves it, and after `network.create replace_network` on another radio a later move onto the host stack is refused (`coordinator_identity_mismatch`) until that file is removed. After one of two moves from the host stack onto EmberZNet 8.0.2 the router stayed silent for 20 minutes and paired again; after the other it answered at once (cause not established). Restores between EmberZNet radios reached it at once.
- **ASH reset over the TCP bridge** (EmberZNet 8.0.2, 115200): RST to RSTACK 1.49–1.64 s (median 1.51 s, 8 trials), with a few bytes of line noise before the CANCEL byte; a fresh flash answers its first RST with code 0x02 (power-on) and needs a few seconds before EZSP commands.
- **Device availability**: the host stack hears routers by their link status; on EmberZNet and Z-Stack a router counts as heard only by frames attributed to it (a map-scan reply is not).
- **IKEA KAJPLATS pairing**: the bulb joins only after 12 short power cycles (about 1 s on, off within 2 s; 15 also worked) ending in a white flash, and only when it is in no live network: a member of a live network flashes and keeps its network (it opens joining instead), so remove it first (`device.leave`) or start from a network that no longer exists. When 12 cycles alone left it unpaired, 6 cycles, an 8-second pause and 12 more made it join 10 s later. A Touchlink reset is acknowledged but ignored while it is a member of a network; once factory-new it answers about 3 of 5 host-stack Touchlink scans on channel 11 and none from Z-Stack or EmberZNet 8.0.2. A reset sets its power-on behaviour back to on.
- **SONOFF SNZB-01P** stores bindings but sends every press only to the coordinator.
- **Chip 1 router firmware 20240716** went silent for 11 minutes once (no Leave, no rejoin) until the adapter restarted the radio (`/api2?action=4&cmd=1&idx=1`).
- **API rate limit**: zeesm's API limits requests per client address, and everything through `ram-forward.py` arrives as 127.0.0.1; poll at most every few seconds or the web UI gets "request budget exhausted". Daemon logs: `GET /api/v1/logs?level=trace` or `/tmp/zhs.log` in the container.
