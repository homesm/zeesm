#!/usr/bin/env python3
"""End-to-end test of zeesm with a running Home Assistant through MQTT discovery.

    python tools/ha_e2e.py            run the checks, then remove every container
    python tools/ha_e2e.py --keep     leave the containers running to look at both web UIs
    python tools/ha_e2e.py --down     remove containers a --keep run left

Three parts on one Docker network, all labelled zeesm.ephemeral=1 and removed afterwards: a gateway
container from the development image that runs Mosquitto, the coordinator emulator and the zeesm
debug build of ZEESM_TARGET (default /target), and a Home Assistant container of the pinned image
(HA_IMAGE). The script sets up Home Assistant through its onboarding API with a throwaway owner,
adds the MQTT integration through its config flow and checks, through Home Assistant's REST API:

- announcement: zeesm's devices appear with their name, manufacturer and model, and the expected
  entities (a JSON light with brightness and colour temperature, a switch, a temperature sensor and
  the bridge device) load without errors;
- bridge sensors: with health reports every minute, each network's bridge device shows its
  coordinator's channel, PAN ID, extended PAN ID and address and its device count as zeesm records
  them, and the gateway's start, memory, CPU and free disk space;
- reporting: a state change the emulated light reports reaches Home Assistant;
- commands: Home Assistant's light and switch services reach the emulated devices, and their
  confirmed state comes back;
- availability: a device that falls silent becomes unavailable and returns when heard;
- restart: after Home Assistant restarts, its birth message brings discovery and state back, and
  the retained reports the bridge sensors' values;
- removal: a device zeesm forgets leaves Home Assistant's device registry;
- logs: Home Assistant logged no MQTT or template error about zeesm's records.

The web UIs stay reachable while it runs: zeesm on http://127.0.0.1:18180 (open access) and Home
Assistant on http://127.0.0.1:18123 (trusted local networks, no password).
"""
import argparse
import datetime
import json
import os
import pathlib
import secrets
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

ROOT = pathlib.Path(__file__).resolve().parent.parent
HA_IMAGE = 'ghcr.io/home-assistant/home-assistant:2026.10.2'
DEV_IMAGE = 'zeesm-dev:local'
NETWORK_ID = 'fdc49662-98a4-47ed-a3ed-8dbd045c3e2d'
ZEESM_PORT, HA_PORT, BROKER_PORT = 18180, 18123, 18883
CLIENT = 'http://127.0.0.1:18123/'
LABEL = 'zeesm.ha-e2e'
# A --real run's gateway and its connector settings before the run, put back by --down or at its end.
RESTORE = ROOT / 'work' / 'ha-e2e-real-restore.json'
began = time.monotonic()


def say(text):
    print(f'{time.monotonic() - began:7.1f}s {text}', flush=True)


def docker(*args, check=True, stdin=None):
    result = subprocess.run(['docker', *args], capture_output=True, text=True, input=stdin)
    if check and result.returncode != 0:
        raise RuntimeError(f'docker {" ".join(args[:3])}: {result.stderr.strip() or result.stdout.strip()}')
    return result.stdout.strip()


def down():
    # A real gateway gets its own MQTT settings back before its broker goes away.
    if RESTORE.exists():
        saved = json.loads(RESTORE.read_text())
        zeesm = Zeesm.open_access(saved['base'])
        configuration = zeesm.get('/configuration')
        zeesm.op({'kind': 'service', 'id': 'daemon'}, 'configuration.connectors.set',
                 {'settings': saved['connectors']}, configuration['revision'])
        RESTORE.unlink()
        say(f'MQTT settings of {saved["base"]} restored')
    for container in docker('ps', '-aq', '--filter', f'label={LABEL}').split():
        docker('rm', '-f', container, check=False)
    for network in docker('network', 'ls', '-q', '--filter', f'label={LABEL}').split():
        docker('network', 'rm', network, check=False)


class Http:
    def __init__(self, base, token=None):
        self.base, self.token = base, token
        # A browser session instead of a token: its cookie and CSRF token.
        self.cookie, self.csrf = None, None

    def call(self, method, path, body=None, form=None, expect=(200, 201, 202)):
        headers = {}
        data = None
        if self.token:
            headers['Authorization'] = f'Bearer {self.token}'
        if self.cookie:
            headers.update({'Cookie': self.cookie, 'Origin': self.base})
            if self.csrf:
                headers['X-CSRF-Token'] = self.csrf
        if form is not None:
            data = urllib.parse.urlencode(form).encode()
            headers['Content-Type'] = 'application/x-www-form-urlencoded'
        elif body is not None:
            data = json.dumps(body).encode()
            headers['Content-Type'] = 'application/json'
        request = urllib.request.Request(self.base + path, data=data, method=method, headers=headers)
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                status, raw = response.status, response.read()
        except urllib.error.HTTPError as error:
            status, raw = error.code, error.read()
        if status not in expect:
            raise RuntimeError(f'{method} {path}: HTTP {status} {raw[:300]!r}')
        text = raw.decode()
        try:
            return json.loads(text) if text else None
        except json.JSONDecodeError:
            return text


