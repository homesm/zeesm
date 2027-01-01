#!/usr/bin/env python3
"""Synthetic live catalog activation/rollback resource diagnostic.

Uses the public fixtures of package_list_export_resource_fixtures.
Measures only the daemon, with separate API-observed operation windows and
reporting follow-ups. This is not full-workload or physical-radio acceptance.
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
import urllib.request
import uuid
from pathlib import Path

from measure import port, process_sample
from measure_catalog import Handler, installed_members
from measure_load import WORKLOADS, phase_summary, utc


from measure_timing import timed_case


@timed_case
def run(args, server, count, repetition):
    networks, report_rate, _ = WORKLOADS[count]
    binaries = args.binary_dir.resolve()
    fixture = args.fixture_dir.resolve() / 'builtins'
    children = []
    with tempfile.TemporaryDirectory(prefix='zeesm-selection-probe-') as temporary:
        root = Path(temporary)
        token = secrets.token_hex(32)
        (root / 'token').write_text(token)
        (root / 'token').chmod(0o600)
        api_port = port()
        configuration = f'''schema_version=1
resource_profile="{'compact' if count <= 250 else 'standard'}"
data_dir={json.dumps(str(root / 'data'))}
[catalog_repository]
list_url="http://127.0.0.1:{server.server_port}/builtins/packages.json"
[api]
unix_socket=""
listen="127.0.0.1:{api_port}"
token_file={json.dumps(str(root / 'token'))}
'''

        def api(route, body=None, headers=None):
            data = body if isinstance(body, bytes) else None if body is None else json.dumps(body).encode()
            request = urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/{route}', data=data,
                headers={'Authorization': f'Bearer {token}', 'Content-Type': 'application/json', **(headers or {})})
            with urllib.request.urlopen(request, timeout=10) as response:
                return json.load(response)

        def envelope(kind, identity, action, arguments, revision=None):
            body = {'request_id': str(uuid.uuid4()), 'admit_before':
                (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=30)).isoformat(),
                'target': {'kind': kind, 'id': identity}, 'action': action,
                'arguments': arguments, 'timeout_ms': 30000}
            if revision is not None:
                body['expected_revision'] = revision
            return body

        def complete(identity):
            until = time.monotonic() + 35
            while time.monotonic() < until:
                value = api(f'operations/{identity}')
                if value['status'] not in ('queued', 'running'):
                    assert value['status'] == 'succeeded', value
                    return value
                time.sleep(.2)
            raise RuntimeError('operation completion deadline')

        def submit(body):
            return api('operations', body)['operation_id']

        def reporting(seconds):
            samples = [process_sample(daemon.pid)]
            until = time.monotonic() + seconds
            while time.monotonic() < until:
                time.sleep(min(1, max(0, until - time.monotonic())))
                samples.append(process_sample(daemon.pid))
            return phase_summary(samples)

        try:
            network_ids = []
            for index in range(networks):
                network, radio_port = str(uuid.uuid4()), port()
                network_ids.append(network)
                configuration += f'''[[networks]]
id="{network}"
name="Catalog diagnostic {index}"
backend="emulator"
transport="tcp:127.0.0.1:{radio_port}"
mode="attach"
'''
                children.append(subprocess.Popen([str(binaries / 'zeesm-emulator'), '--listen',
                    f'127.0.0.1:{radio_port}', '--network-id', network, '--devices', str(count // networks),
                    '--workload', 'twelve-properties', '--reports-per-second', str(report_rate),
                    '--delay-ms', '2000'], stdout=subprocess.DEVNULL))
            (root / 'config.toml').write_text(configuration)
            daemon = subprocess.Popen([str(binaries / 'zeesm'), 'serve', '--config', str(root / 'config.toml')],
                                      stdout=subprocess.DEVNULL)
            children.append(daemon)
            for _ in range(300):
                try:
                    health = api('health')
                    if len(health['networks']) == networks and all(n['state'] == 'ready' for n in health['networks']):
                        break
                except OSError:
                    pass
                time.sleep(.05)
            else:
                raise RuntimeError('gateway readiness deadline')

            def resources():
                result, cursor = [], None
                while True:
                    page = api('resources?limit=250' + (f'&cursor={cursor}' if cursor else ''))
                    result.extend(page['items'])
                    cursor = page['next_cursor']
                    if not cursor:
                        return result
                    time.sleep(.1)

            initial = resources()
            assert len(initial) == count
            assert all(sum(len(c['properties']) for component in r['components']
                           for c in component['capabilities']) == 12 for r in initial)
            identities = {r['id']: [(c['key'], c['id']) for c in r['components']] for r in initial}
            def switch(component):
                return any(c['id'] == 'zeesm.switch' for c in component['capabilities'])
            device = next(r for r in initial if any(switch(c) for c in r['components']))
            component = next(c['id'] for c in device['components'] if switch(c))
            configuration_revision = api('configuration')['revision']
            epoch = api('info')['epoch']
            time.sleep(args.warmup_seconds)
            baseline = reporting(args.baseline_seconds)
            package = (fixture / 'catalog.tar.zst').read_bytes()
            artifact = api('artifacts', package, {'Content-Type': 'application/octet-stream',
                'X-Zeesm-Artifact-Kind': 'profile', 'X-Zeesm-Artifact-Length': str(len(package)),
                'X-Zeesm-Artifact-Sha256': hashlib.sha256(package).hexdigest()})
            installation = complete(submit(envelope('service', 'daemon', 'catalog.install',
                {'artifact_id': artifact['artifact_id'], 'target': 'profiles/fixture.tar.zst'}, configuration_revision)))
            generation = installation['result']['generation_id']
            pre_activation = reporting(args.baseline_seconds)
            phases = {}
            for action in ('catalog.activate', 'catalog.rollback'):
                selected = api('catalogs')
                body = envelope('service', 'daemon', action,
                    {'generation_id': generation} if action == 'catalog.activate' else {}, selected['revision'])
                samples, stop = [process_sample(daemon.pid)], threading.Event()
                failures = []

                def sample():
                    try:
                        while not stop.wait(.02):
                            samples.append(process_sample(daemon.pid))
                    except Exception as error:
                        failures.append(error)

                sampler = threading.Thread(target=sample)
                sampler.start()
                try:
                    command = submit(envelope('component', component, 'switch.toggle', {}))
                    operation = complete(submit(body))
                    overlap = api(f'operations/{command}')['status'] in ('queued', 'running')
                    control = complete(command)
                finally:
                    stop.set()
                    sampler.join()
                    samples.append(process_sample(daemon.pid))
                assert not failures, failures
                assert api('catalogs')['revision'] == ('1' if action == 'catalog.activate' else '2')
                assert api('info')['epoch'] == epoch
                assert api('configuration')['revision'] == configuration_revision
                assert {r['id']: [(c['key'], c['id']) for c in r['components']] for r in resources()} == identities
                phases[action] = {'operation_and_control': phase_summary(samples),
                    'command_pending_after_selection': overlap, 'operation': operation, 'command': control,
                    'reports_after_selection': reporting(args.after_seconds)}

            counts = {}
            for network in network_ids:
                scan = complete(submit(envelope('network', network, 'diagnostics.scan', {})))
                counts[network] = scan['result']['actuations']
                assert counts[network] == (2 if network == device['network_id'] else 0), counts
            catalog_directory = root / 'data/catalogs'
            for member in installed_members(root / 'data', generation):
                path = catalog_directory / 'generations' / generation / member['path']
                assert path.stat().st_size == member['length']
                with path.open('rb') as handle:
                    assert hashlib.file_digest(handle, 'sha256').hexdigest() == member['sha256']
            assert (catalog_directory / 'baseline/catalog.cbor').is_file()
            return {'repetition': repetition, 'devices': count, 'networks': networks,
                'reports_per_second': networks * report_rate, 'properties_per_device': 12,
                'baseline': baseline, 'installed_before_activation': pre_activation, 'phases': phases,
                'verified_radio_actuations': sum(counts.values()), 'finished_at': utc()}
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
    for name in ('binary-dir', 'fixture-dir', 'output'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--build-revision', required=True)
    parser.add_argument('--devices', type=int, nargs='+', choices=(50, 200, 1000), default=[50, 200, 1000])
    parser.add_argument('--repetitions', type=int, default=3)
    parser.add_argument('--warmup-seconds', type=int, default=5)
    parser.add_argument('--baseline-seconds', type=int, default=5)
    parser.add_argument('--after-seconds', type=int, default=15)
    parser.add_argument('--execution-context', choices=('unclassified', 'concurrent-development', 'uncontended'), default='unclassified')
    args = parser.parse_args()
    if not 1 <= args.repetitions <= 5 or not 1 <= args.warmup_seconds <= 60 or not all(
            1 <= v <= 3600 for v in (args.baseline_seconds, args.after_seconds)):
        parser.error('invalid repetitions or sampling durations')
    digest = lambda path: hashlib.sha256(path.read_bytes()).hexdigest()
    result = {'schema_version': 1, 'kind': 'managed catalog selection resource diagnostic',
        'product_workload_compliant': False, 'build_revision': args.build_revision,
        'host': {'uname': list(platform.uname()), 'python': platform.python_version()},
        'binaries': {name: {'sha256': digest(args.binary_dir / name), 'bytes': (args.binary_dir / name).stat().st_size}
                     for name in ('zeesm', 'zeesm-emulator')},
        'fixture_hashes': {str(p.relative_to(args.fixture_dir)): digest(p)
                          for p in sorted((args.fixture_dir / 'builtins').rglob('*')) if p.is_file()},
        'parameters': {key: str(value) if isinstance(value, Path) else value for key, value in vars(args).items()},
        'started_at': utc(), 'results': [], 'sample_interval_seconds': .02,
        'limitations': ['Daemon only; driver, HTTP fixture, emulator and OS costs excluded.',
            'Synthetic twelve-property devices; delivered report rate not independently counted.',
            'API-observed operation windows include control and polling; no allocation or CPU attribution.',
            'A builtins-equivalent generation exercises selection and rollback, not changed manufacturer rules.',
            'Two-second synthetic radio delays expose overlapping command ownership, not physical RF latency.',
            'Finite kernel CPU ticks and sampled RSS can miss short peaks.',
            'Optional consumers disabled; local HTTP package list; no reference hardware, complete workloads or soak.']}
    if args.execution_context != 'uncontended':
        result['limitations'].append('Concurrent development may overlap; unsuitable for comparative CPU/latency claims.')
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0),
        functools.partial(Handler, directory=str(args.fixture_dir.resolve())))
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    args.output.parent.mkdir(parents=True, exist_ok=True)

    def save():
        staging = args.output.with_suffix('.tmp')
        staging.write_text(json.dumps(result, indent=2) + '\n')
        staging.replace(args.output)

    try:
        save()
        for repetition in range(1, args.repetitions + 1):
            for count in args.devices:
                item = run(args, server, count, repetition)
                result['results'].append(item)
                save()
                print(json.dumps({'devices': count, 'repetition': repetition, 'verified_actuations': item['verified_radio_actuations']}), flush=True)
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
