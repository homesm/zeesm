#!/usr/bin/env python3
"""Import declarative manufacturer attribute mappings into zcl/manufacturer_attributes.json.

Source: zigbee-herdsman-converters (MIT) and the zigbee-herdsman manufacturer code table
(MIT). The script reads TypeScript statically and never executes upstream code. It keeps
`m.numeric`, `m.binary` and `m.enumLookup` extends of identified device definitions whose
attribute is manufacturer specific: a custom cluster (0xFC00 and above) or an explicit
manufacturer code, or an identifier the standard cluster does not define (device-specific
attributes on standard clusters, common in DIY and custom firmware). Attributes need a
resolvable cluster ID, attribute ID and data type; anything else is counted as skipped.
As in herdsman, custom clusters belong to the device that adds them (in its definition or
through a helper it calls), and a helper call resolves to the definition's own file or the
library it imports the helper from. Tuya on/off and light settings (`tuyaOnOff`, `tuyaLight`,
`tuyaLedIndicator` and the legacy `tuya.fz` converters they are built from) are transcribed in
tools/zcl/tuya_settings.py; options that depend on the manufacturer name give each fingerprint
group its own entry. Imported mappings are unverified.

Usage: import_manufacturer_attributes.py <converters> <herdsman> [commit]
"""
import json
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'tuya'))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import tuya_settings  # noqa: E402
import vendor_families  # noqa: E402
ROOT = Path(__file__).resolve().parents[2]
CONVERTERS, HERDSMAN = Path(sys.argv[1]), Path(sys.argv[2])
COMMIT = sys.argv[3] if len(sys.argv) > 3 else ''

src = (ROOT / 'tools/tuya/import_converters.py').read_text(encoding='utf-8')
helpers = {'re': re}
exec(src[src.index('def match_bracket'):src.index('def lookup_entries')], helpers)
match_bracket, elements, strings = helpers['match_bracket'], helpers['elements'], helpers['strings']

spec = json.loads((ROOT / 'zcl/clusters.json').read_text(encoding='utf-8'))
TYPES = {name: int(i) for i, name in spec['types'].items()}
CLUSTERS = {c['name']: c for c in spec['clusters']}
STANDARD_IDS = {c['id']: {a['id'] for a in c['attributes']} for c in spec['clusters']}
# Standard attributes zeesm's friendly capabilities interpret, which a device's own extend may
# not take over.
INTERPRETED = {(0x0204, 0x0000), (0x0204, 0x0001)}
CODES = {m.group(1): int(m.group(2), 16) for m in re.finditer(
    r'(\w+) = (0x[0-9a-fA-F]+)', (HERDSMAN / 'src/zspec/zcl/definition/manufacturerCode.ts').read_text(encoding='utf-8'))}


def number(text, consts):
    text = text.strip()
    if re.fullmatch(r'0x[0-9a-fA-F]+|\d+', text):
        return int(text, 0)
    m = re.fullmatch(r'Zcl\.ManufacturerCode\.(\w+)', text)
    if m:
        return CODES.get(m.group(1))
    m = re.fullmatch(r'(?:Zcl\.)?DataType\.(\w+)', text)
    if m:
        return TYPES.get(m.group(1))
    # A standard cluster's identifier, as custom cluster definitions extending it name it.
    m = re.fullmatch(r'Zcl\.Clusters\.(\w+)\.ID', text)
    if m:
        return CLUSTERS[m.group(1)]['id'] if m.group(1) in CLUSTERS else None
    return consts.get(text)


def props(body):
    """Top-level `key: value` pairs of an object literal body (shorthand keys map to themselves)."""
    out = {}
    for item in elements(body):
        m = re.match(r'(\w+|"[^"]+")\s*:\s*(.+)', item, re.S)
        if m:
            out[m.group(1)] = m.group(2).strip()
        elif re.fullmatch(r'\w+', item.strip()):
            out[item.strip()] = item.strip()
    return out


def device_endpoints(definition, text=''):
    """Endpoint IDs by name from `m.deviceEndpoints({endpoints: {...}})`, its map kept in a file
    constant (`endpoints: aqaraH2EuShutterSwitchEndpoints`), or a legacy `endpoint` function."""
    m = re.search(r'deviceEndpoints\(\s*\{\s*endpoints:\s*\{', definition) or re.search(
        r'\bendpoint:\s*\([^)]*\)\s*=>\s*(?:\{\s*return\s+)?\(?\{', definition)
    source = definition
    if not m:
        named = re.search(r'deviceEndpoints\(\s*\{\s*endpoints:\s*(\w+)\b', definition)
        m = named and re.search(r'^const ' + named.group(1) + r'\s*=\s*\{', text, re.M)
        source = text
    if not m:
        return {}
    body = source[m.end() - 1:match_bracket(source, m.end() - 1)]
    return {k.strip('"\''): int(v) for k, v in re.findall(r'("?\'?\w+"?\'?)\s*:\s*(\d+)', body)}


def deref(text, objects):
    """The value a property path of a file-level object constant (`heiwaAttributes.co2`)
    names, or the text itself."""
    m = re.fullmatch(r'(\w+)((?:\.\w+)+)', text.strip())
    if not m or m.group(1) not in objects:
        return text
    value = objects[m.group(1)]
    for key in m.group(2).split('.')[1:]:
        if not value.startswith('{'):
            return text
        value = props(value[1:match_bracket(value, 0)]).get(key)
        if value is None:
            return text
        value = value.strip()
    return value


def custom_clusters(text, consts, objects=None, names=None):
    """Every `deviceAddCustomCluster("name", {...})` of a text, in order: (position, name, cluster).
    The definition may be a file-level object constant, and the name a string constant of the
    file (`names`, by default those of the text itself)."""
    objects = objects or {}
    names = string_consts(text) if names is None else names
    out = []
    for m in re.finditer(r'deviceAddCustomCluster\(\s*("\w+"|[A-Za-z_]\w*)\s*,\s*(?:(\{)|(\w+)\s*\))', text):
        label = names.get(m.group(1), m.group(1))
        if not re.fullmatch(r'"\w+"', label):
            continue
        if m.group(2):
            body = text[m.end() - 1:match_bracket(text, m.end() - 1) + 1]
        elif m.group(3) in objects:
            body = objects[m.group(3)]
        else:
            continue
        p = props(body[1:match_bracket(body, 0)])
        cid = number(deref(p.get('ID', ''), objects), consts)
        if cid is None:
            continue
        code = number(deref(p['manufacturerCode'], objects), consts) if 'manufacturerCode' in p else None
        attributes = {}
        if p.get('attributes', '').startswith('{'):
            a = p['attributes']
            for name, value in props(a[1:match_bracket(a, 0)]).items():
                if value.startswith('{'):
                    q = props(value[1:match_bracket(value, 0)])
                    aid, kind = number(deref(q.get('ID', ''), objects), consts), number(q.get('type', ''), consts)
                    # A type passed in by the declaring helper is resolved per device.
                    if kind is None and re.fullmatch(r'[a-z]\w*', q.get('type', '')):
                        kind = 'param'
                    if aid is not None and kind is not None:
                        attributes[name] = (aid, kind, number(deref(q['manufacturerCode'], objects), consts) if 'manufacturerCode' in q else None)
        out.append((m.start(), label.strip('"'), {'id': cid, 'code': code, 'attributes': attributes}))
    return out


def add_cluster(clusters, name, cluster):
    """Add a custom cluster to a device's set as herdsman does: a standard cluster's name
    extends it (its attributes over the earlier ones, its own manufacturer code); any other
    name replaces an earlier cluster of that name."""
    earlier = clusters.get(name)
    if earlier is not None and name in CLUSTERS:
        cluster = {**cluster, 'attributes': {**earlier['attributes'], **cluster['attributes']}}
    clusters[name] = cluster


def helper_spans(text):
    """(name, start, end) of the named functions of a TypeScript file: object members and
    constants holding an arrow function, constants holding a call (`const c = m.f({...})`) and
    function declarations. `end` closes the body or expression."""
    out = []
    for h in re.finditer(r'(?:(?<![\w.$])(\w+)\s*:\s*(?:async\s+)?(?=\(|\w+\s*=>)'
                         r'|\b(?:const|let)\s+(\w+)(?:\s*:\s*[^=;]+?)?\s*=\s*(?:async\s+)?(?=\(|\w+\s*=>|[\w.]+(?:<[^>]*>)?\()'
                         r'|\bfunction\s+(\w+)\s*(?:<[^>]*>)?\s*(?=\())', text):
        name, i = h.group(1) or h.group(2) or h.group(3), h.end()
        try:
            if h.group(3):
                j = match_bracket(text, i)
                body = text.find('{', j)
                out.append((name, h.start(), match_bracket(text, body)))
                continue
            a = re.match(r'\w+\s*=>\s*', text[i:])
            if a:
                k = i + a.end()
            elif text[i] == '(':
                j = match_bracket(text, i)
                a = re.match(r'\s*(?::\s*[^=;{}()]+?)?\s*=>\s*', text[j + 1:j + 400])
                if not a:
                    # A parenthesised constant expression, or a member that is no function.
                    if h.group(2):
                        out.append((name, h.start(), j))
                    continue
                k = j + 1 + a.end()
            elif h.group(2):
                k = i
            else:
                continue
            if k < len(text) and text[k] in '{([':
                out.append((name, h.start(), match_bracket(text, k)))
                continue
            c = re.match(r'(?:new\s+)?[\w.]+(?:<[^>]*>)?\(', text[k:])
            if c:
                out.append((name, h.start(), match_bracket(text, k + c.end() - 1)))
        except (ValueError, IndexError):
            continue
    return out


def imports(path, text):
    """Names a TypeScript file imports from other converter sources: namespace aliases and
    named imports (with destructured constants of an imported object) to the source file,
    as a path relative to src/."""
    out = {}
    for m in re.finditer(r'^import\s+(?:type\s+)?(.*?)\s+from\s+"(\.\.?/[^"]+)"', text, re.M | re.S):
        target = (path.parent / (m.group(2) + '.ts')).resolve()
        try:
            target = target.relative_to((CONVERTERS / 'src').resolve()).as_posix()
        except ValueError:
            continue
        what = m.group(1).strip()
        ns = re.fullmatch(r'\*\s+as\s+(\w+)', what)
        if ns:
            out[ns.group(1)] = target
            continue
        named = re.fullmatch(r'\{([^}]*)\}', what, re.S)
        for item in (named.group(1).split(',') if named else []):
            item = re.sub(r'^\s*type\s+', '', item).strip()
            alias = re.fullmatch(r'\w+\s+as\s+(\w+)|(\w+)', item)
            if alias:
                out[alias.group(1) or alias.group(2)] = target
    for m in re.finditer(r'^const\s*\{([^}]*)\}\s*=\s*(\w+)(?:\.\w+)*\s*;', text, re.M):
        if m.group(2) in out:
            for item in m.group(1).split(','):
                alias = re.fullmatch(r'\s*(?:\w+\s*:\s*)?(\w+)\s*', item)
                if alias:
                    out[alias.group(1)] = out[m.group(2)]
    return out


def object_consts(text):
    """File-level `const X = {...}` object literals by name."""
    out = {}
    for m in re.finditer(r'^(?:export )?const (\w+)(?:\s*:\s*[^=\n]+?)?\s*=\s*\{', text, re.M):
        start = m.end() - 1
        try:
            out[m.group(1)] = text[start:match_bracket(text, start) + 1]
        except ValueError:
            continue
    return out


# Library helpers whose single attribute is written in custom converter code rather than a
# declarative extend, transcribed from the pinned source (attribute, type, values,
# manufacturer code): sonoff.ts `externalSwitchTriggerMode`, sunricher.ts
# `externalSwitchType` and `minimumPWM`. Helpers called with endpoint names are skipped.
HAND = {
    'externalSwitchTriggerMode': [
        {'name': 'external_trigger_mode', 'kind': 'enumLookup', 'cluster': 0xfc11, 'attribute': 0x0016, 'type': 0x20,
         'manufacturer': None, 'write': True,
         'lookup': [['edge', 0], ['pulse', 1], ['following(off)', 2], ['following(on)', 130]]},
    ],
    'externalSwitchType': [
        {'name': 'external_switch_type', 'kind': 'enumLookup', 'cluster': 0x0000, 'attribute': 0x8803, 'type': 0x20,
         'manufacturer': 0x1224, 'write': True,
         'lookup': [['push_button', 0], ['normal_on_off', 1], ['three_way', 2]]},
    ],
    'minimumPWM': [
        {'name': 'minimum_pwm', 'kind': 'numeric', 'cluster': 0x0000, 'attribute': 0x7809, 'type': 0x20,
         'manufacturer': 0x1224, 'write': True, 'scale': 5.1, 'precision': 0, 'unit': '%', 'valueMin': 0.0,
         'valueMax': 50.0},
    ],
}

# ikea.ts `ikeaAirPurifier` with `addCustomClusterManuSpecificIkeaAirPurifier`: the STARKVIND
# air purifier's cluster 0xFC7D (IKEA code 0x117C). Fan mode 0 is off, 1 auto and 10-50 the
# speeds 1-9; the fan state, running speed, PM2.5 reading, air quality and filter replacement
# are read from those attributes (`Conv::Purifier`); reporting as its configure sets it up.
IKEA_PURIFIER = {'cluster': 0xfc7d, 'manufacturer': 0x117c}
HAND['ikeaAirPurifier'] = [
    {**IKEA_PURIFIER, 'name': 'fan_mode', 'kind': 'enumLookup', 'attribute': 0x0006, 'type': 0x20, 'write': True,
     'lookup': [['off', 0], ['auto', 1]] + [[str(speed), speed * 5 + 5] for speed in range(1, 10)],
     'reporting': [0, 3600, 1]},
    {**IKEA_PURIFIER, 'name': 'fan_state', 'kind': 'purifier', 'field': 0, 'attribute': 0x0006, 'type': 0x20,
     'write': True},
    {**IKEA_PURIFIER, 'name': 'fan_speed', 'kind': 'purifier', 'field': 1, 'attribute': 0x0007, 'type': 0x20,
     'write': False, 'reporting': [0, 3600, 1]},
    {**IKEA_PURIFIER, 'name': 'pm25', 'kind': 'purifier', 'field': 2, 'attribute': 0x0004, 'type': 0x21,
     'write': False, 'unit': 'µg/m³', 'reporting': [60, 3600, 1]},
    {**IKEA_PURIFIER, 'name': 'air_quality', 'kind': 'purifier', 'field': 3, 'attribute': 0x0004, 'type': 0x21,
     'write': False},
    {**IKEA_PURIFIER, 'name': 'led_enable', 'kind': 'binary', 'attribute': 0x0003, 'type': 0x10, 'write': True,
     'on': ['true', 0], 'off': ['false', 1]},
    {**IKEA_PURIFIER, 'name': 'child_lock', 'kind': 'binary', 'attribute': 0x0005, 'type': 0x10, 'write': True,
     'on': ['LOCK', 1], 'off': ['UNLOCK', 0]},
    {**IKEA_PURIFIER, 'name': 'filter_age', 'kind': 'numeric', 'attribute': 0x0000, 'type': 0x23, 'write': False,
     'unit': 'min', 'reporting': [3600, 3600, 0]},
    {**IKEA_PURIFIER, 'name': 'replace_filter', 'kind': 'purifier', 'field': 4, 'attribute': 0x0000, 'type': 0x23,
     'write': False},
    {**IKEA_PURIFIER, 'name': 'device_age', 'kind': 'numeric', 'attribute': 0x0008, 'type': 0x23, 'write': False,
     'unit': 'min'},
]

HEIMAN = {'cluster': 0xfc90, 'manufacturer': 0x120b}
CONNECTION = [['unconfigurated', 0], ['unconnected', 1], ['connected', 2]]
# heiman.ts helpers on the private cluster 0xFC90 (Heiman code 0x120B).
HAND.update({
    'heimanClusterSensorFaultState': [
        {**HEIMAN, 'name': 'fault_state', 'kind': 'flags', 'attribute': 0x0002, 'type': 0x21, 'write': False,
         'flags': [[0, 'fault'], [1, 'open_circuit_fault'], [2, 'short_circuit_fault'], [3, 'pollution_fault']]},
    ],
    'heimanClusterDeviceMuteState': [
        {**HEIMAN, 'name': 'muted', 'kind': 'flags', 'attribute': 0x0009, 'type': 0x19, 'write': False,
         'flags': [[0, 'muted'], [1, 'alarm_muted'], [2, 'fault_muted'], [3, 'low_battery_muted'],
                   [4, 'endoflife_muted'], [5, 'warning_muted']]},
    ],
    'heimanClusterSensorInterconnectable': [
        {**HEIMAN, 'name': 'interconnectable', 'kind': 'binary', 'attribute': 0x1007, 'type': 0x20, 'write': False,
         'on': ['true', 1], 'off': ['false', 0]},
    ],
    'heimanClusterSensorMutable': [
        {**HEIMAN, 'name': 'temporary_mute', 'kind': 'binary', 'attribute': 0x0008, 'type': 0x20, 'write': True,
         'on': ['true', 1], 'off': ['false', 0]},
    ],
    'heimanClusterIndicatorLight': [
        {**HEIMAN, 'name': 'heartbeat_indicator', 'kind': 'binary', 'attribute': 0x1004, 'type': 0x20, 'write': True,
         'on': ['true', 1], 'off': ['false', 0]},
    ],
})

