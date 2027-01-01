"""Tuya on/off and light settings for tools/zcl/import_manufacturer_attributes.py.

Transcribed from zigbee-herdsman-converters (MIT) `src/lib/tuya.ts` at the pinned commit and
read statically; nothing upstream is executed:
  * the attribute converters `tuyaOnOff` and `tuyaLight` are built from (tuyaFz/tuyaTz
    `power_on_behavior_1`, `power_outage_memory`, `power_on_behavior_2`, `switch_type*`,
    `backlight_mode_*`, `indicator_mode*`, `child_lock`, `on_off_countdown`, `inchingSwitch`,
    `brightness`, `min_brightness_*`, `do_not_disturb`, `color_power_on_behavior`), which legacy
    definitions also list one by one, with `relay_din_led_indicator` and `operation_mode`;
  * the attributes and commands of the clusters they use: On/Off 0x5000 (backlight switch),
    0x8000 (child lock), 0x8001 (backlight or indicator mode), 0x8002 (start-up state) and
    0x8004 (operation mode); manuSpecificTuya3 0xE001 0xD010 (power-on behaviour), 0xD020
    (switch mode) and 0xD030 (switch type); manuSpecificTuya4 0xE000 0xD003 (inching records)
    with command 0xFB; Level Control 0xF000 (brightness, 0-1000) and 0xFC00 (minimum
    brightness); Color Control commands 0xE0 (minimum brightness), 0xF9 (start-up colour) and
    0xFA (do not disturb).

`tuyaOnOff` options may be predicates on the manufacturer name (`(m) => m === "_TZ3000_x"`);
`predicate` reads the forms upstream uses (`===`, `!==`, `[...].includes(m)` and its negation,
joined by `&&` and `||`) so each fingerprint gets the settings upstream offers it.
"""
import re

ON_OFF, LEVEL, COVER, COLOR, TUYA3, TUYA4, TUYA = 0x0006, 0x0008, 0x0102, 0x0300, 0xE001, 0xE000, 0xEF00
ENUM8, BOOLEAN, UINT16, CHAR_STR = 0x30, 0x10, 0x21, 0x42
OFF_ON_PREVIOUS = [['off', 0], ['on', 1], ['previous', 2]]


def enum(name, cluster, attribute, lookup, kind=ENUM8):
    return {'name': name, 'kind': 'enumLookup', 'cluster': cluster, 'attribute': attribute, 'type': kind,
            'manufacturer': None, 'write': False, 'lookup': lookup}


def binary(name, cluster, attribute, on, off, kind=ENUM8):
    return {'name': name, 'kind': 'binary', 'cluster': cluster, 'attribute': attribute, 'type': kind,
            'manufacturer': None, 'write': False, 'on': on, 'off': off}


# The attribute of a write-only command setting: 0xFFFF, which no cluster defines, so it never
# names a standard attribute or matches a report.
NO_ATTRIBUTE = 0xffff


def command(name, cluster, command_id, width, lookup=(), prefix='', repeat=1, suffix='', maximum=0,
            attribute=NO_ATTRIBUTE, kind=0x20):
    """A setting written with a cluster command: payload `prefix`, the value as `width`
    little-endian bytes `repeat` times, then `suffix` (hex). It is read from `attribute` when
    `read` is set (by the caller), otherwise write-only."""
    return {'name': name, 'kind': 'command', 'cluster': cluster, 'attribute': attribute, 'type': kind,
            'manufacturer': None, 'write': True, 'command': command_id, 'prefix': prefix, 'width': width,
            'repeat': repeat, 'suffix': suffix, 'lookup': [list(p) for p in lookup], 'maximum': maximum,
            'read': False}


