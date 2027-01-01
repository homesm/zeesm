#!/usr/bin/env python3
"""Import Tuya datapoint device definitions into zcl/tuya_devices.json.

Source: zigbee-herdsman-converters (MIT). The script reads the TypeScript sources
statically: it never executes upstream code. A definition is imported when it has
`meta.tuyaDatapoints`, legacy datapoint converters (tools/tuya/legacy.py) or modern
datapoint extends (tools/tuya/modern.py) and at least one (model ID, manufacturer name)
fingerprint or zigbeeModel entry. Fingerprints keep their priority, application and hardware versions and
endpoints; whitelabel names are not fingerprints. Fingerprints of other definitions that
compete for an imported name pair or zigbeeModel are listed so selection follows upstream.
As upstream, the first entry of a datapoint decodes it (an unsupported or nameless first
entry leaves it undecoded) and the first entry of a property name writes it; a later
writable entry for a datapoint is kept as a write-only alias.
Each datapoint is kept only when its value converter is one of the declarative kinds
below, or a converter written as code whose shape tools/tuya/inline.py recognises (inline
object literals, local converter objects, library converters with arguments); other custom
converters (schedules, functions) are counted as skipped, labelled by their name, so the
coverage stays honest. Imported definitions are unverified.
Per definition it also keeps `meta.tuyaSendCommand` (the command datapoint writes use)
and the `tuyaBase` `timeStart` (the epoch of time synchronization answers).

Usage: import_converters.py <converters checkout> [commit]
"""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SOURCE = Path(sys.argv[1])
COMMIT = sys.argv[2] if len(sys.argv) > 2 else ''
sys.path.insert(0, str(Path(__file__).resolve().parent))
import composite  # noqa: E402
import inline  # noqa: E402
import legacy  # noqa: E402
import modern  # noqa: E402


def match_bracket(text, start):
    """Index of the bracket closing the one at `start`, skipping strings and comments."""
    pairs = {'[': ']', '{': '}', '(': ')'}
    stack = []
    i = start
    while i < len(text):
        c = text[i]
        if c in '"\'`':
            quote = c
            i += 1
            while i < len(text) and text[i] != quote:
                i += 2 if text[i] == '\\' else 1
        elif text.startswith('//', i):
            i = text.find('\n', i)
            if i < 0:
                return len(text)
        elif text.startswith('/*', i):
            i = text.find('*/', i)
            if i < 0:
                return len(text)
            i += 1
        elif c in pairs:
            stack.append(pairs[c])
        elif c in ')]}':
            stack.pop()
            if not stack:
                return i
        i += 1
    raise ValueError('unbalanced')


def elements(text):
    """Top-level comma-separated elements of a bracketed list body."""
    out, depth, current, i = [], 0, '', 0
    while i < len(text):
        c = text[i]
        if c in '"\'`':
            j = i + 1
            while text[j] != c:
                j += 2 if text[j] == '\\' else 1
            current += text[i:j + 1]
            i = j + 1
            continue
        if text.startswith('//', i):
            i = text.find('\n', i)
            i = len(text) if i < 0 else i
            continue
        if text.startswith('/*', i):
            i = text.find('*/', i)
            i = len(text) if i < 0 else i + 2
            continue
        if c in '[{(':
            depth += 1
        elif c in ']})':
            depth -= 1
        if c == ',' and depth == 0:
            out.append(current.strip())
            current = ''
        else:
            current += c
        i += 1
    if current.strip():
        out.append(current.strip())
    return out


def strings(text):
    return re.findall(r'"((?:[^"\\]|\\.)*)"', text)


# `tuya.enum(N)`, `new Enum(N)`, `new tuya.Enum(N)`: an enum datapoint value.
ENUM = r'(?:new\s+)?(?:tuya\.)?(?:enum|Enum)\((\d+)\)'


def lookup_entries(body):
    """Parse a lookup map literal into (name, value, wire kind) entries."""
    entries = []
    for item in elements(body):
        m = re.fullmatch(r'("?)([^":]+)\1\s*:\s*(.+)', item.strip(), re.S)
        if not m:
            return None
        key, value = m.group(2).strip(), m.group(3).strip()
        e = re.fullmatch(ENUM, value)
        if e:
            entries.append([key, int(e.group(1)), 'enum'])
        elif value in ('true', 'false'):
            entries.append([key, int(value == 'true'), 'bool'])
        elif re.fullmatch(r'-?\d+', value):
            entries.append([key, int(value), 'value'])
        else:
            return None
    return entries or None


def basic(expr):
    """Classify a `valueConverterBasic.*` expression."""
    expr = re.sub(r'\s+', ' ', expr.strip())
    m = re.fullmatch(r'(?:tuya\.)?valueConverterBasic\.(\w+)\((.*)\)', expr, re.S)
    if not m:
        return None
    kind, args = m.group(1), m.group(2).strip()
    if kind == 'raw':
        return {'kind': 'raw', 'write': 'value'}
    if kind in ('divideBy', 'multiplyBy') and re.fullmatch(r'\d+', args):
        n = int(args)
        return {'kind': 'scale', 'divisor': n if kind != 'multiplyBy' else 1 / n, 'write': 'value'}
    # Reads divide; writes send the value unscaled.
    if kind == 'divideByFromOnly' and re.fullmatch(r'\d+', args):
        return {'kind': 'scale_from', 'divisor': int(args), 'write': 'value'}
    if kind == 'scale':
        nums = [int(x) for x in re.findall(r'-?\d+', args)]
        if len(nums) == 4:
            return {'kind': 'range', 'range': nums, 'write': 'value'}
    if kind == 'trueFalse':
        e = re.fullmatch(ENUM + r'|(\d+)', args)
        if e:
            return {'kind': 'equals', 'value': int(e.group(1) or e.group(2)), 'write': None}
    if kind == 'lookup' and args.startswith('{'):
        end = match_bracket(args, 0)
        entries = lookup_entries(args[1:end])
        # An optional second argument names every device value the map does not list.
        rest = args[end + 1:].strip().strip(',').strip()
        fallback = re.fullmatch(r'"([^"\\]+)"', rest)
        if entries and len({e[2] for e in entries}) == 1 and (not rest or fallback):
            conv = {'kind': 'lookup', 'entries': [e[:2] for e in entries], 'write': entries[0][2]}
            if fallback:
                conv['fallback'] = fallback.group(1)
            return conv
    return None


