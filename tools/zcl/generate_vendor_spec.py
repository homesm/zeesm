#!/usr/bin/env python3
"""Generate crates/zeesm-tables/src/vendor_spec.rs from zcl/manufacturer_attributes.json: static, heap-free
tables without pointers (tools/table_blob.py)."""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tools'))
from table_blob import Pool, Text  # noqa: E402

data = json.loads((ROOT / 'zcl' / 'manufacturer_attributes.json').read_text(encoding='utf-8'))
rust = Text()
ATTRIBUTES = Pool('ATTRIBUTES', 'Attribute')
LOOKUPS = Pool('LOOKUPS', '(Str, i64)')
FLAGS = Pool('FLAGS', '(u8, Str)')
FRAMES = Pool('FRAMES', 'Str')
STEPS = Pool('STEPS', 'Step')
WRITES = Pool('WRITES', '(u16, u16, u8, Str)')


def conv(a):
    if a['kind'] == 'numeric':
        return f"Conv::Numeric({float(a.get('scale', 1))!r})"
    if a['kind'] == 'metered':
        return 'Conv::Metered'
    if a['kind'] == 'binary':
        return f"Conv::Binary(({rust(a['on'][0])}, {a['on'][1]}), ({rust(a['off'][0])}, {a['off'][1]}))"
    if a['kind'] == 'frames':
        return 'Conv::Frames(%s, %s)' % (FRAMES(rust(f) for f in a['on_frames']),
                                         FRAMES(rust(f) for f in a['off_frames']))
    if a['kind'] == 'steps':
        def step(o):
            name, read, writes = o
            read = 'None' if read is None else f'Some({read})'
            return '(%s, %s, %s)' % (rust(name), read, WRITES(
                f'({c}, {at}, {t}, {rust(v)})' for c, at, t, v in writes))
        return 'Conv::Steps(%s)' % STEPS(step(o) for o in a['options'])
    if a['kind'] == 'bits':
        return f"Conv::Bits({rust(a['prefix'])}, {a['width']})"
    if a['kind'] == 'reach':
        return f"Conv::Reach({rust(a['prefix'])}, {a['width']}, {float(a['step'])!r})"
    if a['kind'] == 'running':
        return "Conv::Running"
    if a['kind'] == 'sentinel':
        return f"Conv::Sentinel({float(a.get('scale', 1))!r}, {a['sentinel']}, {rust(a['sentinel_name'])})"
    if a['kind'] == 'rgb':
        return 'Conv::Rgb'
    if a['kind'] == 'press':
        return 'Conv::Press'
    if a['kind'] == 'day_time':
        return 'Conv::DayTime'
    if a['kind'] == 'local_time':
        return 'Conv::LocalTime'
    if a['kind'] == 'at_least':
        names = a.get('names', ['true', 'false'])
        return f"Conv::AtLeast({float(a['threshold'])!r}, {rust(names[0])}, {rust(names[1])})"
    if a['kind'] == 'purifier':
        return f"Conv::Purifier({a['field']})"
    if a['kind'] == 'frame':
        return f"Conv::Frame({a['field']})"
    if a['kind'] == 'label':
        return f"Conv::Label({str(a['text']).lower()})"
    if a['kind'] == 'message':
        lookup = LOOKUPS(f'({rust(n)}, {v})' for n, v in a.get('lookup', []))
        return f"Conv::Message({a['code']}, {a['width']}, {lookup})"
    if a['kind'] == 'bath':
        return f"Conv::Bath({a['field']})"
    if a['kind'] == 'minutes':
        return f"Conv::Minutes({str(a['end']).lower()})"
    if a['kind'] == 'strip':
        return f"Conv::Strip({str(a['effect']).lower()})"
    if a['kind'] == 'segments':
        return f"Conv::Segments({a['max']})"
    if a['kind'] == 'ntc':
        return f"Conv::Ntc({str(a['beta']).lower()})"
    if a['kind'] == 'colors':
        return f"Conv::Colors({a['max']})"
    if a['kind'] == 'clock':
        return f"Conv::Clock({str(a['end']).lower()})"
    if a['kind'] == 'flags':
        return 'Conv::Flags(%s)' % FLAGS(f'({b}, {rust(n)})' for b, n in a['flags'])
    if a['kind'] == 'command':
        # A write-only command setting has no attribute (0xFFFF, which no cluster defines).
        assert a['read'] or a['attribute'] == 0xffff, a['name']
        lookup = LOOKUPS(f'({rust(n)}, {v})' for n, v in a['lookup'])
        return (f"Conv::Command(Command {{ id: {a['command']}, prefix: {rust(a['prefix'])}, width: {a['width']}, "
                f"repeat: {a['repeat']}, suffix: {rust(a['suffix'])}, maximum: {a['maximum']}, values: {lookup}, "
                f"read: {str(a['read']).lower()} }})")
    if a['kind'] == 'high_byte':
        return 'Conv::HighByte'
    if a['kind'] == 'version':
        return f"Conv::Version({str(a['digits']).lower()})"
    if a['kind'] == 'affine':
        assert 0 <= a['valueMin'] < a['valueMax'] < 65536 and a['valueMin'] == int(a['valueMin']), a['name']
        return f"Conv::Affine({float(a['scale'])!r}, {float(a['offset'])!r}, {int(a['valueMin'])}, {int(a['valueMax'])})"
    if a['kind'] == 'inching':
        return f"Conv::Inching({a['index']}, {str(a['time']).lower()})"
    if a['kind'] == 'mask_bit':
        return f"Conv::MaskBit({a['bit']}, {rust(a['on'])}, {rust(a['off'])})"
    if a['kind'] == 'ewelink_inching':
        # Write-only: the device never reports these, so they have no attribute.
        assert a['attribute'] == 0xffff, a['name']
        return f"Conv::Ewelink({a['field']}, {a['channel']}, {a['max_half_seconds']})"
    return 'Conv::Lookup(%s)' % LOOKUPS(f'({rust(n)}, {v})' for n, v in a['lookup'])