# Legacy fromZigbee converters that decode one manufacturer cluster's attributes, with the
# matching writes in toZigbee: legrand.ts `cluster_fc01` (0xFC01, Legrand code 0x1021) and
# heiman.ts `heimanClusterSpecialfz` (0xFC90; read-only status and diagnostics).
HAND_FZ = {
    'heimanClusterSpecialfz': [
        {**HEIMAN, 'name': 'smoke_level', 'kind': 'numeric', 'attribute': 0x0016, 'type': 0x20, 'write': False,
         'scale': 100.0, 'precision': 2},
        {**HEIMAN, 'name': 'temperature_offset', 'kind': 'numeric', 'attribute': 0x100d, 'type': 0x29, 'write': False},
        {**HEIMAN, 'name': 'humidity_offset', 'kind': 'numeric', 'attribute': 0x1012, 'type': 0x29, 'write': False},
        {**HEIMAN, 'name': 'siren_for_automation_only', 'kind': 'enumLookup', 'attribute': 0x0012, 'type': 0x30,
         'write': False, 'lookup': [['stop', 0], ['smoke_siren', 1], ['co_siren', 2]]},
        {**HEIMAN, 'name': 'chamber_contamination', 'kind': 'enumLookup', 'attribute': 0x0017, 'type': 0x20,
         'write': False, 'lookup': [['normal', 0], ['light_contamination', 1], ['medium_contamination', 2],
                                     ['critical_contamination', 3]]},
        {**HEIMAN, 'name': 'smoke_unit', 'kind': 'binary', 'attribute': 0x0018, 'type': 0x20, 'write': False,
         'on': ['%ft OBS', 1], 'off': ['dB/m', 0]},
        {**HEIMAN, 'name': 'link_available', 'kind': 'enumLookup', 'attribute': 0x1007, 'type': 0x20, 'write': False,
         'lookup': [['inactive', 0], ['smoke_active', 1], ['co_active', 2], ['heat_active', 3]]},
        {**HEIMAN, 'name': 'server_status', 'kind': 'enumLookup', 'attribute': 0x200f, 'type': 0x28, 'write': False,
         'lookup': CONNECTION + [['api1_timeout', 3]]},
        {**HEIMAN, 'name': 'server_candidate_status', 'kind': 'enumLookup', 'attribute': 0x2010, 'type': 0x28,
         'write': False, 'lookup': CONNECTION + [['api1_timeout', 3]]},
        {**HEIMAN, 'name': 'wifi_status', 'kind': 'enumLookup', 'attribute': 0x200c, 'type': 0x20, 'write': False,
         'lookup': CONNECTION + [['connection_timeout', 3]]},
        {**HEIMAN, 'name': 'wifi_candidate_status', 'kind': 'enumLookup', 'attribute': 0x200d, 'type': 0x20,
         'write': False, 'lookup': CONNECTION + [['connection_timeout', 3]]},
        {**HEIMAN, 'name': 'reported_packages', 'kind': 'numeric', 'attribute': 0x001b, 'type': 0x21, 'write': False},
        {**HEIMAN, 'name': 'rejoin_count', 'kind': 'numeric', 'attribute': 0x001a, 'type': 0x21, 'write': False},
        {**HEIMAN, 'name': 'reboot_count', 'kind': 'numeric', 'attribute': 0x0019, 'type': 0x21, 'write': False},
    ],
    'cluster_fc01': [
        {'name': 'device_mode', 'kind': 'enumLookup', 'cluster': 0xfc01, 'attribute': 0x0000, 'type': 0x09,
         'manufacturer': 0x1021, 'write': True,
         'lookup': [['pilot_off', 1], ['pilot_on', 2], ['switch', 3], ['auto', 4], ['dimmer_off', 256], ['dimmer_on', 257]]},
        {'name': 'led_in_dark', 'kind': 'binary', 'cluster': 0xfc01, 'attribute': 0x0001, 'type': 0x10,
         'manufacturer': 0x1021, 'write': True, 'on': ['ON', 1], 'off': ['OFF', 0]},
        {'name': 'led_if_on', 'kind': 'binary', 'cluster': 0xfc01, 'attribute': 0x0002, 'type': 0x10,
         'manufacturer': 0x1021, 'write': True, 'on': ['ON', 1], 'off': ['OFF', 0]},
    ],
}

# philips.ts converters of Hue settings with the Signify code 0x100B, each written by the
# toZigbee converter of the same name: the motion sensors' sensitivity (Occupancy Sensing
# 0x0030) and LED indication (Basic 0x0033, boolean), and the wall switch module's device mode
# (Basic 0x0034).
PHILIPS = 0x100b
HAND_FZ['hue_motion_sensitivity'] = [
    {'name': 'motion_sensitivity', 'kind': 'enumLookup', 'cluster': 0x0406, 'attribute': 0x0030, 'type': 0x20,
     'manufacturer': PHILIPS, 'write': True,
     'lookup': [['low', 0], ['medium', 1], ['high', 2], ['very_high', 3], ['max', 4]]},
]
HAND_FZ['hue_motion_led_indication'] = [
    {'name': 'led_indication', 'kind': 'binary', 'cluster': 0x0000, 'attribute': 0x0033, 'type': 0x10,
     'manufacturer': PHILIPS, 'write': True, 'on': ['true', 1], 'off': ['false', 0]},
]
HAND_FZ['hue_wall_switch_device_mode'] = [
    {'name': 'device_mode', 'kind': 'enumLookup', 'cluster': 0x0000, 'attribute': 0x0034, 'type': 0x30,
     'manufacturer': PHILIPS, 'write': True,
     'lookup': [['single_rocker', 0], ['single_push_button', 1], ['dual_rocker', 2], ['dual_push_button', 3]]},
]
# schneider_electric.ts `wiser_lighting_ballast_configuration`: the standard ballast settings
# plus the Wiser dimmers' control mode, Ballast Configuration 0xE000 with the Schneider code
# 0x105E (`constants.wiserDimmerControlMode`), which `wiser_dimmer_mode` writes.
HAND_FZ['wiser_lighting_ballast_configuration'] = [
    {'name': 'dimmer_mode', 'kind': 'enumLookup', 'cluster': 0x0301, 'attribute': 0xe000, 'type': 0x30,
     'manufacturer': 0x105e, 'write': True, 'lookup': [['auto', 0], ['rc', 1], ['rl', 2], ['rl_led', 3]]},
]
# A device file's own converters, keyed `<file>:<name>`: candeo.ts `switch_type`, the external
# switch type in Basic 0x8803 with code 0x1224, and `minimum_brightness_level`, Basic 0x7809
# kept as 4 + round(level × 4.6615756) for levels 0-50 (%), each written by its writer of the
# same name.
HAND_FZ['candeo.ts:switch_type'] = [
    {'name': 'external_switch_type', 'kind': 'enumLookup', 'cluster': 0x0000, 'attribute': 0x8803, 'type': 0x20,
     'manufacturer': 0x1224, 'write': True, 'lookup': [['momentary', 0], ['toggle', 1]]},
]
HAND_FZ['candeo.ts:minimum_brightness_level'] = [
    {'name': 'minimum_brightness_level', 'kind': 'affine', 'scale': 4.6615756, 'offset': 4.0, 'cluster': 0x0000,
     'attribute': 0x7809, 'type': 0x20, 'manufacturer': 0x1224, 'write': True, 'unit': '%', 'valueMin': 0.0,
     'valueMax': 50.0},
]
# toZigbee converters that write the settings of a fromZigbee transcription: legrand.ts
# `led_mode` (led_in_dark, led_if_on) and `legrand_device_mode` (device_mode), Schneider's
# `wiser_dimmer_mode` and Candeo's `switch_type`.
HAND_FZ_WRITERS = {'cluster_fc01': ['led_mode', 'legrand_device_mode'],
                   'wiser_lighting_ballast_configuration': ['wiser_dimmer_mode'],
                   'candeo.ts:switch_type': ['switch_type'],
                   'candeo.ts:minimum_brightness_level': ['minimum_brightness_level']}

LUMI = 0x115f
# lumi.ts `lumi_operation_mode_basic` / `lumi_switch_operation_mode_basic`: decoupled mode of
# older wall switches in Basic 0xFF22 (left or only rocker) and 0xFF23 (right rocker),
# written on endpoint 1 with the Lumi code. Two-rocker (multiEndpoint) definitions name the
# relay each rocker controls.
HAND_FZ['lumi_operation_mode_basic'] = [
    {'name': 'operation_mode', 'kind': 'enumLookup', 'cluster': 0x0000, 'attribute': 0xff22, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'lookup': [['control_relay', 0x12], ['decoupled', 0xfe]]},
]
# lumi.ts `lumi_curtain_options` (with `lumi_curtain_hand_open` and `lumi_curtain_reverse`):
# curtain motor options on 0xFCC0; hand open reads 0 as enabled; calibration is read-only.
HAND_FZ['lumi_curtain_options'] = [
    {'name': 'reverse_direction', 'kind': 'binary', 'cluster': 0xfcc0, 'attribute': 0x0400, 'type': 0x10,
     'manufacturer': LUMI, 'write': True, 'on': ['true', 1], 'off': ['false', 0]},
    {'name': 'hand_open', 'kind': 'binary', 'cluster': 0xfcc0, 'attribute': 0x0401, 'type': 0x10,
     'manufacturer': LUMI, 'write': True, 'on': ['true', 0], 'off': ['false', 1]},
    {'name': 'limits_calibration', 'kind': 'enumLookup', 'cluster': 0xfcc0, 'attribute': 0x0402, 'type': 0x10,
     'manufacturer': LUMI, 'write': False, 'lookup': [['calibrated', 1], ['recalibrate', 0]]},
]
# One-write actions of the presence radars (lumi.ts `fp1eRestartDevice`, `fp1eSpatialLearning`,
# `fp300TrackDistance`), offered as single-value settings as upstream does.
HAND['fp1eRestartDevice'] = [
    {'name': 'restart_device', 'kind': 'enumLookup', 'cluster': 0xfcc0, 'attribute': 0x00e8, 'type': 0x10,
     'manufacturer': LUMI, 'write': True, 'lookup': [['restart_device', 0]]},
]
HAND['fp1eSpatialLearning'] = [
    {'name': 'spatial_learning', 'kind': 'enumLookup', 'cluster': 0xfcc0, 'attribute': 0x0157, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'lookup': [['start_learning', 1]]},
]
HAND['fp300TrackDistance'] = [
    {'name': 'track_target_distance', 'kind': 'enumLookup', 'cluster': 0xfcc0, 'attribute': 0x0198, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'lookup': [['start_tracking_distance', 1]]},
]
# Detection zones of the presence radars: 0xFCC0 0x019A, an octet string of a two-byte prefix
# (0x0300 as upstream writes it) and a 24-zone mask of 0.25 m zones. lumi.ts
# `fp300DetectionRange` offers the mask itself; the FP310 (lumi devices `fp310DetectionRange`)
# reads it as the distance its low zones cover, 0 to 6 m.
HAND['fp300DetectionRange'] = [
    {'name': 'detection_range', 'kind': 'bits', 'cluster': 0xfcc0, 'attribute': 0x019a, 'type': 0x41,
     'manufacturer': LUMI, 'write': True, 'prefix': '0003', 'width': 3},
]
HAND['fp310DetectionRange'] = [
    {'name': 'detection_range', 'kind': 'reach', 'cluster': 0xfcc0, 'attribute': 0x019a, 'type': 0x41,
     'manufacturer': LUMI, 'write': True, 'prefix': '0003', 'width': 3, 'step': 0.25, 'unit': 'm'},
]
# lumi.ts `lumiT1MEffect`: the T1M ceiling light's RGB ring effect, 0xFCC0 0x051F on endpoint 1.
HAND['lumiT1MEffect'] = [
    {'name': 'effect', 'kind': 'enumLookup', 'cluster': 0xfcc0, 'attribute': 0x051f, 'type': 0x23,
     'manufacturer': LUMI, 'write': True,
     'lookup': [['flow1', 0], ['flow2', 1], ['fading', 2], ['hopping', 3], ['breathing', 4], ['rolling', 5]]},
]
# lumi.ts `lumiRGBEffectColors`: the colours of the lights' dynamic effects, 1 to 8 written to
# 0xFCC0 0x0523.
HAND['lumiRGBEffectColors'] = [
    {'name': 'effect_colors', 'kind': 'colors', 'max': 8, 'cluster': 0xfcc0, 'attribute': 0x0523, 'type': 0x41,
     'manufacturer': LUMI, 'write': True},
]
# lumi.ts `w500NtcSensor`: the W500's external NTC sensor, R25 in kΩ (0xFCC0 0x0315, uint32)
# and beta (0x0316, the 16-bit beta inside a non-integer float); a sensor type writes both,
# its presets using beta 3950 (float bytes 6e0f7745, chosen as upstream encodes it).
HAND['w500NtcSensor'] = [
    {'name': 'ntc_r25', 'kind': 'ntc', 'beta': False, 'cluster': 0xfcc0, 'attribute': 0x0315, 'type': 0x23,
     'manufacturer': LUMI, 'write': True, 'unit': 'kΩ'},
    {'name': 'ntc_beta', 'kind': 'ntc', 'beta': True, 'cluster': 0xfcc0, 'attribute': 0x0316, 'type': 0x39,
     'manufacturer': LUMI, 'write': True, 'unit': 'K'},
    {'name': 'ntc_sensor_type', 'kind': 'steps', 'cluster': 0xfcc0, 'attribute': 0x0315, 'type': 0x23,
     'manufacturer': LUMI, 'write': True,
     'options': [[name, None, [[0xfcc0, 0x0315, 0x23, f'{r25:02x}000000'], [0xfcc0, 0x0316, 0x39, '6e0f7745']]]
                 for name, r25 in (('ntc_10k', 10), ('ntc_50k', 50), ('ntc_100k', 100))]},
]
# lumi.ts `lumiSegmentColors` on the T1M ceiling light (CL-L02D): segment colours to 0xFCC0
# 0x0522, one write per colour. The strip's form needs its length and brightness and is not
# transcribed; models_from keeps the T1M only.
HAND['lumiSegmentColors'] = [
    {'name': 'segment_colors', 'kind': 'segments', 'max': 26, 'cluster': 0xfcc0, 'attribute': 0x0522, 'type': 0x41,
     'manufacturer': LUMI, 'write': True, 'models': ['CL-L02D']},
    # The T1 strip (LGYCDD01LM): 0xFCC0 0x0527 with its level and an 8-byte mask.
    {'name': 'segment_colors', 'kind': 'strip', 'effect': False, 'cluster': 0xfcc0, 'attribute': 0x0527,
     'type': 0x41, 'manufacturer': LUMI, 'write': True, 'models': ['LGYCDD01LM']},
]
# lumi.ts `lumiRGBEffectSegments`: the strip's effect segments as an 8-byte mask, 0xFCC0 0x0530.
HAND['lumiRGBEffectSegments'] = [
    {'name': 'effect_segments', 'kind': 'strip', 'effect': True, 'cluster': 0xfcc0, 'attribute': 0x0530,
     'type': 0x41, 'manufacturer': LUMI, 'write': True},
]
# lumi.ts `lumiBathroomHeaterT1` (ZNYB01LM): its packed uint64 state on 0xFCC0 0x024F (target
# and current temperature in hundredths, control byte, fan byte), prompt-tone mute (0x0256) and
# its hours (0x0257, minutes), constant-temperature mode (0x02BE) and night light (0x0518 bit 0,
# 0 on).
BATH_WRITES = {'current_heating_setpoint', 'operating_mode', 'system_mode', 'fan_mode', 'swing_mode'}
HAND['lumiBathroomHeaterT1'] = [
    {'name': name, 'kind': 'bath', 'field': index, 'cluster': 0xfcc0, 'attribute': 0x024f, 'type': 0x27,
     'manufacturer': LUMI, 'write': name in BATH_WRITES,
     **({'unit': '°C'} if 'temperature' in name or 'setpoint' in name else {})}
    for index, name in enumerate(['current_heating_setpoint', 'local_temperature', 'operating_mode', 'system_mode',
                                  'running_state', 'heater_power', 'fan_mode', 'swing_mode'])
] + [
    {'name': 'mute_prompt_tone', 'kind': 'binary', 'cluster': 0xfcc0, 'attribute': 0x0256, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'on': ['ON', 1], 'off': ['OFF', 0]},
    {'name': 'mute_prompt_start_time', 'kind': 'minutes', 'end': False, 'cluster': 0xfcc0, 'attribute': 0x0257,
     'type': 0x23, 'manufacturer': LUMI, 'write': True},
    {'name': 'mute_prompt_end_time', 'kind': 'minutes', 'end': True, 'cluster': 0xfcc0, 'attribute': 0x0257,
     'type': 0x23, 'manufacturer': LUMI, 'write': True},
    {'name': 'constant_temperature_mode', 'kind': 'binary', 'cluster': 0xfcc0, 'attribute': 0x02be, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'on': ['ON', 1], 'off': ['OFF', 0]},
    {'name': 'night_light_mode', 'kind': 'binary', 'cluster': 0xfcc0, 'attribute': 0x0518, 'type': 0x23,
     'manufacturer': LUMI, 'write': True, 'on': ['ON', 0], 'off': ['OFF', 1]},
]
# Framed hub messages to 0xFCC0 0xFFF2. lumi.ts `lumiExternalSensor`: the display sensor (read
# from 0x0172) and the external temperature and humidity values; the W100's `w100_mode` and
# `w100_pmtsd` (thermostat mode and the hub-held power, mode, setpoint, fan speed and D field).
def frame(name, field, attribute=0xfff2, kind=0x41, **more):
    return {'name': name, 'kind': 'frame', 'field': field, 'cluster': 0xfcc0, 'attribute': attribute, 'type': kind,
            'manufacturer': LUMI, 'write': True, **more}