def packed(expr):
    """Structured datapoint families with hand-written zeesm decoders."""
    m = re.fullmatch(r'tuya\.valueConverter\.thermostatScheduleDayMultiDP(?:WithDayNumber\((\d+)(?:, (\d+))?\)|WithTransitionCount\((\d+)\))?', expr)
    if m:
        day = int(m.group(1) or 0)
        transitions = int(m.group(2) or m.group(3) or 4)
        return {'kind': 'schedule', 'day': day, 'transitions': transitions, 'write': 'raw'}
    # devices/tuya.ts `trv603ScheduleConverter(day)`: the same day layout with four transitions,
    # read only when every time is a valid time of day.
    m = re.fullmatch(r'trv603ScheduleConverter\((\d)\)', expr)
    if m:
        return {'kind': 'schedule', 'day': int(m.group(1)), 'transitions': 4, 'checked': True, 'write': 'raw'}
    # TRV603-WZ: a metadata byte (7), the byte count and (time, temperature) byte pairs.
    if expr == 'tuya.valueConverter.thermostatScheduleDayMultiDP_TRV603WZ':
        return {'kind': 'schedule_pairs', 'write': 'raw'}
    # Ten 10-minute-segment periods of a day, read only: writes need the week-day choice and
    # the device's working-day setting upstream keeps in its state.
    if expr == 'tuya.valueConverter.thermostatScheduleDaySingleDP':
        return {'kind': 'schedule_segments', 'write': None}
    # Circuit breaker fault bitmaps; the second form names bit 14 negative power.
    m = re.fullmatch(r'tuya\.valueConverter\.circuitBreakerFaults(1?)', expr)
    if m:
        return {'kind': 'faults', 'negative_power': bool(m.group(1)), 'write': None}
    m = re.fullmatch(r'tuya\.valueConverter\.phaseVariant(2|3|4|5)', expr)
    if m:
        return {'kind': 'phase', 'layout': int(m.group(1)), 'suffix': '', 'write': None}
    m = re.fullmatch(r'tuya\.valueConverter\.phaseVariant2WithPhase\("(\w+)"\)', expr)
    if m:
        return {'kind': 'phase', 'layout': 6, 'suffix': '_' + m.group(1), 'write': None}
    # Any report of the datapoint reads as one fixed value (one scene per button).
    m = re.fullmatch(r'tuya\.valueConverter\.static\("([^"\\]+)"\)', expr)
    if m:
        return {'kind': 'static', 'value': m.group(1), 'write': None}
    return None


