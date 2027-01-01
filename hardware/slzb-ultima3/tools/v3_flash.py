"""Flash a local image onto one radio through SLZB-OS's v3 API (SLZB-OS 3.4.5 and later).

    ULTIMA_HOST=<address> python hardware/slzb-ultima3/tools/v3_flash.py CHIP IMAGE MODE [--erase-nvm] [--flash]

MODE is what the radio runs afterwards, as GET /api/v3/radios lists it under `modes`
(`coordinator`, `router`, `thread_rcp`, ...). --erase-nvm wipes an EFR32 radio's stored
network; the adapter ignores it for other chips. Without --flash it only prints the radio and
checks the image against it.

The adapter takes the image as the raw body of POST /api/v3/radios/CHIP/flash/upload?mode=MODE
(with the header X-SLZB-UI: 1, without which it refuses a body that is not JSON as cross-site),
checks the flash before it stores the image, flashes it in a task and reports the progress at
GET /api/v3/radioflash (`state`: idle, downloading, bootloader, erasing, flashing, done, error).
Paths number the radios from 1 (`/api/v3/radios/1` is chip 0), while GET /api/v3/radios and
the flash state number them from 0; CHIP here is the chip index, as the README's table uses it.
The radio's port baud is not changed: set it with PATCH /api/v3/radios/CHIP+1 {"baud": ...}.
ULTIMA_HOST is the adapter's address.
"""
import hashlib
import json
import os
import sys
import time
import urllib.error
import urllib.request

import ultima

HOST = ultima.host()
FAMILY_SUFFIX = {"efr32": ".gbl", "cc26": ".bin"}
# A flash of a CC2674P10 took 15-28 s through the older API; allow ten times that.
DEADLINE_S = 300


def request(method, path, body=None, timeout=30):
    req = urllib.request.Request(f"http://{HOST}{path}", data=body, method=method)
    if body is not None:
        req.add_header("Content-Type", "application/octet-stream")
        # The adapter refuses a request with a body that is not JSON as cross-site without it.
        req.add_header("X-SLZB-UI", "1")
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, json.loads(resp.read() or b"null")
    except urllib.error.HTTPError as error:
        return error.code, json.loads(error.read() or b"null")


def radio(chip):
    status, state = request("GET", "/api/v3/radios")
    if status != 200:
        raise SystemExit(f"GET /api/v3/radios answered {status}: {state}")
    for entry in state["radios"]:
        if entry["idx"] == chip:
            return entry
    raise SystemExit(f"the adapter has no radio {chip}")


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    if len(args) != 3:
        raise SystemExit(__doc__)
    chip, image, mode = int(args[0]), args[1], args[2]
    erase = "--erase-nvm" in sys.argv
    data = open(image, "rb").read()
    entry = radio(chip)
    print(f"chip {chip}  {entry['chip']} mode {entry['mode']} fw {entry['fw']['version']} ({entry['fw']['channel']})"
          f" port {entry['port']} baud {entry['baud']} hwFlow {entry['hwFlow']} clients {entry['socket']['clients']}")
    print(f"image   {os.path.basename(image)} {len(data)} bytes sha256 {hashlib.sha256(data).hexdigest()}")
    suffix = FAMILY_SUFFIX.get(entry["family"])
    if suffix is None or not image.endswith(suffix):
        raise SystemExit(f"a {entry['family']} radio takes {suffix} images")
    if mode not in entry["modes"]:
        raise SystemExit(f"mode {mode!r} is not one of {entry['modes']}")
    if entry["socket"]["clients"]:
        raise SystemExit(f"{entry['socket']['clients']} client(s) hold port {entry['port']}: stop them first")
    if "--flash" not in sys.argv:
        print("dry run: nothing uploaded or flashed (add --flash)")
        return
    query = f"mode={mode}" + ("&eraseNvm=1" if erase else "")
    started = time.monotonic()
    status, reply = request("POST", f"/api/v3/radios/{chip + 1}/flash/upload?{query}", data, timeout=120)
    print(f"upload  {status} {reply} after {time.monotonic() - started:.1f} s")
    if status != 200:
        raise SystemExit(1)
    if reply["state"]["idx"] != chip:
        raise SystemExit(f"the adapter is flashing chip {reply['state']['idx']}, not chip {chip}")
    last = None
    while True:
        status, state = request("GET", "/api/v3/radioflash")
        if status != 200:
            raise SystemExit(f"GET /api/v3/radioflash answered {status}: {state}")
        shown = (state["state"], state.get("percent"))
        if shown != last:
            print(f"{time.monotonic() - started:6.1f} s  {state}")
            last = shown
        if state["state"] == "done":
            break
        if state["state"] == "error":
            raise SystemExit(f"flash failed: {state.get('error')}")
        if state["state"] == "idle" and last is not None and time.monotonic() - started > 5:
            raise SystemExit("the adapter went idle without reporting done")
        if time.monotonic() - started > DEADLINE_S:
            raise SystemExit(f"no outcome within {DEADLINE_S} s; last state {state}")
        time.sleep(1)
    entry = radio(chip)
    print(f"after   {entry['chip']} mode {entry['mode']} fw {entry['fw']['version']} ({entry['fw']['channel']})"
          f" port {entry['port']} baud {entry['baud']} hwFlow {entry['hwFlow']}")


if __name__ == "__main__":
    main()