HAND['lumiExternalSensor'] = [
    frame('sensor', 0, attribute=0x0172, kind=0x20),
    frame('external_temperature', 1, unit='°C'),
    frame('external_humidity', 2, unit='%'),
]
HAND_FZ['w100_specific'] = [
    frame('thermostat_mode', 3),
    frame('system_mode', 4),
    frame('occupied_heating_setpoint', 5, unit='°C'),
    frame('fan_mode', 6),
    frame('unused', 7),
]
# The Lumi message protocol on 0xFCC0 0xFFF1 (lumi.ts `lumi_feeder` and `lumi_toilet`): each
# setting or reading is a 32-bit code, a width and its value; names written in lower case.
def message(name, code, width, lookup=(), write=True):
    return {'name': name, 'kind': 'message', 'code': code, 'width': width, 'lookup': [list(p) for p in lookup],
            'cluster': 0xfcc0, 'attribute': 0xfff1, 'type': 0x41, 'manufacturer': LUMI, 'write': write}


ON_OFF_WORDS = [['OFF', 0], ['ON', 1]]
HAND_FZ['lumi_feeder'] = [
    message('feed', 0x04150055, 1, [['feed', 1]]),
    message('feeding_source', 0x041502bc, 0xfe, [['schedule', 0], ['manual', 1], ['remote', 2]], write=False),
    message('feeding_size', 0x041502bc, 0xff, write=False),
    message('portions_per_day', 0x0d680055, 2, write=False),
    message('weight_per_day', 0x0d690055, 4, write=False),
    message('error', 0x0d0b0055, 1, [['false', 0], ['true', 1]], write=False),
    message('schedule', 0x080008c8, 0xfd),
    message('led_indicator', 0x04170055, 1, ON_OFF_WORDS),
    message('child_lock', 0x04160055, 1, [['UNLOCK', 0], ['LOCK', 1]]),
    message('mode', 0x04180055, 1, [['manual', 0], ['schedule', 1]]),
    message('serving_size', 0x0e5c0055, 4),
    message('portion_weight', 0x0e5f0055, 4),
]
LEVELS = lambda names: [[n, i] for i, n in enumerate(names)]
TEMPERATURES = LEVELS(['off', 'temp_31c', 'temp_33c', 'temp_35c', 'temp_37c', 'temp_39c'])
STRENGTH = LEVELS(['back', 'slightly_back', 'middle', 'slightly_front', 'front'])
HAND_FZ['lumi_toilet'] = [
    message('lid_switch', 0x04030055, 1, [['CLOSE', 0], ['OPEN', 1]]),
    message('seat_switch', 0x04040055, 1, [['CLOSE', 0], ['OPEN', 1]]),
    message('night_light', 0x04200055, 1, ON_OFF_WORDS),
    message('seat_temp', 0x0e2f0055, 4, TEMPERATURES),
    message('cleaning_mode', 0x0e300055, 4, LEVELS(['stop', 'rear', 'rear_moving', 'female', 'female_moving', 'child'])),
    message('nozzle_position', 0x0e340055, 4, STRENGTH),
    message('water_pressure', 0x0e330055, 4, LEVELS(['weak', 'slightly_weak', 'middle', 'slightly_strong', 'strong'])),
    message('water_temp', 0x0e320055, 4, TEMPERATURES),
    message('dryer_temp', 0x0e350055, 4, LEVELS(['off', 'normal', 'low', 'mid_low', 'middle', 'mid_high', 'high'])),
    message('nozzle_clean', 0x0e270055, 4, LEVELS(['off', 'auto', 'manual'])),
    message('occupancy_status', 0x03010055, 1, [['false', 0], ['true', 1]], write=False),
    message('stop_button', 0x04010055, 1, [['stop', 1]]),
    message('flush_big', 0x04070055, 1, [['flush', 1]]),
    message('flush_small', 0x04020055, 1, [['flush', 1]]),
    message('foam_shield', 0x04190055, 1, [['shield', 0]]),
    message('foot_sensor_switch', 0x041a0055, 1, ON_OFF_WORDS),
    message('auto_flush_after_leave', 0x041f0055, 1, [['ON', 0], ['OFF', 1]]),
    message('beeper_switch', 0x04220055, 1, [['ON', 0], ['OFF', 1]]),
    message('child_seat_mode', 0x04240055, 1, ON_OFF_WORDS),
    message('pre_mist_switch', 0x04250055, 1, ON_OFF_WORDS),
    message('auto_foam_on_sit', 0x04420055, 1, ON_OFF_WORDS),
    message('auto_foam_on_leave', 0x04430055, 1, ON_OFF_WORDS),
]
# lumi.ts `lumiLedDisabledNightTime`: the hours the LED stays off, 0xFCC0 0x023E as a uint32 of
# start hour, start minute, end hour and end minute bytes.
HAND['lumiLedDisabledNightTime'] = [
    {'name': f'schedule_{end}_time', 'kind': 'clock', 'end': end == 'end', 'cluster': 0xfcc0, 'attribute': 0x023e,
     'type': 0x23, 'manufacturer': LUMI, 'write': True}
    for end in ('start', 'end')
]
# lumi.ts `lumiCurtainReverse`: Window Covering Mode bit 0 (motor direction reversed), a standard
# attribute the cover capability does not expose.
HAND['lumiCurtainReverse'] = [
    {'name': 'reverse_direction', 'kind': 'binary', 'cluster': 0x0102, 'attribute': 0x0017, 'type': 0x18,
     'manufacturer': None, 'write': True, 'on': ['true', 1], 'off': ['false', 0]},
]
# lumi.ts `lumiOffOnDuration`: Level Control On Transition Time in tenths of a second, a
# standard attribute the dimmer profiles do not otherwise expose.
HAND['lumiOffOnDuration'] = [
    {'name': 'off_on_duration', 'kind': 'numeric', 'cluster': 0x0008, 'attribute': 0x0012, 'type': 0x21,
     'manufacturer': None, 'write': True, 'scale': 10.0, 'unit': 's', 'valueMin': 0.0, 'valueMax': 10.0},
]
# lumi.ts `lumi_trv` (and its toZigbee writes): radiator valve settings and state on 0xFCC0.
HAND_FZ['lumi_trv'] = [
    {'name': 'system_mode', 'kind': 'enumLookup', 'cluster': 0xfcc0, 'attribute': 0x0271, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'lookup': [['off', 0], ['heat', 1]]},
    {'name': 'preset', 'kind': 'enumLookup', 'cluster': 0xfcc0, 'attribute': 0x0272, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'lookup': [['manual', 0], ['auto', 1], ['away', 2]]},
    {'name': 'window_detection', 'kind': 'binary', 'cluster': 0xfcc0, 'attribute': 0x0273, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'on': ['true', 1], 'off': ['false', 0]},
    {'name': 'valve_detection', 'kind': 'binary', 'cluster': 0xfcc0, 'attribute': 0x0274, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'on': ['true', 1], 'off': ['false', 0]},
    {'name': 'child_lock', 'kind': 'binary', 'cluster': 0xfcc0, 'attribute': 0x0277, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'on': ['LOCK', 1], 'off': ['UNLOCK', 0]},
    {'name': 'away_preset_temperature', 'kind': 'numeric', 'cluster': 0xfcc0, 'attribute': 0x0279, 'type': 0x23,
     'manufacturer': LUMI, 'write': True, 'scale': 100.0, 'unit': '°C', 'precision': 1},
    {'name': 'schedule', 'kind': 'binary', 'cluster': 0xfcc0, 'attribute': 0x027d, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'on': ['true', 1], 'off': ['false', 0]},
    {'name': 'window_open', 'kind': 'binary', 'cluster': 0xfcc0, 'attribute': 0x027a, 'type': 0x20,
     'manufacturer': LUMI, 'write': False, 'on': ['true', 1], 'off': ['false', 0]},
    {'name': 'calibrated', 'kind': 'binary', 'cluster': 0xfcc0, 'attribute': 0x027b, 'type': 0x20,
     'manufacturer': LUMI, 'write': False, 'on': ['true', 1], 'off': ['false', 0]},
    {'name': 'battery', 'kind': 'numeric', 'cluster': 0xfcc0, 'attribute': 0x040a, 'type': 0x20,
     'manufacturer': LUMI, 'write': False, 'unit': '%'},
    {'name': 'valve_alarm', 'kind': 'binary', 'cluster': 0xfcc0, 'attribute': 0x0275, 'type': 0x20,
     'manufacturer': LUMI, 'write': False, 'on': ['true', 1], 'off': ['false', 0]},
    {'name': 'calibrate', 'kind': 'steps', 'cluster': 0xfcc0, 'attribute': 0x0270, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'options': [['calibrate', None, [[0xfcc0, 0x0270, 0x20, '01']]]]},
    # The temperature source (read from 0x027E) binds the gateway's fictive sensor with framed
    # messages; the external temperature is the external-sensor value frame; the schedule is
    # the 26-byte octet string at 0x0276.
    frame('sensor', 10, attribute=0x027e, kind=0x20),
    frame('external_temperature_input', 1, unit='°C'),
    frame('schedule_settings', 11, attribute=0x0276, kind=0x41),
]
# develco.ts `readGenBasicPrimaryVersions`: Develco and frient firmware keeps its versions in
# Basic 0x8000 (software, octet string read as its bytes joined with dots) and 0x8020
# (hardware, its bytes' digits as one number) with the Develco code 0x1015, read at setup.
HAND['readGenBasicPrimaryVersions'] = [
    {'name': 'software_build_id', 'kind': 'version', 'digits': False, 'cluster': 0x0000, 'attribute': 0x8000,
     'type': 0x41, 'manufacturer': 0x1015, 'write': False},
    {'name': 'hardware_version', 'kind': 'version', 'digits': True, 'cluster': 0x0000, 'attribute': 0x8020,
     'type': 0x41, 'manufacturer': 0x1015, 'write': False},
]
# orvibo.ts `orviboSwitchPowerOnBehavior`: the wall switches' start-up state in 0xFF00 0x0001
# (`clusterManuSpecificOrviboPowerOnBehavior`), 1 off and 2 previous.
HAND['orviboSwitchPowerOnBehavior'] = [
    {'name': 'power_on_behavior', 'kind': 'enumLookup', 'cluster': 0xff00, 'attribute': 0x0001, 'type': 0x20,
     'manufacturer': None, 'write': True, 'lookup': [['off', 1], ['previous', 2]]},
]
# nodon.ts `nodonPilotWire(true)`: the pilot wire heating mode in NodOn's cluster 0xFC00 0x0000
# (code 0x128B), reported every 1-3,600 s and set with the cluster's command 0x00 (`setMode`,
# the mode as uint8).
HAND['nodonPilotWire'] = [
    {'name': 'pilot_wire_mode', 'kind': 'command', 'command': 0x00, 'prefix': '', 'width': 1, 'repeat': 1,
     'suffix': '', 'maximum': 0, 'read': True, 'cluster': 0xfc00, 'attribute': 0x0000, 'type': 0x20,
     'manufacturer': 0x128b, 'write': True, 'reporting': [1, 3600, 0],
     'lookup': [['off', 0], ['comfort', 1], ['eco', 2], ['frost_protection', 3], ['comfort_-1', 4], ['comfort_-2', 5]]},
]
# Literal arguments of hand-transcribed helpers that the transcription is (every other argument
# is skipped): the pilot wire reporting flag every NodOn call sets.
HAND_ARGUMENTS = {'nodonPilotWire': {'true'}}

# sonoff.ts `detachRelayModeControl(relayCount)`: customClusterEwelink (0xFC11, no manufacturer
# code) attribute `detachRelayMode2` (0x0019, bitmap8), outlet n on bit n - 1, ENABLE or
# DISABLE; the call's count takes the first outlets.
SONOFF_EWELINK = 0xfc11
HAND['detachRelayModeControl'] = [
    {'name': f'detach_relay_outlet{n}', 'kind': 'mask_bit', 'cluster': SONOFF_EWELINK, 'attribute': 0x0019, 'type': 0x18,
     'manufacturer': None, 'write': True, 'bit': n - 1, 'on': 'ENABLE', 'off': 'DISABLE'} for n in (1, 2, 3)]
COUNTED = {'detachRelayModeControl'}
# sonoff.ts `inchingControlSet(args = {}, maxTime = 3599.5)`: the eWeLink protocol command
# (`protocolData`, 0x01, with the COOLKIT code 0x1286) carries a channel's inching flag, time in
# half seconds and mode; the device does not report them. Per named endpoint with
# `endpointNames`, where l2 is channel 1.
COOLKIT = 0x1286


def ewelink_inching(max_seconds, suffix='', channel=0, endpoint=None):
    fields = (('inching_control', 0, {}), ('inching_time', 1, {'unit': 's'}), ('inching_mode', 2, {}))
    return [{'name': f'{name}{suffix}', 'kind': 'ewelink_inching', 'cluster': SONOFF_EWELINK, 'attribute': 0xffff,
             'type': 0x20, 'manufacturer': COOLKIT, 'write': True, 'field': field, 'channel': channel,
             'max_half_seconds': round(max_seconds * 2), **extra,
             **({'endpoint': endpoint, 'endpoint_name': suffix[1:]} if suffix else {})}
            for name, field, extra in fields]


def inching_call(inner, ids):
    """`inchingControlSet(...)` arguments as setting entries, or None when not transcribed."""
    m = re.fullmatch(r'(?:\{\s*(?:endpointNames:\s*(\[[^\]]*\])\s*,?\s*)?\}\s*(?:,\s*([\d.]+)\s*)?)?', inner)
    if not m:
        return None
    max_seconds = float(m.group(2)) if m.group(2) else 3599.5
    if not m.group(1):
        return ewelink_inching(max_seconds)
    names = strings(m.group(1))
    if not names or any(n not in ids for n in names):
        return None
    return [e for n in names for e in ewelink_inching(max_seconds, f'_{n}', 1 if n == 'l2' else 0, ids[n])]
# lumi.ts `lumiCommandMode`: buttons send commands (for direct binding) or events, in 0xFCC0
# 0x0009 on endpoint 1 with the Lumi code.
HAND['lumiCommandMode'] = [
    {'name': 'operation_mode', 'kind': 'enumLookup', 'cluster': 0xfcc0, 'attribute': 0x0009, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'lookup': [['command', 0], ['event', 1]]},
]

def lumi(name, kind, attribute, kind_type, **more):
    return {'name': name, 'kind': kind, 'cluster': 0xfcc0, 'attribute': attribute, 'type': kind_type,
            'manufacturer': LUMI, 'write': True, **more}


ON_OFF = {'on': ['true', 1], 'off': ['false', 0]}


def basic_frames(name, on, off, models):
    # Older plugs and relays: fixed Basic 0xFFF0 octet strings with the Lumi code, one write
    # per frame (lumi.ts `lumi_switch_power_outage_memory`, `lumi_led_disabled_night`, `lumi_auto_off`).
    return {'name': name, 'kind': 'frames', 'cluster': 0x0000, 'attribute': 0xfff0, 'type': 0x41,
            'manufacturer': LUMI, 'write': True, 'on_frames': on, 'off_frames': off, 'models': models}
