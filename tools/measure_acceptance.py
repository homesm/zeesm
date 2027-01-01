#!/usr/bin/env python3
"""Validation workload of docs/performance.md for one matrix row per case.

Each case starts the standard matrix row (12 observed properties per device) and runs
sequential phases on one daemon: idle (no telemetry or commands), normal load (table
report and command rates), a burst at ten times the normal rate, and recovery at normal
rates. The API, a WebSocket stream subscriber and MQTT with a subscribing client are
active, plus the MCP stdio helper calling a read tool ("combined" connectors), unless
--connectors=none. Emulators change their report
rate through a rate file. Results include per-phase RSS/CPU, command admission latency,
WebSocket change delivery delay and startup timings. Durations are parameters: shortened
runs are smoke checks, not the documented acceptance workload.
"""
import argparse, base64, datetime, hashlib, json, os, platform, secrets, socket, statistics, struct, subprocess, tempfile, threading, time, urllib.error, urllib.request, uuid
from pathlib import Path
from measure import port, process_sample, percentile
from measure_load import WORKLOADS, phase_summary, utc
from measure_timing import timed_case


class Stream(threading.Thread):
    """Minimal RFC 6455 client subscribed to the change stream; records delivery delay."""
    def __init__(self, api_port, token):
        super().__init__(daemon=True)
        self.sock = socket.create_connection(('127.0.0.1', api_port), timeout=10)
        key = base64.b64encode(os.urandom(16)).decode()
        self.sock.sendall((f'GET /api/v1/ws HTTP/1.1\r\nHost: 127.0.0.1:{api_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n'
                           f'Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: zeesm.v1\r\n'
                           f'Authorization: Bearer {token}\r\n\r\n').encode())
        head = b''
        while b'\r\n\r\n' not in head:
            chunk = self.sock.recv(1)
            if not chunk:
                raise RuntimeError('WebSocket handshake closed')
            head += chunk
        if b' 101 ' not in head.split(b'\r\n')[0]:
            raise RuntimeError('WebSocket handshake refused: ' + head.split(b'\r\n')[0].decode())
        self.sock.settimeout(None)
        self.delays, self.changes, self.gaps, self.stop, self.closed = [], 0, 0, False, None
        self.send({'jsonrpc': '2.0', 'id': '1', 'method': 'stream.subscribe', 'params': {'after': {'epoch': str(uuid.uuid4()), 'seq': '0'}}})

    def send(self, value):
        data, mask = json.dumps(value).encode(), os.urandom(4)
        header = bytes([0x81]) + (bytes([0x80 | len(data)]) if len(data) < 126 else bytes([0x80 | 126]) + struct.pack('>H', len(data)))
        self.sock.sendall(header + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    def read(self, n):
        out = b''
        while len(out) < n:
            chunk = self.sock.recv(n - len(out))
            if not chunk:
                raise EOFError
            out += chunk
        return out

    def run(self):
        message = b''
        try:
            while not self.stop:
                first, second = self.read(2)
                length = second & 0x7f
                if length == 126:
                    length = struct.unpack('>H', self.read(2))[0]
                elif length == 127:
                    length = struct.unpack('>Q', self.read(8))[0]
                payload = self.read(length)
                opcode = first & 0x0f
                if opcode == 9:
                    mask = os.urandom(4)
                    self.sock.sendall(bytes([0x8a, 0x80 | len(payload)]) + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))
                    continue
                if opcode == 10:
                    continue
                if opcode == 8:
                    self.closed = 'close frame ' + payload[2:].decode(errors='replace')
                    return
                message += payload
                if not first & 0x80:
                    continue
                received, text, message = time.time(), message, b''
                value = json.loads(text)
                if value.get('method') == 'stream.change':
                    self.changes += 1
                    at = value.get('params', {}).get('change', {}).get('observed_at')
                    if at:
                        self.delays.append((received - datetime.datetime.fromisoformat(at.replace('Z', '+00:00')).timestamp()) * 1000)
                elif value.get('method') == 'stream.gap':
                    self.gaps += 1
        except (EOFError, OSError, ValueError) as error:
            self.closed = f'{type(error).__name__}: {error}'
            return


NEWLINE = chr(10)


