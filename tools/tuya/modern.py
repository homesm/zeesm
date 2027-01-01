"""Tuya modern datapoint extends transcribed as datapoint tables.

Used by tools/tuya/import_converters.py. zigbee-herdsman-converters (MIT, commit fff5ded,
src/lib/tuya.ts `tuyaModernExtend`) builds some definitions from one extend per datapoint
(`dpBinary`, `dpNumeric`, `dpEnumLookup`, `dpLight` and helpers preset from them) instead of
`meta.tuyaDatapoints`. Each such extend adds its own fromZigbee converter, which decodes its
datapoint from every report, and unless `readOnly` a toZigbee converter writing the property
with the extend's datapoint type. A property of an extend with an `endpoint` is named
`<name>_<endpoint>`. Several extends on one datapoint each decode it (a lookup that does not
list the value decodes nothing), so they become one reader of several properties with a write
alias per settable property.

An extend whose arguments are not literals, or a helper not listed here, is reported by its
name and leaves the definition partly supported.
"""
import re

TYPES = {'bool': 'bool', 'number': 'value', 'value': 'value', 'enum': 'enum', 'string': 'string',
         'raw': 'raw', 'bitmap': 'value'}
UNITS = {'temperature': '°C', 'humidity': '%', 'battery': '%', 'illuminance': 'lx'}


def literal(text):
    """A JSON-like literal: a string, true/false, an integer, or None when it is no literal."""
    text = text.strip()
    m = re.fullmatch(r'"([^"\\]*)"', text)
    if m:
        return m.group(1)
    if text in ('true', 'false'):
        return text == 'true'
    if re.fullmatch(r'0x[0-9a-fA-F]+', text):
        return int(text, 16)
    if re.fullmatch(r'-?\d+', text):
        return int(text)
    return None


def arguments(call, elements, match_bracket):
    """The object literal argument of a call as {key: source text}, or None."""
    start = call.find('({')
    if start < 0:
        return {} if re.search(r'\(\s*\)\s*$', call) else None
    body = call[start + 1:match_bracket(call, start + 1) + 1]
    out = {}
    for item in elements(body[1:-1]):
        m = re.fullmatch(r'(\w+)\s*:\s*(.+)', item.strip(), re.S)
        if not m:
            return None
        out[m.group(1)] = m.group(2).strip()
    return out


def wire(args):
    m = re.fullmatch(r'(?:tuya\.)?dataTypes\.(\w+)', args.get('type', ''))
    return TYPES.get(m.group(1)) if m else None


def pairs(text, elements):
    """A `[property value, device value]` pair of literals."""
    if not text.startswith('['):
        return None
    items = [literal(x) for x in elements(text.strip()[1:-1])]
    return items if len(items) == 2 and None not in items else None


def lookup(text, elements):
    """A lookup map literal as [[name, int value]], booleans as 1 and 0."""
    if not text.startswith('{'):
        return None
    entries = []
    for item in elements(text.strip()[1:-1]):
        m = re.fullmatch(r'"?([^":]+?)"?\s*:\s*(.+)', item.strip(), re.S)
        value = literal(m.group(2)) if m else None
        if value is None or isinstance(value, str):
            return None
        entries.append([m.group(1).strip(), int(value)])
    return entries or None


def binary(on, off, write):
    """`dpBinary`: a report equal to the on value reads as the on property value, any other
    as the off one; a write of the on property value sends the on value, any other the off."""
    if isinstance(on[0], bool) and isinstance(off[0], bool):
        if isinstance(on[1], bool) and isinstance(off[1], bool) and on[1] != off[1]:
            # Booleans read as they are or inverted.
            return {'kind': 'raw' if on[0] == on[1] else 'invert'}
        if write is None and not isinstance(on[1], (bool, str)):
            return {'kind': 'equals', 'value': on[1]}
        return None
    if isinstance(on[0], str) and isinstance(off[0], str) and not isinstance(on[1], str) and not isinstance(off[1], str):
        return {'kind': 'lookup', 'entries': [[on[0], int(on[1])], [off[0], int(off[1])]], 'fallback': off[0]}
    return None


