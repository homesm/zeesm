"""Tuya thermostats whose system mode combines two datapoints, and their schedule triples.

Used by tools/tuya/import_converters.py. zigbee-herdsman-converters (MIT, commit fff5ded) has
thermostats that keep their power and their mode in separate datapoints (engo.ts E40 and
EONE, gluon.ts ST001, tuya.ts BAC-001, BAC-002-ALZB, TYBAC-006 and L2-T-F-MF). The power
datapoint's converter sets `meta.state.system_mode` to "off", or on to the mode the mode
datapoint last reported (`meta.state.system_mode_device`) or a default; the mode datapoint's
converter keeps that mode and returns it as `system_mode`, and its writer switches the power
off for "off" or on before sending the mode as an enum. zeesm reads them as one conversion
(src/tuya.rs `Conv::Power` and `Conv::Mode`): the mode datapoint also reads as
`system_mode_device`, the one value per device the power datapoint reads back, and
`system_mode` stays "off" while the device last reported its power off. Upstream keeps it
"off" that way only for BAC-001; the others publish a mode report as the mode even while the
device is off. The `state` property those definitions offer behind an option
(`expose_device_state`, off by default) and the option that wakes a device before switching
it (`wake_before_power_transition`, off by default) are options, not transcribed.

ST001 and BAC-002-ALZB keep their weekly schedule in one raw datapoint of twelve (hour,
minute, half degrees) triples, published as `schedule` and `schedule_text` and written
through `schedule_text` (`Conv::Triples`); upstream ignores a write without exactly twelve
transitions, zeesm refuses it.
"""
import re

import inline

POWER_SET = re.compile(r'meta\.state\.system_mode = (?:isOn|v === true) \? \(meta\.state\.system_mode_device \?\? "(\w+)"\) : "off";')
POWER_KEEP = re.compile(r'\{ meta\.state\.power_state_device = v; return \{system_mode: (\w+)\(meta\)\}; \}')
MODE_FALLBACK = re.compile(r'\{ const modes = (\[[^\]]*\]); const mode = modes\[v\]; meta\.state\.system_mode_device = mode; '
                           r'const fallbackMode = "(\w+)"; return mode \?\? fallbackMode; \}')
MODE_PLAIN = re.compile(r'\{ const modes = (\[[^\]]*\]); meta\.state\.system_mode_device = modes\[v\]; return modes\[v\]; \}')
MODE_KEPT = re.compile(r'\{ meta\.state\.system_mode_device = (\[[^\]]*\])\[v\]; return (\w+)\(meta\); \}')
SCHEDULE_FROM = ('{ const format = (data: number[]) => data.reduce((txt: string, val: number, i: number) => { if (i % 3 === 0) '
                 'return `${txt}${i > 0 ? " " : ""}${val.toString().padStart(2, "0")}`; if (i % 3 === 1) return '
                 '`${txt}:${val.toString().padStart(2, "0")}`; return `${txt}/${val / 2}`; }, ""); const weekdays = '
                 'format(v.slice(0, 12)); const saturday = format(v.slice(12, 24)); const sunday = format(v.slice(24, 36)); '
                 'const full = `${weekdays} ${saturday} ${sunday}`.trim(); meta.state.schedule_text = full; return full; }')
SCHEDULE_TO = re.compile(r'\{ const regex = /\(\(\?<h>\[01\]\[0-9\]\|2\[0-3\]\):\(\?<m>\[0-5\]\[0-9\]\)\\/\(\?<t>\[0-3\]\?\[0-9\]'
                         r'\(\\\.\[0,5\]\)\?\)\)/gm; const matches = \[\.\.\.v\.matchAll\(regex\)\]; if \(matches\.length !== '
                         r'(\d+)\) return; const result: number\[\] = \[\]; for \(const m of matches\) \{ result\.push\(Number\('
                         r'm\.groups\?\.h\)\); result\.push\(Number\(m\.groups\?\.m\)\); result\.push\(Number\(m\.groups\?\.t\) '
                         r'\* 2\); \} await tuya\.sendDataPointRaw\(meta\.device\.endpoints\[0\], (\d+), Buffer\.from\(result\)\); \}')


def functions(expr, elements):
    """A converter object's members as {name: body with the first parameter renamed `v`}, or
    None for another shape."""
    parts = inline.members(inline.squash(expr), elements)
    if parts is None:
        return None
    out = {}
    for key, value in parts.items():
        fn = inline.arrow(value)
        if fn is None:
            return None
        out[key] = inline.rename(fn[1], fn[0])
    return out


def helper_default(name, text):
    """The default mode of a device file's `(meta) => power off ? "off" : mode ?? default`
    helper (tuya.ts `bac001SystemMode`)."""
    m = re.search(r'const %s = \(meta: Fz\.Meta\)(?:: \w+)? =>\s*meta\.state\.power_state_device === false \? "off" : '
                  r'\(\(meta\.state\.system_mode_device as \w+\) \?\? "(\w+)"\);' % re.escape(name), text)
    return m.group(1) if m else None


