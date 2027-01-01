#!/usr/bin/env python3
"""Automatic device setup after startup beside emulated reports; daemon-only RSS/CPU diagnostics.

Each device count runs two cases: `disabled` (setup off; steady window after readiness) and
`enabled` (default setup; the window spans readiness until every device has a confirmed
coordinator binding and every setup operation is terminal, then a steady window)."""
import argparse, hashlib, json, platform, secrets, subprocess, tempfile, threading, time, urllib.error, urllib.request, uuid
from pathlib import Path
from measure import port, process_sample
from measure_load import phase_summary, utc
from measure_timing import timed_case

PER_NETWORK = 250


@timed_case
def run(args, count, repetition, case):
    children = []; networks = -(-count // PER_NETWORK); binary = args.binary_dir.resolve(); retries = 0
    with tempfile.TemporaryDirectory(prefix='zeesm-setup-review-') as directory:
        root = Path(directory); token = secrets.token_hex(32); (root/'token').write_text(token); (root/'token').chmod(0o600)
        used = set()
        def distinct():
            while True:
                value = port()
                if value not in used: used.add(value); return value
        api_port = distinct(); broker_port = distinct(); ids = [str(uuid.uuid4()) for _ in range(networks)]
        config = '\n'.join(['schema_version=1', 'resource_profile="standard"', 'data_dir='+json.dumps(str(root/'data')), '[api]', 'unix_socket=""', f'listen="127.0.0.1:{api_port}"', 'token_file='+json.dumps(str(root/'token')),
                            '[backup]', 'automatic_refresh=false', '[device_setup]', f'enabled={"true" if case == "enabled" else "false"}', '[mqtt]', 'enabled=true', f'broker="127.0.0.1:{broker_port}"', ''])
        def api(path):
            nonlocal retries
            req = urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/'+path, headers={'Authorization': 'Bearer '+token})
            for attempt in range(6):
                try:
                    with urllib.request.urlopen(req, timeout=15) as response: return json.load(response)
                except urllib.error.HTTPError as error:
                    if error.code != 429 or attempt == 5: raise
                    error.close(); retries += 1; time.sleep(min(.1*2**attempt, 1))
        def pages(collection):
            items = []; cursor = None
            while True:
                page = api(f'{collection}?limit=250'+('&cursor='+cursor if cursor else '')); items += page['items']; cursor = page['next_cursor']
                if not cursor: return items
        try:
            children.append(subprocess.Popen(['mosquitto', '-p', str(broker_port)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
            for index, network in enumerate(ids):
                address = f'127.0.0.1:{distinct()}'
                devices = min(PER_NETWORK, count - index*PER_NETWORK)
                config += f'[[networks]]\nid="{network}"\nname="Resource review network"\nbackend="emulator"\ntransport="tcp:{address}"\nmode="attach"\n'
                children.append(subprocess.Popen([str(binary/'zeesm-emulator'), '--listen', address, '--network-id', network, '--devices', str(devices), '--reports-per-second', str(max(1, devices//5))], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
            (root/'config.toml').write_text(config)
            daemon = subprocess.Popen([str(binary/'zeesm'), 'serve', '--config', str(root/'config.toml')], stdout=subprocess.DEVNULL); children.append(daemon)
            began = time.monotonic()
            samples = [process_sample(daemon.pid)]; stop = threading.Event()
            def sample():
                while not stop.wait(.05): samples.append(process_sample(daemon.pid))
            sampler = threading.Thread(target=sample); sampler.start()
            try:
                for _ in range(1200):
                    if any(c.poll() is not None for c in children): raise RuntimeError('fixture exited before readiness')
                    try:
                        health = api('health')
                        if len(health['networks']) == networks and all(n['state'] == 'ready' for n in health['networks']): break
                    except OSError: pass
                    time.sleep(.05)
                else: raise RuntimeError('readiness deadline')
                ready_seconds = time.monotonic()-began
                setup_seconds = None; operations = []
                if case == 'enabled':
                    deadline = time.monotonic()+args.setup_deadline_seconds
                    while True:
                        time.sleep(1)
                        confirmed = sum(b['status'] == 'confirmed' and b['destination']['kind'] == 'network' for b in pages('bindings'))
                        if confirmed >= count:
                            operations = [o for o in pages('operations') if o['action'] in ('binding.set', 'reporting.configure')]
                            if len(operations) >= 2*count and all(o['status'] not in ('queued', 'running') for o in operations): break
                        if time.monotonic() > deadline: raise RuntimeError(f'setup deadline: {confirmed} confirmed bindings of {count}')
                    setup_seconds = time.monotonic()-began
            finally: stop.set(); sampler.join()
            samples.append(process_sample(daemon.pid)); startup = phase_summary(samples)
            time.sleep(args.warmup_seconds+args.settle_seconds)
            samples = [process_sample(daemon.pid)]; end = time.monotonic()+args.steady_seconds
            while time.monotonic() < end: time.sleep(.1); samples.append(process_sample(daemon.pid))
            steady = phase_summary(samples)
            outcomes = {}
            for o in operations: outcomes[o['status']] = outcomes.get(o['status'], 0)+1
            assert case == 'disabled' or outcomes == {'succeeded': 2*count}, outcomes
            assert all(n['state'] == 'ready' for n in api('health')['networks'])
            return {'devices': count, 'case': case, 'networks': networks, 'repetition': repetition, 'mqtt': True, 'resource_profile': 'standard',
                    'ready_seconds': ready_seconds, 'setup_window_seconds': setup_seconds, 'setup_operations': outcomes,
                    'startup': startup, 'steady': steady, 'warmup_seconds': args.warmup_seconds, 'steady_requested_seconds': args.steady_seconds, 'settle_seconds': args.settle_seconds,
                    'read_rate_limit_retries': retries, 'sample_interval_seconds': .05}
        finally:
            for child in reversed(children):
                child.terminate()
                try: child.wait(timeout=12)
                except subprocess.TimeoutExpired: child.kill(); child.wait()


def main():
    p = argparse.ArgumentParser(description=__doc__); p.add_argument('--binary-dir', type=Path, required=True); p.add_argument('--build-revision', required=True); p.add_argument('--output', type=Path, required=True)
    p.add_argument('--devices', type=int, nargs='+', choices=[50, 200, 1000], default=[50, 200, 1000]); p.add_argument('--repetitions', type=int, default=3); p.add_argument('--warmup-seconds', type=int, default=3); p.add_argument('--steady-seconds', type=int, default=5); p.add_argument('--setup-deadline-seconds', type=int, default=600); p.add_argument('--settle-seconds', type=int, default=0); a = p.parse_args()
    if not (1 <= a.repetitions <= 5 and 1 <= a.warmup_seconds <= 60 and 1 <= a.steady_seconds <= 300 and 0 <= a.settle_seconds <= 600): p.error('invalid bounds')
    result = {'kind': 'automatic device setup diagnostic', 'build_revision': a.build_revision, 'host': list(platform.uname()), 'started_at': utc(), 'product_workload_compliant': False,
              'limitations': ['Default switch/temperature emulator fixtures, 250 devices per emulator network, reports at one fifth of the device count per second per network; no physical devices or RF timing.',
                              'API and MQTT active; the harness polls bindings once per second and operations after all bindings are confirmed, which adds API work to the setup window.',
                              'The startup window spans process start, readiness and, for the enabled case, completion of every setup step.',
                              'Shared host; diagnostic only. Sampled peaks may miss shorter allocations.'],
              'parameters': {k: str(v) if isinstance(v, Path) else v for k, v in vars(a).items()}, 'binaries': {n: hashlib.sha256((a.binary_dir/n).read_bytes()).hexdigest() for n in ['zeesm', 'zeesm-emulator']}, 'results': []}
    a.output.parent.mkdir(parents=True, exist_ok=True)
    def save():
        temp = a.output.with_suffix('.tmp'); temp.write_text(json.dumps(result, indent=2)+'\n'); temp.replace(a.output)
    save()
    try:
        for repetition in range(1, a.repetitions+1):
            for count in a.devices:
                for case in ('disabled', 'enabled'): result['results'].append(run(a, count, repetition, case)); save()
    except Exception as error: result['failure'] = f'{type(error).__name__}: {error}'; save(); raise
    result['finished_at'] = utc(); save()


if __name__ == '__main__': main()