def until(what, check, seconds, every=1.0):
    """Wait for `check()` to return a truthy value, for at most `seconds`; fail naming `what`.
    A connection error or failed request counts as not yet, as while a service starts."""
    deadline = time.monotonic() + seconds
    last = None
    while time.monotonic() < deadline:
        try:
            last = check()
        except (urllib.error.URLError, ConnectionError, RuntimeError, OSError) as error:
            last = error
        else:
            if last:
                return last
        time.sleep(every)
    raise AssertionError(f'{what} within {seconds} s; last: {str(last)[:400]}')


def write(path, text):
    """Files for the Linux containers keep LF line endings on Windows too."""
    path.write_bytes(text.encode())


def check(condition, message):
    if not condition:
        raise AssertionError(message)


class Zeesm:
    def __init__(self, token, base=f'http://127.0.0.1:{ZEESM_PORT}'):
        self.http = Http(base, token)

    @classmethod
    def open_access(cls, base):
        """A zeesm whose owner chose open access: an administrator browser session, no password."""
        zeesm = cls(None, base)
        request = urllib.request.Request(base + '/api/v1/session/open', data=b'{}', method='POST',
                                         headers={'Origin': base, 'Content-Type': 'application/json'})
        with urllib.request.urlopen(request, timeout=30) as response:
            zeesm.http.cookie = '; '.join(v.split(';', 1)[0] for v in response.headers.get_all('Set-Cookie'))
        zeesm.http.csrf = zeesm.get('/session')['csrf_token']
        return zeesm

    def get(self, path):
        return self.http.call('GET', '/api/v1' + path)

    def op(self, target, action, arguments, revision=None):
        body = {'request_id': str(uuid.uuid4()), 'action': action, 'arguments': arguments, 'timeout_ms': 20000,
                'target': target, 'admit_before': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(time.time() + 60))}
        if revision is not None:
            body['expected_revision'] = revision
        receipt = self.http.call('POST', '/api/v1/operations', body)
        done = until(f'{action} to finish', lambda: (lambda o: o if o['status'] not in ('queued', 'running') else None)(
            self.get(f'/operations/{receipt["operation_id"]}')), 30, 0.2)
        check(done['status'] == 'succeeded', f'{action} {done["status"]}: {json.dumps(done.get("error"))}')
        return done

    def devices(self):
        return [r for r in self.get('/resources?limit=100')['items'] if r.get('model') != 'Emulated coordinator']


class HomeAssistant:
    def __init__(self):
        self.http = Http(f'http://127.0.0.1:{HA_PORT}')

    def template(self, text):
        return self.http.call('POST', '/api/template', {'template': text})

    def states(self):
        return {s['entity_id']: s for s in self.http.call('GET', '/api/states')}

    def service(self, domain, service, data):
        return self.http.call('POST', f'/api/services/{domain}/{service}', data)

    def zeesm_devices(self):
        """Home Assistant's devices that hold MQTT entities: name, manufacturer, model, entity IDs."""
        # The template API answers JSON-looking output as parsed JSON.
        return self.template(
            "{% set ns = namespace(out=[]) %}"
            "{% for id in integration_entities('mqtt') | map('device_id') | reject('none') | unique %}"
            "{% set ns.out = ns.out + [{'id': id, 'name': device_attr(id, 'name'), "
            "'manufacturer': device_attr(id, 'manufacturer'), 'model': device_attr(id, 'model'), "
            "'identifiers': device_attr(id, 'identifiers') | map('last') | list, "
            "'entities': device_entities(id) | list}] %}{% endfor %}{{ ns.out | tojson }}")

    def every_entity(self, expected):
        """Home Assistant's zeesm devices once each holds the entities `expected` counts for its
        identifier: discovery records arrive one by one, so a device shows before all of them."""
        def complete():
            found = self.zeesm_devices()
            held = {i: len(d['entities']) for d in found for i in d['identifiers']}
            return found if all(held.get(i, 0) >= n for i, n in expected.items()) else None
        return until('Home Assistant to create every announced entity', complete, 90)


