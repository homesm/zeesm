"""List the SMLIGHT catalog's Zigbee images for both Ultima3 radios and the adapter's port state."""
import json
import os
import sys
import urllib.parse
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import slzb_flash  # noqa: E402
import ultima  # noqa: E402

HOST = ultima.host()
info = slzb_flash.get_json(HOST, "/ha_info")["Info"]
print("model", info.get("model"), "hw", info.get("hw_version"), "os", info.get("sw_version"))
for r in info.get("radios", []):
    print("radio", r.get("chip_index"), r.get("zb_hw"), r.get("zb_version"), "type", r.get("zb_type"))
mode = slzb_flash.get_page(HOST, 1)
print("ports", {k: v for k, v in mode.items() if k.startswith(("baud", "port", "zbFlow", "flow"))})
for idx in (0, 1):
    params = {"type": "ZB", "format": "slzb", "device": 27, "idx": idx}
    if info.get("hw_version"):
        params["hw"] = info["hw_version"]
    url = slzb_flash.CATALOG_URL + "?" + urllib.parse.urlencode(params)
    with urllib.request.urlopen(url, timeout=20) as resp:
        entries = json.loads(resp.read().decode("utf-8"))
    print(f"== chip {idx}: {len(entries)} entries")
    for e in entries:
        print(f"  type {e.get('type')} rev {e.get('rev')} baud {e.get('baud')} prod {e.get('prod')} "
              f"ch {e.get('ch')} {e.get('link', '').rsplit('/', 1)[-1]}")