def named_converters(lib):
    """`valueConverter.<name>` entries that are declarative."""
    start = lib.index('export const valueConverter = {')
    body = lib[start + len('export const valueConverter = '):]
    body = body[1:match_bracket(body, 0)]
    out = {}
    for item in elements(body):
        m = re.match(r'(\w+)\s*:\s*(.+)', item, re.S)
        if not m:
            continue
        name, expr = m.group(1), m.group(2).strip()
        conv = basic(expr)
        if conv is None and re.fullmatch(r'\{\s*to: \(v: boolean\) => !v,\s*from: \(v: boolean\) => !v,?\s*\}', expr):
            conv = {'kind': 'invert', 'write': 'bool'}
        if conv:
            out[name] = conv
    # Closure positions: ZCL-style counting stays as reported; Inverted flips it.
    out['coverPosition'] = {'kind': 'raw', 'write': 'value'}
    out['coverPositionInverted'] = {'kind': 'inverted', 'write': 'value'}
    out['fault'] = {'kind': 'nonzero', 'write': None}
    # `errorOrBatteryLow` also publishes the error as reported: tools/tuya/inline.py reads it
    # as several properties.
    out['utf16BEHexString'] = {'kind': 'utf16', 'write': None}
    out['onOffNotStrict'] = {'kind': 'lookup', 'entries': [['ON', 1], ['OFF', 0]], 'write': 'bool'}
    # Enum lookup; a text report reads "back" as reversed and any other text as normal.
    out['tubularMotorDirection'] = {'kind': 'lookup', 'entries': [['normal', 0], ['reversed', 1]],
                                    'text': [['back', 'reversed'], ['*', 'normal']], 'write': 'enum'}
    # Two's complement within 4096 or 256: reads above the bound are negative.
    out['localTemperatureCalibration'] = {'kind': 'wrap', 'above': 4000, 'modulus': 4096, 'write': 'value'}
    out['localTemperatureCalibration_256'] = {'kind': 'wrap', 'above': 200, 'modulus': 256, 'write': 'value'}
    # Negative power readings: values above 0x0fffffff read as value - 0x1999999c.
    out['power'] = {'kind': 'wrap', 'above': 0x0FFFFFFF, 'modulus': 0x1999999C, 'write': None}
    # Packed protection records: id, state (0 OFF, 1 ON), value (u16 BE) per 4 bytes, as
    # [id, state property, value property, transform]. `threshold_2` and `threshold_3` write one
    # alarm's record at its position (zero records before it; the first record's value is one
    # byte), taking the paired property's observed value; `threshold_4`-`threshold_8`
    # (`encodeThresholds`) write every record whose values are known. Transforms: 1 tenths,
    # 2 halves, 3 RS-485 baud rate (1200 x 2^value), 4 RS-485 data format.
    def alarms(*pairs):
        return [[i, f'{n}_breaker', f'{n}_threshold', 0] for i, n in pairs]
    out['threshold_2'] = {'kind': 'thresholds', 'layout': 0, 'write': 'raw',
                          'records': alarms((3, 'overload'), (4, 'leakage'), (5, 'high_temperature'))}
    out['threshold_3'] = {'kind': 'thresholds', 'layout': 0, 'write': 'raw',
                          'records': alarms((1, 'over_current'), (3, 'over_voltage'), (4, 'under_voltage'),
                                            (8, 'insufficient_balance'))}
    set1 = [[4, 'leakage_current_alarm', 'leakage_current_threshold', 0],
            [5, 'device_temperature_alarm', 'device_temperature_threshold', 0]]
    set1b = [[3, 'rs485_baud_rate_enabled', 'rs485_baud_rate', 3], [4, 'rs485_address_enabled', 'rs485_address', 0],
             [5, 'rs485_data_format_enabled', 'rs485_data_format', 4], [7, 'high_power_alarm', 'high_power_threshold', 0]]
    set2 = [[1, 'over_current_alarm', 'over_current_threshold', 0], [2, 'unbalanced_load_alarm', 'unbalanced_load_threshold', 0],
            [3, 'over_voltage_alarm', 'over_voltage_threshold', 0], [4, 'under_voltage_alarm', 'under_voltage_threshold', 0],
            [5, 'phase_loss_alarm', '', 0], [7, 'negative_active_power_alarm', '', 0],
            [8, 'custom_data_reporting_interval', 'data_reporting_interval', 0],
            [9, 'device_locating', 'device_locating_threshold', 0]]
    set3 = [[3, 'lost_flow_alarm', 'lost_flow_threshold', 0]]

    def scaled(records, name, transform):
        return [[i, e, v, transform if v == name else t] for i, e, v, t in records]
    out['threshold_4'] = {'kind': 'thresholds', 'layout': 1, 'write': 'raw', 'records': set1}
    out['threshold_5'] = {'kind': 'thresholds', 'layout': 1, 'write': 'raw', 'records': scaled(set2, 'over_current_threshold', 1)}
    out['threshold_6'] = {'kind': 'thresholds', 'layout': 1, 'write': 'raw', 'records': scaled(set3, 'lost_flow_threshold', 1)}
    out['threshold_7'] = {'kind': 'thresholds', 'layout': 1, 'write': 'raw', 'records': set1b}
    out['threshold_8'] = {'kind': 'thresholds', 'layout': 1, 'write': 'raw', 'records': scaled(set2, 'data_reporting_interval', 2)}
    return out


UNITS = {
    'temperature': '°C', 'local_temperature': '°C', 'current_heating_setpoint': '°C',
    'humidity': '%', 'battery': '%', 'illuminance': 'lx', 'illuminance_lux': 'lx',
    'power': 'W', 'voltage': 'V', 'current': 'A', 'energy': 'kWh', 'co2': 'ppm',
    'pm25': 'µg/m³', 'soil_moisture': '%', 'position': '%',
}
WRITABLE_HELPERS = {
    'state', 'brightness', 'child_lock', 'position', 'current_heating_setpoint', 'system_mode',
    'preset', 'local_temperature_calibration', 'power_on_behavior', 'indicator_mode',
    'backlight_mode', 'min_brightness', 'max_brightness', 'window_detection', 'valve_detection',
    'eco_temperature', 'comfort_temperature', 'away_mode', 'boost_time', 'countdown',
    'temperature_unit', 'motor_direction', 'calibration', 'light_type', 'switch_type',
}


def raw_wire(name, definition):
    """Upstream sends a raw value with the type of the value itself, so the property's
    expose decides: a true/false binary is a bool, text is a string, others a number."""
    quoted = re.escape(name)
    if re.search(r'e\.binary\(\s*"%s"\s*,\s*ea\.\w+\s*,\s*(?:true\s*,\s*false|false\s*,\s*true)\s*\)' % quoted, definition):
        return 'bool'
    if re.search(r'e\.text\(\s*"%s"\s*,' % quoted, definition):
        return 'string'
    return 'value'


# meta.tuyaSendCommand values: the cluster command datapoint writes use.
SEND_COMMANDS = {'dataRequest': 0x00, 'sendData': 0x04}


LIBRARY_EXPOSES = {}


def library_exposes(lib):
    """Settable properties of the Tuya library's expose helpers (`tuyaExposes.refresh()` is
    `e.enum("refresh", ea.STATE_SET, ...)`), as helper name -> property name."""
    start = lib.index('const tuyaExposes = {')
    body = lib[start + len('const tuyaExposes = '):]
    body = body[1:match_bracket(body, 0)]
    for item in elements(body):
        m = re.match(r'(\w+)\s*:\s*\([^)]*\)\s*=>\s*e\s*\.\s*\w+\(\s*"(\w+)"\s*,\s*ea\.(STATE_SET|ALL|SET)\b', item, re.S)
        if m:
            LIBRARY_EXPOSES[m.group(1)] = m.group(2)


