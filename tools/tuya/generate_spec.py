#!/usr/bin/env python3
"""Generate crates/zeesm-tables/src/tuya_spec.rs from zcl/tuya_devices.json: static, heap-free tables
without pointers (tools/table_blob.py)."""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tools'))
from table_blob import Pool, Text  # noqa: E402

data = json.loads((ROOT / 'zcl' / 'tuya_devices.json').read_text(encoding='utf-8'))
rust = Text()
DATAPOINTS = Pool('DATAPOINTS', 'Datapoint')
LOOKUPS = Pool('LOOKUPS', '(Str, i64)')
TEXTS = Pool('TEXTS', '(Str, Str)')
ALARMS = Pool('ALARMS', '(u8, Str, Str, u8)')
ENDPOINTS = Pool('ENDPOINTS', 'FingerprintEndpoint')
CLUSTERS = Pool('CLUSTERS', 'u16')
NUMBERS = Pool('NUMBERS', 'Number')
VALUES = Pool('VALUES', 'i64')


def real(value):
    """A Rust f64 literal, infinities included."""
    if value == float('inf'):
        return 'f64::INFINITY'
    if value == float('-inf'):
        return 'f64::NEG_INFINITY'
    return repr(float(value))


def option(value, render=str):
    return 'None' if value is None else f'Some({render(value)})'


def number(p):
    """`Conv::Number` for a `number` conversion (tools/tuya/inline.py)."""
    # A reading whose divisor depends on the value cannot be inverted for writes.
    assert p['above'] is None or p['write'] is None, p
    valid = None if p['low'] is None else (p['low'], p['high'])
    entry = (f"Number {{ divisor: {real(p['divisor'])}, offset: {real(p['offset'])}, "
             f"above: {option(p['above'], lambda a: f'({a[0]}, {real(a[1])})')}, decimals: {p['decimals']}, "
             f"valid: {option(valid, lambda r: f'({r[0]}, {r[1]})')}, skip: {option(p['skip'])}, "
             f"min: {real(p['min'])}, max: {real(p['max'])}, limit: {p['limit']}, step: {p['step']}, "
             f"signed16: {str(p['signed16']).lower()} }}")
    return f'Conv::Number({NUMBERS([entry])})'


def datapoint(p):
    return (f"Datapoint {{ dp: {p['dp']}, name: {rust(p['name'])}, conv: {conv(p)}, write: {WIRE[p['write']]}, "
            f"unit: {rust(p.get('unit', ''))} }}")


