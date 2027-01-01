"""Inside zhs-hw: power-cycle a light through the smart plug it is plugged into.

    docker cp hardware/slzb-ultima3/tools/plug_cycle.py zhs-hw:/tmp/
    MSYS_NO_PATHCONV=1 docker exec zhs-hw python3 /tmp/plug_cycle.py SWITCH_COMPONENT CYCLES [ON_S] [OFF_S]

Switches the plug off and on CYCLES times (the IKEA KAJPLATS: 6 cycles reset it, 12 start
Zigbee pairing), each on-phase ON_S seconds (default 1.0) and each off-phase OFF_S seconds
(default 1.0) measured from the confirmed switch command, and leaves the plug on. Each command
must succeed. Prints every phase with its measured duration on a monotonic clock.
"""
import json
import sys
import time
import urllib.error
import urllib.request
import uuid

BASE = 'http://127.0.0.1:18951'
TOKEN = open('/tmp/token').read().strip()
component, cycles = sys.argv[1], int(sys.argv[2])
on_s = float(sys.argv[3]) if len(sys.argv) > 3 else 1.0
off_s = float(sys.argv[4]) if len(sys.argv) > 4 else 1.0
began = time.monotonic()


def call(method, path, body=None):
    request = urllib.request.Request(BASE + path, method=method,
                                     data=json.dumps(body).encode() if body is not None else None,
                                     headers={'Authorization': 'Bearer ' + TOKEN, 'Content-Type': 'application/json'})
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, json.loads(response.read())
    except urllib.error.HTTPError as error:
        return error.code, json.loads(error.read() or b'{}')


def switch(on):
    deadline = time.monotonic() + 20
    while True:
        body = {'request_id': str(uuid.uuid4()), 'action': 'switch.set', 'arguments': {'on': on}, 'timeout_ms': 10000,
                'target': {'kind': 'component', 'id': component},
                'admit_before': time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime(time.time() + 50))}
        status, receipt = call('POST', '/api/v1/operations', body)
        if status == 429 and time.monotonic() < deadline:
            time.sleep(0.2)
            continue
        if status != 202:
            sys.exit(f'switch {on} refused: {status} {receipt}')
        break
    while True:
        status, op = call('GET', f'/api/v1/operations/{receipt["operation_id"]}')
        if status == 200 and op.get('status') not in ('queued', 'running'):
            if op.get('status') != 'succeeded':
                sys.exit(f'switch {on} failed: {json.dumps(op.get("error"))}')
            return
        if time.monotonic() > deadline:
            sys.exit(f'switch {on} did not finish within 20 s')
        time.sleep(0.05)


for cycle in range(1, cycles + 1):
    started = time.monotonic()
    switch(False)
    time.sleep(off_s)
    off_phase = time.monotonic() - started
    started = time.monotonic()
    switch(True)
    if cycle < cycles:
        time.sleep(on_s)
    print(f'{time.monotonic() - began:6.2f}s cycle {cycle}: off {off_phase:.2f} s, on {time.monotonic() - started:.2f} s', flush=True)
print(f'{time.monotonic() - began:6.2f}s done: {cycles} cycles, plug on', flush=True)