# fromZigbee converters (legacy definitions name them as `tuya.fz.<name>`) and their settings.
# `write` is set by the toZigbee converter that writes the same attribute (WRITES below).
SETTINGS = {
    'power_on_behavior_1': [enum('power_on_behavior', ON_OFF, 0x8002, OFF_ON_PREVIOUS)],
    'power_outage_memory': [enum('power_outage_memory', ON_OFF, 0x8002, [['off', 0], ['on', 1], ['restore', 2]])],
    'power_on_behavior_2': [enum('power_on_behavior', TUYA3, 0xd010, OFF_ON_PREVIOUS)],
    'switch_type': [enum('switch_type', TUYA3, 0xd030, [['toggle', 0], ['state', 1], ['momentary', 2]])],
    'switch_type_curtain': [enum('switch_type_curtain', TUYA3, 0xd030,
                                 [['flip-switch', 0], ['sync-switch', 1], ['button-switch', 2], ['button2-switch', 3]])],
    'switch_type_button': [enum('switch_type_button', TUYA3, 0xd030, [['release', 0], ['press', 1]])],
    'backlight_mode_off_on': [binary('backlight_mode', ON_OFF, 0x5000, ['ON', 1], ['OFF', 0])],
    'backlight_mode_low_medium_high': [enum('backlight_mode', ON_OFF, 0x8001, [['low', 0], ['medium', 1], ['high', 2]])],
    'backlight_mode_off_normal_inverted': [enum('backlight_mode', ON_OFF, 0x8001,
                                                [['off', 0], ['normal', 1], ['inverted', 2]])],
    'indicator_mode': [enum('indicator_mode', ON_OFF, 0x8001, [['off', 0], ['off/on', 1], ['on/off', 2], ['on', 3]])],
    'indicator_mode_none_relay_pos': [enum('indicator_mode', ON_OFF, 0x8001, [['none', 0], ['relay', 1], ['pos', 2]])],
    'relay_din_led_indicator': [enum('indicator_mode', ON_OFF, 0x8001, [['off', 0], ['on_off', 1], ['off_on', 2]])],
    # `lock` writes the boolean true; reports read any non-zero value as locked.
    'child_lock': [binary('child_lock', ON_OFF, 0x8000, ['LOCK', 1], ['UNLOCK', 0], kind=BOOLEAN)],
    'operation_mode': [enum('operation_mode', ON_OFF, 0x8004, [['command', 0], ['event', 1]])],
    # The countdown reads On Time and is set with On With Timed Off (0x42): control bits 0,
    # then on time and off wait time both set to the seconds; Tuya documents at most 12 hours.
    'on_off_countdown': [{**command('countdown', ON_OFF, 0x42, 2, prefix='00', repeat=2, maximum=43200,
                                    attribute=0x4001, kind=UINT16), 'read': True, 'unit': 's'}],
    # Level Control 0xF000: the brightness some Tuya lights report, 0-1000 as 0-255.
    'brightness': [{'name': 'brightness', 'kind': 'numeric', 'cluster': LEVEL, 'attribute': 0xf000,
                    'type': UINT16, 'manufacturer': None, 'write': False, 'scale': 1000 / 255, 'precision': 0}],
    'min_brightness_attribute': [{'name': 'min_brightness', 'kind': 'high_byte', 'cluster': LEVEL,
                                  'attribute': 0xfc00, 'type': UINT16, 'manufacturer': None, 'write': False}],
    # Window Covering attributes of Tuya curtain switches (`addTuyaClosuresWindowCoveringCluster`):
    # the motor's movement (0xF000), calibration mode (0xF001, 0 is on), reversal (0xF002) and
    # calibration time (0xF003, tenths of a second).
    'cover_options': [
        enum('moving', COVER, 0xf000, [['UP', 0], ['STOP', 1], ['DOWN', 2]]),
        binary('calibration', COVER, 0xf001, ['ON', 0], ['OFF', 1]),
        binary('motor_reversal', COVER, 0xf002, ['ON', 1], ['OFF', 0]),
        {'name': 'calibration_time', 'kind': 'numeric', 'cluster': COVER, 'attribute': 0xf003, 'type': UINT16,
         'manufacturer': None, 'write': False, 'scale': 10.0, 'unit': 's'},
    ],
}
# Level Control attributes of TS110E dimmers (`TS110E`, `TS110E_light_type` and
# `TS110E_switch_type`, written by `TS110E_options`): the brightness limits 0xFC03 and 0xFC04,
# kept as 0-1000 for 1-255 (`mapNumberRange`: round((value - 1) × 1000 / 254), read back as
# round(1 + raw × 254 / 1000)), and the light or switch type 0xFC02, written as uint8.
# `TS110E` also reads the light's level from 0xF000, which the light component maps
# (`Device::light`).
def brightness_limit(name, attribute):
    return {'name': name, 'kind': 'affine', 'scale': 1000 / 254, 'offset': -1000 / 254, 'valueMin': 1.0,
            'valueMax': 255.0, 'cluster': LEVEL, 'attribute': attribute, 'type': UINT16, 'manufacturer': None,
            'write': False}


