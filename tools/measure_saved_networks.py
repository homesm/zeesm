"""Resident memory and CPU of one running network beside stopped networks, while they are
still loaded and after the daemon saves them to disk, plus Compact against Standard with the
same running network, and 100 or 1,000 saved networks. Optimized build (release profile,
CARGO_PROFILE_RELEASE_CODEGEN_UNITS=4); release builds save a stopped network after the
production delay of 300 idle seconds.

The running network has 50 twelve-property devices reporting 10 times a second; each stopped
network has 10 devices that were interviewed once. A preparation daemon interviews them and
stops the extra networks; the measured daemon then starts fresh from that data directory.
Saved-network counts beyond the real one are copies of one daemon-saved network row with
fresh identifiers and no radio, inserted into a copy of a template data directory. Each case
reports its elapsed time from a monotonic clock, from its directory creation to teardown.

  python3 tools/measure_saved_networks.py --bin target/release --reps 3 > result.json
"""
import argparse, json, os, re, secrets, shutil, socket, sqlite3, subprocess, sys, tempfile, time, urllib.error, urllib.request, uuid
from pathlib import Path

RUNNING = 'fdc49662-98a4-47ed-a3ed-8dbd045c3e2d'
UUID = re.compile(r'[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}')
TICK = os.sysconf('SC_CLK_TCK')
SAVE_DELAY = 300


def free_port():
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]


def proc(pid):
    stat = Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()
    status = {l.split(':')[0]: int(l.split()[1]) for l in Path(f'/proc/{pid}/status').read_text().splitlines()
              if l.startswith(('VmRSS', 'VmHWM'))}
    return (int(stat[11]) + int(stat[12])) / TICK, status['VmRSS'], status['VmHWM']


