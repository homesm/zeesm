# Flashing the SLZB-Ultima3

How to put firmware on the radios of the SMLIGHT SLZB-Ultima3 (and on the adapter itself), which software to use, how to check the result, and what goes wrong. The image list with checksums and the measured behaviour are in [`README.md`](README.md).

## The adapter

The SLZB-Ultima3 is an ESP32-S3 running **SLZB-OS** with up to three radios. SLZB-OS serves each radio on its own TCP port and flashes the radios itself over their internal connection, so **no USB cable, serial flasher or vendor programming tool is needed**: everything goes through the adapter's web UI or its HTTP API.

| chip | radio | TCP port | image format | used for |
|---|---|---|---|---|
| 0 | Silicon Labs EFR32MG24 | 6638 | `.gbl` (`slzb06Mg24` family) | EmberZNet coordinator (EZSP), OpenThread RCP, router |
| 1 | TI CC2674P10 | 7638 | `.bin` (`slzb06p10` family) | Z-Stack coordinator (ZNP), OpenThread RCP, router |
| 2 | EFR32ZG23 (Z-Wave) | 9638 | — | not used by zeesm |

## Which software

You have three ways to flash. They all end in the adapter's own flasher.

1. **The SLZB-OS web UI** (nothing to install). Open the adapter's address in a browser, then **Settings and Tools → Firmware update**:
   - *Coordinator firmware update* flashes a radio: pick the radio, then a firmware from SMLIGHT's update server (release or dev channel) or a file of your own (*Upload a file*). For the EFR32 there is *Erase network data*, which also erases a custom IEEE address flashed earlier.
   - *SLZB OS update (OTA)* updates the adapter itself (*Check for updates*, or upload an image).
   - The page warns that unofficial or corrupt firmware can brick the radio; confirm only for images you know.