# lumi.ts `lumi_smart_panel_ZNCJMB14LM`: the S1 smart panel's display settings on 0xFCC0 and
# its three switch labels (icon and text) on 0x0223-0x0225.
BOOL = {'on': ['true', 1], 'off': ['false', 0]}
HAND_FZ['lumi_smart_panel_ZNCJMB14LM'] = [
    lumi('theme', 'enumLookup', 0x0215, 0x20, lookup=[['classic', 0], ['concise', 1]]),
    lumi('screen_saver_style', 'enumLookup', 0x0214, 0x20, lookup=[['classic', 1], ['analog clock', 2]]),
    lumi('standby_enabled', 'binary', 0x0213, 0x10, **BOOL),
    lumi('beep_volume', 'enumLookup', 0x0212, 0x20, lookup=[['mute', 0], ['low', 1], ['medium', 2], ['high', 3]]),
    lumi('lcd_brightness', 'numeric', 0x0211, 0x20, unit='%'),
    lumi('available_switches', 'enumLookup', 0x022b, 0x20,
         lookup=[['none', 0], ['1', 1], ['2', 2], ['1 and 2', 3], ['3', 4], ['1 and 3', 5], ['2 and 3', 6], ['all', 7]]),
    lumi('font_size', 'enumLookup', 0x0217, 0x20, lookup=[['small', 3], ['medium', 4], ['large', 5]]),
    lumi('homepage', 'enumLookup', 0x0219, 0x20, lookup=[['scene', 0], ['feel', 1], ['thermostat', 2], ['switch', 3]]),
    lumi('language', 'enumLookup', 0x0210, 0x20, lookup=[['chinese', 0], ['english', 1]]),
    lumi('standby_time', 'numeric', 0x0216, 0x23, unit='s'),
    lumi('lcd_auto_brightness_enabled', 'binary', 0x0218, 0x10, **BOOL),
    lumi('screen_saver_enabled', 'binary', 0x0221, 0x10, **BOOL),
    lumi('standby_lcd_brightness', 'numeric', 0x0222, 0x20, unit='%'),
] + [
    {'name': f'switch_{n}_{part}', 'kind': 'label', 'text': part == 'text', 'cluster': 0xfcc0,
     'attribute': 0x0222 + n, 'type': 0x41, 'manufacturer': LUMI, 'write': True}
    for n in (1, 2, 3) for part in ('icon', 'text')
]
# The W600 radiator thermostat (WT-A03E): system mode as heating on/off (0x0271) with its
# schedule (0x027D), presets (0x0311), the standard setpoint hold duration, valve position
# (0x0360, float) and the running state it gives (lumi.ts `w600Thermostat`, `w600Schedule`,
# `w600ValvePosition`). Its heartbeat window and valve-alarm flags are decoded in src/vendor.rs.
HAND['w600Thermostat'] = [
    {'name': 'system_mode', 'kind': 'steps', 'cluster': 0xfcc0, 'attribute': 0x0271, 'type': 0x20,
     'manufacturer': LUMI, 'write': True,
     'options': [['off', None, [[0xfcc0, 0x0271, 0x20, '00'], [0xfcc0, 0x027d, 0x20, '00']]],
                 ['heat', None, [[0xfcc0, 0x0271, 0x20, '01'], [0xfcc0, 0x027d, 0x20, '00']]],
                 ['auto', None, [[0xfcc0, 0x0271, 0x20, '01'], [0xfcc0, 0x027d, 0x20, '01']]]]},
    lumi('preset', 'enumLookup', 0x0311, 0x20,
         lookup=[['home', 1], ['away', 2], ['sleep', 3], ['vacation', 5], ['wind_down', 6]]),
    {'name': 'temperature_setpoint_hold_duration', 'kind': 'numeric', 'cluster': 0x0201, 'attribute': 0x0024,
     'type': 0x21, 'manufacturer': None, 'write': True, 'unit': 'min'},
    {'name': 'running_state', 'kind': 'running', 'cluster': 0xfcc0, 'attribute': 0x0360, 'type': 0x39,
     'manufacturer': LUMI, 'write': False},
]
# lumi.ts `w600ExternalTempSensor`: the temperature source (0xFCC0 0x0280) and the external
# temperature the gateway forwards through sensor-binding frames on 0xFFF2.
HAND['w600ExternalTempSensor'] = [
    {'name': 'sensor', 'kind': 'frame', 'field': 8, 'cluster': 0xfcc0, 'attribute': 0x0280, 'type': 0x20,
     'manufacturer': LUMI, 'write': True},
    {'name': 'external_temperature_input', 'kind': 'frame', 'field': 9, 'cluster': 0xfcc0, 'attribute': 0xfff2,
     'type': 0x41, 'manufacturer': LUMI, 'write': True, 'unit': '°C'},
]
HAND['w600Schedule'] = [lumi('schedule', 'binary', 0x027d, 0x20, on=['true', 1], off=['false', 0])]
HAND['w600ValvePosition'] = [lumi('position', 'numeric', 0x0360, 0x39, write=False, unit='%', precision=2)]
# Legacy lumi.ts toZigbee converters that write one setting, transcribed with their attribute,
# type and values (0xFCC0 with the Lumi code unless noted). `models` restricts an entry to the
# upstream models the converter writes that way; `models_from` reads that list from the
# converter's first model list in the pinned source. Read-only converters (`convertGet` only)
# need no entry: the heartbeat and attribute reports carry those values.
HAND_TZ = {
    'lumi_switch_power_outage_memory': [
        lumi('power_outage_memory', 'binary', 0x0201, 0x10, **ON_OFF, models_from='lumi_switch_power_outage_memory'),
        basic_frames('power_outage_memory', ['aa8005d147070110' '01', 'aa8003d3070801'],
                     ['aa8005d147090110' '00', 'aa8003d3070a01'], ['ZNCZ02LM', 'QBCZ11LM', 'LLKZMK11LM', 'QBKG11LM']),
        basic_frames('power_outage_memory', ['aa8005d147000110' '01'], ['aa8005d147010110' '00'], ['ZNCZ11LM', 'ZNCZ12LM']),
    ],
    'lumi_led_disabled_night': [
        lumi('led_disabled_night', 'binary', 0x0203, 0x10, **ON_OFF, models_from='lumi_led_disabled_night'),
        basic_frames('led_disabled_night', ['aa8005d147000310' '00'], ['aa8005d147010310' '01'], ['ZNCZ11LM']),
    ],
    'lumi_auto_off': [
        lumi('auto_off', 'binary', 0x0202, 0x10, **ON_OFF, models_from='lumi_auto_off'),
        basic_frames('auto_off', ['aa8005d147000210' '01'], ['aa8005d147010210' '00'], ['ZNCZ11LM']),
    ],
    'lumi_flip_indicator_light': [lumi('flip_indicator_light', 'binary', 0x00f0, 0x20, on=['ON', 1], off=['OFF', 0])],
    'lumi_overload_protection': [lumi('overload_protection', 'numeric', 0x020b, 0x39, unit='W')],
    'lumi_motion_sensitivity': [lumi('motion_sensitivity', 'enumLookup', 0x010c, 0x20,
                                     lookup=[['low', 1], ['medium', 2], ['high', 3]])],
    'lumi_switch_type': [lumi('switch_type', 'enumLookup', 0x000a, 0x20, lookup=[['toggle', 1], ['momentary', 2]])],
    'lumi_socket_button_lock': [lumi('button_lock', 'binary', 0x0200, 0x20, on=['ON', 0], off=['OFF', 1])],
    'lumi_detection_interval': [lumi('detection_interval', 'numeric', 0x0102, 0x20, unit='s')],
    'lumi_linkage_alarm': [lumi('linkage_alarm', 'binary', 0x014b, 0x20, **ON_OFF)],
    'lumi_trigger_indicator': [lumi('trigger_indicator', 'binary', 0x0152, 0x20, **ON_OFF)],
    'lumi_heartbeat_indicator': [lumi('heartbeat_indicator', 'binary', 0x013c, 0x20, **ON_OFF)],
    'lumi_gas_sensitivity': [lumi('gas_sensitivity', 'enumLookup', 0x010c, 0x20, lookup=[['15%LEL', 1], ['10%LEL', 2]])],
    'lumi_detection_period': [lumi('detection_period', 'numeric', 0x0000, 0x21, unit='s')],
    'lumi_detection_distance': [lumi('detection_distance', 'enumLookup', 0x010c, 0x20,
                                     lookup=[['10mm', 1], ['20mm', 2], ['30mm', 3]])],
    'lumi_approach_distance': [lumi('approach_distance', 'enumLookup', 0x0146, 0x20,
                                    lookup=[['far', 0], ['medium', 1], ['near', 2]])],
    'lumi_switch_mode_switch': [lumi('mode_switch', 'enumLookup', 0x0004, 0x21,
                                     lookup=[['anti_flicker_mode', 4], ['quick_mode', 1]])],
    'lumi_switch_click_mode': [
        lumi('click_mode', 'enumLookup', 0x0286, 0x20, lookup=[['fast', 1], ['multi', 2]],
             models=['ZNQBKG38LM', 'ZNQBKG39LM', 'ZNQBKG40LM', 'ZNQBKG41LM']),
        lumi('click_mode', 'enumLookup', 0x0125, 0x20, lookup=[['fast', 1], ['multi', 2]],
             not_models=['ZNQBKG38LM', 'ZNQBKG39LM', 'ZNQBKG40LM', 'ZNQBKG41LM']),
    ],
    'lumi_button_switch_mode': [lumi('button_switch_mode', 'enumLookup', 0x0226, 0x20,
                                     lookup=[['relay', 0], ['relay_and_usb', 1]])],
    'lumi_monitoring_mode': [lumi('monitoring_mode', 'enumLookup', 0x0144, 0x20,
                                  lookup=[['undirected', 0], ['left_right', 1]])],
    'lumi_operation_mode_opple': [lumi('operation_mode', 'enumLookup', 0x0009, 0x20,
                                       lookup=[['command', 0], ['event', 1]])],
    'lumi_switch_operation_mode_opple': [lumi('operation_mode', 'enumLookup', 0x0200, 0x20,
                                              lookup=[['control_relay', 1], ['decoupled', 0]], per_endpoint=True)],
    # Basic 0xFF0D and IAS Zone 0xFFF1 with the Lumi code.
    'lumi_vibration_sensitivity': [{**lumi('sensitivity', 'enumLookup', 0xff0d, 0x20,
                                            lookup=[['low', 0x15], ['medium', 0x0b], ['high', 0x01]]), 'cluster': 0x0000}],
    'lumi_sensitivity': [{**lumi('sensitivity', 'enumLookup', 0xfff1, 0x23,
                                 lookup=[['low', 0x04010000], ['medium', 0x04020000], ['high', 0x04030000]]),
                          'cluster': 0x0500}],
    # Smoke and gas detector self-test: 0xFCC0 0x0127, or IAS Zone 0xFFF1 on the older models.
    'lumi_selftest': [
        lumi('selftest', 'binary', 0x0127, 0x10, on=['true', 1], off=['false', 0],
             not_models=['JTYJ-GD-01LM/BW', 'JTQJ-BF-01LM/BW']),
        {**lumi('selftest', 'enumLookup', 0xfff1, 0x23, lookup=[['start', 0x03010000]],
                models=['JTYJ-GD-01LM/BW', 'JTQJ-BF-01LM/BW']), 'cluster': 0x0500},
    ],
    # Curtain motor calibration (0x0407: start, end, reset) and hook lock (0x0427).
    'lumi_curtain_limits_calibration': [lumi('limits_calibration', 'enumLookup', 0x0407, 0x20,
                                             lookup=[['start', 1], ['end', 2], ['reset', 0]])],
    'lumi_curtain_hand_open': [lumi('hand_open', 'binary', 0x0401, 0x10, on=['true', 0], off=['false', 1])],
    'lumi_curtain_reverse': [lumi('reverse_direction', 'binary', 0x0400, 0x10, on=['true', 1], off=['false', 0])],
    'lumi_curtain_hooks_lock': [lumi('hooks_lock', 'binary', 0x0427, 0x20, on=['LOCK', 1], off=['UNLOCK', 0])],
    # Binary Output 0xFF06 with the Lumi code.
    'lumi_interlock': [{**lumi('interlock', 'binary', 0xff06, 0x10, **ON_OFF), 'cluster': 0x0010}],
}
# The decoupled mode of older wall switches whose definitions only write it (QBKG23LM).
HAND_TZ['lumi_switch_operation_mode_basic'] = [dict(e) for e in HAND_FZ['lumi_operation_mode_basic']]
# lumi.ts `lumi_curtain_options` on the ZNCLDJ12LM: reverse direction (Basic 0xFF28) and hand
# open (Basic 0xFF29, written inverted). The ZNCLDJ11LM's combined payload is not transcribed.
HAND_TZ['lumi_curtain_options'] = [
    {'name': 'reverse_direction', 'kind': 'binary', 'cluster': 0x0000, 'attribute': 0xff28, 'type': 0x10,
     'manufacturer': LUMI, 'write': True, 'on': ['true', 1], 'off': ['false', 0], 'models': ['ZNCLDJ12LM']},
    {'name': 'hand_open', 'kind': 'binary', 'cluster': 0x0000, 'attribute': 0xff29, 'type': 0x10,
     'manufacturer': LUMI, 'write': True, 'on': ['true', 0], 'off': ['false', 1], 'models': ['ZNCLDJ12LM']},
]


def curtain_frames(reverse=False, hand_open=True, reset=False):
    # The ZNCLDJ11LM's combined options frame to Basic 0x0401 (char string with the Lumi code),
    # sent twice: limits reset (1) or kept (2), reverse, hand open (inverted); then 8 in its
    # place for the hand-open setting. Settings not given take upstream's defaults.
    frame = lambda first: '00%02x00%02x04%02x12' % (first, int(reverse), int(not hand_open))
    return [frame(1 if reset else 2), frame(8)]


def curtain_option(name, on, off):
    return {'name': name, 'kind': 'frames', 'cluster': 0x0000, 'attribute': 0x0401, 'type': 0x42,
            'manufacturer': LUMI, 'write': True, 'on_frames': on, 'off_frames': off, 'models': ['ZNCLDJ11LM']}


HAND_TZ['lumi_curtain_options'] += [
    curtain_option('reverse_direction', curtain_frames(reverse=True), curtain_frames()),
    curtain_option('hand_open', curtain_frames(), curtain_frames(hand_open=False)),
    curtain_option('reset_limits', curtain_frames(reset=True), curtain_frames()),
]


def buzzer(attribute, **scope):
    # lumi.ts `lumi_buzzer`: mute or sound the alarm with a command value in 0xFCC0 0x013E
    # (JY-GZ-01AQ) or 0x013F (gas detectors), then the manual-mute flag 0x0126.
    return {'name': 'buzzer', 'kind': 'steps', 'cluster': 0xfcc0, 'attribute': attribute, 'type': 0x23,
            'manufacturer': LUMI, 'write': True, **scope,
            'options': [['mute', None, [[0xfcc0, attribute, 0x23, '003c0000'], [0xfcc0, 0x0126, 0x20, '01']]],
                        ['alarm', None, [[0xfcc0, attribute, 0x23, '013c0000'], [0xfcc0, 0x0126, 0x20, '00']]]]}


# lumi.ts `lumi_dimmer_mode` (ZNDDMK11LM): the mode in 0xFCC0 0x0509 (rgbw 3, dual_ct 1),
# then the dimming channels in 0x050F (one for RGBW, both for dual colour temperature).
HAND_TZ['lumi_dimmer_mode'] = [
    {'name': 'dimmer_mode', 'kind': 'steps', 'cluster': 0xfcc0, 'attribute': 0x0509, 'type': 0x23,
     'manufacturer': LUMI, 'write': True,
     'options': [['rgbw', 3, [[0xfcc0, 0x0509, 0x23, '03000000'], [0xfcc0, 0x050f, 0x23, '01000000']]],
                 ['dual_ct', 1, [[0xfcc0, 0x0509, 0x23, '01000000'], [0xfcc0, 0x050f, 0x23, '03000000']]]]},
]
# lumi.ts `lumi_reset_nopresence_status` (FP1): a reset written as 1 to 0xFCC0 0x0157.
HAND_TZ['lumi_reset_nopresence_status'] = [
    {'name': 'reset_nopresence_status', 'kind': 'steps', 'cluster': 0xfcc0, 'attribute': 0x0157, 'type': 0x20,
     'manufacturer': LUMI, 'write': True, 'options': [['reset', None, [[0xfcc0, 0x0157, 0x20, '01']]]]},
]
# lumi.ts `lumi_cube_operation_mode` (CTP-R01): 0xFCC0 0x0148, written while the cube is
# awake (the daemon resends a failed write when the cube next reports).
HAND_TZ['lumi_cube_operation_mode'] = [lumi('operation_mode', 'enumLookup', 0x0148, 0x20,
                                            lookup=[['action_mode', 0], ['scene_mode', 1]])]
HAND_TZ['lumi_buzzer'] = [buzzer(0x013e, models=['JY-GZ-01AQ']), buzzer(0x013f, not_models=['JY-GZ-01AQ'])]
# lumi.ts `lumi_curtain_limits_calibration_ZNCLDJ14LM`: 0xFCC0 0x0402 reads calibrated (1) or
# not; recalibrate clears it, and open and close move to a limit through Multistate Output
# present value (uint16), all with the Lumi code. Upstream's calibrated choice writes nothing.
HAND_TZ['lumi_curtain_limits_calibration_ZNCLDJ14LM'] = [
    {'name': 'limits_calibration', 'kind': 'steps', 'cluster': 0xfcc0, 'attribute': 0x0402, 'type': 0x10,
     'manufacturer': LUMI, 'write': True,
     'options': [['calibrated', 1, []], ['recalibrate', 0, [[0xfcc0, 0x0402, 0x10, '00']]],
                 ['open', None, [[0x0013, 0x0055, 0x21, '0100']]], ['close', None, [[0x0013, 0x0055, 0x21, '0000']]]]},
]
# Read-only legacy converters: the values arrive in reports.
READ_ONLY_TZ = {'lumi_power', 'lumi_presence', 'lumi_density', 'lumi_buzzer_manual', 'lumi_alarm', 'lumi_state',
                'lumi_power_outage_count', 'lumi_curtain_hooks_state', 'lumi_curtain_battery_voltage',
                'lumi_curtain_battery', 'lumi_curtain_charging_status'}