def settable(name, definition):
    """Whether the definition's exposes let a property be set: by name, by the base name of an
    endpoint-suffixed property (`e.text("name", ea.STATE_SET).withEndpoint("l1")` sets
    `name_l1`), or through a settable expose helper of the Tuya library."""
    access = re.search(r'"%s"\s*,\s*ea\.(STATE_SET|ALL|SET)' % re.escape(name), definition)
    # Endpoint-suffixed helpers (state_l1, brightness_2) keep the helper's access.
    base = re.sub(r'_(l\d+|\d+|ch\d+)$', '', name)
    if base != name and re.search(r'"%s"\s*,\s*ea\.(STATE_SET|ALL|SET)' % re.escape(base), definition):
        access = True
    if any(LIBRARY_EXPOSES.get(h) == name for h in re.findall(r'\b(?:te|tuya\.exposes)\.(\w+)\(', definition)):
        access = True
    # A fan expose's speed feature (`e.fan().withSpeed()`) is settable.
    if name == 'speed' and re.search(r'\be\.fan\(\)[^,]*\.withSpeed\(', definition):
        access = True
    # Per-day schedule texts exposed through the shared helper or one text per day.
    if name.startswith('schedule_') and (
            re.search(r'scheduleAllDays\(\s*ea\.(STATE_SET|ALL)', definition)
            or re.search(r'e\.text\(\s*`schedule_\$\{day\}`\s*,\s*ea\.(STATE_SET|ALL)', definition)):
        access = True
    return bool(access or name in WRITABLE_HELPERS or base in WRITABLE_HELPERS)


def writable(name, conv, definition):
    if conv['write'] is None:
        return None
    return conv['write'] if settable(name, definition) else None


def top_level(definition):
    """Top-level `key: value` properties of a definition object literal."""
    out = {}
    for item in elements(definition[1:match_bracket(definition, 0)]):
        m = re.match(r'(\w+)\s*:\s*(.+)', item, re.S)
        if m:
            out[m.group(1)] = m.group(2).strip()
    return out


def number(text):
    text = text.strip()
    if re.fullmatch(r'-?\d+|0x[0-9a-fA-F]+', text):
        return int(text, 0)
    return None


def numbers(text):
    """A literal array of integers, or None."""
    text = text.strip()
    if not text.startswith('['):
        return None
    values = [number(x) for x in elements(text[1:match_bracket(text, 0)])]
    return None if any(v is None for v in values) else values


ENDPOINT_KEYS = {'ID': 'id', 'profileID': 'profile_id', 'deviceID': 'device_id',
                 'inputClusters': 'input_clusters', 'outputClusters': 'output_clusters'}


def fingerprint_object(text):
    """A fingerprint object literal: (model, manufacturer, conditions) or a reason string.
    Conditions hold the fields zeesm matches besides the names; any other field makes the
    fingerprint unsupported."""
    fields, conditions = {}, {}
    for item in elements(text[1:match_bracket(text, 0)]):
        m = re.match(r'(\w+)\s*:\s*(.+)', item, re.S)
        if not m:
            return 'shape'
        fields[m.group(1)] = m.group(2).strip()
    model = re.fullmatch(r'"([^"\\]+)"', fields.pop('modelID', ''))
    manufacturer = re.fullmatch(r'"([^"\\]+)"', fields.pop('manufacturerName', ''))
    for key, name in (('priority', 'priority'), ('applicationVersion', 'application_version'),
                      ('hardwareVersion', 'hardware_version')):
        if key in fields:
            value = number(fields.pop(key))
            if value is None:
                return 'shape'
            conditions[name] = value
    if 'endpoints' in fields:
        body = fields.pop('endpoints')
        if not body.startswith('['):
            return 'shape'
        endpoints = []
        for e in elements(body[1:match_bracket(body, 0)]):
            if not e.startswith('{'):
                return 'shape'
            endpoint = {}
            for item in elements(e[1:match_bracket(e, 0)]):
                m = re.match(r'(\w+)\s*:\s*(.+)', item, re.S)
                if not m or m.group(1) not in ENDPOINT_KEYS:
                    return 'endpoint field'
                value = numbers(m.group(2)) if m.group(1).endswith('Clusters') else number(m.group(2))
                if value is None:
                    return 'shape'
                endpoint[ENDPOINT_KEYS[m.group(1)]] = value
            if 'id' not in endpoint:
                return 'shape'
            endpoints.append(endpoint)
        conditions['endpoints'] = endpoints
    if fields:
        return 'field ' + ','.join(sorted(fields))
    if not model:
        return 'no model'
    if not manufacturer:
        return 'no manufacturer'
    return model.group(1), manufacturer.group(1), conditions


def definition_fingerprints(value, unsupported):
    """(model, manufacturer, conditions) of a definition's `fingerprint` property. Whitelabel
    names are not fingerprints: upstream selects definitions by `fingerprint` only."""
    out = []
    parts = elements(value[1:match_bracket(value, 0)]) if value.startswith('[') else [value]
    for part in parts:
        part = part.strip()
        f = re.fullmatch(r'(?:\.\.\.)?tuya\.fingerprint\(\s*"([^"]+)"\s*,\s*(\[.*\])\s*,?\s*\)', part, re.S)
        if f:
            out += [(f.group(1), name, {}) for name in strings(f.group(2))]
        elif part.startswith('{'):
            parsed = fingerprint_object(part)
            if isinstance(parsed, str):
                unsupported[parsed] = unsupported.get(parsed, 0) + 1
            else:
                out.append(parsed)
        else:
            unsupported['expression'] = unsupported.get('expression', 0) + 1
    return out