SETTINGS['TS110E'] = [brightness_limit('min_brightness', 0xfc03), brightness_limit('max_brightness', 0xfc04)]
SETTINGS['TS110E_light_type'] = [enum('light_type', LEVEL, 0xfc02, [['led', 0], ['incandescent', 1], ['halogen', 2]],
                                      kind=0x20)]
SETTINGS['TS110E_switch_type'] = [enum('switch_type', LEVEL, 0xfc02, [['momentary', 0], ['toggle', 1], ['state', 2]],
                                       kind=0x20)]
# toZigbee converters that change how a definition's light takes its level (`Device::light`):
# Tuya's Move To Level and the 0xF000 level, or On before a level change that switches it on.
LIGHT_WRITERS = {'TS110E_onoff_brightness': 'tuya_level', 'TS110E_light_onoff_brightness': 'on_first'}
# toZigbee converters as the (setting, cluster, attribute) they write.
WRITES = {
    'power_on_behavior_1': {('power_on_behavior', ON_OFF, 0x8002), ('power_outage_memory', ON_OFF, 0x8002)},
    'power_on_behavior_2': {('power_on_behavior', TUYA3, 0xd010)},
    'switch_type': {('switch_type', TUYA3, 0xd030)},
    'switch_type_curtain': {('switch_type_curtain', TUYA3, 0xd030)},
    'switch_type_button': {('switch_type_button', TUYA3, 0xd030)},
    'backlight_indicator_mode_1': {('backlight_mode', ON_OFF, 0x8001), ('indicator_mode', ON_OFF, 0x8001)},
    'backlight_indicator_mode_2': {('backlight_mode', ON_OFF, 0x5000)},
    'backlight_indicator_mode_none_relay_pos': {('backlight_mode', ON_OFF, 0x5000), ('indicator_mode', ON_OFF, 0x8001)},
    'child_lock': {('child_lock', ON_OFF, 0x8000)},
    'relay_din_led_indicator': {('indicator_mode', ON_OFF, 0x8001)},
    'operation_mode': {('operation_mode', ON_OFF, 0x8004)},
    'on_off_countdown': {('countdown', ON_OFF, 0x4001)},
    'min_brightness_attribute': {('min_brightness', LEVEL, 0xfc00)},
    'cover_calibration': {('calibration', COVER, 0xf001), ('calibration_time', COVER, 0xf003)},
    'cover_reversal': {('motor_reversal', COVER, 0xf002)},
    'TS110E_options': {('min_brightness', LEVEL, 0xfc03), ('max_brightness', LEVEL, 0xfc04),
                       ('light_type', LEVEL, 0xfc02), ('switch_type', LEVEL, 0xfc02)},
    'moes_cover_calibration': {('calibration_time', COVER, 0xf003)},
}
# Keys a toZigbee converter also writes that no transcription covers: a definition exposing
# them keeps the converter listed as missing (the second motor's calibration).
UNTRANSCRIBED_KEYS = {'cover_calibration': ('calibration_to_open', 'calibration_to_close', 'calibration_time_to_open',
                                            'calibration_time_to_close')}