# Device files' own converters of one setting each, transcribed with their attribute, type and
# values. A toZigbee converter without a fromZigbee converter for its attribute makes the setting
# write-only (`read` false): upstream writes it and returns the written value as state without
# ever decoding the attribute, so zeesm neither reads it nor reports a value for it.
WRITE_ONLY = {'read': False}
HAND_TZ.update({
    # schneider_electric.ts `lift_duration`: Window Covering 0xE000 (uint16, seconds), Schneider code.
    'lift_duration': [{'name': 'lift_duration', 'kind': 'numeric', 'cluster': 0x0102, 'attribute': 0xe000, 'type': 0x21,
                       'manufacturer': CODES['SCHNEIDER_ELECTRIC'], 'write': True, 'unit': 's', **WRITE_ONLY}],
    # tuya.ts `TS030F_border`: the blind controller's limits, 0xE001 0xE001 (enum8).
    'TS030F_border': [{'name': 'border', 'kind': 'enumLookup', 'cluster': 0xe001, 'attribute': 0xe001, 'type': 0x30,
                       'manufacturer': None, 'write': True, **WRITE_ONLY,
                       'lookup': [['up', 0], ['down', 1], ['up_delete', 2], ['down_delete', 3]]}],
    # tuya.ts `TS0210_sensitivity`: IAS Zone CurrentZoneSensitivityLevel (uint8), 0 most sensitive.
    'TS0210_sensitivity': [{'name': 'sensitivity', 'kind': 'numeric', 'cluster': 0x0500, 'attribute': 0x0013,
                            'type': 0x20, 'manufacturer': None, 'write': True, **WRITE_ONLY}],
    # muller_licht.ts `tint_scene`: the scene number written to Basic 0x4005 (uint8) with the Müller
    # Licht code, which recalls the scene on the light.
    'tint_scene': [{'name': 'tint_scene', 'kind': 'numeric', 'cluster': 0x0000, 'attribute': 0x4005, 'type': 0x20,
                    'manufacturer': CODES['MUELLER_LICHT_INTERNATIONAL_INC'], 'write': True, **WRITE_ONLY}],
    # jxuan.ts `SPZ01_power_outage_memory`: On/Off 0x2000 (uint8), 1 restores the relay.
    'SPZ01_power_outage_memory': [{'name': 'power_outage_memory', 'kind': 'binary', 'cluster': 0x0006,
                                   'attribute': 0x2000, 'type': 0x20, 'manufacturer': None, 'write': True,
                                   'on': ['true', 1], 'off': ['false', 0], **WRITE_ONLY}],
    # stelpro.ts `peak_demand_event_icon`: the hours to show the peak demand icon, kept in seconds in
    # Thermostat 0x4105 (uint16; 18.2 hours at most).
    'peak_demand_event_icon': [{'name': 'peak_demand_icon', 'kind': 'numeric', 'cluster': 0x0201, 'attribute': 0x4105,
                                'type': 0x21, 'manufacturer': None, 'write': True, 'scale': 3600.0, 'unit': 'h',
                                **WRITE_ONLY}],
    # multir.ts `MIRSM200`: silencing the smoke alarm for 90 s is an On/Off Off command (0x00); upstream
    # sends it for ON and nothing for any other value.
    'MIRSM200': [{'name': 'silence', 'kind': 'command', 'cluster': 0x0006, 'attribute': 0xffff, 'type': 0x20,
                  'manufacturer': None, 'write': True, 'command': 0x00, 'prefix': '', 'width': 1, 'repeat': 0,
                  'suffix': '', 'lookup': [['ON', 1]], 'maximum': 0, 'read': False}],
    # tuya.ts `tuya.tz.do_not_disturb` named directly in a definition's toZigbee list (eWeLink
    # CK-BL702-AL-01_1): the write-only Color Control command 0xFA that `tuyaLight` also adds.
    'do_not_disturb': [dict(tuya_settings.DO_NOT_DISTURB)],
    # linkind.ts `LS21001_alert_behaviour`: what the leak sensor does on an alarm, Basic 0x400A
    # (uint8) with the Leedarson code.
    'LS21001_alert_behaviour': [{'name': 'alert_behaviour', 'kind': 'enumLookup', 'cluster': 0x0000,
                                 'attribute': 0x400a, 'type': 0x20, 'manufacturer': CODES['LEEDARSON_LIGHTING_CO_LTD'],
                                 'write': True, **WRITE_ONLY,
                                 'lookup': [['nothing', 0], ['led', 1], ['siren', 2], ['siren_led', 3]]}],
    # legrand.ts `auto_mode`: the DIN contactor's automatic mode, Legrand cluster 0xFC41 command 0x00
    # with the mode as its one-byte buffer (Legrand code).
    'auto_mode': [{'name': 'auto_mode', 'kind': 'command', 'cluster': 0xfc41, 'attribute': 0xffff, 'type': 0x20,
                   'manufacturer': CODES['LEGRAND_GROUP'], 'write': True, 'command': 0x00, 'prefix': '', 'width': 1,
                   'repeat': 1, 'suffix': '', 'lookup': [['off', 0], ['auto', 2], ['on_override', 3]], 'maximum': 0,
                   'read': False}],
})
# Device files' own fromZigbee converters of one attribute each, written by the toZigbee converter
# named in HAND_FZ_WRITERS where one exists.
HAND_FZ.update({
    # tuya.ts `ts020cIlluminance`: manuSpecificTuya2 (0xE002) 0xE001, read as reported.
    'tuya.ts:ts020cIlluminance': [{'name': 'illuminance', 'kind': 'numeric', 'cluster': 0xe002, 'attribute': 0xe001,
                                   'type': 0x21, 'manufacturer': None, 'write': False, 'unit': 'lx'}],
    # tuya.ts `TS0004_backlight_mode`: On/Off 0x8001 (`tuyaBacklightMode`, enum8).
    'tuya.ts:TS0004_backlight_mode': [{'name': 'backlight_mode', 'kind': 'enumLookup', 'cluster': 0x0006,
                                       'attribute': 0x8001, 'type': 0x30, 'manufacturer': None, 'write': True,
                                       'lookup': [['red_when_on', 0], ['pink_when_on', 1], ['red_on_blue_off', 2],
                                                  ['pink_on_blue_off', 3]]}],
    # custom_devices_diy.ts `tirouter`: the router firmware's transmit power, Basic 0x1337 (int8, dBm).
    'custom_devices_diy.ts:tirouter': [{'name': 'transmit_power', 'kind': 'numeric', 'cluster': 0x0000,
                                        'attribute': 0x1337, 'type': 0x28, 'manufacturer': None, 'write': True,
                                        'unit': 'dBm'}],
    # keen_home.ts `keen_home_smart_vent_pressure`: the vents' pressure in Pressure Measurement 0x0020
    # (uint32) divided by 1,000 (zha-device-handlers keenhome/weather.py reads it the same way).
    'keen_home.ts:keen_home_smart_vent_pressure': [{'name': 'pressure', 'kind': 'numeric', 'cluster': 0x0403,
                                                    'attribute': 0x0020, 'type': 0x23, 'manufacturer': None,
                                                    'write': False, 'scale': 1000.0, 'unit': 'hPa'}],
    # nodon.ts `irb_holder_temperature_calibration`: the IR blaster holder's temperature offset in
    # NodOn's 0xFC82 0x8001 (int16, tenths), written by the converter of the same name.
    'irb_holder_temperature_calibration': [{'name': 'irb_holder_temperature_calibration', 'kind': 'numeric',
                                            'cluster': 0xfc82, 'attribute': 0x8001, 'type': 0x29,
                                            'manufacturer': CODES['NODON'], 'write': True, 'scale': 10.0,
                                            'precision': 1, 'unit': '°C'}],
    # ctm.ts `ctm_group_config`: the group the remote sends its commands to, 0xFEA7 0x0000 (uint16,
    # Datek code), read-only.
    'ctm.ts:ctm_group_config': [{'name': 'group_id', 'kind': 'numeric', 'cluster': 0xfea7, 'attribute': 0x0000,
                                 'type': 0x21, 'manufacturer': CODES['DATEK_WIRELESS_AS'], 'write': False}],
    # ctm.ts `ctm_device_mode`, `ctm_device_enabled` and `ctm_child_lock`: the astro clock's mode,
    # enable flag (written by the converter of the same name) and child lock in On/Off 0x2200-0x2202.
    'ctm.ts:ctm_device_mode': [{'name': 'device_mode', 'kind': 'enumLookup', 'cluster': 0x0006, 'attribute': 0x2200,
                                'type': 0x20, 'manufacturer': None, 'write': False,
                                'lookup': [['astro_clock', 0], ['timer', 1], ['daily_timer', 2], ['weekly_timer', 3]]}],
    'ctm.ts:ctm_device_enabled': [{'name': 'device_enabled', 'kind': 'binary', 'cluster': 0x0006, 'attribute': 0x2201,
                                   'type': 0x10, 'manufacturer': None, 'write': True, 'on': ['ON', 1], 'off': ['OFF', 0]}],
    'ctm.ts:ctm_child_lock': [{'name': 'child_lock', 'kind': 'binary', 'cluster': 0x0006, 'attribute': 0x2202,
                               'type': 0x10, 'manufacturer': None, 'write': False, 'on': ['locked', 1],
                               'off': ['unlocked', 0]}],
    # smartthings.ts `acceleration`: the multi sensors' accelerometer (0xFC02, SmartThings code):
    # moving while 0x0010 is 1, and the axes as SmartThings maps them (x from z, y from y, z the
    # negated x; int16).
    'smartthings.ts:acceleration': [
        {'name': 'moving', 'kind': 'binary', 'cluster': 0xfc02, 'attribute': 0x0010, 'type': 0x18,
         'manufacturer': CODES['SMARTTHINGS_INC'], 'write': False, 'on': ['true', 1], 'off': ['false', 0]},
        {'name': 'x_axis', 'kind': 'numeric', 'cluster': 0xfc02, 'attribute': 0x0014, 'type': 0x29,
         'manufacturer': CODES['SMARTTHINGS_INC'], 'write': False},
        {'name': 'y_axis', 'kind': 'numeric', 'cluster': 0xfc02, 'attribute': 0x0013, 'type': 0x29,
         'manufacturer': CODES['SMARTTHINGS_INC'], 'write': False},
        {'name': 'z_axis', 'kind': 'numeric', 'cluster': 0xfc02, 'attribute': 0x0012, 'type': 0x29,
         'manufacturer': CODES['SMARTTHINGS_INC'], 'write': False, 'scale': -1.0}],
    # centralite.ts `d3310_humidity`: humidity in hundredths in 0xFC45 0x0000 (Centralite code).
    'centralite.ts:d3310_humidity': [{'name': 'humidity', 'kind': 'numeric', 'cluster': 0xfc45, 'attribute': 0x0000,
                                      'type': 0x21, 'manufacturer': CODES['CENTRALITE_SYSTEMS_INC'], 'write': False,
                                      'scale': 100.0, 'unit': '%'}],
    # fromZigbee.ts `hw_version`: Basic HWVersion (uint8), which no capability reads.
    'hw_version': [{'name': 'hw_version', 'kind': 'numeric', 'cluster': 0x0000, 'attribute': 0x0003, 'type': 0x20,
                    'manufacturer': None, 'write': False}],
    # bituo_technik.ts `total_power`: Electrical Measurement TotalActivePower, TotalReactivePower and
    # TotalApparentPower (int32), published as reported, which the electrical capability does not
    # read.
    'bituo_technik.ts:total_power': [
        {'name': name, 'kind': 'numeric', 'cluster': 0x0b04, 'attribute': attribute, 'type': 0x2b,
         'manufacturer': None, 'write': False, 'unit': unit}
        for name, attribute, unit in (('total_power', 0x0304, 'W'), ('total_power_reactive', 0x0305, 'VAR'),
                                      ('total_power_apparent', 0x0306, 'VA'))],
})
# nodon.ts `impulseMode` and `switchTypeWindowCovering`: an `m.numeric` and an `m.enumLookup` with
# the NodOn code whose exposes upstream shows only for firmware after 3.4.0; the settings are
# offered for every firmware, and an older firmware's refusal is the write's outcome.
HAND.update({
    'impulseMode': [{'name': 'impulse_mode_configuration', 'kind': 'numeric', 'cluster': 0x0006, 'attribute': 0x0001,
                     'type': 0x21, 'manufacturer': CODES['NODON'], 'write': True, 'unit': 'ms'}],
    'switchTypeWindowCovering': [{'name': 'switch_type_window_covering', 'kind': 'enumLookup', 'cluster': 0x0102,
                                  'attribute': 0x1001, 'type': 0x30, 'manufacturer': CODES['NODON'], 'write': True,
                                  'lookup': [['bistable', 0], ['monostable', 1], ['auto_detect', 2]]}],
    # heiman.ts `heimanClusterRadarActiveIndicatorExtend`: the radar's green indicator, 0xFC8B 0xF001
    # (uint8) of the cluster declared with the Heiman code; written 1 or 0.
    'heimanClusterRadarActiveIndicatorExtend': [
        {'name': 'enable_indicator', 'kind': 'binary', 'cluster': 0xfc8b, 'attribute': 0xf001, 'type': 0x20,
         'manufacturer': CODES['HEIMAN_TECHNOLOGY_CO_LTD'], 'write': True, 'on': ['true', 1], 'off': ['false', 0]}],
})
# tuya.ts `ZM35HQ_attr` (fromZigbee and toZigbee): the motion sensors' PIR sensitivity (IAS Zone
# CurrentZoneSensitivityLevel) and keep time (IAS Zone 0xF001, uint8 0-2 for 30, 60 and 120 s;
# the seconds are kept as names), both read and written without a manufacturer code.
HAND_FZ.update({
    'tuya.ts:ZM35HQ_attr': [
        {'name': 'sensitivity', 'kind': 'enumLookup', 'cluster': 0x0500, 'attribute': 0x0013, 'type': 0x20,
         'manufacturer': None, 'write': True, 'lookup': [['low', 0], ['medium', 1], ['high', 2]]},
        {'name': 'keep_time', 'kind': 'enumLookup', 'cluster': 0x0500, 'attribute': 0xf001, 'type': 0x20,
         'manufacturer': None, 'write': True, 'lookup': [['30', 0], ['60', 1], ['120', 2]], 'unit': 's'}],
})
# pushok.ts `pulseCounter`: the counter mode's pulse frequency (Analog Output PresentValue, single
# precision, Hz) and total pulse count (Analog Output ApplicationType, uint32), read only.
HAND.update({
    'pulseCounter': [
        {'name': 'pulse_frequency', 'kind': 'numeric', 'cluster': 0x000d, 'attribute': 0x0055, 'type': 0x39,
         'manufacturer': None, 'write': False, 'unit': 'Hz'},
        {'name': 'pulse_count', 'kind': 'numeric', 'cluster': 0x000d, 'attribute': 0x0100, 'type': 0x23,
         'manufacturer': None, 'write': False}],
})
HAND_FZ_WRITERS.update({'tuya.ts:TS0004_backlight_mode': ['TS0004_backlight_mode'],
                        'tuya.ts:ZM35HQ_attr': ['ZM35HQ_attr'],
                        'ctm.ts:ctm_device_enabled': ['ctm_device_enabled'],
                        'custom_devices_diy.ts:tirouter': ['tirouter'],
                        'irb_holder_temperature_calibration': ['irb_holder_temperature_calibration']})
# toZigbee converters a library helper adds to a definition: muller_licht.ts `mullerLichtLight`
# pushes `tint_scene` onto every light it builds.
HELPER_TZ = {'mullerLichtLight': 'tint_scene'}


def local_converters(text, file, body):
    """`<file>:<name>` keys of the device-file converters a converter list names: the file's own
    (`fzLocal.<name>`, `bituo_fz.<name>`), another file's imported under an alias
    (`import {fzLocal as fzCentralite} from "./centralite"`, then `fzCentralite.<name>`), or a
    whole imported file's (`import * as stelpro from "./stelpro"`, then `stelpro.fzLocal.<name>`)."""
    keys = [f'{file}:{n}' for n in re.findall(r'(?<![\w.])(?:fzLocal|\w+_fz)\.(\w+)', body)]
    for alias, module in re.findall(r'\bfzLocal as (\w+)\b[^;]*?\}\s*from\s*"\./(\w+)"', text):
        keys += [f'{module}.ts:{n}' for n in re.findall(r'(?<![\w.])%s\.(\w+)' % alias, body)]
    for module, source in re.findall(r'^import \* as (\w+) from "\./(\w+)"', text, re.M):
        keys += [f'{source}.ts:{n}' for n in re.findall(r'(?<![\w.])%s\.fzLocal\.(\w+)' % module, body)]
    return keys

# yandex.ts `binaryWithSetCommand` and `enumLookupWithSetCommand`: a setting read from its
# attribute (the `m.binary` or `m.enumLookup` the helper wraps) and set with the cluster command
# the call names, whose one parameter is the value, then read back. The attribute and command
# IDs come from the file's own cluster declarations (`YandexCluster`, `YandexThermostatCluster`).
SET_COMMAND_HELPERS = ('binaryWithSetCommand', 'enumLookupWithSetCommand')
ZCL_TYPES = {'BOOLEAN': 0x10, 'ENUM8': 0x30, 'UINT8': 0x20}


def declared_clusters(text):
    """{cluster name: (ID, {attribute: (ID, type)}, {command: ID})} of a file's
    `deviceAddCustomCluster` declarations whose ID is a number or a standard cluster's."""
    out = {}
    for m in re.finditer(r'deviceAddCustomCluster\("(\w+)",\s*\{', text):
        body = text[m.end() - 1:match_bracket(text, m.end() - 1)]
        ident = re.search(r'\bID:\s*(0x[0-9a-fA-F]+|\d+|Zcl\.Clusters\.(\w+)\.ID)', body)
        if not ident:
            continue
        cluster = CLUSTERS[ident.group(2)]['id'] if ident.group(2) else int(ident.group(1), 0)
        attributes = {name: (int(i, 0), ZCL_TYPES.get(t)) for name, i, t in re.findall(
            r'(\w+):\s*\{\s*name:\s*"\w+",\s*ID:\s*(0x[0-9a-fA-F]+|\d+),\s*type:\s*Zcl\.DataType\.(\w+)', body)}
        commands = {name: int(i, 0) for name, i in re.findall(
            r'(\w+):\s*\{\s*name:\s*"\w+",\s*ID:\s*(0x[0-9a-fA-F]+|\d+),\s*parameters', body)}
        out[m.group(1)] = (cluster, attributes, commands)
    return out


