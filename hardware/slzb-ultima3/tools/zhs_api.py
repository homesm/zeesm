"""Drive the host-stack hardware daemon (container zhs-hw) through its API.

  python hardware/slzb-ultima3/tools/zhs_api.py start            start the daemon container (data in volume zhs-hw-data)
  python hardware/slzb-ultima3/tools/zhs_api.py restart [binary] restart only the daemon inside the container (default BINARY)
  python hardware/slzb-ultima3/tools/zhs_api.py get <path>       GET an API path
  python hardware/slzb-ultima3/tools/zhs_api.py op <action> '<json arguments>' [seconds]   run a network operation and wait
  python hardware/slzb-ultima3/tools/zhs_api.py devices          list devices with availability and last report
  python hardware/slzb-ultima3/tools/zhs_api.py logs [lines]     daemon log tail

`start` needs ULTIMA_HOST, the adapter's address. ZHS_NETWORK names the daemon's network when the
data volume already holds one with another id. The API token and generated configuration live in
tools/zhs-cfg/ (git-ignored).
"""
import json, os, subprocess, sys, time, uuid
from pathlib import Path

import ultima

NAME = 'zhs-hw'
# The debug build with every non-HA feature; `restart /target/<target>/debug/zeesm` runs another one.
BINARY = '/target/regression/debug/zeesm'
LIFETIME = 129600  # the container ends itself after 36 hours
RUST_LOG = 'zeesm=debug,zeesm::backends::zhs=trace'
NETWORK = os.environ.get('ZHS_NETWORK', '00000000-0000-4000-8000-000000000001')
ROOT = Path(__file__).resolve().parent
REPO = ROOT.parents[2]
ENV = {**os.environ, 'MSYS_NO_PATHCONV': '1'}


def docker(*args, check=True, timeout=120):
    run = subprocess.run(['docker', *args], capture_output=True, text=True, timeout=timeout, env=ENV,
                         encoding='utf-8', errors='replace')
    if check and run.returncode != 0:
        raise RuntimeError(f'docker {" ".join(args[:3])}: {run.stderr.strip()[-400:]}')
    return run.stdout.strip() + ('\n' + run.stderr.strip() if args[0] == 'logs' else '')


def api(method, path, body=None):
    script = ('import json,sys,urllib.request,urllib.error;'
              f'r=urllib.request.Request("http://127.0.0.1:18951{path}",method="{method}",'
              'data=(sys.argv[1].encode() if sys.argv[1] else None),'
              'headers={"Authorization":"Bearer "+open("/tmp/token").read().strip(),"Content-Type":"application/json"});\n'
              'try: print(urllib.request.urlopen(r,timeout=20).read().decode())\n'
              'except urllib.error.HTTPError as e: print(json.dumps({"http_status":e.code,"body":e.read().decode()}))')
    return json.loads(docker('exec', NAME, 'python3', '-c', script, json.dumps(body) if body is not None else ''))


def op(action, arguments, seconds=110, target=None):
    target = target or {'kind': 'network', 'id': NETWORK}
    body = {'request_id': str(uuid.uuid4()), 'action': action, 'arguments': arguments,
            'timeout_ms': min(seconds, 110) * 1000, 'target': target,
            'admit_before': time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime(time.time() + 50))}
    if target['kind'] == 'network':
        body['expected_revision'] = api('GET', f'/api/v1/networks/{NETWORK}')['revision']
    started = time.monotonic()
    receipt = api('POST', '/api/v1/operations', body)
    if 'operation_id' not in receipt:
        return {'action': action, 'refused': receipt}
    deadline = time.monotonic() + seconds + 60
    while time.monotonic() < deadline:
        o = api('GET', f'/api/v1/operations/{receipt["operation_id"]}')
        if o['status'] not in ('queued', 'running'):
            return {'action': action, 'status': o['status'], 'seconds': round(time.monotonic() - started, 2),
                    'evidence': [e.get('kind') for e in o.get('evidence') or []], 'result': o.get('result'),
                    'error': o.get('error')}
        time.sleep(0.5)
    return {'action': action, 'status': 'still running after wait', 'operation_id': receipt['operation_id']}