# Write-only settings `tuyaLight` sends as Color Control commands.
DO_NOT_DISTURB = command('do_not_disturb', COLOR, 0xfa, 1, [['true', 1], ['false', 0]])
COLOR_POWER_ON = command('color_power_on_behavior', COLOR, 0xf9, 2,
                         [['initial', 0], ['previous', 256], ['customized', 512]], suffix='00' * 10)
MIN_BRIGHTNESS_COMMAND = command('min_brightness', COLOR, 0xe0, 2, maximum=255)
# `tuyaSwitchMode` (manuSpecificTuya3 switchMode) and `powerOnBehavior3` (manuSpecificTuya 0x4002).
SWITCH_MODE = {**enum('switch_mode', TUYA3, 0xd020, [['switch', 0], ['scene', 1]]), 'write': True}
POWER_ON_BEHAVIOR_3 = {**enum('power_on_behavior', TUYA, 0x4002, OFF_ON_PREVIOUS), 'write': True}


def inching(quantity):
    """`inchingSwitch`: each endpoint's enable flag and seconds in the inching records."""
    out = []
    for i in range(1, quantity + 1):
        for time in (False, True):
            out.append({'name': f"inching_{'time' if time else 'control'}_{i}", 'kind': 'inching', 'index': i,
                        'time': time, 'cluster': TUYA4, 'attribute': 0xd003, 'type': CHAR_STR,
                        'manufacturer': None, 'write': True, **({'unit': 's'} if time else {})})
    return out


def writable(entry, tz_names):
    """The entry, writable when one of the toZigbee converters writes its attribute."""
    key = (entry['name'], entry['cluster'], entry['attribute'])
    return {**entry, 'write': entry['write'] or any(key in WRITES.get(t, ()) for t in tz_names)}


def scoped(entries, names, ids):
    """Per-endpoint copies named `<setting>_<endpoint name>`, or None when a name has no id."""
    if any(n not in ids for n in names):
        return None
    return [{**e, 'name': f"{e['name']}_{n}", 'endpoint': ids[n], 'endpoint_name': n} for n in names for e in entries]


def predicate(text):
    """A manufacturer-name predicate `(m) => <expr>` as a function, or None for other forms."""
    m = re.fullmatch(r'\s*\(?\s*(\w+)\s*\)?\s*=>\s*(.+?)\s*', text, re.S)
    if not m:
        return None
    var, expr = m.group(1), m.group(2)
    tokens = re.findall(r'"[^"]*"|\[[^\]]*\]\.includes\(\s*\w+\s*\)|===|!==|&&|\|\||!|\(|\)|\w+|\S', expr)
    pos = 0

    def peek():
        return tokens[pos] if pos < len(tokens) else None

    def take():
        nonlocal pos
        pos += 1
        return tokens[pos - 1]

    def atom():
        t = take()
        if t == '(':
            inner = either()
            if take() != ')':
                raise ValueError
            return inner
        if t == '!':
            inner = atom()
            return lambda name: not inner(name)
        included = re.fullmatch(r'\[([^\]]*)\]\.includes\(\s*(\w+)\s*\)', t)
        if included:
            if included.group(2) != var:
                raise ValueError
            values = set(re.findall(r'"([^"]*)"', included.group(1)))
            return lambda name: name in values
        if t == var and peek() in ('===', '!=='):
            op, value = take(), take()
            if not re.fullmatch(r'"[^"]*"', value):
                raise ValueError
            value = value[1:-1]
            return (lambda name: name == value) if op == '===' else (lambda name: name != value)
        raise ValueError

    def both():
        left = atom()
        while peek() == '&&':
            take()
            right, prior = atom(), left
            left = lambda name, a=prior, b=right: a(name) and b(name)
        return left

    def either():
        left = both()
        while peek() == '||':
            take()
            right, prior = both(), left
            left = lambda name, a=prior, b=right: a(name) or b(name)
        return left

    try:
        result = either()
    except (ValueError, IndexError):
        return None
    if pos != len(tokens):
        return None
    # These forms only compare the name with literals: every other name answers alike.
    return Predicate(result, set(re.findall(r'"([^"]*)"', expr)))


