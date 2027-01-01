#!/usr/bin/env python3
"""Bounded standard button-event resource diagnostic, not product acceptance.

Uses the release daemon and independent TCP emulator, a native API subscriber,
and optionally Mosquitto. Standard-library client framing is only a test client:
loopback, unfragmented bounded JSON messages and ping/pong, with explicit failure
for unsupported frames. No production protocol implementation depends on it.
"""
import argparse
import base64
import datetime
import hashlib
import json
import os
import secrets
import socket
import struct
import subprocess
import tempfile
import time
import urllib.request
import uuid
from pathlib import Path
from measure import port, process_sample
from measure_load import WORKLOADS, phase_summary, utc


def helper_sample(pid):
    try:
        return process_sample(pid)
    except PermissionError:
        # Mosquitto drops its UID; Docker can deny /proc/PID/io even to
        # container root. Preserve the readable process evidence explicitly.
        root = Path(f'/proc/{pid}')
        fields = (root / 'stat').read_text().split()
        status = dict(line.split(':',1) for line in (root / 'status').read_text().splitlines())
        return {'pid':pid,'cpu_seconds':(int(fields[13])+int(fields[14]))/os.sysconf('SC_CLK_TCK'),
                'rss_bytes':int(status['VmRSS'].split()[0])*1024,'io_counters':'permission_denied'}


