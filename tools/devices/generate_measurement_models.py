#!/usr/bin/env python3
"""Generate src/measurement_models.rs: meter scaling constants, battery voltage curves and
measurement polling per Zigbee fingerprint.

Sources (read statically, never executed):
  zigbee-herdsman-converters (MIT), the production baseline:
    METER    `endpoint.saveClusterAttributeKeyValue("seMetering" | "haElectricalMeasurement",
             {...})` in a definition's configure (inside a `catch` block it is only a fallback for
             values the device did not give), and the `divisor`/`multiplier` a definition forces
             through `m.electricityMeter({...})` (genericMeter saves both, the missing one as 1,
             unless `configureReporting: false`). `fzLocal.EKO09738_metering` (Schneider
             Electric sockets) reports instantaneous demand in mW.
    BATTERY  `voltageToPercentage` in `m.battery({...})`, in `meta: {battery: {...}}` and in
             lib helpers that wrap `m.battery({...})` (`boschBsenExtend.battery()`).
    POLL     `tuya.modernExtend.electricityMeasurementPoll(...)`: every 60 s read rmsVoltage,
             rmsCurrent and activePower (electricalMeasurement, default on) and
             currentSummDelivered (metering, default off); conditions on the manufacturer,
             application version or software build become fingerprint rows. The same rows
             flag DELAYED_ZERO for definitions decoding through
             `tuya.fz.TS011F_electrical_measurement`, which holds back zero readings.
  zha-device-handlers (Apache-2.0, facts only), filling gaps where herdsman has no entry:
    METER    the `_CONSTANT_ATTRIBUTES` metering and electrical measurement corrections listed
             in ZHA_METER below (transcribed by hand with their source files).
    BATTERY  `MIN_VOLTS`/`MAX_VOLTS` of PowerConfigurationCluster subclasses (not the base
             class default), applied to the quirks that use them.
Where both sources have an entry for a device and they disagree, herdsman's is kept and the
conflict is printed.

Usage:
    generate_measurement_models.py <converters checkout> <zha-device-handlers checkout> [converters commit] [zha commit]
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SOURCE = Path(sys.argv[1])
ZHA = Path(sys.argv[2])
COMMIT = sys.argv[3] if len(sys.argv) > 3 else ''
ZHA_COMMIT = sys.argv[4] if len(sys.argv) > 4 else ''
sys.argv = sys.argv[:1] + [str(SOURCE)]

source = (ROOT / 'tools/tuya/import_converters.py').read_text(encoding='utf-8')
helpers = {'__file__': str(ROOT / 'tools/tuya/import_converters.py')}
exec(compile(source.split('\ndef main():')[0], 'import_converters', 'exec'), helpers)  # parsing helpers only
match_bracket, elements, strings = helpers['match_bracket'], helpers['elements'], helpers['strings']

# Forced factor slots, in the order of the generated arrays.
SLOTS = {
    ('seMetering', 'multiplier'): 0,
    ('seMetering', 'divisor'): 1,
    ('haElectricalMeasurement', 'acVoltageMultiplier'): 2,
    ('haElectricalMeasurement', 'acVoltageDivisor'): 3,
    ('haElectricalMeasurement', 'acCurrentMultiplier'): 4,
    ('haElectricalMeasurement', 'acCurrentDivisor'): 5,
    ('haElectricalMeasurement', 'acPowerMultiplier'): 6,
    ('haElectricalMeasurement', 'acPowerDivisor'): 7,
}
# DC factors (dcVoltageDivisor, ...) are saved by a few DIY definitions; zeesm's friendly
# electrical capability covers AC measurements only, so they are not transcribed.
IGNORED_KEYS = re.compile(r'^dc|^acFrequency')
METERS = re.compile(
    r'\bfz\.(metering|electrical_measurement)\b|\belectricityMeter\(|electricalMeasurements:\s*true'
    r'|\bEKO09738_metering\b|saveClusterAttributeKeyValue\(\s*"(seMetering|haElectricalMeasurement)"')
SAVE = re.compile(r'saveClusterAttributeKeyValue\(\s*"(seMetering|haElectricalMeasurement)"\s*,\s*\{')
DEMAND_MILLI = re.compile(r'\bEKO09738_metering\b')
VTP = re.compile(r'voltageToPercentage:\s*("3V_2100"|"3V_1500_2800"|\{[^{}]*\})')

# zha-device-handlers metering and electrical measurement constants (Apache-2.0, facts only).
# Slots as above; DEMAND is the instantaneous demand reported in mW.
ZHA_METER = [
    # zhaquirks/tuya/__init__.py TuyaZBMeteringCluster(WithUnit): multiplier 1, divisor 100;
    # TuyaZBElectricalMeasurement: AC current multiplier 1, divisor 1000. Signature quirks
    # match these models with any manufacturer when the endpoint has both clusters.
    ('TS0001', '', {0: 1, 1: 100, 4: 1, 5: 1000}, 0, 'zhaquirks/tuya/ts000x.py'),
    ('TS0002', '', {0: 1, 1: 100, 4: 1, 5: 1000}, 0, 'zhaquirks/tuya/ts000x.py'),
    ('TS0003', '', {0: 1, 1: 100, 4: 1, 5: 1000}, 0, 'zhaquirks/tuya/ts000x.py'),
    ('TS0004', '', {0: 1, 1: 100, 4: 1, 5: 1000}, 0, 'zhaquirks/tuya/ts000x.py'),
    ('TS000F', '', {0: 1, 1: 100, 4: 1, 5: 1000}, 0, 'zhaquirks/tuya/ts000f_switch.py'),
    ('TS011F', '', {0: 1, 1: 100, 4: 1, 5: 1000}, 0, 'zhaquirks/tuya/ts011f_plug.py'),
    ('TS0121', '', {0: 1, 1: 100, 4: 1, 5: 1000}, 0, 'zhaquirks/tuya/ts0121_plug.py'),
    # zhaquirks/innr/__init__.py MeteringClusterInnrOld and ElectricalMeasurementClusterInnr.
    ('SP 120', 'innr', {0: 1, 1: 100, 4: 1, 5: 1000, 6: 1, 7: 1}, 0, 'zhaquirks/innr/innr_sp120_plug.py'),
    ('SP 234', 'innr', {0: 1, 1: 100, 4: 1, 5: 1000, 6: 1, 7: 1}, 0, 'zhaquirks/innr/innr_sp234_plug.py'),
    # zhaquirks/develco/emi_han.py FrientMetering: divisor 1000 (device reports are dropped).
    ('EMIZB-132', 'frient A/S', {1: 1000}, 0, 'zhaquirks/develco/emi_han.py'),
    # zhaquirks/schneiderelectric/outlet.py MeteringCluster: instantaneous demand / 1000.
    ('SOCKET/OUTLET/1', 'Schneider Electric', {}, 1, 'zhaquirks/schneiderelectric/outlet.py'),
    ('SOCKET/OUTLET/2', 'Schneider Electric', {}, 1, 'zhaquirks/schneiderelectric/outlet.py'),
]
# Not transcribed: zhaquirks/innr/innr_sp240_plug.py forces divisor 100 below OTA file version
# 0x191B3685 and 1000 from it; herdsman reads SP 240's own multiplier and divisor (it needs
# firmware 1.9.27/1.9.28 or later), so herdsman's choice is kept.


def clean(text):
    text = re.sub(r'\\u([0-9a-fA-F]{4})', lambda m: chr(int(m.group(1), 16)), text)
    return text.rstrip('\0')


def rust(text):
    out = ''
    for c in text:
        if c in '\\"':
            out += '\\' + c
        elif ord(c) < 0x20 or ord(c) == 0x7f:
            out += '\\u{%x}' % ord(c)
        else:
            out += c
    return '"' + out + '"'


def definitions():
    for path in sorted((SOURCE / 'src/devices').glob('*.ts')):
        text = path.read_text(encoding='utf-8')
        m = re.search(r'export const definitions[^=]*=\s*\[', text)
        if not m:
            continue
        start = m.end() - 1
        for definition in elements(text[start + 1:match_bracket(text, start)]):
            model = re.search(r'\bmodel:\s*"([^"]+)"', definition)
            if model:
                yield path.name, model.group(1), definition


def fingerprints(d):
    """(model ID, manufacturer or '', application version or -1, software build or '')."""
    ids = []
    z = re.search(r'\bzigbeeModel:\s*\[', d)
    if z:
        ids += [(clean(i), '', -1, '') for i in strings(d[z.end() - 1:match_bracket(d, z.end() - 1)])]
    for f in re.finditer(r'tuya\.fingerprint\(\s*"([^"]+)"\s*,\s*\[', d):
        body = d[f.end() - 1:match_bracket(d, f.end() - 1)]
        ids += [(clean(f.group(1)), clean(n), -1, '') for n in strings(body)]
    for o in re.finditer(r'\{[^{}]*\bmodelID:\s*"([^"]+)"[^{}]*\}', d):
        obj = o.group(0)
        manufacturer = re.search(r'manufacturerName:\s*"([^"]*)"', obj)
        app = re.search(r'applicationVersion:\s*(\d+)', obj)
        build = re.search(r'softwareBuildID:\s*"([^"]*)"', obj)
        ids.append((clean(o.group(1)), clean(manufacturer.group(1)) if manufacturer else '',
                    int(app.group(1)) if app else -1, clean(build.group(1)) if build else ''))
    return ids


def fields(body):
    out = {}
    for item in elements(body):
        key, sep, value = item.partition(':')
        out[key.strip()] = value.strip() if sep else key.strip()
    return out


def meter(d, file, model):
    """Forced slots, fallback flag and manufacturer variants of one metering definition."""
    slots, fallback, variants = {}, False, {}
    for m in SAVE.finditer(d):
        start = m.end() - 1
        body = d[start + 1:match_bracket(d, start)]
        if re.search(r'catch\s*(\([^)]*\))?\s*\{[^{}]*$', d[:m.start()]):
            fallback = True
        for key, value in fields(body).items():
            if IGNORED_KEYS.search(key) and (m.group(1), key) not in SLOTS:
                continue
            slot = SLOTS.get((m.group(1), key))
            if slot is None:
                raise SystemExit(f'{file} {model}: unknown saved attribute {key}')
            if re.fullmatch(r'\d+', value):
                slots[slot] = int(value)
                continue
            # `const acCurrentDivisor = ["_TZ..."].includes(device.manufacturerName) ? 2000 : 1000;`
            choice = re.search(
                rf'const\s+{value}\s*=\s*\[([^\]]*)\]\.includes\(\s*device\.manufacturerName\s*,?\s*\)\s*\?\s*(\d+)\s*:\s*(\d+)', d)
            if not choice:
                raise SystemExit(f'{file} {model}: unresolved saved value {key}: {value}')
            slots[slot] = int(choice.group(3))
            for name in strings(choice.group(1)):
                variants.setdefault(clean(name), {})[slot] = int(choice.group(2))
    # Manufacturers whose own AC current factors are read instead of the saved ones
    # (`readMeteringScale` in TS011F_plug_1).
    own = {}
    scale = re.search(r'const\s+readMeteringScale\s*=\s*\[([^\]]*)\]\.includes\(\s*device\.manufacturerName\s*,?\s*\)', d)
    if scale:
        reads = re.search(r'if\s*\(readMeteringScale\)\s*\{[^}]*?\[([^\]]*)\]', d)
        keys = strings(reads.group(1)) if reads else []
        cleared = [SLOTS[('haElectricalMeasurement', k)] for k in keys]
        for name in strings(scale.group(1)):
            own[clean(name)] = cleared
    for m in re.finditer(r'\belectricityMeter\(\s*\{', d):
        start = m.end() - 1
        args = fields(d[start + 1:match_bracket(d, start)])
        if args.get('configureReporting') == 'false':
            continue
        cluster = args.get('cluster', '"both"').strip('"')
        dc = args.get('electricalMeasurementType') == '"dc"'

        def forced(name):
            v = args.get(name, '')
            if not v.startswith('{'):
                return None
            sub = fields(v[1:-1])
            mul, div = sub.get('multiplier'), sub.get('divisor')
            if not ((mul and mul != '0') or (div and div != '0')):
                return None
            return int(mul or 1), int(div or 1), sub.get('cluster', '').strip('"')

        for name in ('energy', 'producedEnergy'):
            f = forced(name)
            if f and cluster in ('both', 'metering'):
                slots[0], slots[1] = f[0], f[1]
        f = forced('power')
        if f:
            if cluster == 'metering' or (cluster == 'both' and f[2] == 'metering'):
                slots[0], slots[1] = f[0], f[1]
            elif cluster in ('both', 'electrical') and not dc:
                slots[6], slots[7] = f[0], f[1]
        for name, (mul, div) in (('voltage', (2, 3)), ('current', (4, 5))):
            f = forced(name)
            if f and cluster in ('both', 'electrical') and not dc:
                slots[mul], slots[div] = f[0], f[1]
    flags = (1 if DEMAND_MILLI.search(d) else 0) | (2 if fallback else 0)
    return slots, flags, variants, own


def lib_battery_helpers():
    """`Object.method()` lib helpers that wrap `m.battery({voltageToPercentage: ...})`."""
    out = {}
    for path in sorted((SOURCE / 'src/lib').glob('*.ts')):
        text = path.read_text(encoding='utf-8')
        for obj in re.finditer(r'export const (\w+)\s*=\s*\{', text):
            start = obj.end() - 1
            body = text[start:match_bracket(text, start) + 1]
            for helper in re.finditer(r'(\w+):\s*\(\)\s*=>\s*m\.battery\(\{', body):
                args = body[helper.end() - 1:match_bracket(body, helper.end() - 1) + 1]
                v = VTP.search(args)
                if v:
                    out[f'{obj.group(1)}.{helper.group(1)}()'] = curve(v.group(1))
    return out


def curve(text):
    if text == '"3V_2100"':
        return 'Curve::V3_2100'
    if text == '"3V_1500_2800"':
        return 'Curve::V3_1500_2800'
    f = fields(text[1:-1])
    return f'Curve::Linear({int(f["min"])}, {int(f["max"])}, {int(f.get("vOffset", 0))})'


def battery(d, helpers):
    found = {curve(m.group(1)) for m in VTP.finditer(d)}
    found |= {c for call, c in helpers.items() if call in d}
    if len(found) > 1:
        raise SystemExit(f'conflicting battery curves in one definition: {found}')
    return found.pop() if found else None


def poll(d):
    """electricityMeasurementPoll: (electrical, metering) as True, False or condition terms."""
    m = re.search(r'electricityMeasurementPoll\(', d)
    if not m:
        return None
    start = m.end() - 1
    body = d[start + 1:match_bracket(d, start)].strip()
    args = fields(body[1:-1]) if body.startswith('{') else {}

    def value(name, default):
        v = args.get(name)
        if v is None:
            return default
        if v in ('true', 'false'):
            return v == 'true'
        arrow = re.match(r'\(\s*device\s*\)\s*=>\s*', v)
        if not arrow:
            raise SystemExit(f'unsupported poll condition {v}')
        return terms(v[arrow.end():])

    return value('electricalMeasurement', True), value('metering', False)


def terms(expr):
    """`a || b || c` of `[..].includes(device.X)` conjunctions: [{field: [values]}]."""
    out = []
    for term in split_top(expr, '||'):
        term = term.strip()
        while term.startswith('(') and match_bracket(term, 0) == len(term) - 1:
            term = term[1:-1].strip()
        t = {}
        for part in split_top(term, '&&'):
            inc = re.fullmatch(r'\s*\[([^\]]*)\]\.includes\(device\.(\w+)\)\s*', part)
            if not inc:
                raise SystemExit(f'unsupported poll condition term {part}')
            values = [clean(s) for s in strings(inc.group(1))] or [int(x) for x in re.findall(r'\d+', inc.group(1))]
            t[inc.group(2)] = values
        out.append(t)
    return out


def split_top(expr, op):
    out, depth, current, i = [], 0, '', 0
    while i < len(expr):
        c = expr[i]
        if c == '"':
            j = expr.index('"', i + 1)
            current += expr[i:j + 1]
            i = j + 1
            continue
        if c in '([{':
            depth += 1
        elif c in ')]}':
            depth -= 1
        if depth == 0 and expr.startswith(op, i):
            out.append(current)
            current = ''
            i += len(op)
            continue
        current += c
        i += 1
    out.append(current)
    return out


def holds(condition, manufacturer, app, build):
    if isinstance(condition, bool):
        return condition
    for t in condition:
        ok = True
        for field, values in t.items():
            actual = {'manufacturerName': manufacturer, 'applicationVersion': app, 'softwareBuildID': build}[field]
            ok &= actual in values
        if ok:
            return True
    return False


def condition_rows(condition):
    """Fingerprint keys (manufacturer, app version, build) a condition names."""
    if isinstance(condition, bool):
        return []
    rows = []
    for t in condition:
        manufacturers = t.get('manufacturerName', [''])
        apps = t.get('applicationVersion', [-1])
        builds = t.get('softwareBuildID', [''])
        rows += [(m, a, b) for m in manufacturers for a in apps for b in builds]
    return rows


def zha_constants():
    out, conflicts = {}, set()
    for path in (ZHA / 'zhaquirks').rglob('*.py'):
        for m in re.finditer(r'^([A-Z][A-Z0-9_]*)\s*(?::\s*\w+\s*)?=\s*"([^"]*)"', path.read_text(encoding='utf-8'), re.M):
            if out.get(m.group(1), m.group(2)) != m.group(2):
                conflicts.add(m.group(1))
            out[m.group(1)] = m.group(2)
    for name in conflicts:
        del out[name]
    return out


def zha_battery():
    """(model, manufacturer) -> (min mV, max mV, source) from ZHA voltage ranges."""
    classes, parents = {}, {}
    base = ZHA / 'zhaquirks/__init__.py'
    for path in (ZHA / 'zhaquirks').rglob('*.py'):
        text = path.read_text(encoding='utf-8')
        for m in re.finditer(r'^class (\w+)\(([^)]*)\):\n((?:[ \t]+.*\n|\n)*)', text, re.M):
            name, bases, body = m.group(1), m.group(2), m.group(3)
            parents[name] = [b.strip().split('.')[-1] for b in bases.split(',') if b.strip()]
            lo = re.search(r'^\s+MIN_VOLTS\s*=\s*([\d.]+)', body, re.M)
            hi = re.search(r'^\s+MAX_VOLTS\s*=\s*([\d.]+)', body, re.M)
            if (lo or hi) and path != base:
                classes[name] = (float(lo.group(1)) if lo else None, float(hi.group(1)) if hi else None)

    def resolve(name, seen=()):
        if name in seen:
            return None
        own = classes.get(name, (None, None))
        inherited = [resolve(p, seen + (name,)) for p in parents.get(name, [])]
        inherited = [i for i in inherited if i]
        lo = own[0] if own[0] is not None else next((i[0] for i in inherited if i[0] is not None), None)
        hi = own[1] if own[1] is not None else next((i[1] for i in inherited if i[1] is not None), None)
        if own == (None, None) and not inherited:
            return None
        return lo, hi

    ranges = {}
    for name in parents:
        r = resolve(name)
        if r and (name in classes or any(resolve(p) for p in parents[name])):
            # The PowerConfigurationCluster base default (1.5-2.8 V) fills a missing bound.
            lo, hi = r
            ranges[name] = (lo if lo is not None else 1.5, hi if hi is not None else 2.8)
    constants = zha_constants()

    def token(t):
        t = t.strip()
        if t.startswith('"') and t.endswith('"'):
            return t[1:-1]
        if t.startswith('manufacturer=') or t.startswith('model='):
            return token(t.split('=', 1)[1])
        return constants.get(t)

    out, skipped = {}, []
    for path in sorted((ZHA / 'zhaquirks').rglob('*.py')):
        text = path.read_text(encoding='utf-8')
        chunks, current = [], []
        for line in text.splitlines():
            if line and not line[0].isspace() and not line.startswith(')') and current:
                chunks.append('\n'.join(current))
                current = []
            current.append(line)
        chunks.append('\n'.join(current))
        for chunk in chunks:
            if 'MODELS_INFO' not in chunk and 'QuirkBuilder(' not in chunk and 'MODEL:' not in chunk:
                continue
            defined = re.match(r'class (\w+)', chunk)
            used = {n for n in ranges if re.search(rf'\b{n}\b', chunk) and not (defined and defined.group(1) == n)}
            values = {ranges[n] for n in used}
            if not values:
                continue
            rel = path.relative_to(ZHA).as_posix()
            if len(values) > 1:
                skipped.append(f'{rel}: several voltage ranges in one quirk')
                continue
            lo, hi = values.pop()
            ids = []
            for info in re.finditer(r'MODELS_INFO:\s*\[', chunk):
                body = chunk[info.end() - 1:match_bracket(chunk, info.end() - 1)]
                ids += [(token(b), token(a)) for a, b in re.findall(r'\(\s*([^,()]+?)\s*,\s*([^,()]+?)\s*\)', body)]
            for call in re.finditer(r'(?:QuirkBuilder|\.applies_to)\(\s*([^,()]+?)\s*,\s*([^,()]+?)\s*[,)]', chunk):
                ids.append((token(call.group(2)), token(call.group(1))))
            single = re.search(r'\bMODEL:\s*([^,\n]+)', chunk)
            if single and not ids:
                maker = re.search(r'\bMANUFACTURER:\s*([^,\n]+)', chunk)
                ids.append((token(single.group(1)), token(maker.group(1)) if maker else ''))
            for model, manufacturer in ids:
                if model is None or manufacturer is None:
                    skipped.append(f'{rel}: unresolved identity')
                    continue
                out.setdefault((model, manufacturer), (round(lo * 1000), round(hi * 1000), rel))
    return out, skipped


def main():
    helpers_battery = lib_battery_helpers()
    meter_rows, battery_rows, all_ids, poll_defs = {}, {}, [], []
    for file, model, d in definitions():
        ids = fingerprints(d)
        all_ids += [(i, model) for i in ids]
        if METERS.search(d):
            slots, flags, variants, own = meter(d, file, model)
            for (zigbee, manufacturer, _, _) in ids:
                s = dict(slots)
                for slot in own.get(manufacturer, []):
                    s.pop(slot, None)
                meter_rows.setdefault((zigbee, manufacturer), (s, flags, model))
            for manufacturer, extra in variants.items():
                for (zigbee, _, _, _) in ids:
                    meter_rows.setdefault(('variant', zigbee, manufacturer), ({**slots, **extra}, flags, model))
        c = battery(d, helpers_battery)
        if c:
            for (zigbee, manufacturer, _, _) in ids:
                battery_rows.setdefault((zigbee, manufacturer), (c, model, 'herdsman'))
        p = poll(d)
        # tuya.ts `TS011F_electrical_measurement`: zero power, current and voltage readings wait.
        delayed = 'TS011F_electrical_measurement' in d
        if p or delayed:
            poll_defs.append((model, ids, p or (False, False), delayed))
    # Manufacturer variants of a definition matched by its model ID alone (`zigbeeModel`) apply
    # where no other definition claims that manufacturer.
    for key in [k for k in meter_rows if k[0] == 'variant']:
        value = meter_rows.pop(key)
        if (key[1], '') in meter_rows:
            meter_rows.setdefault((key[1], key[2]), value)
    # ZHA meter constants fill gaps.
    for zigbee, manufacturer, slots, flags, origin in ZHA_METER:
        # A model-wide ZHA entry covers every manufacturer of the model.
        herdsman = [(k, v) for k, v in meter_rows.items()
                    if k[0] == zigbee and (not manufacturer or k[1] in ('', manufacturer)) and not v[1] & 4]
        for k, (s, f, m) in herdsman:
            differ = [i for i in slots if s.get(i) not in (None, slots[i])] + [i for i in slots if i not in s]
            if differ or (f & 1) != (flags & 1):
                print(f'conflict: {origin} {zigbee}/{manufacturer or "*"} {slots} demand_milli={flags & 1}; '
                      f'herdsman {m} {k[1] or "*"} {s} demand_milli={f & 1} kept')
        if not any(k[1] in ('', manufacturer) for k, _ in herdsman):
            meter_rows[(zigbee, manufacturer)] = (dict(slots), flags | 4, origin)
    model_wide = {k[0] for k, v in meter_rows.items() if k[1] == '' and (v[0] or v[1])}
    meter_out = sorted((k, v) for k, v in meter_rows.items() if v[0] or v[1] or k[0] in model_wide)
    # ZHA battery ranges fill gaps.
    zha, skipped = zha_battery()
    for (zigbee, manufacturer), (lo, hi, origin) in sorted(zha.items()):
        mine = f'Curve::Linear({lo}, {hi}, 0)'
        herdsman = [(k, v) for k, v in battery_rows.items() if k[0] == zigbee and k[1] in ('', manufacturer) and v[2] == 'herdsman']
        for k, v in herdsman:
            if v[0] != mine:
                print(f'conflict: {origin} {zigbee}/{manufacturer} {lo}-{hi} mV; herdsman {v[1]} {v[0]} kept')
        if not herdsman:
            battery_rows[(zigbee, manufacturer)] = (mine, origin, 'zha')
    for s in sorted(set(skipped)):
        print(f'zha battery skipped: {s}')
    # Poll rows: every fingerprint of a polling definition, the rows its conditions name, and
    # for model IDs with rows that are not manufacturer-exact, every other definition's
    # fingerprints of that model ID (which outrank them upstream).
    poll_rows = {}
    for model, ids, (electrical, metering), delayed in poll_defs:
        keys = {(z, m, a, b) for (z, m, a, b) in ids}
        zigbees = {z for (z, _, _, _) in ids}
        # A condition naming a manufacturer refines that fingerprint; one naming only an
        # application version or build applies to the definition's own fingerprints.
        for cond in (electrical, metering):
            for (m, a, b) in condition_rows(cond):
                if m:
                    keys |= {(z, m, a, b) for z in zigbees}
        for (z, m, a, b) in sorted(keys):
            flags = ((1 if holds(electrical, m, a, b) else 0) | (2 if holds(metering, m, a, b) else 0)
                     | (4 if delayed else 0))
            poll_rows.setdefault((z, m, a, b), (flags, model))
    loose = {k[0] for k in poll_rows if k[1] == '' or k[2] != -1}
    for (z, m, a, b), model in all_ids:
        if z in loose:
            poll_rows.setdefault((z, m, a, b), (0, model))
    out = [
        '//! Generated by tools/devices/generate_measurement_models.py; do not edit.',
        f'//! Sources: https://github.com/Koenkk/zigbee-herdsman-converters {COMMIT} (src/devices, src/lib)',
        '//! Copyright (c) 2018 Koen Kanters; MIT license.',
        f'//! https://github.com/zigpy/zha-device-handlers {ZHA_COMMIT} (zhaquirks; Apache-2.0, facts only).',
        '//! Fingerprints and constants only; unverified on physical devices.',
        'use super::{Curve, DEMAND_MILLI, FALLBACK, ZHA};',
        '',
        '/// (Zigbee model ID, manufacturer name or "" for any, forced [metering multiplier, metering',
        '/// divisor, AC voltage multiplier, AC voltage divisor, AC current multiplier, AC current',
        "/// divisor, AC power multiplier, AC power divisor] with 0 for the device's own value, flags,",
        '/// upstream model or ZHA source), sorted.',
        'pub static METER: &[(&str, &str, [u32; 8], u8, &str)] = &[',
    ]
    names = {1: 'DEMAND_MILLI', 2: 'FALLBACK', 4: 'ZHA'}
    for (zigbee, manufacturer), (slots, flags, model) in meter_out:
        array = ', '.join(str(slots.get(i, 0)) for i in range(8))
        flag = ' | '.join(n for b, n in names.items() if flags & b) or '0'
        out.append(f'    ({rust(zigbee)}, {rust(manufacturer)}, [{array}], {flag}, {rust(model)}),')
    out += [
        '];',
        '',
        '/// (Zigbee model ID, manufacturer name or "" for any, battery voltage curve, upstream model',
        '/// or ZHA source), sorted.',
        'pub static BATTERY: &[(&str, &str, Curve, &str)] = &[',
    ]
    for (zigbee, manufacturer), (c, model, _) in sorted(battery_rows.items()):
        out.append(f'    ({rust(zigbee)}, {rust(manufacturer)}, {c}, {rust(model)}),')
    out += [
        '];',
        '',
        '/// (Zigbee model ID, manufacturer name or "" for any, application version or -1 for any,',
        '/// software build or "" for any, ELECTRICAL | METERING reads and DELAYED_ZERO, upstream model),',
        '/// sorted.',
        'pub static POLL: &[(&str, &str, i16, &str, u8, &str)] = &[',
    ]
    for (z, m, a, b), (flags, model) in sorted(poll_rows.items()):
        out.append(f'    ({rust(z)}, {rust(m)}, {a}, {rust(b)}, {flags}, {rust(model)}),')
    out.append('];')
    (ROOT / 'src/measurement_models.rs').write_text('\n'.join(out) + '\n', encoding='utf-8', newline='\n')
    print(f'{len(meter_out)} meter rows ({sum(1 for _, v in meter_out if v[1] & 4)} from ZHA), '
          f'{len(battery_rows)} battery rows ({sum(1 for v in battery_rows.values() if v[2] == "zha")} from ZHA), '
          f'{len(poll_rows)} poll rows ({sum(1 for v in poll_rows.values() if v[0] & 3)} polling, '
          f'{sum(1 for v in poll_rows.values() if v[0] & 4)} delaying zero readings)')


main()