class Gateway:
    """One data directory with its configuration file, emulators and daemon."""

    def __init__(self, binaries, root, profile, stopped):
        self.binaries, self.root, self.profile = binaries, root, profile
        self.port, self.token = free_port(), secrets.token_hex(32)
        (root / 'token').write_text(self.token)
        (root / 'token').chmod(0o600)
        self.networks = [{'id': RUNNING, 'name': 'Running', 'radio': free_port(), 'autostart': True, 'devices': 50}]
        self.networks += [{'id': str(uuid.uuid4()), 'name': f'Stopped {i}', 'radio': free_port(), 'autostart': False,
                           'devices': 10} for i in range(stopped)]
        self.emulators = []
        for n in self.networks:
            running = n['id'] == RUNNING
            self.emulators.append(subprocess.Popen(
                [f'{binaries}/zeesm-emulator', '--listen', f'127.0.0.1:{n["radio"]}', '--network-id', n['id'],
                 '--devices', str(n['devices']), '--reports-per-second', '10' if running else '0',
                 '--workload', 'twelve-properties' if running else 'basic'],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        self.write_config()
        self.process = None

    def write_config(self):
        root = self.root
        text = (f'schema_version=1\nresource_profile="{self.profile}"\ndata_dir={json.dumps(str(root / "data"))}\n'
                f'[backup]\nautomatic_refresh=false\n[device_setup]\nenabled=false\n'
                f'[api]\nunix_socket=""\nlisten="127.0.0.1:{self.port}"\ntoken_file={json.dumps(str(root / "token"))}\n')
        for n in self.networks:
            text += (f'[[networks]]\nid="{n["id"]}"\nname="{n["name"]}"\nbackend="emulator"\n'
                     f'transport="tcp:127.0.0.1:{n["radio"]}"\nmode="attach"\nautostart={str(n["autostart"]).lower()}\n')
        (root / 'config.toml').write_text(text)

    def start(self):
        self.process = subprocess.Popen([f'{self.binaries}/zeesm', 'serve', '--config', str(self.root / 'config.toml')],
                                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                        env={**os.environ, 'RUST_LOG': 'error'})
        self.wait(lambda: self.api('health') is not None, 60, 'API')

    def stop(self):
        self.process.terminate()
        try:
            self.process.wait(20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()

    def close(self):
        if self.process and self.process.poll() is None:
            self.stop()
        for e in self.emulators:
            e.terminate()
            e.wait()

    def api(self, path, body=None):
        request = urllib.request.Request(f'http://127.0.0.1:{self.port}/api/v1/{path}',
                                         data=None if body is None else json.dumps(body).encode(),
                                         headers={'Authorization': f'Bearer {self.token}', 'content-type': 'application/json'})
        try:
            with urllib.request.urlopen(request, timeout=10) as r:
                return json.load(r)
        except (urllib.error.URLError, ConnectionError, TimeoutError):
            return None

    def wait(self, check, seconds, what):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            try:
                if check():
                    return
            except (KeyError, TypeError):
                pass
            time.sleep(0.5)
        raise RuntimeError(f'{what} not reached')

    def network(self, network):
        return self.api(f'networks/{network}')

    def devices(self, network):
        items, cursor = [], None
        while True:
            page = self.api('resources?limit=250' + (f'&cursor={cursor}' if cursor else ''))
            items += page['items']
            cursor = page.get('next_cursor')
            if not cursor:
                return sum(1 for r in items if r['network_id'] == network)

    def lifecycle(self, network, action):
        revision = self.network(network)['revision']
        receipt = self.api('operations', {
            'request_id': str(uuid.uuid4()),
            'admit_before': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(time.time() + 30)),
            'target': {'kind': 'network', 'id': network}, 'action': action, 'arguments': {},
            'timeout_ms': 30000, 'expected_revision': revision})
        self.wait(lambda: self.api(f'operations/{receipt["operation_id"]}')['status'] == 'succeeded', 60, action)

    def prepare(self):
        """Interview every network's devices once; leave only the first one running."""
        self.start()
        self.wait(lambda: self.network(RUNNING)['state'] == 'ready' and self.devices(RUNNING) == 50, 120, 'running network')
        if len(self.networks) > 1 and self.profile == 'compact':
            # Compact runs one network at a time; the first starts again with the measured daemon.
            self.lifecycle(RUNNING, 'network.stop')
        for n in self.networks[1:]:
            self.lifecycle(n['id'], 'network.start')
            self.wait(lambda: self.devices(n['id']) == 10, 60, 'stopped network devices')
            self.lifecycle(n['id'], 'network.stop')


def clone(database, template, count):
    """Insert `count` copies of saved network `template` with fresh identifiers and no radio."""
    con = sqlite3.connect(database)
    record, definition, devices, resources, part = con.execute(
        'SELECT record,definition,devices,resources,part FROM saved_networks WHERE id=?', (template,)).fetchone()
    for index in range(count):
        mapping = {}
        fresh = lambda m: mapping.setdefault(m.group(0), str(uuid.uuid4()))
        r, d, res, p = (json.loads(UUID.sub(fresh, text)) for text in (record, definition, resources, part))
        network = mapping[template]
        r['name'] = d['network']['name'] = f'Saved copy {index}'
        r['coordinator_id'] = r['coordinator_name'] = None
        d['network'].update(coordinator_id=None, backend='', transport='', serial=None, tls=None, xbee=None)
        p['networks'][network] = r
        con.execute('INSERT INTO saved_networks(id,record,definition,devices,resources,part) VALUES(?,?,?,?,?,?)',
                    (network, json.dumps(r), json.dumps(d), devices, json.dumps(res), json.dumps(p)))
    con.commit()
    con.close()


def sample(gateway, warmup, seconds):
    time.sleep(warmup)
    pid = gateway.process.pid
    cpu0, _, _ = proc(pid)
    t0 = time.monotonic()
    rss = []
    while time.monotonic() - t0 < seconds:
        rss.append(proc(pid)[1])
        time.sleep(1)
    cpu1, _, hwm = proc(pid)
    wall = time.monotonic() - t0
    rss.sort()
    return {'warmup_seconds': warmup, 'sampling_seconds': round(wall, 1), 'samples': len(rss),
            'rss_median_kib': rss[len(rss) // 2], 'rss_max_kib': rss[-1], 'hwm_kib': hwm,
            'cpu_percent': round(100 * (cpu1 - cpu0) / wall, 3)}


def ready(gateway):
    gateway.wait(lambda: gateway.network(RUNNING)['state'] == 'ready' and gateway.devices(RUNNING) == 50, 120, 'measured network')


def loaded_case(args, profile, stopped, rep):
    """Stopped networks loaded at first, then saved by the running daemon after 300 idle s."""
    started = time.monotonic()
    root = Path(tempfile.mkdtemp())
    gateway = Gateway(args.bin, root, profile, stopped)
    try:
        gateway.prepare()
        gateway.stop()
        setup = time.monotonic() - started
        gateway.start()
        booted = time.monotonic()
        ready(gateway)
        health = gateway.api('health')
        result = {'case': 'loaded_then_saved' if stopped else 'running_only', 'profile': profile,
                  'stopped_networks': stopped, 'repetition': rep, 'setup_seconds': round(setup, 1),
                  'loaded_networks': len(health['networks']), 'saved_networks': health['saved_networks'],
                  'loaded': sample(gateway, args.warmup, args.seconds)}
        if stopped:
            assert time.monotonic() - booted < SAVE_DELAY, 'loaded sample overlapped saving'
            gateway.wait(lambda: gateway.api('health')['saved_networks'] == stopped, SAVE_DELAY + 120, 'saved at runtime')
            result['saved_after_seconds'] = round(time.monotonic() - booted, 1)
            result['saved'] = sample(gateway, args.warmup, args.seconds)
        result['runtime'] = gateway.api('runtime')['process']
        gateway.stop()
        result['case_elapsed_seconds'] = round(time.monotonic() - started, 1)
        return result
    finally:
        gateway.close()
        shutil.rmtree(root, ignore_errors=True)


def template(args):
    """A data directory whose one stopped network the daemon has saved (300 idle seconds)."""
    started = time.monotonic()
    root = Path(tempfile.mkdtemp())
    gateway = Gateway(args.bin, root, 'compact', 1)
    try:
        gateway.prepare()
        saved = gateway.networks[1]['id']
        gateway.wait(lambda: gateway.network(saved).get('saved') is True, SAVE_DELAY + 120, 'template saved')
        gateway.stop()
        return root, gateway.networks, saved, round(time.monotonic() - started, 1)
    finally:
        gateway.close()


def saved_case(args, source, networks, saved, profile, copies, rep):
    """The running network beside `copies` saved networks, measured after a fresh start."""
    started = time.monotonic()
    root = Path(tempfile.mkdtemp())
    try:
        shutil.copytree(source / 'data', root / 'data')
        clone(root / 'data' / 'zeesm.sqlite', saved, copies - 1)
        database = sum(f.stat().st_size for f in (root / 'data').glob('zeesm.sqlite*'))
        gateway = Gateway(args.bin, root, profile, 0)
        gateway.networks[0]['id'] = RUNNING
        gateway.write_config()
        try:
            gateway.start()
            ready(gateway)
            health = gateway.api('health')
            result = {'case': 'saved_copies', 'profile': profile, 'saved_networks': health['saved_networks'],
                      'loaded_networks': len(health['networks']), 'repetition': rep, 'database_bytes': database,
                      'idle': sample(gateway, args.warmup, args.seconds)}
            # One full list of every network, as the Networks page reads it, then a short sample.
            listed, cursor, t0 = 0, None, time.monotonic()
            while True:
                page = gateway.api('networks?limit=250' + (f'&cursor={cursor}' if cursor else ''))
                listed += len(page['items'])
                cursor = page.get('next_cursor')
                if not cursor:
                    break
            result['list'] = {'networks': listed, 'seconds': round(time.monotonic() - t0, 2),
                              **sample(gateway, 2, 10)}
            result['runtime'] = gateway.api('runtime')['process']
            gateway.stop()
        finally:
            gateway.close()
        result['case_elapsed_seconds'] = round(time.monotonic() - started, 1)
        return result
    finally:
        shutil.rmtree(root, ignore_errors=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--bin', required=True)
    parser.add_argument('--reps', type=int, default=3)
    parser.add_argument('--warmup', type=int, default=15)
    parser.add_argument('--seconds', type=int, default=45)
    args = parser.parse_args()
    started = time.monotonic()
    results = []

    def record(result):
        results.append(result)
        print(json.dumps(result), flush=True, file=sys.stderr)

    for profile, stopped in [('compact', 0), ('standard', 0), ('compact', 1), ('standard', 3)]:
        for rep in range(1, args.reps + 1):
            record(loaded_case(args, profile, stopped, rep))
    source, networks, saved, template_seconds = template(args)
    try:
        for profile, copies in [('compact', 100), ('compact', 1000), ('standard', 1000)]:
            for rep in range(1, args.reps + 1):
                record(saved_case(args, source, networks, saved, profile, copies, rep))
    finally:
        shutil.rmtree(source, ignore_errors=True)
    print(json.dumps({'binary_bytes': os.path.getsize(f'{args.bin}/zeesm'), 'repetitions': args.reps,
                      'warmup_seconds': args.warmup, 'sampling_seconds': args.seconds,
                      'template_seconds': template_seconds,
                      'total_elapsed_seconds': round(time.monotonic() - started, 1), 'cases': results}, indent=1))


if __name__ == '__main__':
    main()