def start():
    host = ultima.host()
    cfg = ROOT / 'zhs-cfg'
    cfg.mkdir(exist_ok=True)
    token = cfg / 'token'
    if not token.exists():
        import secrets
        token.write_text(secrets.token_hex(32))
    (cfg / 'zeesm.toml').write_text('\n'.join([
        'schema_version = 1', 'data_dir = "/data"', '', '[api]', 'listen = "127.0.0.1:18951"', 'unix_socket = ""',
        'token_file = "/tmp/token"', '', '[ui]', 'enabled = true', 'assets_dir = "/ui-dist"',
        'language_packs_url = "http://127.0.0.1:19353/packs/"', '', '[host_stack]', 'enabled = true', '', '[[networks]]', f'id = "{NETWORK}"',
        'name = "Host stack test"', 'backend = "zhs"', f'transport = "tcp:{host}:6638"', 'mode = "attach"',
        'autostart = true', '']))
    docker('volume', 'create', 'zhs-hw-data')
    ui = (REPO / 'ui').as_posix()
    tools = ROOT.as_posix()
    print(docker('run', '-d', '--rm', '--label', 'zeesm.ephemeral=1', '--name', NAME, '-e', 'RUST_LOG=zeesm=info',
                 '-p', '127.0.0.1:18951:18952',
                 '-v', 'zeesm-target:/target:ro', '-v', 'zhs-hw-data:/data', '-v', f'{str(cfg).replace(chr(92), "/")}:/cfg:ro',
                 '-v', f'{ui}/dist:/ui-dist:ro', '-v', f'{ui}/dist-languages:/srv/packs:ro', '-v', f'{tools}:/work:ro',
                 '-e', f'RUST_LOG={RUST_LOG}', 'zeesm-dev:local', 'sh', '-c',
                 'cp /cfg/token /tmp/token && chmod 600 /tmp/token && '
                 '(python3 -m http.server 19353 --bind 127.0.0.1 --directory /srv >/dev/null 2>&1 &) && '
                 f'(timeout {LIFETIME} {BINARY} serve --config /cfg/zeesm.toml >>/tmp/zhs.log 2>&1 &) && '
                 f'exec timeout {LIFETIME} python3 -B /work/ram-forward.py 18952:18951'))


def restart(binary=BINARY):
    """Stop the daemon gracefully (never PID 1), then start `binary`; its output appends to /tmp/zhs.log."""
    docker('exec', NAME, 'pkill', '-TERM', '-x', 'zeesm', check=False)
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        alive = docker('exec', NAME, 'sh', '-c', 'ps -eo stat,comm | grep -v "^Z" | grep -cw zeesm || true')
        if alive.strip() == '0':
            break
        time.sleep(1)
    else:
        raise RuntimeError('the daemon did not stop within 60 s')
    docker('exec', '-d', '-e', f'RUST_LOG={RUST_LOG}', NAME, 'sh', '-c',
           f'echo "--- restart on {binary} $(date -u +%H:%M:%S)" >>/tmp/zhs.log; '
           f'exec timeout {LIFETIME} {binary} serve --config /cfg/zeesm.toml >>/tmp/zhs.log 2>&1')
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        try:
            if api('GET', f'/api/v1/networks/{NETWORK}').get('state'):
                print('daemon answering on', binary)
                return
        except (RuntimeError, ValueError):
            pass
        time.sleep(1)
    raise RuntimeError('the daemon did not answer within 60 s')


def main():
    cmd = sys.argv[1]
    if cmd == 'start':
        start()
    elif cmd == 'restart':
        restart(*sys.argv[2:3])
    elif cmd == 'get':
        print(json.dumps(api('GET', sys.argv[2]), indent=1)[:6000])
    elif cmd == 'op':
        seconds = int(sys.argv[4]) if len(sys.argv) > 4 else 110
        print(json.dumps(op(sys.argv[2], json.loads(sys.argv[3]), seconds), indent=1)[:6000])
    elif cmd == 'devices':
        items = api('GET', '/api/v1/resources')['items']
        for r in items:
            print(r.get('name'), r.get('external_ids', {}).get('ieee'), r.get('model'), r.get('availability'),
                  r.get('interview') if not isinstance(r.get('interview'), dict) else r['interview'].get('status'))
    elif cmd == 'logs':
        lines = sys.argv[2] if len(sys.argv) > 2 else '40'
        print(docker('exec', NAME, 'tail', '-n', lines, '/tmp/zhs.log')[-8000:])


if __name__ == '__main__':
    main()
