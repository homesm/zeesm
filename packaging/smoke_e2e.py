#!/usr/bin/env python3
"""Release-binary smoke: a packaged zeesm controls an emulated switch end to end."""
import datetime, json, secrets, subprocess, sys, tempfile, time, urllib.request, uuid
from pathlib import Path

zeesm, emulator = sys.argv[1], sys.argv[2]
network = 'fdc49662-98a4-47ed-a3ed-8dbd045c3e2d'
with tempfile.TemporaryDirectory() as directory:
    root = Path(directory)
    token = secrets.token_hex(32)
    (root / 'token').write_text(token)
    (root / 'token').chmod(0o600)
    # Forward slashes keep Windows paths valid in TOML strings; Linux paths are unchanged.
    (root / 'config.toml').write_text(f'schema_version=1\ndata_dir="{root.as_posix()}/data"\n[api]\nunix_socket=""\nlisten="127.0.0.1:18790"\n'
                                      f'token_file="{root.as_posix()}/token"\n[[networks]]\nid="{network}"\nname="Smoke"\nbackend="emulator"\n'
                                      f'transport="tcp:127.0.0.1:19190"\nmode="attach"\n')
    children = [subprocess.Popen([emulator, '--listen', '127.0.0.1:19190', '--network-id', network], stdout=subprocess.DEVNULL),
                subprocess.Popen([zeesm, 'serve', '--config', str(root / 'config.toml')], stdout=subprocess.DEVNULL)]

    def api(path, body=None):
        request = urllib.request.Request('http://127.0.0.1:18790/api/v1/' + path, data=None if body is None else json.dumps(body).encode(),
                                         headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
        with urllib.request.urlopen(request, timeout=10) as response:
            return json.load(response)
    try:
        for _ in range(300):
            try:
                items = api('resources')['items']
                if len(items) == 2:
                    break
            except OSError:
                pass
            time.sleep(0.1)
        else:
            raise SystemExit('inventory not discovered')
        switch = next(r for r in items if r['profile_id'] == 'standard.on_off')
        receipt = api('operations', {'request_id': str(uuid.uuid4()), 'admit_before': (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=30)).isoformat(),
                                     'target': {'kind': 'component', 'id': switch['components'][0]['id']}, 'action': 'switch.set', 'arguments': {'on': True}, 'timeout_ms': 5000})
        for _ in range(100):
            op = api('operations/' + receipt['operation_id'])
            if op['status'] not in ('queued', 'running'):
                break
            time.sleep(0.05)
        print(json.dumps({'version': subprocess.run([zeesm, '--version'], capture_output=True, text=True).stdout.strip(), 'status': op['status']}))
        if op['status'] != 'succeeded':
            raise SystemExit(f'switch.set {op["status"]}')
        print('switch.set succeeded')
    finally:
        for child in reversed(children):
            child.terminate()
            child.wait(timeout=15)