class Predicate:
    """A manufacturer-name predicate and the names it compares with."""

    def __init__(self, test, names):
        self.test, self.names = test, names

    def __call__(self, name):
        return self.test(name)


def option(value, default=False):
    """An option as True, False, a manufacturer predicate, or None when not static."""
    if value is None:
        return default
    value = value.strip()
    if value in ('true', 'false'):
        return value == 'true'
    return predicate(value)


def on_off(props, strings, ids):
    """`tuyaOnOff(args)` as parts (option value, entries), or None when an option is not
    transcribed. An option value is True, False or a manufacturer predicate (`resolve`)."""
    o = {k: option(props.get(k)) for k in (
        'onOffCountdown', 'indicatorMode', 'powerOutageMemory', 'childLock', 'inchingSwitch', 'backlightModeOffOn',
        'powerOnBehavior2', 'powerOnBehavior3', 'switchType', 'switchTypeButton', 'switchTypeCurtain',
        'backlightModeLowMediumHigh', 'backlightModeOffNormalInverted', 'indicatorModeNoneRelayPos',
        'electricalMeasurements', 'switchMode')}
    known = set(o) | {'endpoints'}
    # The plug variant that holds back zero readings (`TS011F_electrical_measurement`) is the
    # measurement models' DELAYED_ZERO (tools/devices/generate_measurement_models.py); no
    # other converter or unknown option is transcribed.
    converter = props.get('electricalMeasurementsFzConverter', '').strip()
    if converter == 'tuya.fz.TS011F_electrical_measurement':
        known.add('electricalMeasurementsFzConverter')
    if any(v is None for v in o.values()) or any(k not in known for k in props):
        return None
    endpoints = strings(props['endpoints']) if 'endpoints' in props else []
    if endpoints and any(n not in ids for n in endpoints):
        return None
    parts = []

    def add(value, entries):
        if entries is None:
            raise ValueError
        parts.append((value, entries))

    def per_endpoint(entries):
        return scoped(entries, endpoints, ids) if endpoints else entries

    try:
        if o['powerOutageMemory'] is not False or o['powerOnBehavior2'] is not False:
            add(o['powerOnBehavior2'], per_endpoint([writable(e, ['power_on_behavior_2'])
                                                     for e in SETTINGS['power_on_behavior_2']]))
            add(o['powerOutageMemory'], [writable(e, ['power_on_behavior_1']) for e in SETTINGS['power_outage_memory']])
        elif o['powerOnBehavior3'] is True:
            add(True, per_endpoint([POWER_ON_BEHAVIOR_3]))
        else:
            add(True, [writable(e, ['power_on_behavior_1']) for e in SETTINGS['power_on_behavior_1']])
        countdown = SETTINGS['on_off_countdown']
        # A predicate offers one countdown without an endpoint, as upstream exposes it.
        add(o['onOffCountdown'], per_endpoint(countdown) if o['onOffCountdown'] is True else countdown)
        for name, fz, tz in (('switchType', 'switch_type', 'switch_type'),
                             ('switchTypeCurtain', 'switch_type_curtain', 'switch_type_curtain'),
                             ('switchTypeButton', 'switch_type_button', 'switch_type_button'),
                             ('backlightModeOffOn', 'backlight_mode_off_on', 'backlight_indicator_mode_2'),
                             ('backlightModeLowMediumHigh', 'backlight_mode_low_medium_high', 'backlight_indicator_mode_1'),
                             ('backlightModeOffNormalInverted', 'backlight_mode_off_normal_inverted',
                              'backlight_indicator_mode_1'),
                             ('indicatorMode', 'indicator_mode', 'backlight_indicator_mode_1'),
                             ('indicatorModeNoneRelayPos', 'indicator_mode_none_relay_pos',
                              'backlight_indicator_mode_none_relay_pos'),
                             ('childLock', 'child_lock', 'child_lock')):
            add(o[name], [writable(e, [tz]) for e in SETTINGS[fz]])
        add(o['switchMode'], per_endpoint([SWITCH_MODE]))
        add(o['inchingSwitch'], inching(len(endpoints) or 1))
    except ValueError:
        return None
    return parts


