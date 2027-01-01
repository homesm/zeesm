"""Touchlink operations on one network of the zhs-hw daemon: tl_ops.py NETWORK IEEE STEP [STEP ...]

Steps: scan, identify, reset. identify and reset target the device with address IEEE (0x and 16
hexadecimal digits) on the channel the last scan found it on (scan first). Prints each operation's elapsed time and
result on a monotonic clock.
"""
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hw_ops as h  # noqa: E402

network, target, steps = sys.argv[1], sys.argv[2], sys.argv[3:]
channel = None


def op(action, args):
    revision = h.api('GET', f'/api/v1/networks/{network}')['revision']
    started = time.monotonic()
    result = h.post(action, args, {'kind': 'network', 'id': network}, revision, 60)
    return time.monotonic() - started, result


for step in steps:
    if step == 'scan':
        took, r = op('network.touchlink.scan', {})
        res = r.get('result') or {}
        found = next((d for d in res.get('devices', []) if d['ieee'] == target), None)
        channel = found['channel'] if found else None
        print(f'{took:5.1f}s scan {r.get("status")}: complete {res.get("complete")}, channel restored '
              f'{res.get("channel_restored")}, devices {[{k: d.get(k) for k in ("ieee", "channel", "factory_new", "pan_id", "rssi_dbm")} for d in res.get("devices", [])]}'
              + (f' error {json.dumps(r.get("error"))[:200]}' if r.get('error') else ''), flush=True)
    elif channel is None:
        print(f'{step}: skipped, the last scan did not find {target}', flush=True)
    else:
        args = {'ieee': target, 'channel': channel}
        if step == 'identify':
            args['duration'] = 5
        took, r = op(f'network.touchlink.{step}', args)
        print(f'{took:5.1f}s {step} {r.get("status")}: {json.dumps(r.get("result") or r.get("error") or r.get("refused"))[:300]}', flush=True)
