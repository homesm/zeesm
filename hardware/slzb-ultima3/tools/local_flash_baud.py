"""Upload a local image to one Ultima radio and flash it, passing the image's type and baud.

usage: local_flash_baud.py CHIP IMAGE FW_TYPE BAUD [--erase-nvm]
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import slzb_flash  # noqa: E402
import ultima  # noqa: E402

HOST = ultima.host()
chip, image, fw_type, baud = int(sys.argv[1]), sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
erase = 1 if "--erase-nvm" in sys.argv else 0
info, radio, connected, problems = slzb_flash.describe(HOST, chip, image)
for p in problems:
    print(f"note      {p}")
if connected:
    sys.exit("a client is connected to this radio's port; stop that network first")
slzb_flash.upload(HOST, image)
result = slzb_flash.flash(HOST, {"zbChipIdx": chip, "local": 1, "fwVer": -1, "fwType": fw_type,
                                 "baud": baud, "fwCh": 2, "eraseNVM": erase}, 600)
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
      f"port {mode.get('port' + sfx)} @ {mode.get('baud' + sfx)} baud ({os.path.basename(image)})")
