"""Keep pairing open on the zhs-hw network and report devices as they join: pair_watch.py MINUTES EXPECTED

Opens a 254 s pairing window and opens it again every 230 s until MINUTES pass or EXPECTED new
devices have completed their interview; then closes pairing. Every 3 s it lists the network's
devices and prints each new device and each change of model, interview or availability, one line
per event, on a monotonic clock.
"""
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hw_ops as h  # noqa: E402

minutes, expected = float(sys.argv[1]), int(sys.argv[2])
began = time.monotonic()
deadline = began + minutes * 60


def say(text):
    print(f'{time.monotonic() - began:6.0f}s {text}', flush=True)


def snapshot():
    items = h.api('GET', '/api/v1/resources').get('items', [])
    return {r['id']: (r.get('external_ids', {}).get('ieee'), r.get('manufacturer'), r.get('model'),
                      r.get('interview'), r.get('availability')) for r in items}


previous = snapshot()
baseline = set(previous)
say(f'devices before: {sorted(v[0] for v in previous.values())}')
opened = None
complete = set()
while time.monotonic() < deadline and len(complete) < expected:
    if opened is None or time.monotonic() - opened > 230:
        say(f'pairing window opened for 254 s: {h.net("network.permit_join", {"seconds": 254}, 30).get("status")}')
        opened = time.monotonic()
    current = snapshot()
    for rid, value in current.items():
        if value != previous.get(rid):
            ieee, manufacturer, model, interview, availability = value
            kind = 'changed' if rid in previous else 'new'
            say(f'{kind} {ieee} {manufacturer} / {model}: interview {interview}, {availability}')
    complete = {rid for rid, v in current.items() if rid not in baseline and v[3] == 'complete'}
    previous = current
    time.sleep(3)
say(f'{len(complete)} new device(s) interviewed; closing pairing: {h.net("network.permit_join", {"seconds": 0}, 30).get("status")}')
