#!/usr/bin/env python3
"""Flash a radio image onto one radio of an SMLIGHT SLZB adapter.

Local upload, as the adapter's own web UI does it (SLZB-OS v3.4.2.dev1):
  1. POST multipart field "update" to /fileUpload?customName=/fw.bin
  2. GET /api2?action=6&zbChipIdx=N&local=1&fwVer=-1&fwType=0&baud=0&fwCh=2&eraseNVM=0|1
  3. Progress arrives as server-sent events on http://HOST:81/
     (ZB_FW_prgs, ZB_FW_info, ZB_FW_done, ZB_FW_err, FW_UPD_done)

--via-catalog instead finds the image (by file name) in the SMLIGHT catalog for
this chip and has the adapter download it from there, passing the catalog's
type, revision and baud, like the web UI's catalog list. The adapter then
records the radio as router or coordinator, which a local upload cannot do.

--pair sends Router Reconnect (GET /api2?action=4&cmd=0&idx=N) to a radio
running router firmware, so it leaves its network and looks for one to join.

Without --flash or --pair it only reads adapter state and prints what it
would do. Standard library only.
"""

import argparse
import http.client
import json
import os
import re
import sys
import threading
import time
import urllib.parse
import urllib.request
import uuid

import ultima

CATALOG_URL = "https://updates.smlight.tech/services/api/slzb-06x-ota.php"
# SMLIGHT catalog device ids (only the adapter these tools are for)
DEVICE_IDS = {"SLZB-Ultima3": 27}
FW_TYPES = {0: "coordinator", 1: "router", 2: "thread rcp"}