def light(props, strings, ids):
    """`tuyaLight(args)` as parts like `on_off`, or None when not transcribed."""
    color = props.get('color', 'false').strip()
    o = {'doNotDisturb': option(props.get('doNotDisturb'), True), 'powerOnBehavior': option(props.get('powerOnBehavior')),
         'switchType': option(props.get('switchType')),
         'colorPowerOnBehavior': option(props.get('colorPowerOnBehavior'), True)}
    if any(v is None for v in o.values()) or any(callable(v) for v in o.values()):
        return None
    endpoints = strings(props['endpointNames']) if 'endpointNames' in props else []
    minimum = props.get('minBrightness', '"none"').strip()
    if minimum not in ('"none"', '"attribute"', '"command"') or (endpoints and any(n not in ids for n in endpoints)):
        return None

    def per_endpoint(entries):
        return scoped(entries, endpoints, ids) if endpoints else entries

    parts = [(True, per_endpoint(SETTINGS['brightness']))]
    if o['doNotDisturb']:
        parts.append((True, [DO_NOT_DISTURB]))
    if o['powerOnBehavior']:
        parts.append((True, per_endpoint([writable(e, ['power_on_behavior_2']) for e in SETTINGS['power_on_behavior_2']])))
    if o['switchType']:
        parts.append((True, [writable(e, ['switch_type']) for e in SETTINGS['switch_type']]))
    if minimum == '"attribute"':
        parts.append((True, per_endpoint([writable(e, ['min_brightness_attribute'])
                                          for e in SETTINGS['min_brightness_attribute']])))
    elif minimum == '"command"':
        parts.append((True, per_endpoint([MIN_BRIGHTNESS_COMMAND])))
    if color not in ('false', 'undefined') and o['colorPowerOnBehavior']:
        parts.append((True, [COLOR_POWER_ON]))
    return parts


# Device files' own toZigbee converters that write one of these settings, by (file, name):
# tuya.ts `TS0726_switch_mode` writes the switch mode (0xE001 0xD020).
# tuya.ts `ts110eCountdown` sends the countdown as On/Off command 0xF0 (tuyaCountdown): the
# seconds as four little-endian bytes; upstream exposes 0-43200 s and decodes no report of it.
LOCAL_WRITERS = {('tuya.ts', 'TS0726_switch_mode'): SWITCH_MODE,
                 ('tuya.ts', 'ts110eCountdown'): {**command('countdown', ON_OFF, 0xf0, 4, maximum=43200), 'unit': 's'}}
# How a definition's exposes name a setting: a preset (`e.power_on_behavior()`), a Tuya
# preset (`tuya.exposes.backlightModeOffOn()`) or the property name as a string.
EXPOSE_TOKENS = {'backlight_mode': r'backlightMode\w*\(', 'indicator_mode': r'indicatorMode\w*\(',
                 'switch_type': r'switchType\(', 'power_outage_memory': r'powerOutageMemory\(',
                 'countdown': r'countdown\(', 'min_brightness': r'withMinBrightness\(',
                 'max_brightness': r'withMaxBrightness\('}