def print_entry(model, manufacturer, conditions):
    return [model, manufacturer, conditions] if conditions else [model, manufacturer]


def legacy_groups(legacy_fz, legacy_tz, definition, manufacturers):
    """Datapoints of a definition built from legacy converters (tools/tuya/legacy.py), as
    groups of manufacturer names that read and write them alike: [(names, datapoints, write
    aliases)], where `None` among the names stands for a device matched by its Zigbee model
    alone, and the converters left untranscribed. A datapoint is writable when the definition
    lists the toZigbee converter that writes it."""
    missing, covered, variants = set(), set(), {}
    for manufacturer in list(dict.fromkeys(manufacturers)) + [None]:
        datapoints, aliases = [], []
        for name in legacy_fz:
            build = legacy.CONVERTERS.get(name)
            built = build(definition, manufacturer) if build else None
            if built is None:
                missing.add(name)
                continue
            for d in built:
                d = dict(d)
                writer = d.pop('writer', None)
                alias = d.pop('alias', False)
                if writer:
                    covered.add(writer)
                if writer not in legacy_tz:
                    d['write'] = None
                if alias:
                    if d['write']:
                        aliases.append(d)
                else:
                    datapoints.append(d)
        key = json.dumps([datapoints, aliases], sort_keys=True)
        variants.setdefault(key, ([], datapoints, aliases))[0].append(manufacturer)
    missing.update(n for n in legacy_tz if n not in covered)
    return list(variants.values()), missing


# A lookup map chosen by a Zigbee2MQTT device option (`(options) => options.invert_cover ? {...}
# : {...}`): zeesm offers no per-device converter options, so the map for the option's default
# (unset, false) applies.
OPTION_LOOKUP = re.compile(r'tuya\.valueConverterBasic\.lookup\( ?\(options\) => options\.\w+ \? (\{[^{}]*\}) : (\{[^{}]*\})(?:, null)? ?\)')
# `tv02Preset` writes holiday as 2 for this manufacturer name, 3 for every other.
TV02_HOLIDAY_2 = '_TZE200_mudxchsu'


def lookup_conv(entries, fallback=None):
    """A declarative lookup from [name, value, wire kind] entries of one wire kind."""
    if not entries or len({e[2] for e in entries}) != 1:
        return None
    conv = {'kind': 'lookup', 'entries': [e[:2] for e in entries], 'write': entries[0][2]}
    if fallback is not None:
        conv['fallback'] = fallback
    return conv


def transcribed(expr, name, definition, constants, text, local=True):
    """A converter written as code (tools/tuya/inline.py) as a conversion, 'none' for a
    nameless converter that decodes nothing, or None. A conversion without a writer is
    read-only (`write` None)."""
    conv = recognised(expr, name, definition, constants, text, local)
    if isinstance(conv, dict):
        conv.setdefault('write', None)
    return conv


def recognised(expr, name, definition, constants, text, local):
    expr = inline.squash(expr)
    if expr == 'tuya.valueConverter.tv02Preset()' and TV02_HOLIDAY_2 in definition:
        return None
    conv = inline.library(expr)
    if conv:
        return conv
    option = OPTION_LOOKUP.fullmatch(expr)
    if option:
        return lookup_conv(lookup_entries(option.group(2)[1:-1]))
    m = re.fullmatch(r'tuya\.valueConverterBasic\.lookup\((.*)\)', expr)
    if m:
        found = inline.evaluate_lookup(m.group(1), constants)
        if found is None:
            return None
        entries, wire, fallback = found
        if wire == 'string':
            return {'kind': 'texts', 'entries': entries, 'write': 'string'}
        if wire is None:
            # A file constant: its own entries carry their kinds.
            start = re.search(r'^const %s = \{' % re.escape(m.group(1).split(',')[0].strip()), text, re.M)
            body = text[start.end() - 1:match_bracket(text, start.end() - 1) + 1]
            return lookup_conv(lookup_entries(body[1:-1]), fallback)
        return lookup_conv([[n, v, wire] for n, v in entries], fallback)
    if local:
        member = inline.local_member(expr, text)
        if member is not None:
            return basic(member) or recognised(member, name, definition, constants, text, False)
        # A device file's converter object (`const tuyaActionSceneSwitch = {from: ...}`).
        named = re.search(r'^const %s(?:: [\w.<>]+)? = \{' % re.escape(expr), text, re.M) \
            if re.fullmatch(r'[A-Za-z_]\w*', expr) else None
        if named:
            body = text[named.end() - 1:match_bracket(text, named.end() - 1) + 1]
            return recognised(body, name, definition, constants, text, False)
    parts = inline.members(expr, elements)
    if parts is not None:
        found = inline.chars(parts)
        if found:
            return found
        if set(parts) == {'to'}:
            fn = inline.arrow(parts['to'])
            found = inline.template(inline.rename(fn[1], fn[0])) if fn else None
            if found:
                return found
        return inline.inline(expr, name, definition, constants, elements,
                             settable=name is not None and settable(name, definition))
    return None


# `tuyaBase` options zeesm implements: datapoints, the time epoch, the configure query (setup
# queries every datapoint device) and these behaviours, kept per definition.
BASE_FLAGS = {'forceTimeUpdates': 'force_time', 'queryOnDeviceAnnounce': 'query_on_announce',
              'bindBasicOnConfigure': 'bind_basic'}
BASE_KNOWN = {'dp', 'timeStart', 'queryOnConfigure', 'queryIntervalSeconds'} | set(BASE_FLAGS)