# lytko.ts `thermostat` and `thermostat_ui` (fromZigbee, with the toZigbee converters of the
# same names): per thermostat endpoint the hysteresis (Thermostat MinSetpointDeadBand, tenths),
# the sensor type (0x7700, the index in `sensorTypes`) and whether the display shows the target
# first (0x7701); per display endpoint the brightness and standby brightness (Thermostat User
# Interface 0x7700 and 0x7701). The Lytko attributes carry the Lytko code; each setting is named
# by the endpoint its expose names, as upstream's `postfixWithEndpointName` names them.
LYTKO = 0x7777
LYTKO_SENSORS = ['3.3', '5', '6.8', '10', '12', '14.8', '15', '20', '33', '47']


def lytko_settings(definition, text):
    """The settings of a Lytko definition's `thermostat` and `thermostat_ui` converters, and the
    converters transcribed."""
    ids = device_endpoints(definition, text)
    found = re.search(r'\bexposes:\s*\[', definition)
    items = elements(definition[found.end():match_bracket(definition, found.end() - 1)]) if found else []

    def exposed(name):
        """Endpoint names of the exposes of `name`, in order, that the endpoint map lists."""
        names = [m.group(1) for item in items if re.search(r'\(\s*"%s"' % name, item)
                 for m in [re.search(r'\.withEndpoint\("(\w+)"\)', item)] if m]
        return [n for n in dict.fromkeys(names) if n in ids]
    entries, done = [], []
    fz = re.search(r'\bfromZigbee:\s*\[([^\]]*)\]', definition)
    names = re.findall(r'\bfzLocal\.(\w+)', fz.group(1)) if fz else []
    if 'thermostat' in names:
        for n in exposed('sensor_type'):
            scope = {'endpoint': ids[n], 'endpoint_name': n}
            entries += [
                {'name': f'min_setpoint_deadband_{n}', 'kind': 'numeric', 'cluster': 0x0201, 'attribute': 0x0019,
                 'type': 0x28, 'manufacturer': None, 'write': True, 'scale': 10.0, 'precision': 1, 'unit': '°C', **scope},
                {'name': f'sensor_type_{n}', 'kind': 'enumLookup', 'cluster': 0x0201, 'attribute': 0x7700, 'type': 0x30,
                 'manufacturer': LYTKO, 'write': True, 'lookup': [[s, i] for i, s in enumerate(LYTKO_SENSORS)], **scope},
                {'name': f'target_temp_first_{n}', 'kind': 'binary', 'cluster': 0x0201, 'attribute': 0x7701, 'type': 0x10,
                 'manufacturer': LYTKO, 'write': True, 'on': ['true', 1], 'off': ['false', 0], **scope}]
        done.append('thermostat')
    if 'thermostat_ui' in names:
        for n in exposed('brightness'):
            scope = {'endpoint': ids[n], 'endpoint_name': n}
            entries += [
                {'name': f'brightness_{n}', 'kind': 'numeric', 'cluster': 0x0204, 'attribute': 0x7700, 'type': 0x30,
                 'manufacturer': LYTKO, 'write': True, 'unit': '%', **scope},
                {'name': f'brightness_standby_{n}', 'kind': 'numeric', 'cluster': 0x0204, 'attribute': 0x7701,
                 'type': 0x30, 'manufacturer': LYTKO, 'write': True, 'unit': '%', **scope}]
        done.append('thermostat_ui')
    return entries, done


def set_command_settings(definition, text, codes):
    """The `SET_COMMAND_HELPERS` calls of a definition as command settings, with the helpers
    transcribed and the calls left out (a field the transcription does not read)."""
    clusters = declared_clusters(text)
    entries, done, skipped = [], set(), set()
    for m in re.finditer(r'\b(%s)(?:<[^()]*>)?\(\s*\{' % '|'.join(SET_COMMAND_HELPERS), definition):
        body = definition[m.end() - 1:match_bracket(definition, m.end() - 1)]
        fields = dict(re.findall(r'\b(name|cluster|attribute|setCommand|endpointName)\s*:\s*"([^"]+)"', body))
        code = re.search(r'manufacturerCode:\s*(\w+)', body)
        cluster = clusters.get(fields.get('cluster'))
        known = set(re.findall(r'(?<![\w.])(\w+)\s*:', body[1:]))
        if not cluster or fields.get('attribute') not in cluster[1] or fields.get('setCommand') not in cluster[2] \
                or (code and code.group(1) not in codes) \
                or known - {'name', 'cluster', 'attribute', 'setCommand', 'zigbeeCommandOptions', 'manufacturerCode',
                            'description', 'entityCategory', 'lookup', 'valueOn', 'valueOff', 'access', 'reporting',
                            'min', 'max', 'change', 'endpointName'} - set(re.findall(r'(\w+):\s*0x', body)):
            skipped.add(m.group(1))
            continue
        attribute, kind = cluster[1][fields['attribute']]
        if m.group(1) == 'binaryWithSetCommand':
            on = re.search(r'valueOn:\s*\["(\w+)",\s*(\d+)\]', body)
            off = re.search(r'valueOff:\s*\["(\w+)",\s*(\d+)\]', body)
            lookup = [[on.group(1), int(on.group(2))], [off.group(1), int(off.group(2))]]
        else:
            lookup_body = re.search(r'lookup:\s*\{([^{}]*)\}', body).group(1)
            lookup = [[n, int(v, 0)] for n, v in re.findall(r'"?(\w[\w ]*?)"?\s*:\s*(0x[0-9a-fA-F]+|\d+)', lookup_body)]
        entry = {'name': fields['name'], 'kind': 'command', 'cluster': cluster[0], 'attribute': attribute, 'type': kind,
                 'manufacturer': codes[code.group(1)] if code else None, 'write': True,
                 'command': cluster[2][fields['setCommand']], 'prefix': '', 'width': 1, 'repeat': 1, 'suffix': '',
                 'lookup': lookup, 'maximum': 0, 'read': True}
        reporting = re.search(r'reporting:\s*\{\s*min:\s*(\d+),\s*max:\s*(\d+),\s*change:\s*(\d+)\s*\}', body)
        if reporting:
            entry['reporting'] = [int(x) for x in reporting.groups()]
        if 'endpointName' in fields:
            ids = device_endpoints(definition, text)
            if fields['endpointName'] not in ids:
                skipped.add(m.group(1))
                continue
            entry = {**entry, 'name': f"{entry['name']}_{fields['endpointName']}", 'endpoint': ids[fields['endpointName']],
                     'endpoint_name': fields['endpointName']}
        entries.append(entry)
        done.add(m.group(1))
    return entries, done - skipped, skipped


def converter_models(name):
    # The first string list in a converter body: the models it handles in its first branch.
    text = (CONVERTERS / 'src/lib/lumi.ts').read_text(encoding='utf-8')
    m = re.search(r'^    ' + name + r': \{', text, re.M)
    body = text[m.end() - 1:match_bracket(text, m.end() - 1)]
    lst = re.search(r'\[([^\[\]]*)\]\s*\.includes\(meta\.mapped\.model\)', body)
    return strings('[' + lst.group(1) + ']')


LUMI_BASIC_TWO_ROCKERS = [
    {'name': f'operation_mode_{side}', 'kind': 'enumLookup', 'cluster': 0x0000, 'attribute': attribute, 'type': 0x20,
     'manufacturer': LUMI, 'write': True,
     'lookup': [['control_left_relay', 0x12], ['control_right_relay', 0x22], ['decoupled', 0xfe]]}
    for side, attribute in (('left', 0xff22), ('right', 0xff23))
]

TIME_LOOKUP = {'MAX': 65000, '4_HOURS': 14400, '1_HOUR': 3600, '30_MINUTES': 1800, '5_MINUTES': 300,
               '2_MINUTES': 120, '1_MINUTE': 60, '10_SECONDS': 10, '5_SECONDS': 5, '1_SECOND': 1, 'MIN': 0}


def reporting(text, objects=None):
    """`{min, max, change}` of a modern extend's reporting option, given literally or as a
    file-level object constant, or True when not static."""
    text = text.strip()
    if re.fullmatch(r'\w+', text) and objects and text in objects:
        text = objects[text]
    if not text.startswith('{'):
        return True
    p = props(text[1:match_bracket(text, 0)])

    def seconds(v):
        v = (v or '').strip()
        m = re.fullmatch(r'"(\w+)"|(?:m\.|modernExtend\.)?TIME_LOOKUP\[\s*"(\w+)"\s*\]', v)
        if m:
            return TIME_LOOKUP.get(m.group(1) or m.group(2))
        return int(v) if re.fullmatch(r'\d+', v) else None
    low, high = seconds(p.get('min')), seconds(p.get('max'))
    change = p.get('change', '0').strip()
    if low is None or high is None or not re.fullmatch(r'\d+(\.\d+)?', change):
        return True
    return [low, high, float(change)]


def wire_value(text, kind):
    """The integer a lookup or binary value is sent as: a number, or true/false (1/0) for a
    BOOLEAN attribute."""
    text = text.strip()
    if re.fullmatch(r'-?\d+|0x[0-9a-fA-F]+', text):
        return int(text, 0)
    if kind == TYPES.get('BOOLEAN') and text in ('true', 'false'):
        return int(text == 'true')
    return None


def binary_value(text, kind):
    """[exposed value, wire integer] of a binary extend's `[expose, zigbee]` pair. A BOOLEAN
    attribute whose pair puts a label on the wire side ([true, "On"]) is sent as the boolean."""
    m = re.fullmatch(r'\[\s*("?[\w -]+"?)\s*,\s*(-?\d+|0x[0-9a-fA-F]+|true|false|"[\w -]+")\s*\]', text.strip())
    if not m:
        return None
    value = wire_value(m.group(2), kind)
    if value is None and m.group(2).startswith('"'):
        value = wire_value(m.group(1), kind)
    return None if value is None else [m.group(1).strip('"'), value]


def string_consts(text):
    """File-level `const X = "text";` string constants by name."""
    return dict(re.findall(r'^(?:export )?const (\w+)(?:\s*:\s*[^=\n]+?)?\s*=\s*("[^"\n]*")(?:\s+as\s+const)?\s*;', text, re.M))


def indexed_lookup(text, name):
    """A lookup built from a name list's positions (heiman.ts
    `Object.fromEntries(lightEffectNames.map((name, index) => [name, index]))`), as an object
    literal, or None."""
    m = re.search(r'^const ' + name + r'\s*=\s*Object\.fromEntries\(\s*(\w+)\.map\(\s*\(\s*(\w+)\s*,\s*(\w+)\s*\)'
                  r'\s*=>\s*\[\s*\2\s*,\s*\3\s*\]\s*\)\s*\)\s*;', text, re.M)
    names = m and re.search(r'^const ' + m.group(1) + r'\s*=\s*\[', text, re.M)
    if not names:
        return None
    body = text[names.end() - 1:match_bracket(text, names.end() - 1)]
    return '{' + ', '.join(f'"{n}": {i}' for i, n in enumerate(strings(body))) + '}'


def file_consts(text):
    consts = {}
    for m in re.finditer(r'^(?:export )?const (\w+)\s*=\s*([^;{\n]+);', text, re.M):
        v = number(m.group(2), {})
        if v is not None:
            consts[m.group(1)] = v
    return consts


# Tuya extends transcribed in tools/zcl/tuya_settings.py, and lumiOnOff (handled in main).
TUYA_EXTENDS = {'lumiOnOff', 'tuyaOnOff', 'tuyaLight', 'tuyaLedIndicator'}


def tuya_parts(definition, text, filename):
    """Tuya settings of a definition as (parts, transcribed helper names, light): `tuyaOnOff`,
    `tuyaLight` and `tuyaLedIndicator` calls, and legacy `tuya.fz` converters with the
    `tuya.tz` converters that write them. A call whose options are not transcribed is left out
    and not named. `light` names how the light takes its level when a `tuya.tz` converter
    changes it (`tuya_settings.LIGHT_WRITERS`), else None."""
    parts, done, light = [], [], None
    ids = device_endpoints(definition, text)
    for name, build in (('tuyaOnOff', tuya_settings.on_off), ('tuyaLight', tuya_settings.light)):
        calls = list(re.finditer(r'\b' + name + r'\(', definition))
        built = []
        for h in calls:
            inner = definition[h.end():match_bracket(definition, h.end() - 1)].strip()
            if inner and not inner.startswith('{'):
                built = None
                break
            given = build(props(inner[1:match_bracket(inner, 0)]) if inner else {}, strings, ids)
            if given is None:
                built = None
                break
            built += given
        if calls and built is not None:
            parts += built
            done.append(name)
    if re.search(r'\btuyaLedIndicator\(\s*\)', definition):
        parts.append((True, tuya_settings.LED_INDICATOR))
        done.append('tuyaLedIndicator')
    fz = re.search(r'\bfromZigbee:\s*\[', definition)
    tz = re.search(r'\btoZigbee:\s*\[', definition)
    if fz or tz:
        fz_body = definition[fz.end() - 1:match_bracket(definition, fz.end() - 1)] if fz else ''
        tz_body = definition[tz.end() - 1:match_bracket(definition, tz.end() - 1)] if tz else ''
        local = [(n, tuya_settings.LOCAL_WRITERS[(filename, n)]) for n in re.findall(r'\btzLocal\.(\w+)', tz_body)
                 if (filename, n) in tuya_settings.LOCAL_WRITERS]
        ex = re.search(r'\bexposes:\s*\[', definition)
        exposes = elements(definition[ex.end():match_bracket(definition, ex.end() - 1)]) if ex else []
        given = tuya_settings.legacy(re.findall(r'\btuya\.fz\.(\w+)', fz_body), re.findall(r'\btuya\.tz\.(\w+)', tz_body),
                                     definition, ids, local, exposes)
        if given is not None:
            entries, names = given
            if entries:
                parts.append((True, entries))
            done += names
        writers = [n for n in re.findall(r'\btuya\.tz\.(\w+)', tz_body) if n in tuya_settings.LIGHT_WRITERS]
        if len(writers) == 1:
            light = tuya_settings.LIGHT_WRITERS[writers[0]]
            done.append(writers[0])
    return parts, done, light