# Lists the retained discovery records of a prefix (argv[1]) as JSON, run with the container's
# Python beside its broker (the image has no MQTT client program). It speaks MQTT 3.1.1 directly;
# the broker sends retained messages on subscription, before its answer to the ping that follows.
RETAINED = r'''
import json, socket, sys
def packet(kind, body):
    length, size = b'', len(body)
    while True:
        byte, size = size % 128, size // 128
        length += bytes([byte | (128 if size else 0)])
        if not size:
            return bytes([kind]) + length + body
def text(value):
    data = value.encode()
    return len(data).to_bytes(2, 'big') + data
link = socket.create_connection(('127.0.0.1', 1883), 10)
def exact(n):
    data = b''
    while len(data) < n:
        chunk = link.recv(n - len(data))
        if not chunk:
            raise SystemExit('broker closed the connection')
        data += chunk
    return data
def receive():
    kind, length, shift = exact(1)[0], 0, 0
    while True:
        byte = exact(1)[0]
        length |= (byte & 127) << shift
        shift += 7
        if not byte & 128:
            return kind, exact(length)
link.sendall(packet(0x10, text('MQTT') + bytes([4, 2, 0, 30]) + text('zeesm-ha-e2e-retained')))
link.sendall(packet(0x82, bytes([0, 1]) + text(sys.argv[1] + '/#') + bytes([0])))
link.sendall(packet(0xc0, b''))
records = {}
while True:
    kind, body = receive()
    if kind >> 4 == 13:
        break
    if kind >> 4 == 3 and kind & 1:
        size = int.from_bytes(body[:2], 'big')
        records[body[2:2 + size].decode()] = body[2 + size:].decode()
print(json.dumps(records))
'''


def announced(container, prefix):
    """Entities zeesm announced, counted by device identifier: one per retained discovery record
    except device triggers, which are no entities, and entities disabled by default, which
    Home Assistant's device_entities leaves out."""
    counts = {}
    for topic, payload in json.loads(docker('exec', '-i', container, 'python3', '-', prefix, stdin=RETAINED)).items():
        record = json.loads(payload) if payload else None
        if record and topic.split('/')[1] != 'device_automation' and record.get('enabled_by_default', True):
            identifier = next(i for i in record['device']['identifiers'] if i.startswith('zeesm_'))
            counts[identifier] = counts.get(identifier, 0) + 1
    return counts


def ha_device(found, resource):
    """Home Assistant's device for a zeesm resource, by zeesm's device identifier."""
    identifier = f'zeesm_{resource["network_id"]}_{resource["id"]}'
    return next(d for d in found if identifier in d['identifiers'])


CONFIGURATION_YAML = """default_config:
homeassistant:
  name: zeesm test
  auth_providers:
    - type: trusted_networks
      trusted_networks:
        - 127.0.0.1
        - ::1
        - 172.16.0.0/12
        - 192.168.0.0/16
        - 10.0.0.0/8
      allow_bypass_login: true
    - type: homeassistant
logger:
  default: warning
"""

GATEWAY_SCRIPT = """set -e
chmod 600 /run/ha-e2e/token
mkdir -p /var/lib/zeesm-e2e
mosquitto -c /run/ha-e2e/mosquitto.conf -d
{target}/debug/zeesm-emulator --listen 127.0.0.1:19500 --network-id {network} --devices 3 \\
  --color-capabilities 25 --extra-clusters 0008 --attribute-file /run/ha-e2e/attributes.json > /run/ha-e2e/emulator.log 2>&1 &
ZEESM_TEST_AVAILABILITY_SCALE=10 {target}/debug/zeesm serve --config /run/ha-e2e/config.toml > /run/ha-e2e/zeesm.log 2>&1 &
python3 /run/ha-e2e/forward.py 18080:18081 &
wait
"""


def start_home_assistant(run, files):
    ha = docker('create', '--rm', '--label', 'zeesm.ephemeral=1', '--label', f'{LABEL}={run}',
                '--name', f'zeesm-ha-e2e-ha-{run}', '--network', f'zeesm-ha-e2e-{run}', '--network-alias', 'ha',
                '-p', f'127.0.0.1:{HA_PORT}:8123', '-e', 'TZ=UTC', HA_IMAGE)
    configuration = files / 'configuration.yaml'
    write(configuration, CONFIGURATION_YAML)
    docker('cp', str(configuration), f'{ha}:/config/configuration.yaml')
    docker('start', ha)
    return ha


def start_broker(run):
    """For a gateway outside Docker: Mosquitto alone, reachable from the host on BROKER_PORT."""
    down()
    docker('network', 'create', '--label', f'{LABEL}={run}', '--label', 'zeesm.ephemeral=1', f'zeesm-ha-e2e-{run}')
    files = pathlib.Path(tempfile.mkdtemp(prefix='zeesm-ha-e2e-'))
    write(files / 'mosquitto.conf', 'listener 1883 0.0.0.0\nallow_anonymous true\n')
    broker = docker('create', '--rm', '--label', 'zeesm.ephemeral=1', '--label', f'{LABEL}={run}',
                    '--name', f'zeesm-ha-e2e-broker-{run}', '--network', f'zeesm-ha-e2e-{run}', '--network-alias', 'gateway',
                    '-p', f'127.0.0.1:{BROKER_PORT}:1883', DEV_IMAGE, 'mosquitto', '-c', '/run/ha-e2e/mosquitto.conf')
    docker('cp', f'{files}/.', f'{broker}:/run/ha-e2e')
    docker('start', broker)
    return broker, start_home_assistant(run, files)