def numeric(args):
    scale = args.get('scale')
    if scale is None:
        return {'kind': 'raw'}
    value = literal(scale)
    if isinstance(value, int) and not isinstance(value, bool) and value > 0:
        return {'kind': 'scale', 'divisor': value}
    m = re.fullmatch(r'\[\s*(-?\d+)\s*,\s*(-?\d+)\s*,\s*(-?\d+)\s*,\s*(-?\d+)\s*\]', scale)
    if m:
        return {'kind': 'range', 'range': [int(x) for x in m.groups()]}
    return None


def preset(name, args):
    """Arguments of the helpers preset from the three basic extends (later keys win, as the
    helpers spread their caller's arguments last)."""
    defaults = {
        'dpTemperature': ('dpNumeric', {'name': '"temperature"', 'type': 'dataTypes.number', 'readOnly': 'true', 'scale': '10'}),
        'dpHumidity': ('dpNumeric', {'name': '"humidity"', 'type': 'dataTypes.number', 'readOnly': 'true'}),
        'dpBattery': ('dpNumeric', {'name': '"battery"', 'type': 'dataTypes.number', 'readOnly': 'true'}),
        'dpIlluminance': ('dpNumeric', {'name': '"illuminance"', 'type': 'dataTypes.number', 'readOnly': 'true'}),
        'dpBatteryState': ('dpEnumLookup', {'name': '"battery_state"', 'type': 'dataTypes.number',
                                            'lookup': '{low: 0, medium: 1, high: 2}', 'readOnly': 'true'}),
        'dpTemperatureUnit': ('dpEnumLookup', {'name': '"temperature_unit"', 'type': 'dataTypes.enum',
                                               'lookup': '{celsius: 0, fahrenheit: 1}', 'readOnly': 'true'}),
        'dpAction': ('dpEnumLookup', {'name': '"action"', 'type': 'dataTypes.number', 'readOnly': 'true'}),
        'dpOnOff': ('dpBinary', {'name': '"state"', 'type': 'dataTypes.bool', 'valueOn': '["ON", true]',
                                 'valueOff': '["OFF", false]'}),
        'dpPowerOnBehavior': ('dpEnumLookup', {'name': '"power_on_behavior"', 'type': 'dataTypes.enum',
                                               'lookup': '{off: 0, on: 1, previous: 2}'}),
        'dpBacklightMode': ('dpEnumLookup', {'name': '"backlight_mode"', 'type': 'dataTypes.enum',
                                             'lookup': '{off: 0, normal: 1, inverted: 2}'}),
        'dpChildLock': ('dpBinary', {'name': '"child_lock"', 'type': 'dataTypes.bool', 'valueOn': '["LOCK", true]',
                                     'valueOff': '["UNLOCK", false]'}),
    }
    if name in ('dpNumeric', 'dpBinary', 'dpEnumLookup'):
        return name, args
    if name not in defaults:
        return None, None
    base, values = defaults[name]
    return base, {**values, **args}


def entries(name, args, elements, match_bracket):
    """The datapoint entries of one extend call: [(dp, property, conv, wire or None)], or None."""
    if name == 'dpLight':
        out = []
        endpoint = literal(args.get('endpoint', '""')) or ''
        for key, prop in (('state', 'state'), ('brightness', 'brightness'), ('min', 'min_brightness'),
                          ('max', 'max_brightness'), ('colorTemp', 'color_temp')):
            if key not in args:
                continue
            inner = arguments('x(' + args[key] + ')', elements, match_bracket)
            if inner is None:
                return None
            inner = {**inner, 'name': '"%s"' % prop}
            if endpoint:
                inner['endpoint'] = '"%s"' % endpoint
            found = entries('dpBinary' if key == 'state' else 'dpNumeric', inner, elements, match_bracket)
            if found is None:
                return None
            out += found
        return out if 'state' in args and 'brightness' in args else None
    base, args = preset(name, args)
    if base is None:
        return None
    prop = literal(args.get('name', ''))
    number_ = literal(args.get('dp', ''))
    kind = wire(args)
    if not isinstance(prop, str) or not isinstance(number_, int) or kind is None:
        return None
    write = None if args.get('readOnly', 'false') == 'true' else kind
    if args.get('readOnly', 'false') not in ('true', 'false'):
        return None
    if base == 'dpNumeric':
        conv = numeric(args)
    elif base == 'dpEnumLookup':
        found = lookup(args.get('lookup', ''), elements)
        conv = {'kind': 'lookup', 'entries': found} if found else None
    else:
        on, off = pairs(args.get('valueOn', ''), elements), pairs(args.get('valueOff', ''), elements)
        conv = binary(on, off, write) if on and off else None
    if conv is None:
        return None
    endpoint = literal(args.get('endpoint', '""')) or ''
    if endpoint:
        prop = f'{prop}_{endpoint}'
    unit = literal(args.get('unit', '""')) or UNITS.get(prop, '')
    if unit and conv['kind'] in ('raw', 'scale', 'range'):
        conv = {**conv, 'unit': unit}
    # Read-only kinds have no writer.
    if conv['kind'] == 'equals':
        write = None
    return [(number_, prop, conv, write)]