def exposed_endpoints(exposes, name):
    """The endpoint names a multi-endpoint definition's exposes (its top-level expose
    expressions) give a setting: `.withEndpoint("l2")`, or
    `[1, 2].map((ep) => ....withEndpoint(\\`l${ep}\\`))`."""
    token = re.compile(r'(?:e\.' + name + r'\(|"' + name + r'"' + (r'|' + EXPOSE_TOKENS[name] if name in EXPOSE_TOKENS else '') + ')')
    found = []
    for expose in exposes:
        if not token.search(expose):
            continue
        mapped = re.match(r'(?:\.\.\.)?\s*\[([\d,\s]+)\]\.map\(\(?(\w+)\)?\s*=>', expose)
        template = re.search(r'\.withEndpoint\(`(\w*)\$\{(\w+)\}`\)', expose)
        if mapped and template and template.group(2) == mapped.group(2):
            found += [template.group(1) + n.strip() for n in mapped.group(1).split(',') if n.strip()]
        found += re.findall(r'\.withEndpoint\("(\w+)"\)', expose)
    return list(dict.fromkeys(found))


def legacy(fz_names, tz_names, definition='', ids=None, local=(), exposes=()):
    """Settings of legacy `tuya.fz.<name>` converters, writable through the listed toZigbee
    converters, and of the device file's own writers (`local`); per endpoint where a
    multi-endpoint definition exposes them so. Returns (entries, transcribed names), or None
    when an exposed endpoint name has no endpoint."""
    entries, done = [], []
    for name in fz_names:
        if name in SETTINGS:
            entries += [writable(e, tz_names) for e in SETTINGS[name]]
            done.append(name)
    # A toZigbee converter is transcribed when it writes one of these settings.
    keys = {(e['name'], e['cluster'], e['attribute']) for e in entries}
    done += [t for t in tz_names if keys & WRITES.get(t, set())
             and not any(f'"{k}"' in definition for k in UNTRANSCRIBED_KEYS.get(t, ()))]
    # Settings only written (upstream decodes no report of them): their entry, when no
    # decoded setting reads the same attribute.
    read = {(e['cluster'], e['attribute']) for e in entries}
    for t in tz_names:
        for key in sorted(WRITES.get(t, set()) - keys):
            match = [e for es in SETTINGS.values() for e in es if (e['name'], e['cluster'], e['attribute']) == key]
            if match and key[1:] not in read and key[0] not in {e['name'] for e in entries}:
                entries.append({**match[0], 'write': True})
                read.add(key[1:])
                done.append(t)
    for name, entry in local:
        entries.append(entry)
        done.append(name)
    out = []
    # `m.deviceEndpoints` naming more than one endpoint also makes the definition multi-endpoint.
    multi = re.search(r'multiEndpoint:\s*true', definition) or (
        re.search(r'\bm\.deviceEndpoints\(', definition) and len(set((ids or {}).values())) > 1)
    for e in entries:
        names_ = exposed_endpoints(exposes, e['name']) if multi else []
        if names_:
            copies = scoped([e], names_, ids or {})
            if copies is None:
                return None
            out += copies
        else:
            out.append(e)
    return out, list(dict.fromkeys(done))


def names(parts):
    """The manufacturer names the predicates of `parts` compare with."""
    return set().union(*(value.names for value, _ in parts if isinstance(value, Predicate)))


def resolve(parts, manufacturer):
    """The entries `parts` give a fingerprint's manufacturer name. A fingerprint for any
    manufacturer (None) answers as a name none of the predicates names; the importer gives
    each named manufacturer its own fingerprint first."""
    out = []
    for value, entries in parts:
        if isinstance(value, Predicate):
            value = value('' if manufacturer is None else manufacturer)
        if value:
            out += entries
    return out


# `tuyaLedIndicator()`: the legacy backlight converter pair as an extend.
LED_INDICATOR = [writable(e, ['backlight_indicator_mode_1']) for e in SETTINGS['backlight_mode_off_normal_inverted']]