class Stream:
    def __init__(self, address, token):
        self.socket = socket.create_connection(address, timeout=10)
        self.input = self.socket.makefile('rb')
        key = base64.b64encode(secrets.token_bytes(16)).decode()
        request = (f'GET /api/v1/ws HTTP/1.1\r\nHost: {address[0]}:{address[1]}\r\n'
                   f'Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n'
                   f'Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Protocol: zeesm.v1\r\n'
                   f'Authorization: Bearer {token}\r\n\r\n')
        self.socket.sendall(request.encode())
        headers, size = [], 0
        while True:
            line = self.input.readline(16385)
            size += len(line)
            if size > 16384 or not line:
                raise RuntimeError('invalid websocket upgrade')
            if line == b'\r\n':
                break
            headers.append(line.decode().strip())
        assert headers[0].split()[1] == '101', headers[0]
        fields = {key.lower():value.strip() for key,value in (line.split(':',1) for line in headers[1:])}
        accept = base64.b64encode(hashlib.sha1((key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest()).decode()
        assert fields['sec-websocket-accept'] == accept

    def send(self, value, opcode=1):
        payload = json.dumps(value).encode() if opcode == 1 else value
        assert len(payload) <= 65535
        mask = secrets.token_bytes(4)
        header = bytes([0x80 | opcode])
        header += bytes([0x80 | len(payload)]) if len(payload) < 126 else bytes([0xfe]) + struct.pack('!H', len(payload))
        self.socket.sendall(header + mask + bytes(byte ^ mask[i % 4] for i, byte in enumerate(payload)))

    def read(self, count):
        value = self.input.read(count)
        if len(value) != count:
            raise RuntimeError('event stream closed')
        return value

    def next(self):
        while True:
            control, length = self.read(2)
            assert control & 0xf0 == 0x80 and not length & 0x80, 'unsupported fixture frame'
            opcode, length = control & 15, length & 127
            if length == 126:
                length = struct.unpack('!H', self.read(2))[0]
            elif length == 127:
                length = struct.unpack('!Q', self.read(8))[0]
            assert length <= 256 * 1024
            payload = self.read(length)
            if opcode == 9:
                self.send(payload, 10)
            else:
                assert opcode == 1, 'event stream ended or used unsupported framing'
                return json.loads(payload)

    def close(self):
        self.input.close()
        self.socket.close()


from measure_timing import timed_case


@timed_case
def run(args, devices, repetition, mqtt):
    networks, report_rate, command_rate = WORKLOADS[devices]
    children, stream = [], None
    with tempfile.TemporaryDirectory(prefix='zeesm-button-measure-') as directory:
        root, token = Path(directory), secrets.token_hex(32)
        (root / 'token').write_text(token)
        (root / 'token').chmod(0o600)
        api_port = port()
        config = f'schema_version=1\nresource_profile="{"compact" if devices <= 250 else "standard"}"\ndata_dir={json.dumps(str(root / "data"))}\n[api]\nunix_socket=""\nlisten="127.0.0.1:{api_port}"\ntoken_file={json.dumps(str(root / "token"))}\n'
        def api(path, body=None):
            request = urllib.request.Request(f'http://127.0.0.1:{api_port}/api/v1/{path}',
                data=None if body is None else json.dumps(body).encode(),
                headers={'Authorization': f'Bearer {token}', 'Content-Type': 'application/json'})
            with urllib.request.urlopen(request, timeout=10) as response:
                return json.load(response)
        try:
            if mqtt:
                broker = port()
                children.append(subprocess.Popen(['mosquitto', '-p', str(broker)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
                config += f'[mqtt]\nenabled=true\nbroker="127.0.0.1:{broker}"\nprotocol="3.1.1"\n'
            for index in range(networks):
                identity, radio_port = str(uuid.uuid4()), port()
                config += f'[[networks]]\nid="{identity}"\nname="Events {index}"\nbackend="emulator"\ntransport="tcp:127.0.0.1:{radio_port}"\nmode="attach"\n'
                children.append(subprocess.Popen([str(args.binary_dir / 'zeesm-emulator'), '--listen', f'127.0.0.1:{radio_port}',
                    '--network-id', identity, '--devices', str(devices // networks), '--workload', 'twelve-properties',
                    '--reports-per-second', str(report_rate), '--button-events', '10000', '--button-interval-ms', '20'], stdout=subprocess.DEVNULL))
            (root / 'config.toml').write_text(config)
            daemon = subprocess.Popen([str(args.binary_dir / 'zeesm'), 'serve', '--config', str(root / 'config.toml')], stdout=subprocess.DEVNULL)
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
                raise RuntimeError('readiness deadline')
            resources, cursor = [], None
            while True:
                page = api('resources?limit=250' + (f'&cursor={cursor}' if cursor else ''))
                resources.extend(page['items'])
                cursor = page['next_cursor']
                if not cursor:
                    break
                time.sleep(.06)
            assert len(resources) == devices
            remotes = [r['id'] for r in resources if r['model'] == 'Emulated standard remote']
            switches = [c['id'] for r in resources for c in r['components'] if any(cap['id'] == 'zeesm.switch' for cap in c['capabilities'])]
            assert len(remotes) == networks and len(switches) == devices - networks
            stream = Stream(('127.0.0.1', api_port), token)
            stream.send({'jsonrpc':'2.0', 'id':'events', 'method':'stream.subscribe', 'params':{'filter':{'resources':remotes, 'kinds':['event']}}})
            while True:
                message = stream.next()
                assert 'error' not in message, message
                if message.get('method') == 'stream.snapshot.end':
                    break
            started, count, previous = time.monotonic(), 0, None
            repetitions = 0
            commands, samples, counts = [], [], {}
            end = started + args.warmup_seconds + args.seconds
            next_sample, next_command = started + args.warmup_seconds, started + args.warmup_seconds
            while time.monotonic() < end:
                message = stream.next()
                assert message.get('method') != 'stream.gap', message
                if message.get('method') != 'stream.change':
                    continue
                change = message['params']['change']
                assert change['kind'] == 'event' and change['data']['event'] == 'action', change
                assert change['data']['resource_id'] in remotes and change['data']['endpoint'] == 1
                cursor = change['cursor']
                if previous:
                    assert previous['epoch'] == cursor['epoch'] and int(previous['seq']) < int(cursor['seq'])
                previous = cursor
                now = time.monotonic()
                if now < started + args.warmup_seconds:
                    continue
                action = change['data']['parameters']['action']
                assert action in ('on', 'brightness_move_up', 'brightness_stop', 'brightness_step_down')
                count += 1
                counts[action] = counts.get(action, 0) + 1
                if action == 'on':
                    repetitions += 1
                if now >= next_sample:
                    samples.append(process_sample(daemon.pid))
                    next_sample += 1
                if now >= next_command:
                    operation = api('operations', {'request_id':str(uuid.uuid4()), 'admit_before':(datetime.datetime.now(datetime.timezone.utc)+datetime.timedelta(seconds=30)).isoformat(),
                        'target':{'kind':'component','id':switches[len(commands) % len(switches)]}, 'action':'switch.set', 'arguments':{'on':bool(len(commands)%2)}, 'timeout_ms':5000})
                    commands.append(operation['operation_id'])
                    next_command += 1 / command_rate
            samples.append(process_sample(daemon.pid))
            assert count > networks * args.seconds * 10 and repetitions > 1
            for operation in (commands[0], commands[-1]):
                for _ in range(50):
                    outcome = api(f'operations/{operation}')
                    if outcome['status'] not in ('queued','running'):
                        assert outcome['status'] == 'succeeded', outcome
                        break
                    time.sleep(.1)
                else:
                    raise RuntimeError('actuation did not complete')
            result = {'devices':devices, 'networks':networks, 'repetition':repetition, 'mqtt':mqtt,
                'configured_raw_event_frames_per_second':50 * networks, 'event_remote_devices':networks,
                'reports_per_second':report_rate * networks, 'events_verified':count, 'actions':counts,
                'commands_admitted':len(commands), 'outcomes_checked':2, 'load':phase_summary(samples),
                'helpers_at_end':[helper_sample(child.pid) for child in children[:-1]], 'finished_at':utc()}
            print(json.dumps({key:result[key] for key in ('devices','mqtt','repetition','events_verified','commands_admitted')}),flush=True)
            return result
        finally:
            if stream:
                stream.close()
            for child in reversed(children):
                child.terminate()
                try:
                    child.wait(timeout=12)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary-dir',type=Path,required=True)
    parser.add_argument('--build-revision',required=True)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--repetitions',type=int,default=3,choices=range(1,6))
    parser.add_argument('--devices',type=int,nargs='+',default=[50,200,1000],choices=[50,200,1000])
    parser.add_argument('--mqtt-mode',default='both',choices=['off','on','both'])
    parser.add_argument('--seconds',type=int,default=15,choices=range(5,301))
    parser.add_argument('--warmup-seconds',type=int,default=3,choices=range(1,31))
    args = parser.parse_args()
    args.binary_dir = args.binary_dir.resolve()
    result = {'schema_version':1,'kind':'discrete event/API/MQTT diagnostic','build_revision':args.build_revision,
        'execution_context':'concurrent-development','comparison_eligible':False,'product_workload_compliant':False,
        'started_at':utc(),'parameters':{key:str(value) if isinstance(value,Path) else value for key,value in vars(args).items()},
        'binaries':{name:hashlib.sha256((args.binary_dir/name).read_bytes()).hexdigest() for name in ('zeesm','zeesm-emulator')},
        'limitations':['Synthetic standard devices; one remote per network plus twelve-property devices.',
            'Half the configured raw commands are intentionally rejected malformed/direction/endpoint fixtures.',
            'API events are counted and checked; MQTT broker output is covered by E2E, not individually counted here.',
            'No physical radio, manufacturer handler, UI browser or MCP consumer load.',
            'Sampled RSS/CPU on a shared development host; no comparative or acceptance claim.',
            'Only first and last command outcomes checked; this is not the complete acceptance workload.'], 'results':[]}
    args.output.parent.mkdir(parents=True,exist_ok=True)
    def save():
        args.output.write_text(json.dumps(result,indent=2)+'\n')
    try:
        for repetition in range(1,args.repetitions+1):
            for mqtt in ((False,True) if args.mqtt_mode == 'both' else (args.mqtt_mode == 'on',)):
                for devices in args.devices:
                    result['results'].append(run(args,devices,repetition,mqtt))
                    save()
    except Exception as error:
        result['failure'] = f'{type(error).__name__}: {error}'
        save()
        raise
    result['finished_at'] = utc()
    save()


if __name__ == '__main__':
    main()