2. **The Python tools in this repository**, `hardware/slzb-ultima3/tools/` (Python 3, standard library only, Windows or Linux; run from the repository root). They check an image against the chip and the port before flashing, follow the progress and read the result back. They take the adapter's address from the environment variable `ULTIMA_HOST` and stop when it is not set.
3. **The HTTP API with curl**, for scripts elsewhere (steps under [The API](#the-api)).

## Before you flash

1. **Read the state**: `python hardware/slzb-ultima3/tools/catalog.py` prints the radios, each one's recorded type and firmware revision, the port bauds and the catalog entries for both radios. Without the tool: `GET /ha_info` (`Info.radios[]`) and `GET /api2?action=0&page=1` (ports and bauds).
2. **Free the radio**: stop whatever uses its port (zeesm network, Zigbee2MQTT, ZHA). The tools refuse to flash while a client is connected; in the API, page 0's `zbConn` / `zbConn2` must read `[NC]`.
3. **Expect the radio's network to be gone afterwards.** Every flash of chip 1 in our tests left it without its network, also with *Erase network data* off. Zigbee2MQTT restores its own `coordinator_backup.json` onto a blank radio when its configuration matches the backup; zeesm offers *Restore the last backup* or *Start a fresh network*. Make the host's backup first if the network matters.
4. **The other radio's port stalls** while one radio is flashed; a network running there reconnects afterwards.
5. **Check the mode**: the adapter must be in **LAN** mode for the ports to serve anything. After a power cut it can come back in USB mode, where 6638/7638 refuse connections (fix under [Recovery](#recovery)).

## Flashing

### From SMLIGHT's catalog (preferred)

The adapter downloads the image from the update server itself, sets the port's baud to the image's and records the radio type. List the images for both radios with `catalog.py`, then dry-run and flash by file name:

```
python hardware/slzb-ultima3/tools/catalog_flash.py 1 znp-SLZB-06P10-115200-20260310.bin
python hardware/slzb-ultima3/tools/catalog_flash.py 1 znp-SLZB-06P10-115200-20260310.bin --flash
python hardware/slzb-ultima3/tools/catalog_flash.py 0 slzb06Mg24_zigbee_ncp_8.0.2.0_115200_20250212.gbl --erase-nvm --flash
```

Without `--flash` the tool only checks the entry and the port. `--erase-nvm` erases the EFR32's stored network and custom IEEE address. A chip 1 flash takes about 15 to 25 s. The first line is the standard Z-Stack coordinator for chip 1 (rev 20260311, 115,200 baud), the last the EmberZNet 8.0.2 coordinator (EZSP 14) for chip 0.

### A local image file

For images that are not in the catalog (Nerivec's EmberZNet and OpenThread builds, builds of your own), with SLZB-OS before 3.4.5:

```
python hardware/slzb-ultima3/tools/local_flash_baud.py CHIP IMAGE TYPE BAUD [--erase-nvm]
python hardware/slzb-ultima3/tools/local_flash_baud.py 0 hardware/slzb-ultima3/firmware/efr32mg24/smlight_slzb06Mg24_openthread_rcp_2026.6.1_3.1.1_460800_sw_flow.gbl 2 460800 --erase-nvm
```

`TYPE` is what the adapter records the radio as: **0** coordinator, **1** router, **2** Thread RCP (SLZB-OS also knows 3 multi-protocol, 4 its own Zigbee Hub, 5 to 7 Z-Wave EU/US/ANZ, 8 Thread border router, 9 remote router). `BAUD` is the image's serial speed. The example flashes OpenThread RCP 3.1.1 onto chip 0.

`slzb_flash.py --chip CHIP --image IMAGE` is the older helper: a dry run that checks the image against the chip (`.gbl` for the EFR32, `.bin` for the CC2674P10, image baud against port baud, free storage, a connected client); `--flash` flashes (keeping the port's baud), `--via-catalog` flashes the catalog copy of a local file instead, `--erase-nvm` erases the EFR32's network, `--host` names another adapter.

SLZB-OS 3.4.5 and later refuse that upload. Use the v3 API there:

```
python hardware/slzb-ultima3/tools/v3_flash.py 1 hardware/slzb-ultima3/firmware/cc2674p10/znp-SLZB-06P10-115200-20260310.bin coordinator --flash
```

### Afterwards

- The tools print the radio's recorded firmware and the port's baud when they finish.
- After a **local** flash the adapter records the revision as `-1`, so `/ha_info` cannot confirm which image is on the radio. Read it from the radio instead: zeesm's radio check (Coordinators view), or Zigbee2MQTT's log line `Coordinator firmware version: {... "revision": ...}`.
- Check the port's baud on the web UI's **Mode** page against the image's.
- Start the host software and let it find the radio blank (see step 3 of [Before you flash](#before-you-flash)).

## The API

What the web UI and the tools send (port 80, no authentication by default):

1. Upload a local image: `POST /fileUpload?customName=/fw.bin`, multipart field `update`.
2. Open the progress stream before flashing: server-sent events on `http://ADAPTER:81/`, events `ZB_FW_prgs`, `ZB_FW_info`, then `ZB_FW_done` / `FW_UPD_done` or `ZB_FW_err`.
3. Flash a local image: `GET /api2?action=6&zbChipIdx=<chip>&local=1&fwVer=-1&fwType=<type>&baud=<baud or 0>&fwCh=2&eraseNVM=<0|1>`. A catalog image: `GET /api2?action=6&zbChipIdx=<chip>&fwUrl=<link>&fwVer=<rev>&fwType=<type>&baud=<baud>&fwCh=<0 release, 1 dev>&eraseNVM=<0|1>`.
4. Confirm: `GET /ha_info`, `Info.radios[]` (`zb_version`, `zb_type`), and the bauds with `GET /api2?action=0&page=1`.

The catalog for this adapter: `https://updates.smlight.tech/services/api/slzb-06x-ota.php?type=ZB&format=slzb&device=27&idx=<chip>&hw=104`.

## Where the firmware comes from

| source | what | how to get it |
|---|---|---|
| SMLIGHT update server (catalog) | Z-Stack and OpenThread for the CC2674P10, EmberZNet coordinator and router and OpenThread for the EFR32MG24 | in the web UI's list or `catalog.py`; the adapter downloads them itself |
| Nerivec/silabs-firmware-builder (GitHub releases) | EmberZNet 9.x and OpenThread RCP builds for the EFR32MG24 | download the `smlight_slzb06Mg24_*` `.gbl` |

The images used in zeesm's tests, with sizes and SHA-256, are listed in the README's [*Firmware images*](README.md#firmware-images) table.

## Known problems

- **Chip 1: a local flash does not apply the baud it passes** (SLZB-OS 3.4.2): flashing the 460,800-baud OpenThread RCP locally left the port at 115,200 and the RCP silent; the catalog flash of the same image set 460,800. Prefer the catalog for chip 1, or change the port's baud on the Mode page.
- **Local flashes record revision `-1`** (see [Afterwards](#afterwards)).
- **Flashing erases the radio's network** (chip 1, every time, also with *Erase network data* off).
- **USB mode after a power cut**: ports 6638/7638 refuse connections until LAN mode is set again.
- **Nerivec's EmberZNet 9.1.1 build** has a key table of one entry: too small for networks whose devices keep their own link keys.
- **After an EFR32 flash**, the first ASH reset answers with "power-on" and EZSP needs a few seconds before it takes commands.

## Recovery

| what | call |
|---|---|
| restart one radio | `GET /api2?action=4&cmd=1&idx=<chip>` |
| put a radio into its bootloader | `GET /api2?action=4&cmd=2&idx=<chip>` |
| reboot the adapter | `GET /api2?action=4&cmd=3` |
| let a router look for a network again | `GET /api2?action=4&cmd=0&idx=<chip>` |
| back to LAN mode from USB mode | `POST /settings/saveParams` with `pageId=1&coordMode=0`, then reboot (`cmd=3`) |

A failed or interrupted flash can simply be repeated, or replaced by a catalog image.

## Changing the coordinator firmware under Zigbee2MQTT

Tested with Zigbee2MQTT 2.14.2 between two ZNP coordinator firmwares on chip 1, both directions: stop Zigbee2MQTT and let it finish its shutdown backup (over a slow link it took about 60 s, and a container stop timeout of 60 s cut the first one off, so allow more), flash the other firmware, start Zigbee2MQTT. It finds the radio blank, restores `coordinator_backup.json` (about 145 s) and the devices keep working without pairing; end devices that were the coordinator's children rejoin by themselves the first time they wake.