def conv(p):
    k = p['kind']
    if k == 'number':
        return number(p)
    if k == 'many':
        # The entries of a datapoint read as several properties carry the parent's datapoint.
        return f"Conv::Many({DATAPOINTS(datapoint({**s, 'dp': p['dp']}) for s in p['subs'])})"
    if k == 'among':
        return f"Conv::Among {{ yes: {VALUES(str(v) for v in p['yes'])}, known: {VALUES(str(v) for v in p['known'])} }}"
    if k == 'bits':
        flags = LOOKUPS(f'({rust(n)}, {v})' for n, v in p['flags'])
        return f"Conv::Bits {{ flags: {flags}, none: {rust(p['none'])}, separator: {rust(p['separator'])} }}"
    if k == 'field':
        names = LOOKUPS(f'({rust(n)}, {v})' for n, v in p['names'])
        return (f"Conv::Field {{ offset: {p['offset']}, width: {p['width']}, min_len: {p['min_len']}, "
                f"divisor: {real(p['divisor'])}, names: {names} }}")
    if k == 'text':
        return 'Conv::Text'
    if k == 'chars':
        return f"Conv::Chars {{ encoding: {p['encoding']}, max: {p['max']} }}"
    if k == 'action':
        return f"Conv::Action({LOOKUPS(f'({rust(n)}, {v})' for n, v in p['entries'])}, {rust(p['read'])})"
    if k == 'limit':
        return 'Conv::Limit'
    if k == 'template':
        return (f"Conv::Template {{ prefix: {rust(p['prefix'])}, suffix: {rust(p['suffix'])}, min: {p['min']}, "
                f"max: {p['max']}, factor: {p['factor']} }}")
    if k == 'texts':
        return f"Conv::Texts({TEXTS(f'({rust(n)}, {rust(t)})' for n, t in p['entries'])})"
    if k == 'power':
        return f"Conv::Power({rust(p['default'])})"
    if k == 'mode':
        modes = LOOKUPS(f'({rust(n)}, {v})' for n, v in p['modes'])
        fallback = f"Some({rust(p['fallback'])})" if p.get('fallback') else 'None'
        return f"Conv::Mode {{ power: {p['power']}, modes: {modes}, fallback: {fallback} }}"
    if k == 'triples':
        return f"Conv::Triples({p['count']})"
    if k == 'raw':
        return 'Conv::Raw'
    if k == 'scale':
        return f"Conv::Scale({float(p['divisor'])!r})"
    if k == 'scale_from':
        return f"Conv::ScaleFrom({float(p['divisor'])!r})"
    if k == 'wrap':
        return f"Conv::Wrap {{ above: {p['above']}, modulus: {p['modulus']} }}"
    if k == 'thresholds':
        records = ALARMS(f"({i}, {rust(state)}, {rust(value)}, {transform})" for i, state, value, transform in p['records'])
        return f"Conv::Thresholds {{ layout: {p['layout']}, records: {records} }}"
    if k == 'schedule_pairs':
        return 'Conv::SchedulePairs'
    if k == 'schedule_segments':
        return 'Conv::ScheduleSegments'
    if k == 'faults':
        return f"Conv::Faults({str(p['negative_power']).lower()})"
    if k == 'range':
        return 'Conv::Range([%s])' % ', '.join(str(n) for n in p['range'])
    if k == 'inverted':
        return 'Conv::Inverted'
    if k == 'invert':
        return 'Conv::Invert'
    if k == 'equals':
        return f"Conv::Equals({p['value']})"
    if k == 'nonzero':
        return 'Conv::NonZero'
    if k == 'utf16':
        return 'Conv::Utf16'
    if k == 'static':
        return f"Conv::Static({rust(p['value'])})"
    if k == 'schedule':
        checked = str(p.get('checked', False)).lower()
        return f"Conv::Schedule {{ day: {p['day']}, transitions: {p['transitions']}, checked: {checked} }}"
    if k == 'phase':
        names = ', '.join(rust(f'{q}{p["suffix"]}') for q in ('voltage', 'current', 'power'))
        return f"Conv::Phase {{ layout: {p['layout']}, names: [{names}] }}"
    if k == 'lookup':
        entries = LOOKUPS(f'({rust(n)}, {v})' for n, v in p['entries'])
        if 'fallback' in p or 'text' in p:
            fallback = f"Some({rust(p['fallback'])})" if 'fallback' in p else 'None'
            text = TEXTS(f'({rust(t)}, {rust(n)})' for t, n in p.get('text', []))
            return f"Conv::LookupOr({entries}, {fallback}, {text})"
        return f'Conv::Lookup({entries})'
    raise ValueError(k)


WIRE = {None: 'None', 'bool': 'Some(Wire::Bool)', 'value': 'Some(Wire::Value)', 'enum': 'Some(Wire::Enum)', 'string': 'Some(Wire::String)', 'raw': 'Some(Wire::Raw)'}
# meta.tuyaSendCommand: dataRequest (0x00) unless the definition names sendData (0x04).
SEND = {None: '0x00', 'sendData': '0x04'}
# tuyaBase timeStart; unset means upstream leaves time requests unanswered.
TIME_START = {None: 'TimeStart::Unset', '1970': 'TimeStart::Y1970', '2000': 'TimeStart::Y2000'}
# tuyaBase behaviours (tools/tuya/import_converters.py `BASE_FLAGS`).
BASE = {'force_time': 'BASE_FORCE_TIME', 'query_on_announce': 'BASE_QUERY_ON_ANNOUNCE', 'bind_basic': 'BASE_BIND_BASIC'}
# Devices are emitted sorted by key so capability lookups can binary search.
for d in data['devices']:
    d['_base'] = re.sub(r'[^a-z0-9]+', '_', f"{d['vendor']}_{d['model']}".lower()).strip('_')
keys, out = set(), []
for d in sorted(data['devices'], key=lambda d: d['_base']):
    key, n = d['_base'], 2
    while key in keys:
        key, n = f"{d['_base']}_{n}", n + 1
    keys.add(key)
    d['_key'] = key