def main():
    lib_consts = {}
    for path in sorted((CONVERTERS / 'src/lib').glob('*.ts')):
        text = path.read_text(encoding='utf-8')
        lib_consts.update(file_consts(text))
    sources = sorted((CONVERTERS / 'src/lib').glob('*.ts')) + sorted((CONVERTERS / 'src/devices').glob('*.ts'))
    texts = {p.relative_to(CONVERTERS / 'src').as_posix(): p.read_text(encoding='utf-8') for p in sources}
    imported = {rel: imports(CONVERTERS / 'src' / rel, text) for rel, text in texts.items()}
    objects = {rel: object_consts(text) for rel, text in texts.items()}
    strings_of = {rel: string_consts(text) for rel, text in texts.items()}
    # Hand-transcribed helpers whose only parameter names their setting, with its default
    # (heiman.ts `heimanClusterIndicatorLight: (componentName = "heartbeat_indicator")`): a
    # string argument names the setting instead.
    renamable = {}
    for text in texts.values():
        for m in re.finditer(r'\b(\w+):\s*\(\s*\w+\s*=\s*"([a-z0-9_]+)"\s*\)\s*(?::\s*\w+\s*)?=>', text):
            entries = HAND.get(m.group(1))
            if entries and len(entries) == 1 and entries[0]['name'] == m.group(2):
                renamable[m.group(1)] = m.group(2)
    # Custom clusters belong to the device that adds them: in its own definition or through a
    # helper it calls (herdsman keeps them per device). Each declaration is kept with the
    # innermost named function enclosing it; a name declared once across the sources (or only
    # identically) is the fallback for extends whose device does not visibly add it.
    defined, bodies, declared, everywhere = {}, {}, {}, {}
    def source_consts(rel, text):
        consts = {**lib_consts, **file_consts(text)}
        # The Lumi library exports its manufacturer code as `manufacturerCode`.
        lumi = everywhere.get('manuSpecificLumi')
        if rel == 'devices/lumi.ts' and lumi and lumi[0]['code'] is not None:
            consts['manufacturerCode'] = lumi[0]['code']
        for m in re.finditer(r'^const (\w+)\s*=\s*\{\s*manufacturerCode:\s*([^,}]+)', text, re.M):
            v = number(m.group(2), consts)
            if v is not None:
                consts[m.group(1)] = v
        return consts

    # Library sources come first, so the Lumi code is known for the device file.
    for rel, text in texts.items():
        consts = source_consts(rel, text) if rel.startswith('devices/') else {**lib_consts, **file_consts(text)}
        spans = helper_spans(text)
        defined[rel] = {name for name, _, _ in spans}
        for name, start, end in spans:
            bodies.setdefault((rel, name), []).append(text[start:end + 1])
        for pos, cname, cluster in custom_clusters(text, consts, objects[rel]):
            everywhere.setdefault(cname, []).append(cluster)
            inner = [(start, name) for name, start, end in spans if start < pos <= end]
            if inner:
                declared.setdefault((rel, max(inner)[1]), []).append((cname, cluster))
    lib = {name: defs[0] for name, defs in everywhere.items()
           if (name not in CLUSTERS or CLUSTERS[name]['id'] >= 0xfc00) and all(d == defs[0] for d in defs)}

    def resolve(rel, prefix, name):
        """The source file defining a helper called from `rel`: the file itself, or the
        library the call's prefix (or the bare name) is imported from."""
        if prefix:
            target = imported[rel].get(prefix)
            if target is None:
                return rel if name in defined.get(rel, ()) else None
            return target if name in defined.get(target, ()) or (target, name) in templates else None
        if name in defined.get(rel, ()) or (rel, name) in templates:
            return rel
        target = imported[rel].get(name)
        return target if target and (name in defined.get(target, ()) or (target, name) in templates) else None

    references = re.compile(r'(?<![\w.$])((?:\w+\.)*)(\w+)\b(?!\s*:)')

    memo = {}

    def helper_clusters(key, seen):
        """Clusters a helper adds itself or through the helpers it references."""
        if key in memo:
            return memo[key]
        if key in seen:
            return []
        seen.add(key)
        out = list(declared.get(key, []))
        for body in bodies.get(key, []):
            for r in references.finditer(body):
                target = resolve(key[0], r.group(1).split('.')[0], r.group(2))
                if target is not None and (target, r.group(2)) != key:
                    out += helper_clusters((target, r.group(2)), seen)
        memo[key] = out
        return out

    def device_clusters(rel, definition, consts):
        """The custom clusters a definition adds, in extend order."""
        found = [(pos, [(cname, cluster)]) for pos, cname, cluster in custom_clusters(definition, consts, objects[rel], strings_of[rel])]
        for r in references.finditer(definition):
            target = resolve(rel, r.group(1).split('.')[0], r.group(2))
            if target is not None:
                added = helper_clusters((target, r.group(2)), set())
                if added:
                    found.append((r.start(), added))
        clusters = {}
        for _, added in sorted(found, key=lambda f: f[0]):
            for cname, cluster in added:
                add_cluster(clusters, cname, cluster)
        return clusters

    templates = {}
    value_extends = {}
    # Vendor helper objects live in library files and in device files (heimanExtend).
    for path in sources:
        rel = path.relative_to(CONVERTERS / 'src').as_posix()
        text = texts[rel]
        consts = {**lib_consts, **file_consts(text)}
        # Helper forms that wrap exactly one declarative extend: an arrow returning it, an
        # exported function returning it, or a block body assigning and returning it.
        forms = (
            r'\b(\w+):\s*\([^)]*\)\s*(?::\s*ModernExtend\s*)?=>\s*(?:(?:modernExtend|m)\.)?(numeric|binary|enumLookup)(?:<[^>]*>)?\(\s*\{',
            r'(?:export )?function (\w+)\([^)]*\)[^{]*\{\s*return\s+(?:(?:modernExtend|m)\.)?(numeric|binary|enumLookup)(?:<[^>]*>)?\(\s*\{',
            r'\b(\w+):\s*\([^)]*\)\s*=>\s*\{(?:\s*const \w+ = "[^"]*";)*\s*const result: ModernExtend = (?:(?:modernExtend|m)\.)?(numeric|binary|enumLookup)(?:<[^>]*>)?\(\s*\{',
            r'\b(\w+):\s*\([^)]*\)\s*(?::\s*ModernExtend\s*)?=>\s*\{\s*return\s+(?:(?:modernExtend|m)\.)?(numeric|binary|enumLookup)(?:<[^>]*>)?\(\s*\{',
            # Block bodies that declare the attribute (or a name) as a local constant first.
            r'\b(\w+):\s*\([^)]*\)\s*(?::\s*ModernExtend\s*)?=>\s*\{(?:\s*const \w+ = (?:"[^"]*"|\{[^{}]*\});(?:[ \t]*//[^\n]*)?)+\s*return\s+(?:(?:modernExtend|m)\.)?(numeric|binary|enumLookup)(?:<[^>]*>)?\(\s*\{',
        )
        for t in (t for form in forms for t in re.finditer(form, text)):
            # An unqualified extend must be the one imported from modernExtend.
            if text[t.start(2) - 1] != '.' and imported[rel].get(t.group(2)) != 'lib/modernExtend.ts':
                continue
            s0 = t.end() - 1
            body = {k: v for k, v in props(text[s0 + 1:match_bracket(text, s0)]).items() if not k.startswith('.')}
            # Block-body helpers name their result through local string constants.
            local = dict(re.findall(r'const (\w+) = ("[^"]*"|\{[^{}]*\});', t.group(0)))
            body = {k: local.get(v, v) for k, v in body.items()}
            # Shorthand manufacturer codes refer to the library file's own constant.
            if body.get('zigbeeCommandOptions', '').replace(' ', '') == '{manufacturerCode}' and 'manufacturerCode' in consts:
                body['zigbeeCommandOptions'] = '{manufacturerCode: %d}' % consts['manufacturerCode']
            # Helpers taking a destructured array (visaIndicatorMode([a, b, c, d])) substitute
            # the call's literal values into the body.
            array = re.search(r'\(\s*\[([^\]]*)\]', t.group(0))
            params = [n.strip() for n in array.group(1).split(',')] if array else []
            # A leading object parameter other than `args` (lumiRGBEffect(lookup, args)) is
            # substituted from the call's first argument.
            leading = re.match(r'\b\w+:\s*\(\s*(\w+)\s*:', t.group(0))
            if not params and leading and leading.group(1) != 'args' and leading.group(1) in body.values():
                params = ['{' + leading.group(1)]
            templates.setdefault((rel, t.group(1)), (t.group(2), body, params))
        # Functions without parameters, or with one optional string parameter, whose body
        # returns one declarative extend after other statements (schneider_electric.ts
        # `indicatorMode(endpoint?: string)`, `fanIndicatorMode()`): the call's string, or its
        # absence, takes the parameter's place.
        for t in re.finditer(r'(?:export )?function (\w+)\(\s*(?:(\w+)\??\s*:\s*string\s*)?\)[^{]*\{', text):
            end = match_bracket(text, t.end() - 1)
            r = None
            for r in re.finditer(r'\breturn\s+(?:(?:modernExtend|m)\.)?(numeric|binary|enumLookup)(?:<[^>]*>)?\(\s*\{',
                                 text[t.end():end]):
                pass
            if r is None or (text[t.end() + r.start(1) - 1] != '.'
                             and imported[rel].get(r.group(1)) != 'lib/modernExtend.ts'):
                continue
            s0 = t.end() + r.end() - 1
            body = {k: v for k, v in props(text[s0 + 1:match_bracket(text, s0)]).items() if not k.startswith('.')}
            templates.setdefault((rel, t.group(1)), (r.group(1), body, ['$' + t.group(2)] if t.group(2) else []))
        # Arrow helpers that assign one declarative extend to a constant, add only a setup read
        # of its attribute and return it (schneider_electric.ts `dimmingMode`): the setup read
        # of manufacturer settings reads it as well.
        for t in re.finditer(r'\b(\w+):\s*\(\)\s*(?::\s*ModernExtend\s*)?=>\s*\{\s*const (\w+) = (?:modernExtend|m)\.'
                             r'(numeric|binary|enumLookup)(?:<[^>]*>)?\(\s*\{', text):
            s0 = t.end() - 1
            close = match_bracket(text, s0)
            end = match_bracket(text, text.index('{', t.start(0) + len(t.group(1))))
            rest = re.sub(r'\b' + t.group(2) + r'\.configure\.push\(\s*(?:modernExtend|m)\.setupConfigureForReading'
                          r'(?:<[^>]*>)?\([^;]*\)\s*,?\s*\);', '', text[close + 1:end])
            if re.fullmatch(r'\s*\)\s*;\s*return\s+' + t.group(2) + r'\s*;\s*', rest):
                body = {k: v for k, v in props(text[s0 + 1:close]).items() if not k.startswith('.')}
                templates.setdefault((rel, t.group(1)), (t.group(3), body, []))
        # Device files may also keep declarative extends as values of a local object
        # (zigbeetlc.ts `extend.enableDisplay`), referenced without a call.
        for t in re.finditer(r'^\s+(\w+):\s*(?:modernExtend|m)\.(numeric|binary|enumLookup)(?:<[^>]*>)?\(\s*\{',
                             text, re.M):
            if path.parent.name != 'devices':
                continue
            s0 = t.end() - 1
            body = {k: v for k, v in props(text[s0 + 1:match_bracket(text, s0)]).items() if not k.startswith('.')}
            value_extends.setdefault(path.name, {}).setdefault(t.group(1), (t.group(2), body))
    template_names = {name for _, name in templates}
    devices, seen, skipped, duplicates = [], set(), {}, 0
    # Every (model ID, manufacturer name) fingerprint of every definition.
    explicit = set()
    for path in sorted((CONVERTERS / 'src/devices').glob('*.ts')):
        for f in re.finditer(r'\{\s*modelID:\s*"([^"]+)"\s*,\s*manufacturerName:\s*"([^"]+)"', texts[f'devices/{path.name}']):
            explicit.add((f.group(1), f.group(2)))
        for f in re.finditer(r'tuya\.fingerprint\(\s*"([^"]+)"\s*,\s*\[', texts[f'devices/{path.name}']):
            body = texts[f'devices/{path.name}'][f.end() - 1:match_bracket(texts[f'devices/{path.name}'], f.end() - 1)]
            explicit.update((f.group(1), name) for name in strings(body))

    # Skips of the current definition that leave a setting out: standard attributes belong to
    # the standard layers, duplicates repeat a name and Lumi power is read natively.
    missing = set()

    def skip(reason):
        skipped[reason] = skipped.get(reason, 0) + 1
        if reason not in ('duplicate', 'standard_attribute', 'native_lumi_power'):
            missing.add(reason)

    for path in sorted((CONVERTERS / 'src/devices').glob('*.ts')):
        rel = path.relative_to(CONVERTERS / 'src').as_posix()
        text = texts[rel]
        consts = source_consts(rel, text)
        local = value_extends.get(path.name, {})
        m = re.search(r'export const definitions[^=]*=\s*\[', text)
        if not m:
            continue
        start = m.end() - 1
        for definition in elements(text[start + 1:match_bracket(text, start)]):
            if not definition.startswith('{'):
                continue
            missing.clear()
            if not re.search(r'\bm\.(numeric|binary|enumLookup)(?:<[^>]*>)?\(', definition) and not any(
                    (h.group(1) in template_names or h.group(1) in HAND or h.group(1) in TUYA_EXTENDS
                     or h.group(1) == 'inchingControlSet')
                    for h in re.finditer(r'(\w+)\(', definition)) and not any(
                    n in tuya_settings.SETTINGS for n in re.findall(r'\btuya\.fz\.(\w+)', definition)) and not any(
                    n in tuya_settings.WRITES for n in re.findall(r'\btuya\.tz\.(\w+)', definition)) and not any(
                    (path.name, n) in tuya_settings.LOCAL_WRITERS for n in re.findall(r'\btzLocal\.(\w+)', definition)) and not any(
                    key in HAND_FZ for key in local_converters(text, path.name, definition)) and not any(
                    re.search(r'\.' + name + r'\b', definition) for name in [*HAND_FZ, *HAND_TZ, *READ_ONLY_TZ]) and not any(
                    re.search(r'\b' + h + r'\(', definition) for h in HELPER_TZ) and not any(
                    re.search(r'\b' + h + r'\b', definition) for h in SET_COMMAND_HELPERS) and not (
                    path.name == 'lytko.ts' and re.search(r'\bfzLocal\.thermostat', definition)) and not (
                    vendor_families.family_settings(path.name, definition, device_endpoints(definition, text))[0]) and not any(
                    h.group(1) in local for h in re.finditer(r'(?<![\w.])\w+\.(\w+)\b(?!\s*[\w(.])', definition)):
                continue
            model = re.search(r'\bmodel:\s*"([^"]+)"', definition)
            vendor = re.search(r'\bvendor:\s*"([^"]+)"', definition)
            description = re.search(r'\bdescription:\s*"([^"]+)"', definition)
            if not (model and vendor):
                continue
            prints = []
            z = re.search(r'\bzigbeeModel:\s*\[', definition)
            if z:
                body = definition[z.end() - 1:match_bracket(definition, z.end() - 1)]
                prints += [[name, None] for name in strings(body)]
            for f in re.finditer(r'\{\s*modelID:\s*"([^"]+)"\s*,\s*manufacturerName:\s*"([^"]+)"', definition):
                prints.append([f.group(1), f.group(2)])
            # A fingerprint naming only the model ID matches it from any manufacturer.
            for f in re.finditer(r'\{\s*modelID:\s*"([^"]+)"\s*,?\s*\}', definition):
                prints.append([f.group(1), None])
            for f in re.finditer(r'tuya\.fingerprint\(\s*"([^"]+)"\s*,\s*\[', definition):
                body = definition[f.end() - 1:match_bracket(definition, f.end() - 1)]
                prints += [[f.group(1), name] for name in strings(body)]
            fingerprints = []
            for p in prints:
                # Devices pad model IDs with NUL bytes, which matching ignores; upstream spells
                # the padding as a "\u0000" escape.
                p = [v if v is None else re.sub(r'(\\u0000)+$', '', v) for v in p]
                key = (p[0], p[1])
                if key in seen:
                    duplicates += 1
                    continue
                seen.add(key)
                fingerprints.append(p)
            if not fingerprints:
                continue
            attributes = []
            # The custom clusters this device adds, over the declarations unique across the sources.
            clusters = {**lib, **device_clusters(rel, definition, consts)}
            # Calls as (kind, options, helper, source file of the options).
            calls = []
            for e in re.finditer(r'\bm\.(numeric|binary|enumLookup)(?:<[^>]*>)?\(\s*\{', definition):
                s0 = e.end() - 1
                calls.append((e.group(1), props(definition[s0 + 1:match_bracket(definition, s0)]), None, rel))
            # Library helpers that wrap one declarative extend (lumiPowerOnBehavior()).
            # Hand-transcribed helpers as (helper, variant): None, a new setting name, or the
            # (endpoint name, endpoint) pairs of a call with `endpointNames`.
            hand = []
            # Calls may be spread into the extend list (`...nodonPilotWire(true)`).
            for h in re.finditer(r'(?:\b\w+\.(?:modernExtend|extend)\.|\b\w+(?:ModernExtend|Extend)\.|(?<![\w.])|(?<=\.\.\.))(\w+)\(', definition):
                if h.group(1) == 'inchingControlSet':
                    inner = definition[h.end():match_bracket(definition, h.end() - 1)].strip()
                    entries = inching_call(inner, device_endpoints(definition, text))
                    if entries is None:
                        skip('helper_arguments')
                    else:
                        hand.append((h.group(1), ('entries', entries)))
                    continue
                if h.group(1) in HAND:
                    inner = definition[h.end():match_bracket(definition, h.end() - 1)].strip()
                    named = re.fullmatch(r'"([a-z0-9_]+)"', inner)
                    scoped = re.fullmatch(r'\{\s*endpointNames:\s*(\[[^\]]*\])\s*,?\s*\}', inner)
                    counted = re.fullmatch(r'\d', inner)
                    if counted and h.group(1) in COUNTED:
                        hand.append((h.group(1), ('count', int(inner))))
                    elif scoped:
                        ids = device_endpoints(definition, text)
                        names = strings(scoped.group(1))
                        if names and all(n in ids for n in names) and all(
                                e['kind'] in ('enumLookup', 'binary', 'numeric') for e in HAND[h.group(1)]):
                            hand.append((h.group(1), [(n, ids[n]) for n in names]))
                        else:
                            skip('endpoint_or_custom_conversion')
                    elif named and h.group(1) in renamable:
                        hand.append((h.group(1), named.group(1)))
                    elif inner not in ('', '{}') and inner not in HAND_ARGUMENTS.get(h.group(1), ()):
                        # Arguments change names or behavior the transcription does not cover.
                        skip('helper_arguments')
                    else:
                        hand.append((h.group(1), None))
                    continue
                # A helper resolves to the definition's own file, else to the library its
                # prefix (or bare name) is imported from.
                chain = re.search(r'((?:\w+\.)*)$', definition[max(0, h.start(1) - 200):h.start(1)]).group(1)
                source = resolve(rel, chain.split('.')[0], h.group(1))
                if (source, h.group(1)) not in templates:
                    continue
                s0 = h.end() - 1
                inner = definition[s0 + 1:match_bracket(definition, s0)].strip()
                kind, base, params = templates[(source, h.group(1))]
                if params and params[0].startswith('$'):
                    # A string parameter: the call's literal replaces it; without one, the
                    # options it fills are left out.
                    name_of = params[0][1:]
                    given = re.fullmatch(r'"([a-z0-9_]*)"', inner)
                    if inner and not given:
                        skip('helper_arguments')
                        continue
                    base = {k: (f'"{given.group(1)}"' if given else None) if v.strip() == name_of else v
                            for k, v in base.items()}
                    base = {k: v for k, v in base.items() if v is not None}
                    params, inner = [], ''
                if params and params[0].startswith('{'):
                    given = elements(inner)
                    if not given or not given[0].startswith('{'):
                        skip('helper_arguments')
                        continue
                    base = {k: (given[0] if v == params[0][1:] else v) for k, v in base.items()}
                    params, inner = [], (given[1] if len(given) > 1 else '')
                literal = re.fullmatch(r'\[([-\d,\s]*)\]', inner)
                if params and literal:
                    values = [v.strip() for v in literal.group(1).split(',') if v.strip()]
                    if len(values) != len(params):
                        skip('helper_arguments')
                        continue
                    subst = dict(zip(params, values))
                    base = {k: re.sub(r'\b(\w+)\b', lambda w: subst.get(w.group(1), w.group(1)), v)
                            for k, v in base.items()}
                    inner = ''
                if inner and not inner.startswith('{'):
                    skip('helper_arguments')
                    continue
                extra = props(inner[1:match_bracket(inner, 0)]) if inner else {}
                calls.append((kind, {**base, **extra}, h.group(1), source))
            for h in re.finditer(r'(?<![\w.])\w+\.(\w+)\b(?!\s*[\w(.])', definition):
                if h.group(1) in local:
                    kind, body = local[h.group(1)]
                    calls.append((kind, dict(body), h.group(1), rel))
            helpers_done = []
            # lumiOnOff options add Lumi settings to the standard relay (lumi.ts `lumiOnOff`):
            # decoupled mode and relay lock, per named endpoint when given, and power-outage memory.
            for h in re.finditer(r'\blumiOnOff\(', definition):
                inner = definition[h.end():match_bracket(definition, h.end() - 1)].strip()
                o = props(inner[1:match_bracket(inner, 0)]) if inner.startswith('{') else {}
                scope = {'endpointNames': o['endpointNames']} if 'endpointNames' in o else {}
                if o.get('operationMode') == 'true':
                    calls.append(('enumLookup', {**templates[('lib/lumi.ts', 'lumiOperationMode')][1], **scope},
                                  'lumiOnOff', 'lib/lumi.ts'))
                if o.get('lockRelay') == 'true':
                    calls.append(('binary', {**templates[('lib/lumi.ts', 'lumiLockRelay')][1], **scope},
                                  'lumiOnOff', 'lib/lumi.ts'))
                memory = {'"binary"': 'lumiPowerOutageMemory', '"enum"': 'lumiPowerOnBehavior'}.get(o.get('powerOutageMemory'))
                if memory:
                    template = templates[('lib/lumi.ts', memory)]
                    calls.append((template[0], template[1], 'lumiOnOff', 'lib/lumi.ts'))
            endpoint_ids = device_endpoints(definition, text)
            for kind, p, helper, source in calls:
                # Options naming a property of a file-level object constant take its value.
                scope_objects = {**objects[rel], **objects[source]}
                p = {k: deref(v, scope_objects) for k, v in p.items()}
                name = p.get('name', '')
                # Property names are lowercase snake case: an upstream name written with a capital
                # or spaces (efekta.ts `Bar`, `ntc status`) takes that form; a camelCase name,
                # whose words cannot be told apart reliably, is not imported.
                if re.fullmatch(r'"[A-Za-z0-9_ ]+"', name) and not re.search(r'[a-z0-9][A-Z]', name):
                    name = '"%s"' % re.sub(r'[ _]+', '_', name.strip('"').strip().lower())
                    p = {**p, 'name': name}
                if not re.fullmatch(r'"[a-z0-9_]+"', name):
                    skip('name')
                    continue
                if 'fzConvert' in p:
                    skip('endpoint_or_custom_conversion')
                    continue
                # Endpoint-scoped settings keep their endpoint and the upstream `<name>_<endpoint>` name.
                scoped = [(None, None)]
                if 'endpointName' in p or 'endpointNames' in p:
                    scoped = [(n, endpoint_ids.get(n)) for n in strings(p.get('endpointNames') or p['endpointName'])]
                    if not scoped or any(e is None for _, e in scoped):
                        skip('endpoint_or_custom_conversion')
                        continue
                cluster = p.get('cluster', '').strip()
                # A cluster named by a string constant of the definition's or the helper's file.
                if re.fullmatch(r'[A-Za-z_]\w*', cluster):
                    cluster = strings_of[rel].get(cluster) or strings_of[source].get(cluster) or cluster
                cname = cluster.strip('"')
                if cname in clusters:
                    cid, ccode, cattrs = clusters[cname]['id'], clusters[cname]['code'], clusters[cname]['attributes']
                elif cname in CLUSTERS:
                    cid, ccode, cattrs = CLUSTERS[cname]['id'], None, {}
                else:
                    cid = number(cluster, consts)
                    ccode, cattrs = None, {}
                    if cid is None:
                        skip('cluster')
                        continue
                attribute = p.get('attribute', '').strip()
                code = None
                if attribute.startswith('{'):
                    q = props(attribute[1:match_bracket(attribute, 0)])
                    aid, atype = number(deref(q.get('ID', ''), scope_objects), consts), number(q.get('type', ''), consts)
                elif attribute.strip('"') in cattrs:
                    aid, atype, code = cattrs[attribute.strip('"')]
                    if atype == 'param':
                        # The device passes the type to its cluster declaration helper.
                        given = re.search(r'add\w*Cluster\(\s*Zcl\.DataType\.(\w+)\s*\)', definition)
                        atype = TYPES.get(given.group(1)) if given else None
                elif cname in CLUSTERS:
                    a = next((a for a in CLUSTERS[cname]['attributes'] if a['name'] == attribute.strip('"')), None)
                    aid, atype = (a['id'], a['type']) if a else (None, None)
                    code = a.get('manufacturerCode') if a else None
                else:
                    aid = atype = None
                if aid is None or atype is None:
                    skip('attribute')
                    continue
                options = p.get('zigbeeCommandOptions', '')
                if options.startswith('{'):
                    o = props(options[1:match_bracket(options, 0)])
                    if 'manufacturerCode' in o:
                        resolved = number(deref(o['manufacturerCode'], scope_objects), consts)
                        code = resolved if resolved is not None else code
                elif options:
                    code = consts.get(options, code)
                code = code if code is not None else ccode
                # Standard attributes belong to the standard layers; identifiers a standard
                # cluster does not define are the device's own.
                standard = STANDARD_IDS.get(cid)
                # A device file's own extend declaring an explicit identifier and type gives
                # it the device's meaning (ZigbeeTLc reuses hvacUserInterfaceCfg 0x0002 for its
                # comfort smiley); zeesm's thermostat interface reads only 0x0000 and 0x0001.
                own = helper in local and attribute.startswith('{') and (cid, aid) not in INTERPRETED
                if cid < 0xfc00 and code is None and standard is not None and aid in standard and not own:
                    skip('standard_attribute')
                    # A helper wrapping a standard attribute (onokom.ts `systemMode`) is served
                    # by the standard capability of its cluster.
                    if helper:
                        helpers_done.append(helper)
                    continue
                # Lumi Analog Input power is the native zeesm.power reading (src/vendor_lumi.rs).
                if path.name == 'lumi.ts' and (cid, aid) == (0x000c, 0x0055):
                    skip('native_lumi_power')
                    continue
                entry = {'name': name.strip('"'), 'kind': kind, 'cluster': cid, 'attribute': aid, 'type': atype,
                         'manufacturer': code, 'write': p.get('access', '"ALL"').strip('"') in ('ALL', 'STATE_SET', 'SET')}
                # Reporting the definition configures: [minimum s, maximum s, raw change]. A
                # configuration that cannot be read statically keeps `true` (not configured).
                if 'reporting' in p and p['reporting'].strip() not in ('false', 'undefined'):
                    entry['reporting'] = reporting(p['reporting'], objects[source])
                if kind == 'numeric':
                    scale = p.get('scale')
                    if scale is not None:
                        # A number, or a quotient of two (`255 / 100`).
                        quotient = re.fullmatch(r'(\d+(?:\.\d+)?)\s*/\s*(\d+(?:\.\d+)?)', scale.strip())
                        if quotient and float(quotient.group(2)) != 0:
                            scale = repr(float(quotient.group(1)) / float(quotient.group(2)))
                        if not re.fullmatch(r'\d+(\.\d+)?', scale):
                            skip('scale')
                            continue
                        entry['scale'] = float(scale)
                    precision = p.get('precision', '').strip()
                    if re.fullmatch(r'\d', precision):
                        entry['precision'] = int(precision)
                    unit = p.get('unit')
                    if unit and re.fullmatch(r'"[^"]*"', unit):
                        entry['unit'] = unit.strip('"')
                    for k in ('valueMin', 'valueMax'):
                        if k in p and re.fullmatch(r'-?\d+(\.\d+)?', p[k]):
                            entry[k] = float(p[k])
                elif kind == 'enumLookup':
                    lookup = p.get('lookup', '').strip()
                    # A lookup kept in a file-level constant of the helper's or the device's file.
                    if re.fullmatch(r'\w+', lookup):
                        lookup = (objects[source].get(lookup) or objects[rel].get(lookup)
                                  or indexed_lookup(texts[rel], lookup) or '')
                    # Spread file-level constants (`{...baseLookup, ...chimeLookup}`).
                    spread = re.fullmatch(r'\{\s*((?:\.\.\.\w+\s*,?\s*)+)\}', lookup)
                    if spread:
                        parts = [objects[source].get(n) or objects[rel].get(n)
                                 for n in re.findall(r'\.\.\.(\w+)', spread.group(1))]
                        lookup = '{' + ', '.join(q[1:match_bracket(q, 0)] for q in parts) + '}' if all(parts) else ''
                    if not lookup.startswith('{'):
                        skip('lookup')
                        continue
                    pairs = []
                    for k, v in props(lookup[1:match_bracket(lookup, 0)]).items():
                        value = wire_value(v, atype)
                        if value is None:
                            pairs = None
                            break
                        pairs.append([k.strip('"'), value])
                    if not pairs:
                        skip('lookup')
                        continue
                    entry['lookup'] = pairs
                else:
                    on, off = binary_value(p.get('valueOn', ''), atype), binary_value(p.get('valueOff', ''), atype)
                    if not (on and off):
                        skip('binary_values')
                        continue
                    entry['on'], entry['off'] = on, off
                kept = False
                for endpoint_name, endpoint in scoped:
                    item = dict(entry)
                    if endpoint is not None:
                        item['name'] = f"{entry['name']}_{endpoint_name}"
                        item['endpoint'] = endpoint
                        item['endpoint_name'] = endpoint_name
                    if any(a['name'] == item['name'] for a in attributes):
                        skip('duplicate')
                        continue
                    attributes.append(item)
                    kept = True
                if helper and kept:
                    helpers_done.append(helper)
            fz = re.search(r'\bfromZigbee:\s*\[', definition)
            if fz:
                body = definition[fz.end() - 1:match_bracket(definition, fz.end() - 1)]
                hand += [(name, None) for name in HAND_FZ if ':' not in name and re.search(r'\.' + name + r'\b', body)]
                # Device files' own converters, keyed `<file>:<name>` (`local_converters`).
                hand += [(key, None) for key in dict.fromkeys(local_converters(text, path.name, body))
                         if key in HAND_FZ]
            tz = re.search(r'\btoZigbee:\s*\[', definition)
            # Converters a helper in the extend list adds (`HELPER_TZ`) count as listed.
            added = {HELPER_TZ[h] for h in HELPER_TZ if re.search(r'\b' + h + r'\(', definition)}
            if tz or added:
                body = definition[tz.end() - 1:match_bracket(definition, tz.end() - 1)] if tz else ''
                for name in HAND_TZ:
                    if not re.search(r'\.' + name + r'\b', body) and name not in added:
                        continue
                    entries = HAND_TZ[name]
                    if name == 'lumi_switch_operation_mode_basic' and re.search(r'multiEndpoint:\s*true', definition):
                        entries = LUMI_BASIC_TWO_ROCKERS
                    for entry in entries:
                        allowed = entry.get('models') or (converter_models(entry['models_from'])
                                                          if 'models_from' in entry else None)
                        if (allowed is not None and model.group(1) not in allowed) or model.group(1) in entry.get('not_models', ()):
                            continue
                        entry = {k: v for k, v in entry.items() if k not in ('models', 'models_from', 'not_models', 'per_endpoint')}
                        # Per-endpoint settings of multi-endpoint definitions follow their exposes.
                        scoped = []
                        if HAND_TZ[name][0].get('per_endpoint'):
                            names = re.findall(r'"' + entry['name'] + r'"[^)]*\)(?:\.\w+\([^)]*\))*?\.withEndpoint\("(\w+)"\)', definition)
                            ids = device_endpoints(definition, text)
                            scoped = [(n, ids[n]) for n in dict.fromkeys(names) if n in ids]
                        for endpoint_name, endpoint in scoped or [(None, None)]:
                            item = dict(entry)
                            if endpoint is not None:
                                item['name'] = f"{entry['name']}_{endpoint_name}"
                                item['endpoint'] = endpoint
                                item['endpoint_name'] = endpoint_name
                            if any(a['name'] == item['name'] for a in attributes):
                                skip('duplicate')
                                continue
                            attributes.append(item)
                        helpers_done.append(name)
                helpers_done += [name for name in READ_ONLY_TZ if re.search(r'\.' + name + r'\b', body)]
            for helper, variant in hand:
                entries = variant[1] if isinstance(variant, tuple) and variant[0] == 'entries' else (
                    HAND.get(helper) or HAND_FZ[helper])
                if isinstance(variant, tuple):
                    if variant[0] == 'count':
                        entries = entries[:variant[1]]
                elif isinstance(variant, str):
                    entries = [{**entries[0], 'name': variant}]
                elif variant:
                    entries = [{**e, 'name': f"{e['name']}_{n}", 'endpoint': i, 'endpoint_name': n}
                               for n, i in variant for e in entries]
                if helper == 'lumi_operation_mode_basic' and re.search(r'multiEndpoint:\s*true', definition):
                    entries = LUMI_BASIC_TWO_ROCKERS
                kept = False
                for entry in entries:
                    # Hand transcriptions limited to the models whose form they follow.
                    if 'models' in entry and model.group(1) not in entry['models']:
                        continue
                    if any(a['name'] == entry['name'] for a in attributes):
                        skip('duplicate')
                        continue
                    attributes.append({k: v for k, v in entry.items() if k != 'models'})
                    kept = True
                # A helper counts unless every entry belongs to other models.
                if kept or not all('models' in e and model.group(1) not in e['models'] for e in entries):
                    # A device file's own converter is named without its file.
                    helpers_done.append(helper.split(':')[-1])
                    # The toZigbee converters that write its settings.
                    helpers_done += HAND_FZ_WRITERS.get(helper, [])
            # Lytko thermostat and display settings, per endpoint (lytko.ts).
            if path.name == 'lytko.ts':
                extra, done = lytko_settings(definition, text)
                for entry in extra:
                    if any(a['name'] == entry['name'] for a in attributes):
                        skip('duplicate')
                        continue
                    attributes.append(entry)
                helpers_done += done
            # Device-file converter families transcribed by hand (tools/zcl/vendor_families.py).
            extra, done = vendor_families.family_settings(path.name, definition, device_endpoints(definition, text))
            for entry in extra:
                if any(a['name'] == entry['name'] for a in attributes):
                    skip('duplicate')
                    continue
                attributes.append(entry)
            helpers_done += done
            # Settings read from an attribute and set with a cluster command (yandex.ts).
            if path.name == 'yandex.ts':
                codes = {k: int(v, 16) for k, v in re.findall(r'^const (\w+) = (0x[0-9a-fA-F]+);', text, re.M)}
                extra, done, left = set_command_settings(definition, text, codes)
                for entry in extra:
                    if any(a['name'] == entry['name'] for a in attributes):
                        skip('duplicate')
                        continue
                    attributes.append(entry)
                helpers_done += sorted(done)
                for name in left:
                    skip(name)
            # Tuya on/off and light settings, per fingerprint where options depend on the
            # manufacturer name.
            parts, tuya_done, light = tuya_parts(definition, text, path.name)
            # A fingerprint for any manufacturer gets one per manufacturer a predicate names,
            # unless another definition fingerprints that name (upstream matches it there).
            named = sorted(tuya_settings.names(parts))
            for p in [p for p in fingerprints if p[1] is None and named]:
                for name in named:
                    if (p[0], name) not in explicit and (p[0], name) not in seen:
                        seen.add((p[0], name))
                        fingerprints.append([p[0], name])
            groups = {}
            for p in fingerprints:
                extra = tuya_settings.resolve(parts, p[1])
                key = json.dumps(extra, sort_keys=True)
                groups.setdefault(key, (extra, []))[1].append(p)
            for extra, prints in groups.values():
                merged = list(attributes)
                for entry in extra:
                    if any(a['name'] == entry['name'] for a in merged):
                        skip('duplicate')
                        continue
                    merged.append(entry)
                done = sorted(set(helpers_done + tuya_done))
                if merged:
                    devices.append({'model': model.group(1), 'vendor': vendor.group(1),
                                    'description': description.group(1) if description else '',
                                    'file': path.name, 'fingerprints': prints, 'attributes': merged,
                                    **({'light': light} if light else {}),
                                    **({'helpers': done} if done else {}),
                                    **({'skipped': sorted(missing)} if missing else {})})
    out = {
        'source': {'repository': 'https://github.com/Koenkk/zigbee-herdsman-converters', 'commit': COMMIT,
                   'license': 'MIT', 'copyright': 'Copyright (c) 2018 Koen Kanters',
                   'note': 'Statically imported manufacturer attribute mappings; physical compatibility unverified.'},
        'summary': {'devices': len(devices), 'fingerprints': sum(len(d['fingerprints']) for d in devices),
                    'attributes': sum(len(d['attributes']) for d in devices), 'duplicate_fingerprints': duplicates,
                    'vendors': len({d['vendor'] for d in devices}),
                    'skipped': dict(sorted(skipped.items(), key=lambda x: -x[1]))},
        'devices': devices,
    }
    (ROOT / 'zcl/manufacturer_attributes.json').write_text(json.dumps(out, indent=1, ensure_ascii=False) + '\n', encoding='utf-8', newline='\n')
    print(json.dumps(out['summary']))


main()
