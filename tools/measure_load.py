#!/usr/bin/env python3
"""Release/debug process diagnostics with rich reports and durable control load.

This is intentionally labelled synthetic, not full product acceptance. All
measurement phases are sequential so this harness does not compete with itself.
"""
import argparse
import datetime
import hashlib
import json
import platform
import secrets
import statistics
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path
from measure import port, process_sample, percentile

# devices: (networks, reports/s per network, commands/s total).
# Keep 250 available only to reproduce the historical diagnostic workload.
WORKLOADS = {50: (1, 10, 1), 200: (1, 40, 2), 250: (1, 50, 2),
             1000: (4, 50, 10)}
DEFAULT_DEVICES = (50, 200, 1000)


def utc():
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


def phase_summary(samples):
    first, last = samples[0], samples[-1]
    seconds = last['at_monotonic'] - first['at_monotonic']
    rss = [s['rss_bytes'] for s in samples]
    return {'duration_seconds': seconds, 'cpu_percent_one_core':
            100 * (last['cpu_seconds'] - first['cpu_seconds']) / seconds,
            'rss_median_bytes': statistics.median(rss), 'rss_peak_bytes': max(rss),
            'rss_growth_bytes': rss[-1] - rss[0],
            'write_bytes': None if last['write_bytes'] is None else last['write_bytes'] - first['write_bytes'],
            'samples': samples}


from measure_timing import timed_case


