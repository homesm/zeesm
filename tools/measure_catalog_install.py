#!/usr/bin/env python3
"""Synthetic in-daemon catalog-install diagnostics with a reporting emulator.

Measures daemon RSS/CPU only, excluding the Python HTTP fixture/driver and emulator.
Short API-observed windows include upload, polling and a concurrent control command;
they do not isolate verifier CPU or prove full-workload resource acceptance.
"""
import argparse
import datetime
import functools
import hashlib
import http.server
import json
import platform
import secrets
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path
from measure import port, process_sample
from measure_load import utc, phase_summary
from measure_catalog import Handler, installed_members


from measure_timing import timed_case


@timed_case
def run(args, server, case, repetition):
    binaries = args.binary_dir.resolve()
    fixture = args.fixture_dir.resolve() / case
    children = []
    with tempfile.TemporaryDirectory(prefix='zeesm-install-probe-') as directory:
        root = Path(directory)
        token = secrets.token_hex(32)
        (root / 'token').write_text(token)
        (root / 'token').chmod(0o600)
        api_port, radio_port, network = port(), port(), str(uuid.uuid4())
        configuration = f'''schema_version=1
data_dir={json.dumps(str(root / 'data'))}
[catalog_repository]
list_url="http://127.0.0.1:{server.server_port}/{case}/packages.json"
[api]
unix_socket=""
listen="127.0.0.1:{api_port}"
token_file={json.dumps(str(root / 'token'))}
[[networks]]
id="{network}"
name="Catalog diagnostic"
backend="emulator"
transport="tcp:127.0.0.1:{radio_port}"
mode="attach"
'''
        (root / 'config.toml').write_text(configuration)

        def api(route, body=None, headers=None):
            data = body if isinstance(body, bytes) else None if body is None else json.dumps(body).encode()
            request = urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/{route}', data=data,
                headers={'Authorization': f'Bearer {token}', 'Content-Type': 'application/json', **(headers or {})})
            with urllib.request.urlopen(request, timeout=5) as response:
                return json.load(response)

        def operation(kind, identity, action, arguments, revision=None):
            body = {'request_id': str(uuid.uuid4()), 'admit_before':
                datetime.datetime.fromtimestamp(time.time()+30, datetime.timezone.utc).isoformat(),
                'target': {'kind': kind, 'id': identity}, 'action': action, 'arguments': arguments, 'timeout_ms': 30000}
            if revision is not None:
                body['expected_revision'] = revision
            return api('operations', body)['operation_id']

        def terminal(identity):
            value = api(f'operations/{identity}')
            return value if value['status'] not in ('queued', 'running') else None

        try:
            emulator = subprocess.Popen([str(binaries / 'zeesm-emulator'), '--listen', f'127.0.0.1:{radio_port}',
                '--network-id', network, '--devices', '200', '--workload', 'twelve-properties',
                '--reports-per-second', '40'], stdout=subprocess.DEVNULL)
            children.append(emulator)
            daemon = subprocess.Popen([str(binaries / 'zeesm'), 'serve', '--config', str(root / 'config.toml')], stdout=subprocess.DEVNULL)
            children.append(daemon)
            for _ in range(300):
                try:
                    health = api('health')
                    if health['networks'] and all(n['state'] == 'ready' for n in health['networks']):
                        break
                except (OSError, urllib.error.URLError):
                    pass
                time.sleep(.05)
            else:
                raise RuntimeError('readiness deadline')
            resources, cursor = [], None
            while True:
                page = api('resources?limit=250' + (f'&cursor={cursor}' if cursor else ''))
                resources.extend(page['items'])
                cursor = page['next_cursor']
                if not cursor:
                    break
                time.sleep(.06)
            assert len(resources) == 200
            assert all(sum(len(capability['properties']) for component in resource['components']
                           for capability in component['capabilities']) == 12 for resource in resources)
            component = next(c['id'] for r in resources for c in r['components']
                             if any(v['id'] == 'zeesm.switch' for v in c['capabilities']))
            revision = api('configuration')['revision']
            time.sleep(args.warmup_seconds)
            baseline = [process_sample(daemon.pid)]
            for _ in range(args.baseline_seconds):
                time.sleep(1)
                baseline.append(process_sample(daemon.pid))
            package = (fixture / 'catalog.tar.zst').read_bytes()
            samples, stop = [process_sample(daemon.pid)], threading.Event()

            def sample():
                while not stop.wait(.01):
                    samples.append(process_sample(daemon.pid))

            sampler = threading.Thread(target=sample)
            sampler.start()
            try:
                artifact = api('artifacts', package, {'Content-Type': 'application/octet-stream',
                    'X-Zeesm-Artifact-Kind': 'profile', 'X-Zeesm-Artifact-Length': str(len(package)),
                    'X-Zeesm-Artifact-Sha256': hashlib.sha256(package).hexdigest()})
                install = operation('service', 'daemon', 'catalog.install',
                    {'artifact_id': artifact['artifact_id'], 'target': 'profiles/fixture.tar.zst'}, revision)
                command = operation('component', component, 'switch.toggle', {})
                install_result = command_result = None
                until = time.monotonic() + 35
                while time.monotonic() < until:
                    install_result = install_result or terminal(install)
                    command_result = command_result or terminal(command)
                    if install_result and command_result:
                        break
                    time.sleep(.1)
                assert install_result and command_result, 'operation timeout'
            finally:
                stop.set()
                sampler.join()
                samples.append(process_sample(daemon.pid))
            expected = 'failed' if case == 'decompression-limit' else 'succeeded'
            assert install_result['status'] == expected, install_result
            assert command_result['status'] == 'succeeded', command_result
            installed = api('catalogs')['items']
            assert len(installed) == (0 if expected == 'failed' else 1)
            if installed:
                assert installed[0]['sha512'] == hashlib.sha512(package).hexdigest()
                content = root / 'data/catalogs/generations' / install
                for member in installed_members(root / 'data', install):
                    path = content / member['path']
                    assert path.stat().st_size == member['length']
                    with path.open('rb') as file:
                        assert hashlib.file_digest(file, 'sha256').hexdigest() == member['sha256']
            scan = operation('network', network, 'diagnostics.scan', {})
            for _ in range(100):
                result = terminal(scan)
                if result:
                    assert result['status'] == 'succeeded' and result['result']['actuations'] == 1, result
                    break
                time.sleep(.1)
            else:
                raise RuntimeError('independent actuation check timed out')
            time.sleep(1)
            after = [process_sample(daemon.pid)]
            for _ in range(args.after_seconds):
                time.sleep(1)
                after.append(process_sample(daemon.pid))
            return {'case': case, 'repetition': repetition, 'devices': 200, 'networks': 1,
                'reports_per_second': 40, 'baseline': phase_summary(baseline),
                'reports_after_install': phase_summary(after),
                'upload_install_control': phase_summary(samples), 'install_result': install_result,
                'command_result': command_result, 'verified_radio_actuations': 1,
                'emulator_at_end': process_sample(emulator.pid), 'finished_at': utc()}
        finally:
            for child in reversed(children):
                child.terminate()
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary-dir', type=Path, required=True)
    parser.add_argument('--fixture-dir', type=Path, required=True)
    parser.add_argument('--build-revision', required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--repetitions', type=int, default=3)
    parser.add_argument('--warmup-seconds', type=int, default=5)
    parser.add_argument('--baseline-seconds', type=int, default=5)
    parser.add_argument('--after-seconds', type=int, default=5)
    parser.add_argument('--execution-context', choices=('unclassified', 'concurrent-development', 'uncontended'),
                        default='unclassified', help='declared host activity; not proof of isolation')
    args = parser.parse_args()
    if not 1 <= args.repetitions <= 5:
        parser.error('repetitions must be in 1..5')
    if not (1 <= args.warmup_seconds <= 60 and 1 <= args.baseline_seconds <= 3600
            and 1 <= args.after_seconds <= 3600):
        parser.error('warmup must be 1..60 seconds; baseline and follow-up 1..3600 seconds')
    result = {'schema_version': 1, 'kind': 'managed catalog installation resource diagnostic',
        'product_workload_compliant': False, 'build_revision': args.build_revision,
        'host': {'uname': list(platform.uname()), 'python': platform.python_version()},
        'binaries': {}, 'fixture_hashes': {}, 'results': [], 'started_at': utc(),
        'repetitions': args.repetitions, 'sample_interval_seconds': .01,
        'parameters': {key: str(value) if isinstance(value, Path) else value for key, value in vars(args).items()},
        'limitations': ['Daemon only; driver, list server, OS and emulator excluded',
            'Short API-observed upload/install/control windows include polling; no verifier-only CPU attribution',
            'Kernel CPU accounting has finite tick resolution; sampled RSS may miss transient peaks',
            '200 standard twelve-property devices, 40 configured reports/s; delivered-report count not independently measured',
            'Core/API only; no activation, connector costs, reference hardware or long soak',
            'Local HTTP package list; unisolated x86-64 WSL2/Docker host, not frequency-pinned']}
    if args.execution_context != 'uncontended':
        result['limitations'].append('Host development load may overlap; this run cannot establish comparative CPU/latency performance')
    for name in ('zeesm', 'zeesm-emulator'):
        path = args.binary_dir / name
        result['binaries'][name] = {'sha256': hashlib.sha256(path.read_bytes()).hexdigest(), 'bytes': path.stat().st_size}
    for path in sorted(args.fixture_dir.rglob('*')):
        if path.is_file():
            result['fixture_hashes'][str(path.relative_to(args.fixture_dir))] = hashlib.sha256(path.read_bytes()).hexdigest()
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0),
        functools.partial(Handler, directory=str(args.fixture_dir.resolve())))
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    args.output.parent.mkdir(parents=True, exist_ok=True)

    def save():
        staging = args.output.with_suffix('.tmp')
        staging.write_text(json.dumps(result, indent=2)+'\n')
        staging.replace(args.output)

    try:
        save()
        for repetition in range(1, args.repetitions+1):
            for case in ('builtins', '1000-profiles', 'decompression-limit'):
                item = run(args, server, case, repetition)
                result['results'].append(item)
                save()
                print(json.dumps({'case': case, 'repetition': repetition,
                    'peak_rss_MiB': item['upload_install_control']['rss_peak_bytes']/2**20}), flush=True)
        result['finished_at'] = utc()
    except Exception as error:
        result['failure'] = f'{type(error).__name__}: {error}'
        raise
    finally:
        save()
        server.shutdown()
        server.server_close()
        thread.join()


if __name__ == '__main__':
    main()
