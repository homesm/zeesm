"""Touchlink snapshot wait on the zhs-hw network: tl_snapshot.py

Starts the stopped network and, as soon as the start succeeds, submits a Touchlink scan, so the
automatic snapshot that falls due 5 s after the network came online is due while the scan holds
the radio. Then it waits for the scan and for a snapshot after it, and prints every snapshot
operation since the start with its timing relative to the scan, the scan result and the network.
Times are monotonic seconds from the start submission.
"""
import json
import os
import sys
import time
import uuid
from datetime import datetime

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hw_ops as h  # noqa: E402

NET = h.NET
began = time.monotonic()


def show(label, value):
    print(f'{time.monotonic() - began:6.2f}s {label}: {json.dumps(value, ensure_ascii=False)[:700]}', flush=True)


def submit(action, args, seconds):
    body = {'request_id': str(uuid.uuid4()), 'action': action, 'arguments': args, 'timeout_ms': seconds * 1000,
            'target': {'kind': 'network', 'id': NET},
            'admit_before': time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime(time.time() + 50)),
            'expected_revision': h.api('GET', f'/api/v1/networks/{NET}')['revision']}
    receipt = h.api('POST', '/api/v1/operations', body)
    if 'operation_id' not in receipt:
        sys.exit(f'{action} refused: {receipt}')
    return receipt['operation_id']


def finish(operation, seconds):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        op = h.api('GET', f'/api/v1/operations/{operation}')
        if op['status'] not in ('queued', 'running'):
            return op
        time.sleep(0.2)
    sys.exit(f'operation {operation} did not finish within {seconds} s')


def at(value):
    return datetime.fromisoformat(value.replace('Z', '+00:00'))


start = finish(submit('network.start', {}, 110), 140)
show('start', {k: start.get(k) for k in ('status', 'error', 'updated_at')})
if start['status'] != 'succeeded':
    sys.exit(1)
scan_id = submit('network.touchlink.scan', {}, 60)
show('scan submitted', scan_id)
scan = finish(scan_id, 90)
show('scan', {'status': scan['status'], 'result': scan.get('result'), 'error': scan.get('error'),
              'created_at': scan['created_at'], 'updated_at': scan['updated_at']})
scan_ended = at(scan['updated_at'])
deadline = time.monotonic() + 90
while True:
    captures = [o for o in h.api('GET', '/api/v1/operations?limit=40').get('items', [])
                if o['action'] == 'network.backup' and at(o['created_at']) >= at(start['created_at'])]
    if any(o['status'] == 'succeeded' and at(o['created_at']) >= scan_ended for o in captures):
        break
    if time.monotonic() > deadline:
        show('captures without a success after the scan', captures)
        sys.exit(1)
    time.sleep(1)
for o in sorted(captures, key=lambda o: o['created_at']):
    show('capture', {'status': o['status'], 'error': o.get('error'),
                     'created_after_scan_end_s': round((at(o['created_at']) - scan_ended).total_seconds(), 2),
                     'created_after_start_end_s': round((at(o['created_at']) - at(start['updated_at'])).total_seconds(), 2),
                     'source_state': (o.get('result') or {}).get('source_state')})
show('network', h.network())