def base_options(definition, manufacturers=()):
    """A definition's `tuyaBase({...})` options as ({'base': [flags], 'query_interval': s},
    labels of options not transcribed). An option given as a test of the manufacturer name
    (`(device) => device.manufacturerName !== "_TZE..."`) applies when it holds for every
    fingerprint of the definition and not at all when it holds for none."""
    m = re.search(r'tuyaBase\(\s*\{', definition)
    if not m:
        return {}, set()
    body = definition[m.end() - 1:match_bracket(definition, m.end() - 1) + 1]
    out, unread = {}, set()
    for item in elements(body[1:-1]):
        kv = re.fullmatch(r'(\w+)\s*:\s*(.+)', item.strip(), re.S)
        if not kv or kv.group(1) not in BASE_KNOWN:
            unread.add('tuyaBase.' + (kv.group(1) if kv else 'shape'))
            continue
        key, value = kv.group(1), re.sub(r'\s+', ' ', kv.group(2).strip())
        if key in BASE_FLAGS:
            test = re.fullmatch(r'\((\w+)\) => \1\.manufacturerName (===|!==) "([^"]+)"', value)
            if test and manufacturers:
                held = {(name == test.group(3)) == (test.group(2) == '===') for name in manufacturers}
                value = 'true' if held == {True} else 'false' if held == {False} else value
            if value == 'true':
                out.setdefault('base', []).append(BASE_FLAGS[key])
            elif value != 'false':
                unread.add('tuyaBase.' + key)
        elif key == 'queryIntervalSeconds':
            if re.fullmatch(r'\d+(?: \* \d+)*', value):
                seconds = 1
                for factor in value.split(' * '):
                    seconds *= int(factor)
                out['query_interval'] = seconds
            else:
                unread.add('tuyaBase.' + key)
    return out, unread


FILE_CONSTANTS = {}


def constants(path, text):
    """A device file's numeric and lookup constants (tools/tuya/inline.py), read once."""
    if path not in FILE_CONSTANTS:
        FILE_CONSTANTS[path] = inline.file_constants(text)
    return FILE_CONSTANTS[path]


def skip_label(expr):
    """The name an unimported converter is reported by: the library or local converter's
    own name (`thermostatHolidayStartStop`, `convLocal.name`), or `inline` for code written
    in the definition."""
    expr = expr.strip()
    m = re.match(r'tuya\.valueConverter(?:Basic)?\.(\w+)', expr)
    if m:
        return m.group(1)
    m = re.match(r'(\w+(?:\.\w+)?)', expr)
    return m.group(1) if m else 'inline'


