#!/usr/bin/env python3
"""Linux resource diagnostics for the catalog command with public synthetic inputs.

Generate inputs with the ignored package_list_export_resource_fixtures test and
ZEESM_CATALOG_FIXTURE_DIR pointing to a new directory.
Build tools/measure_child.c as work/measure-child before running. Its small native
parent avoids inheriting Python's RSS high-water mark across fork/exec. Kernel
rusage measures the CLI child, excluding the parent and HTTP fixture server.
"""
import argparse
import contextlib
import functools
import hashlib
import http.server
import json
import platform
import sqlite3
import subprocess
import tempfile
import threading
from pathlib import Path


class Handler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


def installed_members(data, generation):
    """The files of an installed catalog, as the gateway recorded them."""
    with contextlib.closing(sqlite3.connect(data / 'zeesm.sqlite')) as database:
        body, = database.execute('SELECT body FROM catalog_installations WHERE id=?', [generation]).fetchone()
    return json.loads(body)['manifest']['files']


from measure_timing import timed_case


@timed_case
def run_case(args, binary, runner, fixtures, server, case, repetition):
    with tempfile.TemporaryDirectory(prefix='zeesm-catalog-probe-') as state:
        destination = Path(state) / 'generation'
        arguments = [str(binary), 'catalog-verify', '--list-url', f'http://127.0.0.1:{server.server_port}/{case}/packages.json',
            '--target', 'profiles/fixture.tar.zst', '--package', str(fixtures / case / 'catalog.tar.zst'),
            '--output', str(destination)]
        statistics_path = Path(state) / 'rusage.json'
        output = subprocess.run([str(runner), str(statistics_path), *arguments], capture_output=True, timeout=60)
        measurement = json.loads(statistics_path.read_text())
        measurement.update({'returncode': output.returncode,
            'result': json.loads(output.stdout) if output.returncode == 0 else None,
            'error': output.stderr.decode(errors='replace')[:4096] if output.returncode else None})
        measurement.update({'case': case, 'repetition': repetition})
        expected = case != 'decompression-limit'
        assert (measurement['returncode'] == 0) == expected, measurement
        if expected:
            unpacked = measurement['result']
            assert unpacked['target'] == 'profiles/fixture.tar.zst', measurement
            for member in unpacked['manifest']['files']:
                path = destination / member['path']
                digest = hashlib.sha256()
                with path.open('rb') as source:
                    while chunk := source.read(64 * 1024):
                        digest.update(chunk)
                assert path.stat().st_size == member['length'] and digest.hexdigest() == member['sha256']
        else:
            assert 'decompressed archive exceeds quota' in measurement['error'], measurement
            assert not destination.exists(), measurement
        print(json.dumps({'case': case, 'repetition': repetition,
            'peak_rss_mib': measurement['peak_rss_bytes'] / 2**20,
            'cpu_ms': measurement['cpu_seconds'] * 1000,
            'wall_ms': measurement['wall_seconds'] * 1000}), flush=True)
    return measurement


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--runner', type=Path, default=Path('work/measure-child'))
    parser.add_argument('--build-revision', required=True)
    parser.add_argument('--fixture-dir', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--repetitions', type=int, default=3)
    args = parser.parse_args()
    if not 1 <= args.repetitions <= 10:
        parser.error('repetitions must be within 1..10')
    cases = ('builtins', '1000-profiles', 'decompression-limit')
    fixtures = args.fixture_dir.resolve()
    for case in cases:
        assert (fixtures / case / 'catalog.tar.zst').is_file(), case
    binary = args.binary.resolve()
    runner = args.runner.resolve()
    assert runner.is_file(), 'build tools/measure_child.c before measuring'
    result = {'schema_version': 1, 'kind': 'catalog CLI synthetic resource diagnostic',
        'product_workload_compliant': False, 'build_revision': args.build_revision,
        'binary_sha256': hashlib.sha256(binary.read_bytes()).hexdigest(),
        'binary_bytes': binary.stat().st_size,
        'runner_sha256': hashlib.sha256(runner.read_bytes()).hexdigest(),
        'host': {'uname': list(platform.uname()), 'python': platform.python_version()},
        'repetitions': args.repetitions,
        'limitations': ['Short standalone CLI runs, not concurrent daemon activation',
            'Local HTTP package list, not remote HTTPS transport',
            'No allocation or execution-stack profile; context switches are not wakeups',
            'Reference Pi/kernel/storage not exercised; host not isolated or frequency-pinned',
            'CLI rusage excludes the Python launcher and HTTP fixture server'],
        'inputs': {}, 'results': []}
    for path in sorted(fixtures.rglob('*')):
        if path.is_file():
            result['inputs'][str(path.relative_to(fixtures))] = {
                'sha256': hashlib.sha256(path.read_bytes()).hexdigest(), 'bytes': path.stat().st_size}
    server = http.server.ThreadingHTTPServer(('127.0.0.1', 0),
        functools.partial(Handler, directory=str(fixtures)))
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
            for case in cases:
                measurement = run_case(args, binary, runner, fixtures, server, case, repetition)
                result['results'].append(measurement)
                save()
        result['completed'] = True
        save()
    except Exception as error:
        result['failure'] = f'{type(error).__name__}: {error}'
        save()
        raise
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


if __name__ == '__main__':
    main()
