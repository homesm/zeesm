"""Have the Ultima download and flash one catalog image onto one radio, as its web UI does.

usage: catalog_flash.py CHIP FILE_NAME [--erase-nvm] [--flash]
"""
import json
import os
import sys
import time
import urllib.parse
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import slzb_flash  # noqa: E402
import ultima  # noqa: E402

HOST = ultima.host()
chip, name = int(sys.argv[1]), sys.argv[2]
erase = 1 if "--erase-nvm" in sys.argv else 0
info, radio, connected, _ = slzb_flash.describe(HOST, chip, None)
params = {"type": "ZB", "format": "slzb", "device": 27, "idx": chip, "hw": info["hw_version"]}
url = slzb_flash.CATALOG_URL + "?" + urllib.parse.urlencode(params)
with urllib.request.urlopen(url, timeout=20) as resp:
    entries = json.loads(resp.read().decode("utf-8"))
matches = [e for e in entries if e.get("link", "").rsplit("/", 1)[-1] == name]
if len(matches) != 1:
    sys.exit(f"{name}: {len(matches)} catalog entries for chip {chip}")
e = matches[0]
print(f"catalog   type {e['type']} rev {e['rev']} baud {e.get('baud')} prod {e.get('prod')}")
print(f"          {e['link']}")
if connected:
    sys.exit("a client is connected to this radio's port; stop that network first")
if "--flash" not in sys.argv:
    sys.exit("dry run: nothing flashed (add --flash)")
result = slzb_flash.flash(HOST, {"zbChipIdx": chip, "fwUrl": e["link"], "fwVer": e["rev"],
                                 "fwType": e["type"], "baud": e.get("baud") or 0,
                                 "fwCh": 0 if e.get("prod") else 1, "eraseNVM": erase}, 600)
print(f"result: {result}")
deadline = time.monotonic() + 90
while time.monotonic() < deadline:
    try:
        after = {r["chip_index"]: r for r in slzb_flash.get_json(HOST, "/ha_info")["Info"]["radios"]}
        mode = slzb_flash.get_page(HOST, 1)
        break
    except OSError as err:
        print(f"adapter busy: {err}")
        time.sleep(3)
else:
    sys.exit("adapter did not answer within 90 s after flashing")
r = after[chip]
sfx = slzb_flash.chip_suffix(chip)
print(f"chip {chip} now {r.get('zb_hw')} fw {r.get('zb_version')} type {r.get('zb_type')}; "
      f"port {mode.get('port' + sfx)} @ {mode.get('baud' + sfx)} baud")
