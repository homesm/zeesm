"""Small helpers for the zhs-hw daemon: configuration switch and network operations."""
import sys, json, time, uuid, re
sys.path.insert(0, __import__('os').path.dirname(__import__('os').path.abspath(__file__)))
import ultima
import zhs_api as z
NET = z.NETWORK
def api(method, path, body=None):
    end = time.monotonic() + 60
    while True:
        r = z.api(method, path, body)
        if r.get('http_status') != 429 or time.monotonic() > end:
            return r
        time.sleep(2)
def wait(receipt, seconds=110):
    if 'operation_id' not in receipt: return {'refused': receipt}
    end = time.monotonic() + seconds + 30
    while time.monotonic() < end:
        o = api('GET', f"/api/v1/operations/{receipt['operation_id']}")
        if o.get('status') not in ('queued', 'running'):
            return {k: o.get(k) for k in ('status', 'result', 'error') if o.get(k) is not None}
        time.sleep(2)
    return {'status': 'still running'}
def post(action, args, target, rev, seconds=110):
    body = {'request_id': str(uuid.uuid4()), 'action': action, 'arguments': args, 'timeout_ms': seconds * 1000,
            'target': target, 'admit_before': time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime(time.time() + 50))}
    if rev is not None: body['expected_revision'] = rev
    return wait(api('POST', '/api/v1/operations', body), seconds)
def net(action, args=None, seconds=110):
    return post(action, args or {}, {'kind': 'network', 'id': NET}, api('GET', f'/api/v1/networks/{NET}')['revision'], seconds)
def configure(backend, port):
    cur = api('GET', '/api/v1/configuration')
    doc = re.sub(r'transport = "tcp:[^:"]+:\d+"', f'transport = "tcp:{ultima.host()}:{port}"', cur['document'])
    doc = re.sub(r'(\[\[networks\]\][^\[]*?)backend = "[a-z]+"', rf'\1backend = "{backend}"', doc, flags=re.S)
    if doc == cur['document']: return 'unchanged'
    return post('configuration.apply', {'document': doc}, {'kind': 'service', 'id': 'daemon'}, cur['revision'], 60)
def network():
    n = api('GET', f'/api/v1/networks/{NET}')
    return {k: n.get(k) for k in ('state', 'backend', 'firmware', 'diagnostic', 'nwk_frame_counter')}
def devices():
    return {r['model']: r['availability'] for r in api('GET', '/api/v1/resources')['items']}
def show(label, value):
    print(time.strftime('%H:%M:%S', time.gmtime()), label, json.dumps(value, ensure_ascii=False)[:700]); sys.stdout.flush()
if __name__ == '__main__':
    step = sys.argv[1]
    if step == 'start-znp':
        show('configure znp', configure('znp', 7638)); show('start', net('network.start'))
        time.sleep(10); show('network', network()); show('devices', devices())
    elif step == 'stop':
        show('stop', net('network.stop')); show('network', network())
    elif step == 'op':
        show('operation', api('GET', f'/api/v1/operations/{sys.argv[2]}'))