def get_json(host, path, timeout=15):
    with urllib.request.urlopen(f"http://{host}{path}", timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def get_page(host, page, timeout=15):
    """Read-only page values (returned in the respValuesArr header)."""
    req = urllib.request.Request(f"http://{host}/api2?action=0&page={page}")
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        hdr = resp.headers.get("respValuesArr")
        resp.read()
    return json.loads(hdr) if hdr else {}


def chip_suffix(idx):
    return "" if idx == 0 else str(idx + 1)


def image_baud(name):
    m = re.search(r"(?<!\d)(115200|230400|460800|921600)(?!\d)", name)
    return int(m.group(1)) if m else None


def catalog_entry(info, idx, image):
    """Find the catalog entry whose link has the same file name as the image."""
    model = info.get("model")
    if model not in DEVICE_IDS:
        sys.exit(f"no catalog device id known for {model}")
    params = {"type": "ZB", "format": "slzb", "device": DEVICE_IDS[model], "idx": idx}
    if info.get("hw_version"):
        params["hw"] = info["hw_version"]
    url = CATALOG_URL + "?" + urllib.parse.urlencode(params)
    with urllib.request.urlopen(url, timeout=20) as resp:
        entries = json.loads(resp.read().decode("utf-8"))
    name = os.path.basename(image)
    matches = [e for e in entries if os.path.basename(e.get("link", "")) == name]
    if not matches:
        sys.exit(f"{name} is not in the catalog for chip {idx}; use a local upload")
    entry = matches[0]
    head = urllib.request.Request(entry["link"], method="HEAD")
    with urllib.request.urlopen(head, timeout=20) as resp:
        remote_size = int(resp.headers.get("Content-Length", -1))
    return entry, remote_size


def describe(host, idx, image):
    info = get_json(host, "/ha_info")["Info"]
    sensors = get_json(host, "/ha_sensors")["Sensors"]
    mode = get_page(host, 1)
    dash = get_page(host, 0)

    radios = {r["chip_index"]: r for r in info.get("radios", [])}
    if idx not in radios:
        sys.exit(f"chip {idx} not reported by /ha_info")
    radio = radios[idx]
    sfx = chip_suffix(idx)
    port = mode.get(f"port{sfx}")
    baud = mode.get(f"baud{sfx}")
    conn = dash.get(f"zbConn{sfx}", "?")
    connected = conn not in ("[NC]", "?")

    print(f"adapter   {info.get('model')} SLZB-OS {info.get('sw_version')}")
    rtype = radio.get("zb_type")
    print(f"chip {idx}    {radio.get('zb_hw')} fw {radio.get('zb_version')} "
          f"type {rtype} ({FW_TYPES.get(rtype, '?')}) channel {radio.get('zb_channel')}")
    print(f"port      TCP {port} @ {baud} baud, client "
          f"{'CONNECTED' if connected else 'not connected'} ({conn})")
    free_kb = info.get("fs_total", 0) - sensors.get("fs_used", 0)
    print(f"adapter fs free ~{free_kb} KB")

    problems = []
    if not image:
        return info, radio, connected, problems
    hw = radio.get("zb_hw") or ""
    name = os.path.basename(image)
    size = os.path.getsize(image)
    print(f"image     {name} ({size} bytes)")
    if name.lower().endswith(".gbl") and not hw.startswith("EFR32"):
        problems.append(f".gbl image but chip {idx} is {hw}")
    if name.lower().endswith(".bin") and hw.startswith("EFR32"):
        problems.append(f".bin image but chip {idx} is {hw} (expects .gbl)")
    if hw.startswith("EFR32") and "mg24" not in name.lower() and "MG24" in hw:
        problems.append("image name does not mention Mg24")
    if hw.startswith("CC2674P10") and "p10" not in name.lower():
        problems.append("image name does not mention P10")
    ib = image_baud(name)
    if ib and baud and ib != int(baud):
        problems.append(f"image baud {ib} differs from port baud {baud}; "
                        "change the port baud on the adapter's Mode page too")
    if size // 1024 + 1 > free_kb:
        problems.append("image larger than free adapter storage")
    return info, radio, connected, problems


class EventWatcher(threading.Thread):
    def __init__(self, host):
        super().__init__(daemon=True)
        self.host = host
        self.done = threading.Event()
        self.ready = threading.Event()
        self.result = None

    def run(self):
        conn = http.client.HTTPConnection(self.host, 81, timeout=600)
        conn.request("GET", "/", headers={"Accept": "text/event-stream"})
        resp = conn.getresponse()
        self.ready.set()
        ev, data = None, []
        while not self.done.is_set():
            line = resp.fp.readline()
            if not line:
                break
            line = line.decode("utf-8", "replace").rstrip("\r\n")
            if line.startswith("event:"):
                ev = line[6:].strip()
            elif line.startswith("data:"):
                data.append(line[5:].strip())
            elif line == "":
                if ev:
                    self.handle(ev, "\n".join(data))
                ev, data = None, []

    def handle(self, ev, data):
        if ev == "ZB_FW_prgs":
            print(f"\r  progress {data}%   ", end="", flush=True)
        elif ev in ("ZB_FW_info", "ZB_FW_done", "ZB_FW_err", "FW_UPD_done", "LOG_STR"):
            print(f"\n  {ev}: {data.replace('`', ' | ')}")
        if ev in ("ZB_FW_done", "FW_UPD_done"):
            self.result = "done"
            self.done.set()
        elif ev == "ZB_FW_err":
            self.result = f"error: {data}"
            self.done.set()


def upload(host, image):
    boundary = uuid.uuid4().hex
    with open(image, "rb") as f:
        payload = f.read()
    body = (
        f"--{boundary}\r\n"
        'Content-Disposition: form-data; name="update"; filename="upload.bin"\r\n'
        "Content-Type: application/octet-stream\r\n\r\n"
    ).encode() + payload + f"\r\n--{boundary}--\r\n".encode()
    conn = http.client.HTTPConnection(host, 80, timeout=300)
    conn.request("POST", "/fileUpload?customName=" + urllib.parse.quote("/fw.bin"), body,
                 {"Content-Type": f"multipart/form-data; boundary={boundary}"})
    resp = conn.getresponse()
    text = resp.read().decode("utf-8", "replace")
    if resp.status != 200:
        sys.exit(f"upload failed: HTTP {resp.status} {text[:200]}")
    print(f"uploaded {len(payload)} bytes to /fw.bin")


def flash(host, params, timeout):
    watcher = EventWatcher(host)
    watcher.start()
    if not watcher.ready.wait(15):
        sys.exit("event stream on port 81 did not open")
    url = f"http://{host}/api2?" + urllib.parse.urlencode({"action": 6, **params})
    with urllib.request.urlopen(url, timeout=30) as resp:
        print(f"flash request: HTTP {resp.status} {resp.read()[:80]!r}")
    watcher.done.wait(timeout)
    print()
    return watcher.result or "timeout"


def pair(host, idx):
    url = f"http://{host}/api2?" + urllib.parse.urlencode({"action": 4, "cmd": 0, "idx": idx})
    with urllib.request.urlopen(url, timeout=15) as resp:
        text = resp.read().decode("utf-8", "replace")
    print(f"router reconnect: HTTP {resp.status} {text[:80]!r}")
    return text.strip() == "ok"


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--host", help="the adapter's address (default: ULTIMA_HOST)")
    ap.add_argument("--chip", type=int, required=True,
                    help="0 = EFR32MG24 (TCP 6638), 1 = CC2674P10 (TCP 7638) on the Ultima3")
    ap.add_argument("--image", help="image file to flash (required unless --pair)")
    ap.add_argument("--via-catalog", action="store_true",
                    help="have the adapter download the same file from the SMLIGHT catalog "
                         "and record its type (router/coordinator)")
    ap.add_argument("--erase-nvm", action="store_true",
                    help="EFR32 only: wipe network data (and any custom IEEE) in the radio")
    ap.add_argument("--flash", action="store_true",
                    help="really flash; without it nothing is written")
    ap.add_argument("--pair", action="store_true",
                    help="send Router Reconnect to a radio running router firmware")
    ap.add_argument("--allow-connected", action="store_true",
                    help="flash even though a TCP client is attached to this radio's port")
    ap.add_argument("--force", action="store_true", help="ignore image/chip warnings")
    ap.add_argument("--timeout", type=int, default=600)
    args = ap.parse_args()
    args.host = args.host or ultima.host()
    if not args.image and not args.pair:
        ap.error("--image is required unless --pair is given")
    if args.pair and args.flash:
        ap.error("flash first, then run --pair separately")

    info, radio, connected, problems = describe(args.host, args.chip, args.image)

    if args.pair:
        if radio.get("zb_type") != 1:
            print(f"WARNING   chip {args.chip} is recorded as type {radio.get('zb_type')}, "
                  "not router; the adapter's UI only offers Router Reconnect for routers")
        sys.exit(0 if pair(args.host, args.chip) else 1)

    entry = None
    if args.via_catalog:
        entry, remote_size = catalog_entry(info, args.chip, args.image)
        local_size = os.path.getsize(args.image)
        print(f"catalog   type {entry.get('type')} ({FW_TYPES.get(int(entry.get('type')), '?')}) "
              f"rev {entry.get('rev')} baud {entry.get('baud')} prod {entry.get('prod')}")
        print(f"          {entry['link']} ({remote_size} bytes)")
        if remote_size != local_size:
            problems.append(f"catalog file is {remote_size} bytes, local file {local_size}")
        cb = int(entry.get("baud") or 0)
        port_baud = get_page(args.host, 1).get(f"baud{chip_suffix(args.chip)}")
        if cb and port_baud and cb != int(port_baud):
            problems.append(f"catalog baud {cb} differs from port baud {port_baud}")

    for p in problems:
        print(f"WARNING   {p}")
    if args.erase_nvm and not (radio.get("zb_hw") or "").startswith("EFR32"):
        sys.exit("--erase-nvm is only offered for EFR32 radios")
    if not args.flash:
        print("dry run: nothing uploaded or flashed (add --flash)")
        return
    if problems and not args.force:
        sys.exit("refusing to flash with warnings (add --force)")
    if connected and not args.allow_connected:
        sys.exit("a client is connected to this radio's port; stop that network first "
                 "or add --allow-connected")

    erase = 1 if args.erase_nvm else 0
    if entry:
        params = {"zbChipIdx": args.chip, "fwUrl": entry["link"], "fwVer": entry["rev"],
                  "fwType": entry["type"], "baud": entry.get("baud") or 0,
                  "fwCh": 0 if entry.get("prod") else 1, "eraseNVM": erase}
    else:
        upload(args.host, args.image)
        params = {"zbChipIdx": args.chip, "local": 1, "fwVer": -1, "fwType": 0,
                  "baud": 0, "fwCh": 2, "eraseNVM": erase}
    result = flash(args.host, params, args.timeout)
    print(f"result: {result}")
    last = None
    for _ in range(30):
        try:
            time.sleep(2)
            after = {r["chip_index"]: r for r in get_json(args.host, "/ha_info")["Info"]["radios"]}
            r = after[args.chip]
            print(f"chip {args.chip} now {r.get('zb_hw')} fw {r.get('zb_version')} "
                  f"type {r.get('zb_type')} channel {r.get('zb_channel')}")
            break
        except Exception as e:  # adapter may be busy right after flashing
            last = e
    else:
        print(f"could not re-read /ha_info: {last}")
    if result != "done":
        sys.exit(1)


if __name__ == "__main__":
    main()