devices = sorted(data['devices'], key=lambda d: d['_key'])
out.append('//! Generated by tools/tuya/generate_spec.py from zcl/tuya_devices.json; do not edit.')
src = data['source']
out.append(f"//! Source: {src['repository']} {src['commit']} (src/devices, meta.tuyaDatapoints)")
out.append(f"//! {src['copyright']}; MIT license. Imported mappings are unverified on physical devices.")
out.append('#![allow(clippy::unreadable_literal, clippy::excessive_precision)]')
other = ', OTHER_DEFINITION' if data.get('competing_fingerprints') else ''
out.append('use super::{BASE_BIND_BASIC, BASE_FORCE_TIME, BASE_QUERY_ON_ANNOUNCE, Conv, Datapoint, Device, Fingerprint, '
           'FingerprintEndpoint, List%s, Number, Pooled, Str, TimeStart, Wire};' % other)
out.append('')
# Entries go to `body`; the pools and the text block follow once every entry is known.
body = ['pub static DEVICES: [Device; %d] = [' % len(devices)]
prints, zigbee_models = [], []
for index, d in enumerate(devices):
    key = d['_key']
    body.append('    Device {')
    body.append(f'        key: {rust(key)},')
    body.append(f"        model: {rust(d['model'])},")
    body.append(f"        vendor: {rust(d['vendor'])},")
    body.append(f"        description: {rust(d['description'])},")
    body.append(f"        write_command: {SEND[d.get('send_command')]},")
    body.append(f"        time_start: {TIME_START[d.get('time_start')]},")
    base = ' | '.join(BASE[f] for f in d.get('base', [])) or '0'
    body.append(f'        base: {base},')
    body.append(f"        query_interval: {d.get('query_interval', 0)},")
    for field, entries in (('datapoints', sorted(d['datapoints'], key=lambda p: p['dp'])),
                           ('write_aliases', d.get('write_aliases', []))):
        run = DATAPOINTS(datapoint(p) for p in entries)
        body.append(f'        {field}: {run},')
    body.append('    },')
    for f in d['fingerprints']:
        prints.append((f, index, d['order']))
    for model in d.get('zigbee_models', []):
        zigbee_models.append((model, index))
for other in data.get('competing_fingerprints', []):
    prints.append((other['fingerprint'], 'OTHER_DEFINITION', other['order']))


def endpoint(e):
    def hex16(v):
        return '0x%04x' % v

    def clusters(c):
        return CLUSTERS(hex16(x) for x in c)
    return ('FingerprintEndpoint { id: %d, profile_id: %s, device_id: %s, input_clusters: %s, output_clusters: %s }'
            % (e['id'], option(e.get('profile_id'), hex16), option(e.get('device_id'), hex16),
               option(e.get('input_clusters'), clusters), option(e.get('output_clusters'), clusters)))


# Sorted by names, then highest priority first; ties in upstream candidate order, where the
# definition indexed last comes first.
prints.sort(key=lambda p: (p[0][1], p[0][0], -(p[0][2] if len(p[0]) > 2 else {}).get('priority', 0), -p[2]))
body.append('];')
body.append('/// Fingerprints sorted by (manufacturer name, model ID), then in match precedence.')
body.append('pub static FINGERPRINTS: [Fingerprint; %d] = [' % len(prints))
for f, i, _ in prints:
    c = f[2] if len(f) > 2 else {}
    endpoints = c.get('endpoints')
    endpoints = 'None' if endpoints is None else 'Some(%s)' % ENDPOINTS(endpoint(e) for e in endpoints)
    body.append(f"    Fingerprint {{ manufacturer: {rust(f[1])}, model: {rust(f[0])}, device: {i}, priority: {c.get('priority', 0)}, "
                f"application_version: {option(c.get('application_version'))}, hardware_version: {option(c.get('hardware_version'))}, endpoints: {endpoints} }},")
body.append('];')
body.append('/// (model ID, device index) of upstream zigbeeModel lists, sorted: they select the')
body.append('/// definition when no fingerprint matches.')
body.append('pub static ZIGBEE_MODELS: [(Str, u16); %d] = [' % len(zigbee_models))
for model, i in sorted(zigbee_models):
    body.append(f'    ({rust(model)}, {i}),')
body.append('];')
out += body
for pool in (DATAPOINTS, LOOKUPS, TEXTS, ALARMS, ENDPOINTS, CLUSTERS, NUMBERS, VALUES):
    out += pool.rust()
out.append('/// Every string of these tables; `Str` values are byte ranges in it.')
out.append(rust.rust())
(ROOT / 'crates' / 'zeesm-tables' / 'src' / 'tuya_spec.rs').write_text('\n'.join(out) + '\n', encoding='utf-8', newline='\n')
print(len(data['devices']), 'devices', len(prints), 'fingerprints')