class Mcp(threading.Thread):
    """Official-SDK stdio helper driven with a read tool call every few seconds."""
    def __init__(self, binary, api_port, token_file, interval):
        super().__init__(daemon=True)
        self.process = subprocess.Popen([str(binary), 'mcp', '--stdio', '--api', f'http://127.0.0.1:{api_port}', '--token-file', str(token_file)],
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(str(token_file) + '.mcp.log', 'w'), text=True, bufsize=1)
        self.log = str(token_file) + '.mcp.log'
        self.interval, self.calls, self.latencies, self.errors, self.stop, self.next_id, self.failure = interval, 0, [], 0, False, 1, None
        self.rpc('initialize', {'protocolVersion': '2025-11-25', 'capabilities': {}, 'clientInfo': {'name': 'zeesm-measure', 'version': '1'}})
        self.process.stdin.write(json.dumps({'jsonrpc': '2.0', 'method': 'notifications/initialized'}) + NEWLINE)

    def rpc(self, method, params):
        self.next_id += 1
        self.process.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': self.next_id, 'method': method, 'params': params}) + NEWLINE)
        while True:
            line = self.process.stdout.readline()
            if not line:
                raise EOFError('MCP helper exited')
            value = json.loads(line)
            if value.get('id') == self.next_id:
                return value

    def run(self):
        while not self.stop:
            began = time.monotonic()
            try:
                # Read the whole paged listing so its snapshot is released, like a client should.
                cursor = None
                while True:
                    called = time.monotonic()
                    value = self.rpc('tools/call', {'name': 'list_devices', 'arguments': {'cursor': cursor} if cursor else {}})
                    self.calls += 1
                    self.latencies.append((time.monotonic() - called) * 1000)
                    if 'error' in value or value.get('result', {}).get('isError'):
                        self.errors += 1
                        self.failure = json.dumps(value)[:400]
                        break
                    cursor = (value.get('result', {}).get('structuredContent') or {}).get('next_cursor')
                    if not cursor:
                        break
            except (EOFError, OSError, ValueError) as error:
                self.errors += 1
                self.failure = f'{type(error).__name__}: {error}; ' + open(self.log).read()[-500:]
                return
            time.sleep(max(0, self.interval - (time.monotonic() - began)))


class Subscriber(threading.Thread):
    """Minimal MQTT 3.1.1 client subscribed to every topic; counts publishes."""
    def __init__(self, broker_port):
        super().__init__(daemon=True)
        self.sock = socket.create_connection(('127.0.0.1', broker_port), timeout=10)
        client = b'zeesm-measure'
        variable = b'\x00\x04MQTT\x04\x02\x00\x3c'
        payload = struct.pack('>H', len(client)) + client
        self.sock.sendall(bytes([0x10, len(variable) + len(payload)]) + variable + payload)
        self.sock.recv(4)
        topic = b'#'
        body = struct.pack('>H', 1) + struct.pack('>H', len(topic)) + topic + b'\x00'
        self.sock.sendall(bytes([0x82, len(body)]) + body)
        self.sock.settimeout(None)
        self.publishes = 0

    def run(self):
        try:
            while True:
                head = self.sock.recv(1)
                if not head:
                    return
                multiplier, length = 1, 0
                while True:
                    byte = self.sock.recv(1)[0]
                    length += (byte & 0x7f) * multiplier
                    multiplier *= 128
                    if not byte & 0x80:
                        break
                remaining = length
                while remaining:
                    remaining -= len(self.sock.recv(min(remaining, 65536)))
                if head[0] >> 4 == 3:
                    self.publishes += 1
        except OSError:
            return