def main():
    lib = (SOURCE / 'src/lib/tuya.ts').read_text(encoding='utf-8')
    named = named_converters(lib)
    library_exposes(lib)
    devices, skipped, unsupported = [], {}, {}
    # Every upstream definition in index order: (file, file text, fingerprints, definition).
    upstream = []
    for path in sorted((SOURCE / 'src/devices').glob('*.ts')):
        text = path.read_text(encoding='utf-8')
        m = re.search(r'export const definitions[^=]*=\s*\[', text)
        if not m:
            continue
        start = m.end() - 1
        for definition in elements(text[start + 1:match_bracket(text, start)]):
            if not definition.startswith('{'):
                continue
            props = top_level(definition)
            prints = definition_fingerprints(props['fingerprint'], unsupported) if 'fingerprint' in props else []
            # Model IDs that select the definition when no fingerprint of any definition matches.
            zigbee = strings(props['zigbeeModel']) if props.get('zigbeeModel', '').startswith('[') else []
            upstream.append((path, text, prints, zigbee, definition))
    keys, zigbee_models = set(), set()
    for order, (path, text, prints, zigbee, definition) in enumerate(upstream):
        # Definitions built from legacy datapoint converters (`legacy.fz.tuya_switch`).
        legacy_fz, legacy_tz = [], []
        # Modern datapoint extends (`tuya.modernExtend.dpBinary`), each decoding its datapoint.
        modern_points, modern_aliases, modern_missing = modern.datapoints(definition, elements, match_bracket, text)
        with_table = 'tuyaDatapoints' in definition
        if not with_table:
            props = top_level(definition)
            legacy_fz = re.findall(r'\blegacy\.(?:fz|fromZigbee)\.(\w+)', props.get('fromZigbee', ''))
            legacy_tz = re.findall(r'\blegacy\.(?:tz|toZigbee)\.(\w+)', props.get('toZigbee', ''))
            if not any(n in legacy.CONVERTERS for n in legacy_fz):
                legacy_fz, legacy_tz = [], []
                if not (modern_points or modern_aliases):
                    continue
        model = re.search(r'\bmodel:\s*"([^"]+)"', definition)
        vendor = re.search(r'\bvendor:\s*"([^"]+)"', definition)
        description = re.search(r'\bdescription:\s*"([^"]+)"', definition)
        if not (model and vendor and (prints or zigbee)):
            continue
        # File-level aliases such as `const tvc = tuya.valueConverter`.
        aliases = re.findall(r'^const (\w+) = (tuya\.valueConverter(?:Basic)?);', text, re.M)
        # Upstream decodes a report with the first entry for its datapoint, whatever its name
        # or converter, and writes a property through the first entry with its name.
        datapoints, write_aliases, seen_dps, claimed, missing = [], [], set(), set(), set()
        groups = None
        if legacy_fz:
            groups, missing = legacy_groups(legacy_fz, legacy_tz, definition, [p[1] for p in prints])
        dp_start = definition.index('[', definition.index('tuyaDatapoints')) if with_table else len(definition)

        def skip(label):
            skipped[label] = skipped.get(label, 0) + 1
            # Later entries of a decoded datapoint and nameless entries without a converter
            # add nothing upstream decodes; every other skip leaves a feature out.
            if label not in ('duplicate', 'unnamed'):
                missing.add(label)

        table = elements(definition[dp_start + 1:match_bracket(definition, dp_start)]) if with_table else []
        # Thermostats whose system mode combines two datapoints, and their schedule triples
        # (tools/tuya/composite.py).
        joint = composite.combined(table, text, elements)
        claimed.update(joint['names'])
        for entry in table:
            if not entry.startswith('['):
                found = inline.invoked(inline.squash(entry))
                if found is None or found[0] in seen_dps or found[1] in claimed:
                    skip('spread')
                    continue
                dp, name, read, write = found
                seen_dps.add(dp)
                datapoints.append({'dp': dp, 'name': f'datapoint_{dp}', **read, 'write': None})
                claimed.update(s['name'] for s in read['subs'])
                if settable(name, definition):
                    write_aliases.append({'dp': dp, 'name': name, **write})
                continue
            parts = elements(entry[1:-1])
            if len(parts) < 3 or not re.fullmatch(r'\d+|0x[0-9a-fA-F]+', parts[0]):
                skip('shape')
                continue
            dp = int(parts[0], 0)
            first = dp not in seen_dps
            seen_dps.add(dp)
            if dp in joint['dps']:
                if first:
                    datapoints += [p for p in joint['datapoints'] if p['dp'] == dp]
                    write_aliases += [a for a in joint['aliases'] if a['dp'] == dp]
                continue
            raw_name = parts[1].strip()
            name = raw_name.strip('"') if re.fullmatch(r'"[a-z0-9_]+"', raw_name) else None
            first_named = name is not None and name not in claimed
            if name is not None:
                claimed.add(name)
            expr = re.sub(r'\s+', ' ', parts[2].strip())
            for alias, target in aliases:
                expr = re.sub(r'(?<![\w.])%s\.' % alias, target + '.', expr)
            conv = packed(expr)
            ref = re.fullmatch(r'tuya\.valueConverter\.(\w+)', expr)
            if conv is None and expr != 'null':
                conv = named.get(ref.group(1)) if ref else basic(expr)
            if conv is None and expr != 'null':
                conv = transcribed(expr, name, definition, constants(path, text), text)
                # A library converter returning several properties keeps them for a named
                # entry only where its own result is one of them (tools/tuya/inline.py).
                if conv not in (None, 'none') and conv['kind'] == 'many' and name is not None:
                    conv = inline.named_many(expr, name, conv)
            if conv == 'none':
                # `{from: () => undefined}`: upstream decodes nothing for this datapoint.
                skip('unnamed')
                continue
            multi = conv is not None and conv['kind'] in ('phase', 'thresholds', 'many')
            if raw_name == 'null' and multi:
                # Threshold datapoints are written through their records' properties, so each
                # keeps a name of its own; so does a datapoint read as several properties.
                name = ('phase' + conv['suffix'] if conv['kind'] == 'phase' else f'thresholds_{dp}'
                        if conv['kind'] == 'thresholds' else f'datapoint_{dp}')
            # A named threshold entry (`alarm_set_1`) carries its records' properties; entries
            # naming one record's property only write it through the first entry.
            if conv is not None and conv['kind'] == 'thresholds' and not first and raw_name != 'null':
                skip('duplicate')
                continue
            if name is None:
                # A nameless entry without a multi-property converter (`[12, null, null]`); as
                # the first entry it leaves the datapoint undecoded and later entries only write.
                skip('shape' if raw_name != 'null' else 'unnamed' if expr == 'null' else 'unnamed_converter')
                continue
            if conv is None:
                skip(skip_label(expr))
                continue
            if conv['kind'] == 'raw' and conv['write'] == 'value':
                conv = {**conv, 'write': raw_wire(name, definition)}
            item = {'dp': dp, 'name': name, **{k: v for k, v in conv.items() if k not in ('write', 'only_write')}}
            item['write'] = writable(name, conv, definition) if first_named and not multi else None
            # Threshold records are written through their own properties (`src/tuya.rs`).
            if multi and conv['kind'] == 'thresholds':
                item['write'] = 'raw'

            if name in UNITS and conv['kind'] in ('raw', 'scale', 'scale_from', 'range', 'inverted', 'wrap', 'number', 'field'):
                item['unit'] = UNITS[name]
            if conv.get('only_write'):
                # A converter without `from` writes its datapoint and never decodes it.
                if item['write']:
                    item.pop('unit', None)
                    write_aliases.append(item)
                else:
                    skip('unexposed_writer')
                continue
            if first:
                datapoints.append(item)
            elif item['write']:
                # A later entry for a datapoint never decodes; it is the property's writer.
                item.pop('unit', None)
                write_aliases.append(item)
            else:
                skip('duplicate')
        if not legacy_fz:
            # A modern extend on a datapoint the table already maps, or writing a property
            # another entry writes, would decode or write it a second way. Read-only properties
            # (one `action` per scene datapoint) may come from several datapoints.
            for p in modern_points:
                props_ = {s['name'] for s in p['subs']} if p['kind'] == 'many' else {p['name']}
                written = {a['name'] for a in modern_aliases if a['dp'] == p['dp']} | ({p['name']} if p['write'] else set())
                if p['dp'] in seen_dps or written & claimed:
                    skip('datapoint_conflict')
                    continue
                seen_dps.add(p['dp'])
                claimed.update(props_)
                datapoints.append(p)
            write_aliases += [a for a in modern_aliases if a['dp'] in seen_dps]
            for label in sorted(modern_missing):
                skip(label)
        if groups is None:
            groups = [([p[1] for p in prints] + [None], datapoints, write_aliases)]
        for names, datapoints, write_aliases in groups:
            # A property reads one kind of value: names (lookups, fixed and action texts) or values.
            # Upstream lets a later datapoint publish the other kind under the same name (a relay
            # status read raw from one datapoint and named from another); that later reader is
            # left out and the definition stays partly supported.
            kinds, kept = {}, []
            for p in datapoints:
                readers = p['subs'] if p['kind'] == 'many' else [p]
                ok = []
                for r in readers:
                    if r['kind'] in ('phase', 'thresholds'):
                        ok.append(r)
                        continue
                    named_kind = r['kind'] in ('lookup', 'static', 'action', 'texts', 'power', 'mode') \
                        or (r['kind'] == 'field' and bool(r['names']))
                    if kinds.setdefault(r['name'], named_kind) != named_kind:
                        skip('mixed_property')
                        continue
                    ok.append(r)
                if p['kind'] == 'many':
                    if ok:
                        kept.append({**p, 'subs': ok})
                elif ok:
                    kept.append(p)
            datapoints = kept
            # Upstream nests an alarm set's records under its datapoint (`alarm_set_2`); zeesm lists
            # them as properties, so a record named like another datapoint of the device
            # (`device_locating`) takes the datapoint's name as a prefix.
            others = {p['name'] for p in datapoints + write_aliases if p['kind'] != 'thresholds'}
            for p in datapoints:
                if p['kind'] == 'thresholds':
                    own = lambda n: f"{p['name']}_{n}" if n in others else n
                    p['records'] = [[i, own(s), own(v) if v else v, t] for i, s, v, t in p['records']]
            if not (datapoints or write_aliases):
                continue
            # A definition split by manufacturer name keeps each group's fingerprints; a device
            # matched by Zigbee model alone reads as upstream does without a manufacturer name.
            group_prints = [p for p in prints if p[1] in names]
            group_zigbee = zigbee if None in names else []
            if not (group_prints or group_zigbee):
                continue
            keys.update((p[1], p[0]) for p in group_prints)
            zigbee_models.update(group_zigbee)
            device = {
                'model': model.group(1), 'vendor': vendor.group(1),
                'description': description.group(1) if description else '',
                'file': path.name, 'order': order,
                'fingerprints': [print_entry(*p) for p in group_prints], 'datapoints': datapoints,
            }
            if group_zigbee:
                device['zigbee_models'] = group_zigbee
            if write_aliases:
                device['write_aliases'] = write_aliases
            if missing:
                device['skipped'] = sorted(missing)
            send = re.search(r'\btuyaSendCommand:\s*"(\w+)"', definition)
            if send and send.group(1) != 'dataRequest':
                if send.group(1) not in SEND_COMMANDS:
                    raise ValueError('unknown tuyaSendCommand %s (%s)' % (send.group(1), model.group(1)))
                device['send_command'] = send.group(1)
            # Legacy writers that send with sendData (`legacy.SEND_DATA`).
            if legacy_tz and set(legacy_tz) <= legacy.SEND_DATA:
                device['send_command'] = 'sendData'
            # Without timeStart upstream leaves time requests unanswered ("off").
            epoch = re.search(r'tuyaBase\(\{[^}]*\btimeStart:\s*"(\d+)"', definition)
            if epoch:
                device['time_start'] = epoch.group(1)
            base, unread = base_options(definition, [p[1] for p in group_prints])
            device.update(base)
            if unread:
                device['skipped'] = sorted(set(device.get('skipped', [])) | unread)
            devices.append(device)
    # Fingerprints of other definitions for an imported (manufacturer, model), or for a model
    # ID an imported definition lists in zigbeeModel: upstream picks the highest priority
    # fingerprint match among all definitions before it falls back to zigbeeModel.
    imported = {d['order'] for d in devices}
    others = []
    for order, (path, text, prints, zigbee, definition) in enumerate(upstream):
        if order in imported:
            continue
        model = re.search(r'\bmodel:\s*"([^"]+)"', definition)
        for p in prints:
            if (p[1], p[0]) in keys or p[0] in zigbee_models:
                others.append({'model': model.group(1) if model else '', 'file': path.name, 'order': order,
                               'fingerprint': print_entry(*p)})
    out = {
        'source': {'repository': 'https://github.com/Koenkk/zigbee-herdsman-converters', 'commit': COMMIT,
                   'license': 'MIT', 'copyright': 'Copyright (c) 2018 Koen Kanters',
                   'note': 'Statically imported datapoint mappings; physical compatibility unverified.'},
        'summary': {'devices': len(devices), 'fingerprints': sum(len(d['fingerprints']) for d in devices),
                    'zigbee_models': sum(len(d.get('zigbee_models', [])) for d in devices),
                    'conditional_fingerprints': sum(len(p) == 3 for d in devices for p in d['fingerprints']),
                    'competing_fingerprints': len(others),
                    'datapoints': sum(len(d['datapoints']) for d in devices),
                    'write_aliases': sum(len(d.get('write_aliases', [])) for d in devices),
                    'unsupported_fingerprints': dict(sorted(unsupported.items(), key=lambda x: -x[1])),
                    'skipped_datapoints': dict(sorted(skipped.items(), key=lambda x: -x[1]))},
        'devices': devices,
        'competing_fingerprints': others,
    }
    (ROOT / 'zcl/tuya_devices.json').write_text(json.dumps(out, indent=1, ensure_ascii=False) + '\n', encoding='utf-8', newline='\n')
    print(json.dumps(out['summary'])[:2500])


main()