@timed_case
def run(args, count, repetition):
    networks, reports_per_network, command_rate = WORKLOADS[count]
    profile = 'compact' if count <= 250 else 'standard'
    children = []
    binaries = args.binary_dir.resolve()
    with tempfile.TemporaryDirectory(prefix='zeesm-load-') as directory:
        root = Path(directory)
        token = secrets.token_hex(32)
        (root / 'token').write_text(token)
        (root / 'token').chmod(0o600)
        # Keep not-yet-bound ports distinct while children start. Closing a
        # probe socket lets the OS choose the same free port again.
        allocated_ports = set()
        def distinct_port():
            for _ in range(100):
                value = port()
                if value not in allocated_ports:
                    allocated_ports.add(value)
                    return value
            raise RuntimeError('could not select distinct fixture ports')
        api_port = distinct_port()
        config = f'schema_version=1\nresource_profile="{profile}"\ndata_dir={json.dumps(str(root / "data"))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:{api_port}"\ntoken_file={json.dumps(str(root / "token"))}\n'
        network_ids = []

        def api(route, body=None):
            req = urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/{route}',
                data=None if body is None else json.dumps(body).encode(),
                headers={'Authorization': f'Bearer {token}', 'Content-Type': 'application/json'})
            with urllib.request.urlopen(req, timeout=10) as response:
                return json.load(response)

        def command(kind, identity, action, arguments):
            return api('operations', {'request_id': str(uuid.uuid4()),
                'admit_before': (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=30)).isoformat(),
                'target': {'kind': kind, 'id': identity}, 'action': action,
                'arguments': arguments, 'timeout_ms': 5000})

        def runtime_memory():
            """The daemon's own memory figures and parts (runtime summary), read after a sampled
            window; the request time includes counting the parts when they are due again."""
            before = time.monotonic()
            summary = api('runtime')
            process = summary['process']
            return {'request_ms': (time.monotonic() - before) * 1000,
                    **{key: process.get(key) for key in ('rss_bytes', 'private_resident_bytes', 'data_bytes',
                                                          'data_peak_bytes', 'program_resident_bytes')},
                    'memory': summary.get('memory')}

        def complete(identity):
            for _ in range(100):
                value = api(f'operations/{identity}')
                if value['status'] not in ('queued', 'running'):
                    assert value['status'] == 'succeeded', value
                    return value
                time.sleep(.1)
            raise RuntimeError('command did not complete')

        try:
            for index in range(networks):
                identity, radio_port = str(uuid.uuid4()), distinct_port()
                network_ids.append(identity)
                config += f'[[networks]]\nid="{identity}"\nname="Measured network {index}"\nbackend="emulator"\ntransport="tcp:127.0.0.1:{radio_port}"\nmode="attach"\n'
                children.append(subprocess.Popen([str(binaries / 'zeesm-emulator'), '--listen', f'127.0.0.1:{radio_port}',
                    '--network-id', identity, '--devices', str(count // networks), '--workload', 'twelve-properties',
                    '--reports-per-second', str(reports_per_network)], stdout=subprocess.DEVNULL))
            (root / 'config.toml').write_text(config)
            started = time.monotonic()
            daemon = subprocess.Popen([str(binaries / 'zeesm'), 'serve', '--config', str(root / 'config.toml')],stdout=subprocess.DEVNULL)
            children.append(daemon)
            api_ready = None
            for _ in range(300):
                if any(child.poll() is not None for child in children):
                    raise RuntimeError('fixture or daemon exited before gateway readiness; inspect process log')
                try:
                    health = api('health')
                    if api_ready is None:
                        api_ready = time.monotonic() - started
                    if len(health['networks']) == networks and all(n['state'] == 'ready' for n in health['networks']):
                        break
                except (OSError, urllib.error.URLError):
                    pass
                time.sleep(.05)
            else:
                raise RuntimeError('gateway readiness deadline')
            inventory_ready = time.monotonic() - started
            resources, cursor = [], None
            while True:
                page = api('resources?limit=250' + (f'&cursor={cursor}' if cursor else ''))
                resources.extend(page['items'])
                cursor = page['next_cursor']
                if not cursor:
                    break
                time.sleep(.06)
            assert len(resources) == count
            assert all(sum(len(c['properties']) for component in r['components'] for c in component['capabilities']) == 12 for r in resources)
            switches = [(r['network_id'], c['id']) for r in resources for c in r['components'] if any(cap['id'] == 'zeesm.switch' for cap in c['capabilities'])]
            time.sleep(args.warmup_seconds)
            result = {'repetition': repetition, 'devices': count, 'networks': networks, 'properties_per_device': 12,
                'resource_profile': profile, 'reports_per_second': networks * reports_per_network, 'api_ready_seconds': api_ready,
                'inventory_ready_seconds': inventory_ready, 'started_at': utc()}
            # Reports stay active; this phase is explicitly not idle CPU.
            samples = [process_sample(daemon.pid)]
            end = time.monotonic() + args.reports_seconds
            while time.monotonic() < end:
                time.sleep(min(1, max(0,end-time.monotonic())))
                samples.append(process_sample(daemon.pid))
            result['reports_only'] = phase_summary(samples)
            result['reports_only']['runtime_memory'] = runtime_memory()
            samples = [process_sample(daemon.pid)]
            began = time.monotonic()
            rate = command_rate
            accepted, latencies, outcomes = [], [], {}
            next_sample = began + 1
            while time.monotonic() - began < args.load_seconds:
                index = len(accepted)
                network_id, component_id = switches[index % len(switches)]
                before = time.monotonic()
                value = command('component', component_id, 'switch.set', {'on': bool(index % 2)})
                latencies.append((time.monotonic()-before)*1000)
                accepted.append(value['operation_id'])
                outcomes[network_id] = outcomes.get(network_id,0) + 1
                if time.monotonic() >= next_sample:
                    samples.append(process_sample(daemon.pid))
                    next_sample += 1
                time.sleep(max(0, began + len(accepted)/rate - time.monotonic()))
            samples.append(process_sample(daemon.pid))
            result['reports_and_commands'] = {**phase_summary(samples), 'commands': len(accepted),
                'requested_commands_per_second': rate, 'achieved_commands_per_second': len(accepted)/(time.monotonic()-began),
                'admission_p95_ms':percentile(latencies,.95),'admission_p99_ms':percentile(latencies,.99),
                'admission_samples_ms':latencies, 'runtime_memory': runtime_memory()}
            # Verify sampled durable outcomes and independent radio counts outside
            # the measured interval, without polling every command at load time.
            for index in sorted(set([0,len(accepted)//2,len(accepted)-1])):
                complete(accepted[index])
                time.sleep(.06)
            diagnostics=[]
            for identity in network_ids:
                done=complete(command('network',identity,'diagnostics.scan',{})['operation_id'])
                diagnostics.append(done)
                assert done['result']['actuations'] == outcomes.get(identity,0), (done,outcomes)
                time.sleep(.1)
            result['verified_radio_actuations'] = sum(outcomes.values())
            result['diagnostics'] = diagnostics
            if getattr(args, "network_map", False):
                from measure_network_map import review as map_review
                result['network_map'] = map_review(api, daemon.pid, network_ids, args.warmup_seconds, args.load_seconds)
            if getattr(args, "coordinator_settings", False):
                from measure_coordinator_settings import review as settings_review
                result['coordinator_settings'] = settings_review(api, daemon.pid, network_ids, args.warmup_seconds, args.load_seconds)
            if getattr(args, "network_lifecycle", False):
                from measure_network_runtime import review
                result['network_runtime'] = review(api, daemon.pid, network_ids, resources, args.warmup_seconds, args.load_seconds)
            result['emulators_at_end'] = [process_sample(child.pid) for child in children[:-1]]
            result['finished_at'] = utc()
            print(json.dumps({'devices':count,'repetition':repetition,
                'rss_peak_mib':result['reports_and_commands']['rss_peak_bytes']/2**20,
                'cpu_percent':result['reports_and_commands']['cpu_percent_one_core'],
                'admission_p99_ms':result['reports_and_commands']['admission_p99_ms'],
                'commands':len(accepted)}),flush=True)
            return result
        finally:
            for child in reversed(children):
                child.terminate()
                try: child.wait(timeout=12)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary-dir',type=Path,default=Path('target/release'))
    parser.add_argument('--build-revision',required=True)
    parser.add_argument('--network-map',action='store_true',help='also sample explicit map refresh and bounded snapshot reads during reports')
    parser.add_argument('--coordinator-settings',action='store_true',help='also sample typed configuration saves while all networks continue reporting')
    parser.add_argument('--network-lifecycle',action='store_true',help='also measure independent stop, stopped retention and restart with identity verification')
    parser.add_argument('--devices', type=int, nargs='+', choices=sorted(WORKLOADS),
                        default=list(DEFAULT_DEVICES),
                        help='sequential workloads (default: 50 200 1000; 250 reproduces historical runs)')
    parser.add_argument('--repetitions',type=int,default=5)
    parser.add_argument('--warmup-seconds',type=int,default=5)
    parser.add_argument('--reports-seconds',type=int,default=60)
    parser.add_argument('--load-seconds',type=int,default=60)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--execution-context', choices=('unclassified', 'concurrent-development', 'uncontended'),
                        default='unclassified', help='declared host activity; not proof of isolation')
    args=parser.parse_args()
    if not (1<=args.repetitions<=5 and 1<=args.reports_seconds<=3600 and 1<=args.load_seconds<=259200 and 1<=args.warmup_seconds<=60):
        parser.error('invalid workload bounds')
    if len(args.devices) != len(set(args.devices)):
        parser.error('duplicate workloads; use --repetitions for repeated measurements')
    result={'schema_version':1,'kind':'synthetic rich report/control diagnostic', 'product_workload_compliant':False,
        'limitations':['All devices use standard profiles; no manufacturer handlers or discrete events',
            'Reference Pi/kernel/storage hardware not exercised','Core/API only; optional consumers disabled',
            'RSS is sampled; transient peaks may occur between samples','No comparative Z2M/ZHA baseline'],
        'host':{'uname':list(platform.uname()),'python':platform.python_version()},
        'build_revision':args.build_revision,'binaries':{},'parameters':{k:str(v) if isinstance(v,Path) else v for k,v in vars(args).items()},
        'started_at':utc(),'results':[]}
    if args.execution_context != 'uncontended':
        result['limitations'].append('Host development load may overlap; this run cannot establish comparative CPU/latency performance')
    for name in ('zeesm','zeesm-emulator'):
        binary=args.binary_dir/name
        result['binaries'][name]={'sha256':hashlib.sha256(binary.read_bytes()).hexdigest(),'bytes':binary.stat().st_size}
    args.output.parent.mkdir(parents=True,exist_ok=True)
    def save():
        staging=args.output.with_suffix('.tmp')
        staging.write_text(json.dumps(result,indent=2)+'\n')
        staging.replace(args.output)
    save()
    try:
        for repetition in range(1,args.repetitions+1):
            for count in args.devices:
                result['results'].append(run(args,count,repetition))
                save()
    except Exception as error:
        result['failure']=f'{type(error).__name__}: {error}'
        save()
        raise
    result['finished_at']=utc()
    save()


if __name__=='__main__': main()