@timed_case
def run(args, count, repetition):
    networks, reports_per_network, command_rate = WORKLOADS[count]
    profile = 'compact' if count <= 250 else 'standard'
    children, binaries = [], args.binary_dir.resolve()
    with tempfile.TemporaryDirectory(prefix='zeesm-acceptance-') as directory:
        root = Path(directory)
        token = secrets.token_hex(32)
        (root / 'token').write_text(token)
        (root / 'token').chmod(0o600)
        used = set()
        def distinct():
            while True:
                value = port()
                if value not in used:
                    used.add(value)
                    return value
        api_port, broker_port = distinct(), distinct()
        combined = args.connectors == 'combined'
        config = '\n'.join(['schema_version=1', f'resource_profile="{profile}"', 'data_dir=' + json.dumps(str(root / 'data')),
                            '[api]', 'unix_socket=""', f'listen="127.0.0.1:{api_port}"', 'token_file=' + json.dumps(str(root / 'token'))]
                           + (['[mqtt]', 'enabled=true', f'broker="127.0.0.1:{broker_port}"'] if combined else []) + [''])
        rate_files, network_ids = [], []

        def api(route, body=None):
            req = urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/{route}', data=None if body is None else json.dumps(body).encode(),
                                         headers={'Authorization': f'Bearer {token}', 'Content-Type': 'application/json'})
            with urllib.request.urlopen(req, timeout=10) as response:
                return json.load(response)

        def rates(multiplier):
            for path in rate_files:
                path.write_text(str(reports_per_network * multiplier))

        def sample_phase(daemon, seconds, commands_per_second, switches, stream):
            samples, latencies, accepted = [process_sample(daemon.pid)], [], 0
            delays_before, changes_before = len(stream.delays) if stream else 0, stream.changes if stream else 0
            began = time.monotonic()
            next_sample = began + 1
            while time.monotonic() - began < seconds:
                if commands_per_second:
                    network_id, component = switches[accepted % len(switches)]
                    before = time.monotonic()
                    api('operations', {'request_id': str(uuid.uuid4()), 'admit_before': (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=30)).isoformat(),
                                       'target': {'kind': 'component', 'id': component}, 'action': 'switch.set', 'arguments': {'on': bool(accepted % 2)}, 'timeout_ms': 5000})
                    latencies.append((time.monotonic() - before) * 1000)
                    accepted += 1
                    wait = began + accepted / commands_per_second - time.monotonic()
                else:
                    wait = next_sample - time.monotonic()
                if time.monotonic() >= next_sample:
                    samples.append(process_sample(daemon.pid))
                    next_sample += 1
                time.sleep(max(0, min(wait, next_sample - time.monotonic())))
            samples.append(process_sample(daemon.pid))
            summary = phase_summary(samples)
            summary['samples'] = summary['samples'][:: max(1, len(summary['samples']) // 600)]
            summary.update(commands=accepted, admission_p95_ms=percentile(latencies, .95) if latencies else None,
                           admission_p99_ms=percentile(latencies, .99) if latencies else None)
            if stream:
                delays = stream.delays[delays_before:]
                summary.update(stream_changes=stream.changes - changes_before,
                               stream_delay_p95_ms=percentile(delays, .95) if delays else None,
                               stream_delay_p99_ms=percentile(delays, .99) if delays else None)
            return summary

        try:
            if combined:
                children.append(subprocess.Popen(['mosquitto', '-p', str(broker_port)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
            for index in range(networks):
                identity, radio_port = str(uuid.uuid4()), distinct()
                network_ids.append(identity)
                rate_file = root / f'rate-{index}'
                rate_file.write_text('0')
                rate_files.append(rate_file)
                config += f'[[networks]]\nid="{identity}"\nname="Measured network {index}"\nbackend="emulator"\ntransport="tcp:127.0.0.1:{radio_port}"\nmode="attach"\n'
                children.append(subprocess.Popen([str(binaries / 'zeesm-emulator'), '--listen', f'127.0.0.1:{radio_port}', '--network-id', identity,
                                                  '--devices', str(count // networks), '--workload', 'twelve-properties', '--rate-file', str(rate_file)], stdout=subprocess.DEVNULL))
            (root / 'config.toml').write_text(config)
            started = time.monotonic()
            daemon = subprocess.Popen([str(binaries / 'zeesm'), 'serve', '--config', str(root / 'config.toml')], stdout=subprocess.DEVNULL)
            children.append(daemon)
            api_ready = None
            for _ in range(1200):
                if any(child.poll() is not None for child in children):
                    raise RuntimeError('fixture or daemon exited before readiness')
                try:
                    health = api('health')
                    api_ready = api_ready or time.monotonic() - started
                    if len(health['networks']) == networks and all(n['state'] == 'ready' for n in health['networks']):
                        break
                except (OSError, urllib.error.URLError):
                    pass
                time.sleep(.05)
            else:
                raise RuntimeError('readiness deadline')
            inventory_ready = time.monotonic() - started
            resources, cursor = [], None
            while True:
                page = api('resources?limit=250' + (f'&cursor={cursor}' if cursor else ''))
                resources += page['items']
                cursor = page['next_cursor']
                if not cursor:
                    break
                time.sleep(.06)
            assert len(resources) == count
            switches = [(r['network_id'], c['id']) for r in resources for c in r['components'] if any(cap['id'] == 'zeesm.switch' for cap in c['capabilities'])]
            # Default automatic setup binds and configures every device once; measure after it.
            setup_began = time.monotonic()
            while True:
                bound, cursor = 0, None
                while True:
                    page = api('bindings?limit=250' + (f'&cursor={cursor}' if cursor else ''))
                    bound += sum(b['status'] == 'confirmed' and b['destination']['kind'] == 'network' for b in page['items'])
                    cursor = page['next_cursor']
                    if not cursor:
                        break
                if bound >= count:
                    break
                if time.monotonic() - setup_began > 900:
                    raise RuntimeError(f'automatic setup incomplete: {bound} of {count} coordinator bindings')
                time.sleep(2)
            setup_seconds = time.monotonic() - setup_began
            stream = subscriber = mcp = None
            if combined:
                stream = Stream(api_port, token)
                stream.start()
                subscriber = Subscriber(broker_port)
                subscriber.start()
                mcp = Mcp(binaries / 'zeesm', api_port, root / 'token', args.mcp_interval_seconds)
                children.insert(0, mcp.process)
                mcp.start()
            time.sleep(args.warmup_seconds)
            result = {'repetition': repetition, 'devices': count, 'networks': networks, 'properties_per_device': 12, 'resource_profile': profile,
                      'connectors': args.connectors, 'normal_reports_per_second': networks * reports_per_network, 'normal_commands_per_second': command_rate,
                      'api_ready_seconds': api_ready, 'inventory_ready_seconds': inventory_ready, 'setup_wait_seconds': setup_seconds, 'started_at': utc(), 'phases': {}}
            rates(0)
            time.sleep(1.5)
            result['phases']['idle'] = sample_phase(daemon, args.idle_seconds, 0, switches, stream)
            rates(1)
            result['phases']['normal'] = sample_phase(daemon, args.normal_seconds, command_rate, switches, stream)
            rates(10)
            result['phases']['burst'] = sample_phase(daemon, args.burst_seconds, command_rate * 10, switches, stream)
            rates(1)
            result['phases']['recovery'] = sample_phase(daemon, args.recovery_seconds, command_rate, switches, stream)
            rates(0)
            health = api('health')
            assert all(n['state'] == 'ready' for n in health['networks']), health
            if stream:
                result['stream'] = {'changes': stream.changes, 'gaps': stream.gaps, 'closed': stream.closed}
            if subscriber:
                result['mqtt_publishes_received'] = subscriber.publishes
            if mcp:
                mcp.stop = True
                result['mcp'] = {'tool_calls': mcp.calls, 'errors': mcp.errors, 'interval_seconds': args.mcp_interval_seconds,
                                 'p95_ms': percentile(mcp.latencies, .95) if mcp.latencies else None,
                                 'p99_ms': percentile(mcp.latencies, .99) if mcp.latencies else None, 'failure': mcp.failure}
            result['finished_at'] = utc()
            print(json.dumps({'devices': count, 'repetition': repetition, 'connectors': args.connectors,
                              **{phase: {'rss_mib': round(v['rss_median_bytes'] / 2**20, 2), 'cpu': round(v['cpu_percent_one_core'], 2)} for phase, v in result['phases'].items()}}), flush=True)
            return result
        finally:
            for child in reversed(children):
                child.terminate()
                try:
                    child.wait(timeout=12)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--binary-dir', type=Path, required=True)
    p.add_argument('--build-revision', required=True)
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--devices', type=int, nargs='+', choices=[50, 200, 1000], default=[50, 200, 1000])
    p.add_argument('--repetitions', type=int, default=5)
    p.add_argument('--connectors', choices=['none', 'combined'], default='combined')
    p.add_argument('--warmup-seconds', type=int, default=30)
    p.add_argument('--idle-seconds', type=int, default=900)
    p.add_argument('--normal-seconds', type=int, default=3600)
    p.add_argument('--burst-seconds', type=int, default=10)
    p.add_argument('--recovery-seconds', type=int, default=60)
    p.add_argument('--mcp-interval-seconds', type=float, default=5)
    p.add_argument('--execution-context', choices=('concurrent-development', 'uncontended'), required=True)
    a = p.parse_args()
    if not (1 <= a.repetitions <= 5):
        p.error('repetitions must be 1-5')
    documented = (a.idle_seconds, a.normal_seconds, a.burst_seconds) == (900, 3600, 10) and a.repetitions == 5
    result = {'kind': 'validation workload', 'build_revision': a.build_revision, 'host': list(platform.uname()), 'started_at': utc(),
              'documented_durations': documented, 'acceptance_eligible': documented and a.execution_context == 'uncontended',
              'limitations': ['Emulated devices on loopback; no RF or physical radios.', 'MCP is exercised through the stdio helper and HTTP API with one read tool call per interval; MCP Streamable HTTP with OAuth is not.',
                              'WebSocket delay is client receipt minus the daemon change timestamp and includes transport.',
                              '72-hour soak is a separate run of this harness with a long normal phase.'],
              'parameters': {k: str(v) if isinstance(v, Path) else v for k, v in vars(a).items()},
              'binaries': {n: hashlib.sha256((a.binary_dir / n).read_bytes()).hexdigest() for n in ['zeesm', 'zeesm-emulator']}, 'results': []}
    a.output.parent.mkdir(parents=True, exist_ok=True)
    def save():
        temp = a.output.with_suffix('.tmp')
        temp.write_text(json.dumps(result, indent=1) + '\n')
        temp.replace(a.output)
    save()
    try:
        for repetition in range(1, a.repetitions + 1):
            for count in a.devices:
                result['results'].append(run(a, count, repetition))
                save()
    except Exception as error:
        result['failure'] = f'{type(error).__name__}: {error}'
        save()
        raise
    result['finished_at'] = utc()
    save()


if __name__ == '__main__':
    main()