def start(run, target):
    down()
    docker('network', 'create', '--label', f'{LABEL}={run}', '--label', 'zeesm.ephemeral=1', f'zeesm-ha-e2e-{run}')
    files = pathlib.Path(tempfile.mkdtemp(prefix='zeesm-ha-e2e-'))
    token = secrets.token_hex(32)
    write(files / 'token', token)
    write(files / 'mosquitto.conf', 'listener 1883 0.0.0.0\nallow_anonymous true\n')
    write(files / 'attributes.json', '[]')
    write(files / 'forward.py', (ROOT / 'hardware/slzb-ultima3/tools/ram-forward.py').read_text())
    write(files / 'config.toml',
        'schema_version=1\ndata_dir="/var/lib/zeesm-e2e"\n[api]\nunix_socket=""\nlisten="127.0.0.1:18081"\n'
        'token_file="/run/ha-e2e/token"\n[ui]\nenabled=true\nassets_dir="/ui-dist"\n'
        '[mqtt]\nenabled=true\nbroker="127.0.0.1:1883"\ndiscovery=true\nhealth_interval_minutes=1\n'
        f'[[networks]]\nid="{NETWORK_ID}"\nname="Living room"\nbackend="emulator"\n'
        'transport="tcp:127.0.0.1:19500"\nmode="attach"\n')
    write(files / 'start.sh', GATEWAY_SCRIPT.format(target='/t' + target.removeprefix('/target'), network=NETWORK_ID))
    volume = '--mount=type=volume,source=zeesm-target,target=/t,readonly'
    dist = str(ROOT / 'ui' / 'dist')
    gateway = docker('create', '--rm', '--label', 'zeesm.ephemeral=1', '--label', f'{LABEL}={run}',
                     '--name', f'zeesm-ha-e2e-gateway-{run}', '--network', f'zeesm-ha-e2e-{run}', '--network-alias', 'gateway',
                     '-p', f'127.0.0.1:{ZEESM_PORT}:18080', volume, '-v', f'{dist}:/ui-dist:ro',
                     DEV_IMAGE, 'sh', '/run/ha-e2e/start.sh')
    docker('cp', f'{files}/.', f'{gateway}:/run/ha-e2e')
    docker('start', gateway)
    return gateway, start_home_assistant(run, files), token


def set_attributes(gateway, values):
    docker('exec', '-i', gateway, 'sh', '-c', 'cat > /run/ha-e2e/attributes.json.tmp && mv /run/ha-e2e/attributes.json.tmp /run/ha-e2e/attributes.json',
           stdin=json.dumps(values))


def onboard(ha):
    until('Home Assistant to answer', lambda: ha.http.call('GET', '/api/onboarding', expect=(200,)), 240, 2)
    password = secrets.token_urlsafe(24)
    code = ha.http.call('POST', '/api/onboarding/users', {
        'client_id': CLIENT, 'name': 'zeesm test', 'username': 'zeesm-test', 'password': password, 'language': 'en'})['auth_code']
    tokens = ha.http.call('POST', '/auth/token', form={'grant_type': 'authorization_code', 'code': code, 'client_id': CLIENT})
    ha.http.token = tokens['access_token']
    ha.http.call('POST', '/api/onboarding/core_config', {})
    ha.http.call('POST', '/api/onboarding/analytics', {})
    ha.http.call('POST', '/api/onboarding/integration', {'client_id': CLIENT, 'redirect_uri': CLIENT + '?auth_callback=1'})


def fill(schema, given):
    """A config-flow form's answer: the given values, each section filled the same way, and the
    form's own defaults for the rest."""
    answer = {}
    for field in schema:
        name = field['name']
        if field.get('type') == 'expandable':
            answer[name] = fill(field['schema'], given.get(name, {}))
        elif name in given:
            answer[name] = given[name]
        elif 'default' in field:
            answer[name] = field['default']
        elif field.get('type') == 'boolean' or 'boolean' in (field.get('selector') or {}):
            # A choice without a default (the broker form's certificate switches): off.
            answer[name] = False
        elif field.get('required') and 'select' in (field.get('selector') or {}):
            # A required list without a default (the broker form's CA choice): "off" where offered.
            options = [o['value'] if isinstance(o, dict) else o for o in field['selector']['select']['options']]
            answer[name] = 'off' if 'off' in options else options[0]
    return answer