for d in data['devices']:
    d['_base'] = re.sub(r'[^a-z0-9]+', '_', f"{d['vendor']}_{d['model']}".lower()).strip('_')
keys = set()
for d in sorted(data['devices'], key=lambda d: d['_base']):
    key, n = d['_base'], 2
    while key in keys:
        key, n = f"{d['_base']}_{n}", n + 1
    keys.add(key)
    d['_key'] = key
devices = sorted(data['devices'], key=lambda d: d['_key'])
src = data['source']
out = [
    '//! Generated by tools/zcl/generate_vendor_spec.py from zcl/manufacturer_attributes.json; do not edit.',
    f"//! Source: {src['repository']} {src['commit']} (declarative m.numeric/m.binary/m.enumLookup extends, transcribed helpers and Tuya settings)",
    f"//! {src['copyright']}; MIT license. Imported mappings are unverified on physical devices.",
    '#![allow(clippy::unreadable_literal)]',
    'use super::{Attribute, Command, Conv, Device, LIGHT_ON_FIRST, LIGHT_STANDARD, LIGHT_TUYA_LEVEL, List, Pooled, Step, Str};',
    '',
    'pub static DEVICES: [Device; %d] = [' % len(devices),
]
# How a device's light takes its level (`Device::light`).
LIGHTS = {'standard': 'LIGHT_STANDARD', 'on_first': 'LIGHT_ON_FIRST', 'tuya_level': 'LIGHT_TUYA_LEVEL'}
prints = []
for index, d in enumerate(devices):
    out += ['    Device {', f"        key: {rust(d['_key'])},", f"        model: {rust(d['model'])},",
            f"        vendor: {rust(d['vendor'])},", f"        description: {rust(d['description'])},"]
    attributes = []
    for a in d['attributes']:
        mfr = 'None' if a['manufacturer'] is None else f"Some({a['manufacturer']})"
        r = a.get('reporting')
        rep = f"Some(({r[0]}, {r[1]}, {int(r[2])}))" if isinstance(r, list) else 'None'
        precision = 'None' if a.get('precision') is None else f"Some({a['precision']})"
        endpoint = 'None' if a.get('endpoint') is None else f"Some({a['endpoint']})"
        # The endpoint name ends the setting's name ("operation_mode_left"): its length in bytes.
        endpoint_name = len(a.get('endpoint_name', '').encode('utf-8'))
        assert not endpoint_name or (endpoint_name < 256 and a['name'].endswith('_' + a['endpoint_name']))
        attributes.append(f"Attribute {{ name: {rust(a['name'])}, cluster: {a['cluster']}, attribute: {a['attribute']}, kind: {a['type']}, manufacturer: {mfr}, write: {str(a['write']).lower()}, unit: {rust(a.get('unit', ''))}, conv: {conv(a)}, reporting: {rep}, precision: {precision}, endpoint: {endpoint}, endpoint_name: {endpoint_name}, read: {str(a.get('read', True)).lower()}, standard: {str(a.get('standard', False)).lower()} }}")
    out += [f'        attributes: {ATTRIBUTES(attributes)},', f"        light: {LIGHTS[d.get('light', 'standard')]},", '    },']
    for model, manufacturer in d['fingerprints']:
        prints.append((model, manufacturer or '', index))
out.append('];')
out.append('/// (model ID, manufacturer name or "" for any, device index), sorted for binary search.')
out.append('pub static FINGERPRINTS: [(Str, Str, u16); %d] = [' % len(prints))
for model, m, i in sorted(prints):
    out.append(f'    ({rust(model)}, {rust(m)}, {i}),')
out.append('];')
for pool in (ATTRIBUTES, LOOKUPS, FLAGS, FRAMES, STEPS, WRITES):
    out += pool.rust()
out.append('/// Every string of these tables; `Str` values are byte ranges in it.')
out.append(rust.rust())
(ROOT / 'crates' / 'zeesm-tables' / 'src' / 'vendor_spec.rs').write_text('\n'.join(out) + '\n', encoding='utf-8', newline='\n')
print(len(devices), 'devices', len(prints), 'fingerprints')
