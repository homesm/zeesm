"""Inside zhs-hw: a burst of zcl.read operations on one component, with the serial-link counters.

    docker cp hardware/slzb-ultima3/tools/read_burst.py zhs-hw:/tmp/
    MSYS_NO_PATHCONV=1 docker exec zhs-hw python3 /tmp/read_burst.py COMPONENT READS WORKERS SECONDS [ACTION]

ACTION is zcl.read (the default, for a generic ZCL component) or device.read (for a capability
component such as a switch). WORKERS threads submit READS reads in total and wait for each outcome; a submission refused
with 429 is sent again after its Retry-After. The burst ends after SECONDS at the latest. It
prints the network's serial_link counters (EmberZNet: ACK/NAK frames with nRdy and with the
reserved bit since the network started) before and after, the outcomes and the latencies, on a
monotonic clock.
"""
import json
import statistics
import sys
import threading
import time
import urllib.error
import urllib.request
import uuid

BASE = 'http://127.0.0.1:18951'
TOKEN = open('/tmp/token').read().strip()
component, reads, workers, seconds = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), float(sys.argv[4])
action = sys.argv[5] if len(sys.argv) > 5 else 'zcl.read'
if action not in ('zcl.read', 'device.read'):
    sys.exit(f'unsupported action {action}')
began = time.monotonic()
deadline = began + seconds


def call(method, path, body=None):
    request = urllib.request.Request(BASE + path, method=method,
                                     data=json.dumps(body).encode() if body is not None else None,
                                     headers={'Authorization': 'Bearer ' + TOKEN, 'Content-Type': 'application/json'})
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, json.loads(response.read()), response.headers
    except urllib.error.HTTPError as error:
        return error.code, json.loads(error.read() or b'{}'), error.headers


def serial_link():
    status, runtime, _ = call('GET', '/api/v1/runtime')
    if status != 200:
        sys.exit(f'runtime read failed: {status} {runtime}')
    return [n.get('serial_link') for n in runtime['networks']['items']]


lock = threading.Lock()
outcomes, latencies, limited = {}, [], [0]
remaining = [reads]


def take():
    with lock:
        if remaining[0] == 0:
            return False
        remaining[0] -= 1
        return True


def wait_after(headers):
    time.sleep(float(headers.get('Retry-After') or 1))
    with lock:
        limited[0] += 1


def worker():
    while take():
        submitted = time.monotonic()
        while True:
            if time.monotonic() > deadline:
                with lock:
                    outcomes['not_submitted_by_deadline'] = outcomes.get('not_submitted_by_deadline', 0) + 1
                return
            body = {'request_id': str(uuid.uuid4()), 'action': action, 'arguments': {}, 'timeout_ms': 30000,
                    'target': {'kind': 'component', 'id': component},
                    'admit_before': time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime(time.time() + 50))}
            status, receipt, headers = call('POST', '/api/v1/operations', body)
            if status == 429:
                wait_after(headers)
                continue
            break
        if status != 202:
            with lock:
                key = f'refused {status} {receipt.get("code")}'
                outcomes[key] = outcomes.get(key, 0) + 1
            continue
        while True:
            if time.monotonic() > deadline:
                with lock:
                    outcomes['unfinished_at_deadline'] = outcomes.get('unfinished_at_deadline', 0) + 1
                return
            status, op, headers = call('GET', f'/api/v1/operations/{receipt["operation_id"]}')
            if status == 429:
                wait_after(headers)
                continue
            if op.get('status') not in ('queued', 'running'):
                break
            time.sleep(0.1)
        with lock:
            key = op.get('status') if op.get('status') == 'succeeded' else f'{op.get("status")} {(op.get("error") or {}).get("code")}'
            outcomes[key] = outcomes.get(key, 0) + 1
            latencies.append(time.monotonic() - submitted)


before = serial_link()
print(f'{time.monotonic() - began:7.2f}s serial_link before: {json.dumps(before)}', flush=True)
threads = [threading.Thread(target=worker) for _ in range(workers)]
for thread in threads:
    thread.start()
for thread in threads:
    thread.join(max(0.0, deadline - time.monotonic()) + 35)
burst = time.monotonic() - began
after = serial_link()
print(f'{burst:7.2f}s burst ended: {reads} reads, {workers} workers, outcomes {json.dumps(outcomes)}, '
      f'429 answers {limited[0]}', flush=True)
if latencies:
    ordered = sorted(latencies)
    print(f'latency s: median {statistics.median(ordered):.3f}, p95 {ordered[int(0.95 * (len(ordered) - 1))]:.3f}, '
          f'max {ordered[-1]:.3f}; {len(ordered) / burst:.1f} completed reads/s', flush=True)
print(f'{time.monotonic() - began:7.2f}s serial_link after: {json.dumps(after)}', flush=True)