def add_mqtt(ha):
    flow = ha.http.call('POST', '/api/config/config_entries/flow', {'handler': 'mqtt', 'show_advanced_options': False})
    for _ in range(5):
        if flow.get('type') == 'create_entry':
            return flow
        if flow.get('type') == 'menu':
            option = next(o for o in flow['menu_options'] if 'broker' in o or o == 'user')
            flow = ha.http.call('POST', f'/api/config/config_entries/flow/{flow["flow_id"]}', {'next_step_id': option})
            continue
        check(flow.get('type') == 'form', f'unexpected MQTT flow step: {json.dumps(flow)[:400]}')
        answer = fill(flow['data_schema'], {'broker': 'gateway', 'port': 1883})
        try:
            flow = ha.http.call('POST', f'/api/config/config_entries/flow/{flow["flow_id"]}', answer)
        except RuntimeError as error:
            raise AssertionError(f'{error}; form: {json.dumps(flow["data_schema"])[:1500]}; answer: {json.dumps(answer)}') from error
    raise AssertionError(f'the MQTT flow did not finish: {json.dumps(flow)[:400]}')


def ha_answers(ha):
    try:
        ha.http.call('GET', '/api/', expect=(200,))
        return True
    except (urllib.error.URLError, ConnectionError, RuntimeError, OSError):
        return False


def log_problems(container):
    """Home Assistant's warnings and errors about MQTT, templates or zeesm."""
    output = subprocess.run(['docker', 'logs', container], capture_output=True, text=True)
    return [line for line in (output.stdout + '\n' + output.stderr).splitlines() if ('ERROR' in line or 'WARNING' in line)
            and ('mqtt' in line.lower() or 'template' in line.lower() or 'zeesm' in line.lower())]


def parsed(kind, text):
    """`text` read as `kind`; a value that is not one fails the check."""
    try:
        return kind(text)
    except ValueError:
        raise AssertionError(f'{text!r} is not a {kind.__name__} value') from None


def bridge_sensors(ha, zeesm):
    """Every network's bridge device shows its coordinator and the gateway's health: each sensor
    has a value, and channel, PAN ID, coordinator and device count match zeesm's own records."""
    networks = {f'zeesm {n["name"]}': n for n in zeesm.get('/networks')['items']}
    resources = zeesm.get('/resources?limit=250')['items']

    def shown():
        states = ha.states()
        bridges = [d for d in ha.zeesm_devices() if d['name'] in networks]
        if len(bridges) < len(networks):
            return None
        values = {}
        for bridge in bridges:
            sensors = {states[e]['attributes'].get('friendly_name', '').removeprefix(bridge['name']).strip(): states[e]['state']
                       for e in bridge['entities'] if e.startswith('sensor.') and e in states}
            if len(sensors) < 12 or any(v in ('unknown', 'unavailable') for v in sensors.values()):
                return None
            values[bridge['name']] = sensors
        return values
    values = until('every bridge sensor to show a value', shown, 120, 2)
    for name, sensors in sorted(values.items()):
        network, identity = networks[name], networks[name]['coordinator_identity']
        expected = {'Channel': str(network['channel']), 'PAN ID': '0x%04x' % identity['pan_id'],
                    'Extended PAN ID': identity['extended_pan_id'], 'Coordinator IEEE address': identity['coordinator_ieee'],
                    'Devices': str(sum(r['network_id'] == network['id'] for r in resources))}
        for sensor, value in expected.items():
            check(sensors.get(sensor) == value, f'{name} {sensor} shows {sensors.get(sensor)}, zeesm has {value}')
        check(parsed(int, sensors['Devices online']) <= parsed(int, sensors['Devices']), f'{name} devices online: {sensors}')
        check(parsed(float, sensors['Memory used']) > 0 and parsed(float, sensors['Free disk space']) > 0, f'{name}: {sensors}')
        check(parsed(float, sensors['CPU']) >= 0, f'{name} CPU: {sensors["CPU"]}')
        parsed(datetime.datetime.fromisoformat, sensors['Started'])
        say(f'  {name}: ' + ', '.join(f'{k} {v}' for k, v in sorted(sensors.items())))