def helper_list(text, name, elements, match_bracket):
    """The items of the list a device file's helper without parameters returns (box.ts
    `function sceneAction() {... return [...]}`, tuya.ts `convLocal.sceneCubeAction: () => {...
    return [...]}`), or None."""
    m = re.search(r'(?:\bfunction ' + name + r'\(\s*\)|(?<![\w.])' + name + r':\s*\(\s*\)\s*=>)\s*\{', text or '')
    if not m:
        return None
    body = text[m.end() - 1:match_bracket(text, m.end() - 1) + 1]
    found = re.search(r'\breturn\s*\[', body)
    if not found:
        return None
    start = found.end() - 1
    return elements(body[start + 1:match_bracket(body, start)])


def calls(definition, elements, match_bracket, text=None):
    """Modern datapoint extend calls of a definition's `extend` list, with `combineActions`
    and the lists a device file's helpers return (`...sceneAction()`) opened into their
    members: [(helper name, call text)]."""
    m = re.search(r'\bextend:\s*\[', definition)
    if not m:
        return []
    start = m.end() - 1
    out = []
    items = []
    for item in elements(definition[start + 1:match_bracket(definition, start)]):
        spread = re.fullmatch(r'\.\.\.(?:\w+\.)?(\w+)\(\s*\)', item.strip())
        listed = helper_list(text, spread.group(1), elements, match_bracket) if spread else None
        items += listed if listed is not None else [item]
    for item in items:
        call = re.match(r'(?:tuya\.modernExtend\.|tuyaModernExtend\.)?(dp[A-Z]\w*|combineActions)\s*\(', item.strip())
        if not call:
            continue
        if call.group(1) == 'combineActions':
            inner = item[item.index('[', call.end() - 1):]
            for member in elements(inner[1:match_bracket(inner, 0)]):
                own = re.match(r'(?:tuya\.modernExtend\.|tuyaModernExtend\.)?(dp[A-Z]\w*)\s*\(', member.strip())
                out.append((own.group(1) if own else 'combineActions', member.strip()))
            continue
        out.append((call.group(1), item.strip()))
    return out


def datapoints(definition, elements, match_bracket, text=None):
    """(datapoints, write aliases, labels of untranscribed extends) of a definition's modern
    datapoint extends, in the table entry shape of tools/tuya/import_converters.py."""
    found, missing = [], set()
    for name, call in calls(definition, elements, match_bracket, text):
        args = arguments(call, elements, match_bracket)
        got = entries(name, args, elements, match_bracket) if args is not None else None
        if got is None:
            missing.add(name)
            continue
        found += got
    by_dp = {}
    for number_, prop, conv, write in found:
        by_dp.setdefault(number_, []).append((prop, conv, write))
    points, aliases = [], []
    for number_, items in by_dp.items():
        if len(items) == 1:
            prop, conv, write = items[0]
            points.append({'dp': number_, 'name': prop, **conv, 'write': write})
            continue
        subs = [{'name': prop, **conv, 'write': None} for prop, conv, _ in items]
        points.append({'dp': number_, 'name': f'datapoint_{number_}', 'kind': 'many', 'subs': subs, 'write': None})
        for prop, conv, write in items:
            if write:
                aliases.append({'dp': number_, 'name': prop, **{k: v for k, v in conv.items() if k != 'unit'}, 'write': write})
    return points, aliases, missing