def modes_of(body, text):
    """(modes, fallback) of a mode datapoint's `from`, or None."""
    m = MODE_FALLBACK.fullmatch(body)
    if m:
        return re.findall(r'"([^"]*)"', m.group(1)), m.group(2)
    m = MODE_PLAIN.fullmatch(body)
    if m:
        return re.findall(r'"([^"]*)"', m.group(1)), None
    m = MODE_KEPT.fullmatch(body)
    if m and helper_default(m.group(2), text):
        return re.findall(r'"([^"]*)"', m.group(1)), helper_default(m.group(2), text)
    return None


def writes(body):
    """(power datapoint, mode datapoint, {mode: value}) a mode writer sends, or None: the power
    is switched on for every mode and off for "off"."""
    power = set(re.findall(r'sendDataPointBool\(\w+, (\d+), (?:v !== "off"|true|false)', body))
    switched = 'v !== "off"' in body or (re.search(r'if \(v === "off"\) \{.*sendDataPointBool\(\w+, \d+, false', body)
                                          and re.search(r'sendDataPointBool\(\w+, \d+, true', body))
    if len(power) != 1 or not switched:
        return None
    sent = re.findall(r'(?:case "(\w+)":|if \(v === "(\w+)"\)) await tuya\.sendDataPointEnum\(\w+, (\d+), (\d+)', body)
    values = {a or b: (int(dp), int(v)) for a, b, dp, v in sent}
    m = re.search(r'sendDataPointEnum\(\w+, (\d+), utils\.getFromLookup\(v, \{([^}]*)\}\)', body)
    if m:
        values = {n: (int(m.group(1)), int(v)) for n, v in re.findall(r'(\w+): (\d+)', m.group(2))}
    dps = {dp for dp, _ in values.values()}
    if len(dps) != 1:
        return None
    return int(power.pop()), dps.pop(), {n: v for n, (_, v) in values.items()}


def combined(entries, text, elements):
    """The datapoints a definition's composite converters read and write: {'dps': datapoints
    they replace, 'datapoints': [...], 'aliases': [...], 'names': properties they claim}."""
    out = {'dps': set(), 'datapoints': [], 'aliases': [], 'names': set()}
    parsed = []
    for entry in entries:
        if not entry.startswith('['):
            continue
        parts = elements(entry[1:-1])
        if len(parts) < 3 or not re.fullmatch(r'\d+|0x[0-9a-fA-F]+', parts[0]):
            continue
        parsed.append((int(parts[0], 0), parts[1].strip(), functions(parts[2], elements)))
    for dp, name, members in parsed:
        if name != '"system_mode"' or not members or set(members) != {'from', 'to'}:
            continue
        found, sent = modes_of(members['from'], text), writes(members['to'])
        if not found or not sent or sent[1] != dp:
            continue
        (modes, fallback), (power, _, values) = found, sent
        if values != {m: i for i, m in enumerate(modes)}:
            continue
        default = None
        for other, _, power_members in parsed:
            if other != power or not power_members or 'from' not in power_members:
                continue
            # The power datapoint's own writer acts only behind an option.
            if 'to' in power_members and 'expose_device_state === true' not in power_members['to']:
                continue
            m = POWER_SET.search(power_members['from']) or POWER_KEEP.fullmatch(power_members['from'])
            if m:
                default = m.group(1) if m.re is POWER_SET else helper_default(m.group(1), text)
        if default is None:
            continue
        entries_ = [[m, i] for i, m in enumerate(modes)]
        mode = {'kind': 'mode', 'power': power, 'modes': entries_, 'fallback': fallback}
        out['dps'].update((power, dp))
        out['names'].update(('system_mode', 'system_mode_device'))
        out['datapoints'] += [
            {'dp': power, 'name': 'system_mode', 'kind': 'power', 'default': default, 'write': None},
            {'dp': dp, 'name': f'datapoint_{dp}', 'kind': 'many', 'write': None,
             'subs': [inline.sub('system_mode_device', {'kind': 'lookup', 'entries': entries_}),
                      inline.sub('system_mode', mode)]}]
        out['aliases'].append({'dp': dp, 'name': 'system_mode', **mode, 'write': 'enum'})
    # A schedule read from one datapoint and written through a text entry naming another.
    for dp, name, members in parsed:
        if name != '"schedule"' or not members or members.get('from') != SCHEDULE_FROM or 'to' in members:
            continue
        for other, other_name, writer in parsed:
            m = SCHEDULE_TO.fullmatch(writer.get('to', '')) if writer and set(writer) == {'to'} else None
            if other_name != '"schedule_text"' or not m or int(m.group(2)) != dp:
                continue
            count = int(m.group(1))
            # Upstream formats the first 36 bytes: twelve transitions.
            if count != 12:
                continue
            triples = {'kind': 'triples', 'count': count}
            out['dps'].update((dp, other))
            out['names'].update(('schedule', 'schedule_text'))
            out['datapoints'].append({'dp': dp, 'name': f'datapoint_{dp}', 'kind': 'many', 'write': None,
                                      'subs': [inline.sub('schedule', triples), inline.sub('schedule_text', triples)]})
            out['aliases'].append({'dp': dp, 'name': 'schedule_text', **triples, 'write': 'raw'})
    return out