def real(args):
    """The same path with a running zeesm and its physical network: zeesm keeps running where it
    is; only its MQTT connector is pointed at the test broker for the run. Nothing is removed and
    no device setting changes; the light is switched briefly at a low warm level."""
    base = args.real.rstrip('/')
    zeesm = Zeesm.open_access(base)
    run = time.strftime('%Y%m%d%H%M%S')
    broker, ha_container = start_broker(run)
    say(f'broker on 127.0.0.1:{BROKER_PORT}, Home Assistant on http://127.0.0.1:{HA_PORT}')
    failures = 0

    def step(name, function):
        nonlocal failures
        try:
            function()
            say(f'PASS {name}')
        except AssertionError as error:
            failures += 1
            say(f'FAIL {name}: {error}')

    try:
        configuration = zeesm.get('/configuration')
        connectors = {key: configuration['configuration'][key] for key in ('mqtt', 'mcp', 'zha')}
        RESTORE.parent.mkdir(exist_ok=True)
        write(RESTORE, json.dumps({'base': base, 'connectors': connectors}))
        mqtt = dict(connectors['mqtt'], enabled=True, broker=f'127.0.0.1:{BROKER_PORT}', discovery=True, health_interval_minutes=1)
        zeesm.op({'kind': 'service', 'id': 'daemon'}, 'configuration.connectors.set',
                 {'settings': dict(connectors, mqtt=mqtt)}, configuration['revision'])
        say('zeesm publishes to the test broker')
        ha = HomeAssistant()
        onboard(ha)
        add_mqtt(ha)
        say('Home Assistant onboarded, MQTT integration added')
        devices = zeesm.devices()
        # Entities by zeesm resource: two networks may each hold a device of the same name.
        entities = {}

        def announcement():
            expected = announced(broker, mqtt.get('discovery_prefix') or 'homeassistant')
            found = ha.every_entity(expected)
            for device in devices:
                record = ha_device(found, device)
                check(record['manufacturer'] == device['manufacturer'] and record['model'] == device['model'],
                      f'{device["name"]}: Home Assistant shows {record["manufacturer"]} / {record["model"]}')
                entities[device['id']] = record['entities']
                say(f'  {device["name"]}: {", ".join(sorted(record["entities"]))}')
            # A device that left its network stays unavailable.
            every = [e for d in devices if not d.get('left_at') for e in entities[d['id']]]
            until('every zeesm entity to be available', lambda: not [
                e for e in every if ha.states().get(e, {}).get('state') in (None, 'unavailable')], 60)
        step('announcement', announcement)
        step('bridge sensors', lambda: bridge_sensors(ha, zeesm))

        def commands():
            # The bulb: a light with colour temperature (a relay with a level reads as a light too).
            lights = [(d, e) for d in devices if any(c['key'] == 'color_temperature' for c in d['components'])
                      for e in entities.get(d['id'], []) if e.startswith('light.')]
            check(lights, 'no colour-temperature light entity')
            device, light = lights[0]
            try:
                ha.service('light', 'turn_on', {'entity_id': light, 'brightness': 26, 'color_temp_kelvin': 2700})
                on = until(f'{light} on at a low warm level', lambda: (
                    lambda s: s if s['state'] == 'on' and abs((s['attributes'].get('brightness') or 0) - 26) <= 3 else None)(ha.states()[light]), 20, 0.5)
                say(f'  {light}: on, brightness {on["attributes"].get("brightness")}, {on["attributes"].get("color_temp_kelvin")} K')
            finally:
                # Off again even when the check failed, so the bulb is not left on.
                ha.service('light', 'turn_off', {'entity_id': light})
            until(f'{light} off', lambda: ha.states()[light]['state'] == 'off', 20, 0.5)
            # The relay: another device's main on/off entity, a switch or a light.
            relays = [e for d in devices if d['id'] != device['id'] for e in sorted(entities.get(d['id'], []), key=len)
                      if e.startswith(('switch.', 'light.'))]
            check(relays, 'no relay entity')
            relay = relays[0]
            ha.service('homeassistant', 'turn_off', {'entity_id': relay})
            until(f'{relay} off', lambda: ha.states()[relay]['state'] == 'off', 20, 0.5)
            ha.service('homeassistant', 'turn_on', {'entity_id': relay})
            until(f'{relay} on', lambda: ha.states()[relay]['state'] == 'on', 20, 0.5)
            say(f'  {relay}: off and on again')
        step('commands', commands)

        def reporting():
            compared = 0
            for device in devices:
                observed = {item['path'].split('/', 1)[1]: item['observation']['value']
                            for item in zeesm.get(f'/resources/{device["id"]}/state')['items']}
                for entity in entities.get(device['id'], []):
                    attributes = ha.states().get(entity, {}).get('attributes', {})
                    kind = attributes.get('device_class')
                    if entity.startswith('sensor.') and kind in ('temperature', 'humidity') and kind in observed:
                        # zeesm sends every state 2-7 s after Home Assistant's birth message.
                        # A one-element tuple, so a reading of 0 still counts as shown.
                        shown, = until(f'{entity} to show a reading', lambda: (
                            lambda s: (float(s),) if s not in ('unknown', 'unavailable') else None)(ha.states()[entity]['state']), 30)
                        check(abs(shown - float(observed[kind])) < 0.05, f'{entity} shows {shown}, zeesm observed {observed[kind]}')
                        say(f'  {entity}: {shown} {attributes.get("unit_of_measurement")} (zeesm {observed[kind]})')
                        compared += 1
            check(compared, 'no temperature or humidity reading to compare')
        step('reporting', reporting)

        if args.press:
            def press():
                events = [e for es in entities.values() for e in es if e.startswith('event.')]
                check(events, 'no event entity')
                before = {e: ha.states()[e]['state'] for e in events}
                say(f'  press a button now (waiting {args.press} s): {", ".join(events)}')
                pressed = until('a button press to reach Home Assistant', lambda: next(
                    (e for e in events if ha.states()[e]['state'] != before[e]), None), args.press, 0.5)
                say(f'  {pressed}: {ha.states()[pressed]["attributes"].get("event_type")}')
            step('button press', press)

        def restart():
            ha.service('homeassistant', 'restart', {})
            until('Home Assistant to stop for its restart', lambda: not ha_answers(ha), 60, 0.5)
            until('Home Assistant to answer after its restart', lambda: ha.http.call('GET', '/api/', expect=(200,)), 180, 2)
            ha.every_entity(announced(broker, mqtt.get('discovery_prefix') or 'homeassistant'))
            bridge_sensors(ha, zeesm)
        step('restart', restart)
        step('logs', lambda: check(not log_problems(ha_container), 'Home Assistant logged:\n  ' + '\n  '.join(log_problems(ha_container)[:20])))
    finally:
        if args.keep:
            say(f'kept: Home Assistant http://127.0.0.1:{HA_PORT}, zeesm still publishing to the test broker; '
                'end with: python tools/ha_e2e.py --down')
        else:
            down()
    say(f'{"all checks passed" if failures == 0 else f"{failures} check(s) failed"}')
    sys.exit(1 if failures else 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--keep', action='store_true', help='leave the containers running afterwards')
    parser.add_argument('--down', action='store_true', help='remove the containers of an earlier --keep run')
    parser.add_argument('--target', default=None, help='target directory with the debug binaries (default ZEESM_TARGET or /target)')
    parser.add_argument('--real', metavar='URL', help='test a running zeesm with open access at URL and its physical devices')
    parser.add_argument('--press', type=int, default=0, metavar='SECONDS',
                        help='with --real: wait this long for someone to press a button')
    args = parser.parse_args()
    if args.down:
        down()
        return
    if args.real:
        real(args)
        return
    target = args.target or os.environ.get('ZEESM_TARGET', '/target')
    check(target == '/target' or target.startswith('/target/'), 'the target must be /target or below it')
    run = time.strftime('%Y%m%d%H%M%S')
    gateway, ha_container, token = start(run, target)
    say(f'containers started: zeesm on http://127.0.0.1:{ZEESM_PORT}, Home Assistant on http://127.0.0.1:{HA_PORT}')
    failures = 0
    try:
        zeesm, ha = Zeesm(token), HomeAssistant()
        until('zeesm to list the emulated devices', lambda: len(zeesm.devices()) >= 3, 60)
        # Open access lets the web UI in without a password, as on a home installation.
        Http(f'http://127.0.0.1:{ZEESM_PORT}').call('POST', '/api/v1/session/setup', {'open_access': True})
        onboard(ha)
        say('Home Assistant onboarded')
        add_mqtt(ha)
        say('MQTT integration added')

        def step(name, function):
            nonlocal failures
            try:
                function()
                say(f'PASS {name}')
            except AssertionError as error:
                failures += 1
                say(f'FAIL {name}: {error}')

        devices = zeesm.devices()
        light = next(d for d in devices if any(c['key'] in ('color_temperature', 'color_xy') for c in d['components']))
        names = {d['name'] for d in devices}
        entities = {}

        def announcement():
            found = ha.every_entity(announced(gateway, 'homeassistant'))
            for device in devices:
                record = ha_device(found, device)
                check(record['manufacturer'] == device['manufacturer'] and record['model'] == device['model'],
                      f'{device["name"]}: Home Assistant shows {record["manufacturer"]} / {record["model"]}')
                entities[device['name']] = record['entities']
            states = ha.states()
            lights = [e for e in entities[light['name']] if e.startswith('light.')]
            check(len(lights) == 1, f'{light["name"]} has lights {lights}')
            attributes = states[lights[0]]['attributes']
            check('color_temp' in attributes.get('supported_color_modes', []), f'light colour modes: {attributes.get("supported_color_modes")}')
            check(attributes.get('min_color_temp_kelvin') and attributes.get('max_color_temp_kelvin'), f'light colour range: {attributes}')
            sensors = [e for es in entities.values() for e in es if states.get(e, {}).get('attributes', {}).get('device_class') == 'temperature']
            check(sensors, 'no temperature sensor entity')
            check(any(e.startswith('switch.') for es in entities.values() for e in es), 'no switch entity')
            bridge = [d for d in found if d['name'] not in names]
            check(bridge, 'no bridge device')
            # Home Assistant subscribes to an entity's availability topics once it set the entity up;
            # the retained "online" then arrives.
            every = [e for es in entities.values() for e in es]
            until('every zeesm entity to be available', lambda: not [
                e for e in every if ha.states().get(e, {}).get('state') in (None, 'unavailable')], 30)
        step('announcement', announcement)
        step('bridge sensors', lambda: bridge_sensors(ha, zeesm))
        light_entity = next(e for e in entities.get(light['name'], []) if e.startswith('light.'))

        def commands():
            ha.service('light', 'turn_on', {'entity_id': light_entity, 'brightness': 100, 'color_temp_kelvin': 3000})
            # The command runs as one operation per property, and state is published after each,
            # so the colour temperature can arrive after the brightness.
            until('Home Assistant to show the light on at brightness 100 and about 3000 K', lambda: (
                lambda s: s['state'] == 'on' and s['attributes'].get('brightness') == 100
                and s['attributes'].get('color_temp_kelvin') is not None
                and abs(s['attributes']['color_temp_kelvin'] - 3000) <= 60)(ha.states()[light_entity]), 20, 0.5)
            observed = zeesm.get(f'/resources/{light["id"]}/state')
            check('items' in observed, f'zeesm state: {observed}')
            ha.service('light', 'turn_off', {'entity_id': light_entity})
            until('Home Assistant to show the light off', lambda: ha.states()[light_entity]['state'] == 'off', 20, 0.5)
            device = next(d for d in devices if d['id'] != light['id'] and 'switch' in d['model'].lower())
            switches = sorted((e for e in entities[device['name']] if e.startswith('switch.')), key=len)
            check(switches, f'{device["name"]} has no switch entity')
            switch = switches[0]
            ha.service('switch', 'turn_on', {'entity_id': switch})
            until(f'{switch} on', lambda: ha.states()[switch]['state'] == 'on', 20, 0.5)
            ha.service('switch', 'turn_off', {'entity_id': switch})
            until(f'{switch} off', lambda: ha.states()[switch]['state'] == 'off', 20, 0.5)
        step('commands', commands)

        def reporting():
            set_attributes(gateway, [{'endpoint': 1, 'cluster': 6, 'attribute': 0, 'value': True}])
            until('the light reported on to reach Home Assistant', lambda: ha.states()[light_entity]['state'] == 'on', 20, 0.5)
            set_attributes(gateway, [{'endpoint': 1, 'cluster': 6, 'attribute': 0, 'value': False}])
            until('the light reported off to reach Home Assistant', lambda: ha.states()[light_entity]['state'] == 'off', 20, 0.5)
        step('reporting', reporting)

        def revision(resource):
            return zeesm.get(f'/resources/{resource["id"]}')['revision']

        def availability():
            zeesm.op({'kind': 'resource', 'id': light['id']}, 'device.availability.set', {'timeout_seconds': 60, 'ping': False}, revision(light))
            until('the silent light to be unavailable in Home Assistant', lambda: ha.states()[light_entity]['state'] == 'unavailable', 40, 0.5)
            set_attributes(gateway, [{'endpoint': 1, 'cluster': 6, 'attribute': 0, 'value': True}])
            until('the light to be available and on again', lambda: ha.states()[light_entity]['state'] == 'on', 20, 0.5)
            zeesm.op({'kind': 'resource', 'id': light['id']}, 'device.availability.set', {'timeout_seconds': None, 'ping': None}, revision(light))
        step('availability', availability)

        def ha_answers():
            try:
                ha.http.call('GET', '/api/', expect=(200,))
                return True
            except (urllib.error.URLError, ConnectionError, RuntimeError, OSError):
                return False

        def restart():
            before = ha.states()[light_entity]['state']
            ha.service('homeassistant', 'restart', {})
            until('Home Assistant to stop for its restart', lambda: not ha_answers(), 60, 0.5)
            until('Home Assistant to answer after its restart', lambda: ha.http.call('GET', '/api/', expect=(200,)), 180, 2)
            until('the light to come back with its state', lambda: ha.states().get(light_entity, {}).get('state') == before, 60, 1)
            ha.every_entity(announced(gateway, 'homeassistant'))
            # The retained reports give the bridge sensors their values at once.
            bridge_sensors(ha, zeesm)
        step('restart', restart)

        def removal():
            sensor = next(d for d in devices if d['id'] != light['id'] and d['name'] != light['name'] and 'temperature' in d['model'].lower())
            zeesm.op({'kind': 'resource', 'id': sensor['id']}, 'device.forget', {'detach': True}, revision(sensor))
            until(f'{sensor["name"]} to leave Home Assistant', lambda: sensor['name'] not in {d['name'] for d in ha.zeesm_devices()}, 30, 1)
        step('removal', removal)

        def logs():
            output = subprocess.run(['docker', 'logs', ha_container], capture_output=True, text=True)
            log = output.stdout + '\n' + output.stderr
            bad = [line for line in log.splitlines() if ('ERROR' in line or 'WARNING' in line)
                   and ('mqtt' in line.lower() or 'template' in line.lower() or 'zeesm' in line.lower())]
            check(not bad, 'Home Assistant logged:\n  ' + '\n  '.join(bad[:20]))
        step('logs', logs)
    finally:
        if args.keep:
            say(f'containers kept: zeesm http://127.0.0.1:{ZEESM_PORT}, Home Assistant http://127.0.0.1:{HA_PORT}; '
                'remove them with: python tools/ha_e2e.py --down')
        else:
            down()
    say(f'{"all checks passed" if failures == 0 else f"{failures} check(s) failed"}')
    sys.exit(1 if failures else 0)


if __name__ == '__main__':
    main()
