"""Inline, local and library Tuya value converters transcribed as table conversions.

Used by tools/tuya/import_converters.py. zigbee-herdsman-converters (MIT) definitions write
many datapoint converters as code: object literals `{from: ..., to: ...}` in the definition,
local converter objects of a device file (`convLocal.name`) and library converters that take
arguments (`tuya.valueConverter.thermostatSystemModeAndPresetMap({...})`). The functions here
read those sources statically, never executing them, and recognise the shapes that recur
across definitions. Each recognised shape becomes a conversion of the generated table:

  number    a value datapoint read as device / divisor + offset, with the rounding, limits,
            skipped values and signed 16-bit readings upstream's arithmetic applies
  many      a datapoint upstream decodes into several properties (a nameless entry whose
            converter returns an object), each with its own conversion
  among     a boolean: the device value is one of a set (presence from a state number)
  bits      named bits of a fault bitmap joined into one text, or a text for no fault
  field     a number (or a name) from bytes of a raw datapoint
  text      a string datapoint with NUL characters removed and trimmed
  hex_text  text kept as UTF-8 bytes written as four hexadecimal digits each
  action    a write-only command whose reports always read as one text ("idle")
  limit     a raw value whose write may not be 0 (a cover limit that only a reset clears)
  template  a write-only raw datapoint: fixed bytes around a 16-bit value
  texts     names written and read as string datapoint values

Anything else stays unrecognised and is reported as skipped by the importer, so the
supported-device index keeps counting its definition as partly supported.
"""
import re

NO_LIMIT, LIMIT_REFUSE, LIMIT_CLAMP, LIMIT_CLAMP_BOTH = 0, 1, 2, 3
STEP_ANY, STEP_ROUND, STEP_WHOLE = 0, 1, 2
INF = float('inf')


def squash(text):
    """Whitespace collapsed to single spaces, trailing commas before a closing bracket
    removed."""
    text = re.sub(r'\s+', ' ', text.strip())
    return re.sub(r',\s*([}\])])', r' \1', text).replace('  ', ' ')


def arrow(text):
    """An arrow function `(a: T, b) => body` as (parameter names, body), the body of a block
    `{ return x; }` holding one return statement reduced to its expression."""
    text = squash(text)
    text = re.sub(r'^async ', '', text)
    m = re.match(r'^\(([^()]*(?:\([^()]*\)[^()]*)*)\)\s*(?::\s*[\w.<>\[\]| ]+)?\s*=>\s*(.*)$', text, re.S)
    if not m:
        m = re.match(r'^(\w+)\s*=>\s*(.*)$', text, re.S)
        if not m:
            return None
        params = [m.group(1)]
    else:
        params = [p.split(':')[0].split('=')[0].strip() for p in split_top(m.group(1)) if p.strip()]
    body = m.group(2).strip()
    block = re.fullmatch(r'\{ return (.*?);? \}', body)
    if block and ' return ' not in block.group(1):
        body = block.group(1)
    while body.startswith('(') and closing(body, 0) == len(body) - 1:
        body = body[1:-1].strip()
    return params, body


def split_top(text):
    """Top-level comma-separated parts of a parameter list."""
    out, depth, current = [], 0, ''
    for c in text:
        if c in '([{<':
            depth += 1
        elif c in ')]}>':
            depth -= 1
        if c == ',' and depth == 0:
            out.append(current)
            current = ''
        else:
            current += c
    out.append(current)
    return out


def closing(text, start):
    """Index of the bracket closing the one at `start` (strings skipped)."""
    pairs = {'(': ')', '[': ']', '{': '}'}
    stack, i = [], start
    while i < len(text):
        c = text[i]
        if c in '"\'`':
            q = c
            i += 1
            while i < len(text) and text[i] != q:
                i += 2 if text[i] == '\\' else 1
        elif c in pairs:
            stack.append(pairs[c])
        elif c in ')]}':
            if not stack or stack.pop() != c:
                return -1
            if not stack:
                return i
        i += 1
    return -1


def rename(body, params):
    """The body with its first parameter renamed `v`."""
    if not params:
        return body
    return re.sub(r'(?<![\w.$"])%s(?![\w"])' % re.escape(params[0]), 'v', body)


def members(expr, elements):
    """`{from: ..., to: ...}` as a dict of member texts, or None for another shape."""
    expr = expr.strip()
    if not expr.startswith('{') or closing(expr, 0) != len(expr) - 1:
        return None
    out = {}
    for item in elements(expr[1:-1]):
        m = re.match(r'(\w+)\s*:\s*(.+)$', item.strip(), re.S)
        if not m:
            return None
        out[m.group(1)] = m.group(2).strip()
    return out


def number(divisor=1.0, offset=0.0, **kw):
    conv = {'kind': 'number', 'divisor': float(divisor), 'offset': float(offset), 'above': None, 'decimals': -1,
            'low': None, 'high': None, 'skip': None, 'min': -INF, 'max': INF, 'limit': NO_LIMIT, 'step': STEP_ANY,
            'signed16': False, 'write': None}
    conv.update(kw)
    return conv


NUM = r'(-?\d+(?:\.\d+)?)'


def read_shape(body, constants):
    """A `from` body (parameter renamed `v`) as a conversion, or None."""
    if body == 'v':
        return {'kind': 'raw'}
    m = re.fullmatch(r'v / %s' % NUM, body)
    if m:
        return number(float(m.group(1)))
    # `value === -1 || value === 0xffffffff ? undefined : value / 10`: a 32-bit -1 is no
    # reading (value datapoints arrive as signed 32-bit numbers).
    m = re.fullmatch(r'v === -1 \|\| v === 0xffffffff \? undefined : v / %s' % NUM, body)
    if m:
        return number(float(m.group(1)), skip=-1)
    m = re.fullmatch(r'\(v > 32767 \? v - 65536 : v\) / %s' % NUM, body)
    if m:
        return number(float(m.group(1)), signed16=True)
    m = re.fullmatch(r'Math\.round\(v / %s\)' % NUM, body)
    if m:
        return number(float(m.group(1)), decimals=0)
    m = re.fullmatch(r'\+\(v / %s\)\.toFixed\((\d)\)' % NUM, body)
    if m:
        return number(float(m.group(1)), decimals=int(m.group(2)))
    m = re.fullmatch(r'\(v \+ %s\) \* %s' % (NUM, NUM), body)
    if m:
        a, b = float(m.group(1)), float(m.group(2))
        return number(1 / b, a * b)
    m = re.fullmatch(r'v \+ %s' % NUM, body)
    if m:
        return number(1.0, float(m.group(1)))
    m = re.fullmatch(r'typeof v === "number" && v > %s \? v / %s : v' % (NUM, NUM), body)
    if m:
        return number(1.0, above=(int(m.group(1)), float(m.group(2))))
    m = re.fullmatch(r'\{ if \(v > %s\) \{ return v / %s; \} return v / %s; \}' % (NUM, NUM, NUM), body)
    if m:
        return number(float(m.group(3)), above=(int(m.group(1)), float(m.group(2))))
    m = re.fullmatch(r'v >= (\w+) && v <= (\w+) \? v : undefined', body)
    if m and m.group(1) in constants and m.group(2) in constants:
        return number(1.0, low=constants[m.group(1)], high=constants[m.group(2)])
    m = re.fullmatch(r'v === %s \? undefined : v' % NUM, body)
    if m:
        return number(1.0, skip=int(m.group(1)))
    # A 32-bit two's complement correction of a value datapoint is a no-op: value datapoints
    # already arrive as signed 32-bit numbers, and a negative write sends the same four bytes.
    m = re.fullmatch(r'\{ let value = v; if \(value > 0x7fffffff\) value -= 4294967296; return value / %s; \}' % NUM, body)
    if m:
        return number(float(m.group(1)))
    if body == 'v > 0x7fffffff ? v - 0x100000000 : v':
        return {'kind': 'raw'}
    m = re.fullmatch(r'v === %s' % NUM, body) or re.fullmatch(r'v === true \|\| v === %s' % NUM, body) \
        or re.fullmatch(r'v === %s \|\| v === true' % NUM, body)
    if m:
        return {'kind': 'equals', 'value': int(m.group(1))}
    if body == 'v !== 0':
        return {'kind': 'nonzero'}
    m = re.fullmatch(r'v(?: === true)? \? "([^"]+)" : "([^"]+)"', body)
    if m:
        return {'kind': 'lookup', 'entries': [[m.group(1), 1], [m.group(2), 0]]}
    # The same, kept in the device state under its own name before it is returned (gluon.ts
    # ST001 `preset`): the state holds what the property publishes anyway.
    m = re.fullmatch(r'\{ const (\w+) = v \? "([^"]+)" : "([^"]+)"; meta\.state\.\1 = \1; return \1; \}', body)
    if m:
        return {'kind': 'lookup', 'entries': [[m.group(2), 1], [m.group(3), 0]]}
    # The first byte of a raw report, or a number as reported, read as a name (tuya.ts
    # HY607W-3A `mode_state`); a byte the lookup does not list is no reading. Upstream also
    # reads the digits of a text report; the datapoint is raw, so zeesm reads no text.
    m = re.fullmatch(re.escape(FIRST_BYTE) + r' const b = extractFirstNumericByte\(v\); const lookup: \{\[key: number\]: '
                     r'string\} = (\{[^{}]*\}); return b !== undefined \? lookup\[b\] : undefined; \}', body)
    if m:
        return field(0, 1, 1, names=[(n, int(v)) for v, n in re.findall(r'(\d+): "([^"]*)"', m.group(1))])
    # The last element of an array report, else the value: "ON" for 1, "OFF" for anything else.
    m = re.fullmatch(r'\{ const value = Array\.isArray\(v\) \? v\[v\.length - 1\] : v; return value === 1 \? "(\w+)" : "(\w+)"; \}', body)
    if m:
        return {'kind': 'lookup', 'entries': [[m.group(1), 1], [m.group(2), 0]], 'fallback': m.group(2)}
    if body == 'v.replaceAll("\\u0000", "").trim()':
        return {'kind': 'text'}
    # Clamped linear maps (tuya.ts Nova Digital dimmers): the device value is clamped to
    # [a, b] (0 reads as a), then mapped and rounded.
    m = re.fullmatch(r'\{ const clamped = Math\.max\((\d+), Math\.min\((\d+), Number\(v\) \|\| \1\)\); return Math\.round\(\(\(clamped - \1\) \* (\d+)\) / (\d+)\); \}', body)
    if m:
        a, b, c, d = (int(m.group(i)) for i in range(1, 5))
        return number(d / c, -a * c / d, decimals=0, min=0.0, max=(b - a) * c / d, limit=LIMIT_CLAMP_BOTH)
    m = re.fullmatch(r'\{ const clamped = Math\.max\((\d+), Math\.min\((\d+), Number\(v\) \|\| \1\)\); return Math\.round\(clamped / (\d+)\); \}', body)
    if m:
        a, b, d = (int(m.group(i)) for i in range(1, 4))
        return number(float(d), decimals=0, min=a / d, max=b / d, limit=LIMIT_CLAMP_BOTH)
    m = re.fullmatch(r'Buffer\.isBuffer\(v\) \? v\.readUInt32BE\(0\) : v', body)
    if m:
        return field(0, 4, 4)
    return None


# `extractFirstNumericByte` of tuya.ts HY607W-3A: the first byte of a raw report (as a buffer,
# an array or `{data}`), a number as reported, or the digits of a text.
FIRST_BYTE = ('{ function extractFirstNumericByte(v: Buffer | number | number[] | string | undefined | {data: number[]}) '
              '{ try { if (v === undefined || v === null) return undefined; if (Buffer.isBuffer(v)) return v.length > 0 ? '
              'v[0] : undefined; if (typeof v === "object" && !Array.isArray(v) && "data" in v && Array.isArray(v.data)) '
              'return v.data.length > 0 ? v.data[0] : undefined; if (Array.isArray(v)) return v.length > 0 && typeof v[0] '
              '=== "number" ? v[0] : undefined; if (typeof v === "number") return v; if (typeof v === "string" && '
              'v.length > 0) { const n = Number.parseInt(v, 10); return Number.isNaN(n) ? undefined : n; } } catch '
              '(_err) {} return undefined; }')


def write_shape(body, read):
    """A `to` body (parameter renamed `v`) applied to the read conversion `read`: the
    completed conversion with its wire kind, or None."""
    kind = read['kind']
    # A named byte written back as a one-byte raw value; another name writes nothing.
    if kind == 'field' and read['names'] and (read['offset'], read['width'], read['min_len']) == (0, 1, 1):
        m = re.fullmatch(r'\{ if \(typeof v !== "string"\) return undefined; const lookup: \{\[key: string\]: number\} = '
                         r'(\{[^{}]*\}); const n = lookup\[v\]; return n !== undefined \? \[n\] : undefined; \}', body)
        if m and sorted([n, int(v)] for n, v in re.findall(r'(\w+): (\d+)', m.group(1))) == sorted(read['names']):
            return {**read, 'write': 'raw'}
        return None
    if kind == 'number':
        m = re.fullmatch(r'(?:Math\.round\()?v \* %s\)?' % NUM, body)
        if m and float(m.group(1)) == read['divisor'] and read['offset'] == 0:
            return {**read, 'write': 'value'}
        if body == 'v' and read['divisor'] == 1 and read['offset'] == 0 and read['above'] is None:
            return {**read, 'write': 'value'}
        m = re.fullmatch(r'Math\.round\(v\) \* %s' % NUM, body)
        if m and float(m.group(1)) == read['divisor']:
            return {**read, 'step': STEP_ROUND, 'write': 'value'}
        m = re.fullmatch(r'Math\.min\(%s, Math\.round\(v \* %s\)\)' % (NUM, NUM), body)
        if m and float(m.group(2)) == read['divisor']:
            return {**read, 'max': float(m.group(1)) / read['divisor'], 'limit': LIMIT_CLAMP, 'write': 'value'}
        m = re.fullmatch(r'v - %s' % NUM, body)
        if m and read['divisor'] == 1 and float(m.group(1)) == read['offset']:
            return {**read, 'write': 'value'}
        # A 32-bit two's complement write is the signed value's own four bytes.
        m = re.fullmatch(r'\{ let val = Math\.round\(v \* %s\); if \(val < 0\) val \+= 4294967296; return val; \}' % NUM, body)
        if m and float(m.group(1)) == read['divisor'] and read['offset'] == 0:
            return {**read, 'write': 'value'}
        # Clamped linear maps: the property clamped to [min, max] (0 counts as min), mapped back.
        m = re.fullmatch(r'\{ const clamped = Math\.max\((\d+), Math\.min\((\d+), Number\(v\) \|\| \1\)\); '
                         r'return Math\.round\((\d+) \+ \(clamped \* (\d+)\) / (\d+)\); \}', body)
        if m and read['limit'] == LIMIT_CLAMP_BOTH:
            p, q, a, d, c = (int(m.group(i)) for i in range(1, 6))
            if (p, q) == (read['min'], read['max']) and abs(read['divisor'] - d / c) < 1e-12 \
                    and abs(read['offset'] + a * c / d) < 1e-12:
                return {**read, 'write': 'value'}
        m = re.fullmatch(r'\{ const clamped = Math\.max\((\d+), Math\.min\((\d+), Number\(v\) \|\| \1\)\); return Math\.round\(clamped \* (\d+)\); \}', body)
        if m and read['limit'] == LIMIT_CLAMP_BOTH and read['offset'] == 0:
            p, q, d = (int(m.group(i)) for i in range(1, 4))
            if (p, q, d) == (read['min'], read['max'], read['divisor']):
                return {**read, 'write': 'value'}
        # `if (!Number.isInteger(value) || value < 16 || value > 32) { throw ... } return value * 10;`
        m = re.fullmatch(r'\{ if \(!Number\.isInteger\(v\) \|\| v < %s \|\| v > %s\) \{ throw new Error\(`[^`]*`\); \} return v \* %s; \}'
                         % (NUM, NUM, NUM), body)
        if m and float(m.group(3)) == read['divisor']:
            return {**read, 'min': float(m.group(1)), 'max': float(m.group(2)), 'limit': LIMIT_REFUSE,
                    'step': STEP_WHOLE, 'write': 'value'}
        # A fan speed (v + 1) * 51 written as the enum round(v / 51) - 1, clamped to 0-4.
        m = re.fullmatch(r'\{ const snappedStep = Math\.max\((\d+), Math\.min\((\d+), Math\.round\(v / %s\) - 1\)\); '
                         r'return tuya\.enum\(snappedStep\); \}' % NUM, body)
        if m and abs(read['divisor'] * float(m.group(3)) - 1) < 1e-12 and read['offset'] == float(m.group(3)):
            low, high = int(m.group(1)), int(m.group(2))
            return {**read, 'min': (low + 1) * read['offset'], 'max': (high + 1) * read['offset'],
                    'limit': LIMIT_CLAMP, 'write': 'enum'}
        return None
    if kind == 'raw' and body in ('v', 'v < 0 ? 0x100000000 + v : v'):
        return {**read, 'write': 'value'}
    if kind == 'lookup':
        names = [n for n, _ in read['entries']]
        m = re.fullmatch(r'v === "([^"]+)"', body)
        if m and m.group(1) == names[0]:
            return {**read, 'write': 'bool'}
        m = re.fullmatch(r'v === "([^"]+)" \? 1 : 0', body)
        if m and m.group(1) == names[0]:
            return {**read, 'write': 'value'}
        return None
    return None


FAULTS = re.compile(r'\{ const faults = \[\]; const faultMap = \{ (.*?) \}; if \(v === 0\) \{ return "([^"]*)"; \} '
                    r'for \(const \[bit, name\] of Object\.entries\(faultMap\)\) \{ if \(v & Number\.parseInt\(bit, 10\)\) '
                    r'\{ faults\.push\(name\); \} \} return faults\.join\("([^"]*)"\); \}')
ZHT_FAULTS = re.compile(r'\{ if \(v === 0\) return "([^"]*)"; const faults: string\[\] = \[\]; ((?:if \(v & \d+\) faults\.push\("[^"]*"\); )+)'
                        r'return faults\.join\("([^"]*)"\) \|\| "\1"; \}')


def bits(body):
    """A fault bitmap read as the names of its set bits joined by a separator, or a text when
    no bit is set."""
    m = FAULTS.fullmatch(body)
    if m:
        flags = [[name, int(bit)] for bit, name in re.findall(r'(\d+): "([^"]*)"', m.group(1))]
        return {'kind': 'bits', 'flags': flags, 'none': m.group(2), 'separator': m.group(3)}
    m = ZHT_FAULTS.fullmatch(body)
    if m:
        flags = [[name, int(bit)] for bit, name in re.findall(r'if \(v & (\d+)\) faults\.push\("([^"]*)"\);', m.group(2))]
        return {'kind': 'bits', 'flags': flags, 'none': m.group(1), 'separator': m.group(3)}
    return None


# Byte readings of raw datapoints, as (offset, width, minimum length, divisor). A shorter
# frame is no reading: upstream reads some of them as 0, which would invent a value.
FIELDS = [
    (r'\{ const buf = Buffer\.isBuffer\(v\) \? v : Buffer\.from\(v \|\| \[\]\); if \(buf\.length >= 8\) \{ const value = '
     r'\(buf\.readUInt8\(4\) << 24\) \+ \(buf\.readUInt8\(5\) << 16\) \+ \(buf\.readUInt8\(6\) << 8\) \+ buf\.readUInt8\(7\); '
     r'return value; \} return 0; \}', (4, 4, 8, 1)),
    (r'\{ const buf = Buffer\.isBuffer\(v\) \? v : Buffer\.from\(v \|\| \[\]\); if \(buf\.length >= 4\) \{ const value = '
     r'buf\.readUInt32BE\(0\); return value; \} return 0; \}', (0, 4, 4, 1)),
    (r'\{ const buf = Buffer\.isBuffer\(v\) \? v : Buffer\.from\(v \|\| \[\]\); if \(buf\.length >= 4\) \{ const value = '
     r'buf\.readUInt32BE\(0\); return value / 1000; \} return 0; \}', (0, 4, 4, 1000)),
    (r'\{ const buffer = Buffer\.from\(v\); if \(buffer\.length >= 4\) \{ return buffer\.readUInt32BE\(0\) / 1000; \} \}',
     (0, 4, 4, 1000)),
    (r'\{ const buffer = Buffer\.from\(v\); if \(buffer\.length >= 8\) \{ try \{ const uintValue = buffer\.slice\(-4\)'
     r'\.readUInt32BE\(0\); return uintValue / 1000; \} catch \(_error\) \{ return null; \} \} return null; \}', (-4, 4, 8, 1000)),
    (r'\{ const buffer = Buffer\.from\(v\); if \(buffer\.length >= 4\) \{ try \{ const uintValue = buffer\.slice\(-4\)'
     r'\.readUInt32BE\(0\); return uintValue / 1000; \} catch \(_error\) \{ return null; \} \} return null; \}', (-4, 4, 4, 1000)),
    (r'\{ const buffer = Buffer\.from\(v\); if \(buffer\.length >= 4\) \{ try \{ const uintValue = buffer\.readUInt32BE\(0\); '
     r'return uintValue / 1000; \} catch \(_error\) \{ return null; \} \} return null; \}', (0, 4, 4, 1000)),
    # A meter number: the first four bytes of a raw report, or a number as reported.
    (r'\{ if \(typeof v === "object"\) \{ const buf = Buffer\.from\(\[v\[0\], v\[1\], v\[2\], v\[3\]\]\); return buf\.readUInt32BE\(\); \} '
     r'return v; \}', (0, 4, 4, 1)),
]


def field(offset, width, minimum, divisor=1, names=()):
    return {'kind': 'field', 'offset': offset, 'width': width, 'min_len': minimum, 'divisor': float(divisor),
            'names': [list(n) for n in names]}


def fields(body):
    for pattern, (offset, width, minimum, divisor) in FIELDS:
        if re.fullmatch(pattern, body):
            return field(offset, width, minimum, divisor)
    return None


def sub(name, conv, unit=''):
    return {'name': name, **conv, 'write': None, **({'unit': unit} if unit else {})}


def lookup_list(text):
    """`{a: tuya.enum(0), b: 1}` or `["a", "b"]` as [[name, value]], or None."""
    text = text.strip()
    if text.startswith('['):
        names = re.findall(r'"([^"]*)"', text)
        return [[n, i] for i, n in enumerate(names)] if names else None
    if not text.startswith('{'):
        return None
    out = []
    for item in re.finditer(r'"?([\w ]+?)"?: (?:tuya\.enum\((\d+)\)|new tuya\.Enum\((\d+)\)|(\d+))(?=,|\s*\}|$)', text):
        out.append([item.group(1).strip(), int(item.group(2) or item.group(3) or item.group(4))])
    return out or None


def many(body):
    """A nameless entry's converter returning several properties, as `many` sub-entries."""
    # Smoke detectors: {smoke: state === "alarm", smoke_state: state} from an enum lookup.
    m = re.fullmatch(r'\{ const lookup = (\{[^{}]*\}); const smokeState = Object\.entries\(lookup\)\.find\(\(i\) => '
                     r'i\[1\]\.valueOf\(\) === v\)\[0\]; return \{ smoke: smokeState === "alarm", smoke_state: smokeState \}; \}', body)
    if m:
        entries = lookup_list(m.group(1))
        known = [v for _, v in entries]
        alarm = [v for n, v in entries if n == 'alarm']
        return [sub('smoke', {'kind': 'among', 'yes': alarm, 'known': known}),
                sub('smoke_state', {'kind': 'lookup', 'entries': entries})]
    # Presence radars: {presence: state !== "none", presence_state: state} from an enum lookup.
    m = re.fullmatch(r'\{ const lookup = (\{[^{}]*\}); const presenceState = Object\.entries\(lookup\)\.find\(\(i\) => '
                     r'i\[1\]\.valueOf\(\) === v\)\[0\]; return \{ presence: presenceState !== "none", presence_state: '
                     r'presenceState \}; \}', body)
    if m:
        entries = lookup_list(m.group(1))
        known = [v for _, v in entries]
        return [sub('presence', {'kind': 'among', 'yes': [v for n, v in entries if n != 'none'], 'known': known}),
                sub('presence_state', {'kind': 'lookup', 'entries': entries})]
    # {presence: v !== 0, state: v === 0 ? "none" : v === 1 ? "presence" : "move"}
    m = re.fullmatch(r'\{ presence: v !== 0, state: v === 0 \? "(\w+)" : v === 1 \? "(\w+)" : "(\w+)" \}', body)
    if m:
        return [sub('presence', {'kind': 'nonzero'}),
                sub('state', {'kind': 'lookup', 'entries': [[m.group(1), 0], [m.group(2), 1]], 'fallback': m.group(3)})]
    # if (v === 0) {state: "none", presence: false} ... any other value reads as the first.
    m = re.fullmatch(r'\{ if \(v === 0\) \{ return \{ state: "(\w+)", presence: false \}; \} if \(v === 1\) \{ return \{ state: '
                     r'"(\w+)", presence: true \}; \} if \(v === 2\) \{ return \{ state: "(\w+)", presence: true \}; \} return '
                     r'\{ state: "\1", presence: false \}; \}', body)
    if m:
        return [sub('state', {'kind': 'lookup', 'entries': [[m.group(1), 0], [m.group(2), 1], [m.group(3), 2]],
                              'fallback': m.group(1)}),
                sub('presence', {'kind': 'among', 'yes': [1, 2], 'known': []})]
    # Noise sensors: {noise_detected: [0, 2, 3].includes(v), noise_state: states[v]}.
    m = re.fullmatch(r'\{ const states = (\[[^\]]*\]); return \{noise_detected: \[([\d, ]+)\]\.includes\(v\), noise_state: '
                     r'states\[v\]\}; \}', body)
    if m:
        return [sub('noise_detected', {'kind': 'among', 'yes': [int(x) for x in m.group(2).split(',')], 'known': []}),
                sub('noise_state', {'kind': 'lookup', 'entries': lookup_list(m.group(1))})]
    # A valve's state and the running state it implies, from a boolean, a number or "open".
    m = re.fullmatch(r'\{ valve_state: v === "open" \|\| v === true \|\| v === 1 \? "open" : "close", running_state: '
                     r'v === "open" \|\| v === true \|\| v === 1 \? "heat" : "idle" \}', body)
    if m:
        return [sub('valve_state', {'kind': 'lookup', 'entries': [['open', 1]], 'fallback': 'close',
                                    'text': [['open', 'open'], ['*', 'close']]}),
                sub('running_state', {'kind': 'lookup', 'entries': [['heat', 1]], 'fallback': 'idle',
                                      'text': [['open', 'heat'], ['*', 'idle']]})]
    # One name of a lookup published under several properties, nothing for another value
    # (lincukoo.ts `tuyaActionSceneSwitch`: {action, scene_switch}).
    m = re.fullmatch(r'\{ const lookup: Record<number, string> = (\{[^{}]*\}); const v = lookup\[v\]; '
                     r'return v \? \{((?:\w+: v, )*\w+: v)\} : null; \}', body)
    if m:
        entries = [[n, int(v)] for v, n in re.findall(r'(\d+): "([^"]*)"', m.group(1))]
        return [sub(name, {'kind': 'lookup', 'entries': entries}) for name in re.findall(r'(\w+): v', m.group(2))]
    # A cover position published under its name from a nameless entry (`coverPosition` reads
    # the position as reported).
    if body == '{ position: tuya.valueConverter.coverPosition.from(v, meta, options, publish) }':
        return [sub('position', {'kind': 'raw'}, '%')]
    return None


INVOKED = re.compile(r'\(\(\) => \{ const (\w+) = tuya\.valueConverterBasic\.lookup\((\{[^{}]*\})\); return \[ (\d+), '
                     r'"(\w+)", \{ to: \(v: string, meta: Tz\.Meta\) => \{ return \1\.to\(v, meta\); \}, from: \(v: number, '
                     r'meta: Fz\.Meta, options: KeyValue, publish: Publish\) => \{ const (\w+) = \1\.from\(v, meta, options\); '
                     r'publish\(\{(\w+): v === 0 \? "(\w+)" : "(\w+)"\}\); return \5; \} \} \]; \}\)\(\)')


def invoked(entry):
    """An entry an immediately invoked function returns: a lookup that also publishes a
    second property, the first name for 0 and the second for any other value (avatto.ts ZBS16
    `switch_on_time` with `state`), as (dp, name, datapoint read as both, the lookup's write),
    or None."""
    m = INVOKED.fullmatch(entry)
    if not m:
        return None
    entries = lookup_list(m.group(2))
    # Every member is an enum name.
    if not entries or not len(entries) == m.group(2).count('tuya.enum(') == m.group(2).count(':'):
        return None
    dp, name = int(m.group(3)), m.group(4)
    read = {'kind': 'many', 'subs': [sub(name, {'kind': 'lookup', 'entries': entries}),
                                     sub(m.group(6), {'kind': 'lookup', 'entries': [[m.group(7), 0]], 'fallback': m.group(8)})]}
    return dp, name, read, {'kind': 'lookup', 'entries': entries, 'write': 'enum'}


def library(expr):
    """Library converters taking arguments, and constants of the library: (conversion, label)
    or None."""
    m = re.fullmatch(r'tuya\.valueConverter\.thermostatSystemModeAndPreset\((null|"preset"|"system_mode")\)', expr)
    if m:
        preset = [['auto', 0], ['manual', 1], ['off', 2], ['on', 3]]
        if m.group(1) == 'null':
            # upstream: preset {0 auto, 1 manual, 2 off, 3 on}, system_mode {0 auto, 1 auto, 2 off, 3 heat}
            return {'kind': 'many', 'subs': [sub('preset', {'kind': 'lookup', 'entries': preset}),
                                             sub('system_mode', {'kind': 'lookup',
                                                                 'entries': [['auto', 0], ['auto', 1], ['off', 2], ['heat', 3]]})]}
        if m.group(1) == '"preset"':
            return {'kind': 'lookup', 'entries': preset, 'write': 'enum'}
        return {'kind': 'lookup', 'entries': [['auto', 1], ['off', 2], ['heat', 3]], 'write': 'enum'}
    m = re.fullmatch(r'tuya\.valueConverter\.thermostatSystemModeAndPresetMap\(\{ (fromMap|toMap): (\{.*\}) \}\)', expr)
    if m:
        if m.group(1) == 'toMap':
            entries = lookup_list(m.group(2))
            return {'kind': 'lookup', 'entries': entries, 'write': 'enum'} if entries else None
        rows = re.findall(r'(\d+): \{ ?deviceMode: "(\w+)", systemMode: "(\w+)", preset: "(\w+)" ?\}', m.group(2))
        if not rows:
            return None
        return {'kind': 'many', 'subs': [
            sub('running_mode', {'kind': 'lookup', 'entries': [[d, int(k)] for k, d, _, _ in rows]}),
            sub('system_mode', {'kind': 'lookup', 'entries': [[s, int(k)] for k, _, s, _ in rows]}),
            sub('preset', {'kind': 'lookup', 'entries': [[p, int(k)] for k, _, _, p in rows]})]}
    # `tv02Preset()`: 0 auto, 1 manual, anything else holiday; holiday is written as 3 (2 on
    # one other model's manufacturer, which `library` callers rule out).
    if expr == 'tuya.valueConverter.tv02Preset()':
        return {'kind': 'lookup', 'entries': [['auto', 0], ['manual', 1], ['holiday', 3]], 'fallback': 'holiday',
                'write': 'enum'}
    # `errorOrBatteryLow` publishes `error` as reported; its boolean result has no name.
    if expr == 'tuya.valueConverter.errorOrBatteryLow':
        return {'kind': 'many', 'subs': [sub('error', {'kind': 'raw'})]}
    # Write-only commands that every report reads back as "idle".
    actions = {'refresh': ([['refresh', 1]], 'bool'), 'reset': ([['RESET', 0]], 'bool'),
               'dismiss': ([['DISMISS', 0]], 'enum'), 'autoAdjustment': ([['START', 1]], 'bool')}
    m = re.fullmatch(r'tuya\.valueConverter\.(\w+)', expr)
    if m and m.group(1) in actions:
        entries, wire = actions[m.group(1)]
        return {'kind': 'action', 'entries': entries, 'read': 'idle', 'write': wire}
    if expr == 'tuya.valueConverter.setLimit':
        return {'kind': 'limit', 'write': 'value'}
    if expr == 'tuya.valueConverter.plus1':
        return number(1.0, 1.0, write='value')
    m = re.fullmatch(r'tuya\.valueConverterBasic\.divideByWithLimits\((\d+), (\d+), (\d+)\)', expr)
    if m:
        return number(float(m.group(1)), min=float(m.group(2)), max=float(m.group(3)), limit=LIMIT_CLAMP_BOTH,
                      write='value')
    # `phaseVariant1`: voltage (bytes 13-14, tenths) and current (bytes 11-12, thousandths).
    if expr == 'tuya.valueConverter.phaseVariant1':
        return {'kind': 'many', 'subs': [sub('voltage', field(13, 2, 15, 10), 'V'), sub('current', field(11, 2, 15, 1000), 'A')]}
    # `threshold`: two (alarm, protection, value) records of 4 bytes.
    if expr == 'tuya.valueConverter.threshold':
        alarm = [['not_set', 0], ['over_current_threshold', 1], ['over_voltage_threshold', 3]]
        protection = [['OFF', 0], ['ON', 1]]
        subs = []
        for i, base in ((1, 0), (2, 4)):
            subs += [sub(f'threshold_{i}_protection', field(base + 1, 1, base + 2, 1, protection)),
                     sub(f'threshold_{i}', field(base, 1, base + 1, 1, alarm)),
                     sub(f'threshold_{i}_value', field(base + 2, 2, base + 4))]
        return {'kind': 'many', 'subs': subs}
    # `waterConsumption`: bytes 4-7 of an 8-byte report, thousandths.
    if expr == 'tuya.valueConverter.waterConsumption':
        return field(4, 4, 8, 1000)
    return None


def named_many(expr, name, conv):
    """A library converter that returns several properties, used by a named entry: upstream
    stores its result under the entry's name and publishes the rest itself. Only
    `errorOrBatteryLow` is known: the name reads true for 1, and `error` as reported."""
    if expr == 'tuya.valueConverter.errorOrBatteryLow':
        return {'kind': 'many', 'subs': [sub(name, {'kind': 'equals', 'value': 1})] + conv['subs']}
    return None


# The `lookup` constants of the Tuya library.
LIBRARY_LOOKUPS = {
    'tuya.BacklightColorEnum': [['red', 0], ['blue', 1], ['green', 2], ['white', 3], ['yellow', 4], ['magenta', 5],
                                ['cyan', 6], ['warm_white', 7]],
}


def evaluate_lookup(args, constants):
    """`tuya.valueConverterBasic.lookup(...)` arguments the basic parser does not read: a
    library or file constant, values written as shifts (`1 << 3`), names built from a range
    (`Object.fromEntries(Array.from({length: 32}, (_, i) => [\\`ringtone ${i + 1}\\`, tuya.enum(i)]))`)
    and string values. Returns (entries, wire, fallback) or None."""
    args = args.strip()
    m = re.fullmatch(r'([\w.]+)(?:, "([^"]*)")?', args)
    if m and (m.group(1) in LIBRARY_LOOKUPS or m.group(1) in constants):
        table = LIBRARY_LOOKUPS.get(m.group(1)) or constants[m.group(1)]
        if isinstance(table, list):
            return table, 'enum' if m.group(1) in LIBRARY_LOOKUPS else None, m.group(2)
        return None
    m = re.fullmatch(r'Object\.fromEntries\(Array\.from\(\{length: (\d+)\}, \(_, i\) => \[`([^`$]*)\$\{i \+ (\d+)\}([^`]*)`, '
                     r'tuya\.enum\(i\)\]\)\)', args)
    if m:
        return [[f'{m.group(2)}{i + int(m.group(3))}{m.group(4)}', i] for i in range(int(m.group(1)))], 'enum', None
    if args.startswith('{') and closing(args, 0) == len(args) - 1:
        body = args[1:-1]
        entries = []
        for item in re.finditer(r'(\w+): (\d+) << (\d+)', body):
            entries.append([item.group(1), int(item.group(2)) << int(item.group(3))])
        plain = re.findall(r'(\w+): (\d+)(?=,|\s*$)', body)
        entries = [[n, int(v)] for n, v in plain] + entries
        if entries and len(entries) == len(re.findall(r'\w+:', body)):
            return sorted(entries, key=lambda e: body.index(e[0] + ':')), 'value', None
        texts = re.findall(r'(\w+): "([^"]*)"', body)
        if texts and len(texts) == len(re.findall(r'\w+:', body)):
            return [[n, t] for n, t in texts], 'string', None
    return None


def file_constants(text):
    """Numeric and lookup constants of a device file (`const X = 3;`, `const y = {a: tuya.enum(0)};`)."""
    out = {}
    for name, value in re.findall(r'^const (\w+) = (-?\d+);', text, re.M):
        out[name] = int(value)
    for m in re.finditer(r'^const (\w+) = \{', text, re.M):
        start = m.end() - 1
        end = closing(text, start)
        if end < 0:
            continue
        entries = lookup_list(squash(text[start:end + 1]))
        if entries and len(entries) == len(re.findall(r'\w+\s*:', text[start:end + 1])):
            out[m.group(1)] = entries
    return out


TEMPLATE = re.compile(r'\{ const value = Math\.max\((\d+), Math\.min\((\d+), Math\.round\(v\)\)\)(?: \* (\d+))?; '
                      r'const byte1 = \(value >> 8\) & 0xff; const byte2 = value & 0xff; return \[ (.*) \]; \}')


def template(body):
    """A write-only raw datapoint: fixed bytes around a 16-bit big-endian value clamped to
    [min, max] and multiplied by a factor (energy monitors' report interval)."""
    m = TEMPLATE.fullmatch(body)
    if not m:
        return None
    items = [x.strip() for x in m.group(4).split(',') if x.strip()]
    if items.count('byte1') != 1 or items.count('byte2') != 1 or items.index('byte2') != items.index('byte1') + 1:
        return None
    at = items.index('byte1')
    try:
        prefix = bytes(int(x, 0) for x in items[:at]).hex()
        suffix = bytes(int(x, 0) for x in items[at + 2:]).hex()
    except ValueError:
        return None
    return {'kind': 'template', 'prefix': prefix, 'suffix': suffix, 'min': int(m.group(1)), 'max': int(m.group(2)),
            'factor': int(m.group(3) or 1), 'write': 'raw', 'only_write': True}


# Text a device keeps as bytes, by encoding: UTF-8 bytes each written as four hexadecimal
# digits in a string datapoint (tuya.ts `convLocal.name`, `nameTrunc`), plain UTF-8 bytes in a
# raw datapoint (zemismart.ts `name`), one byte per character (zemismart.ts `cycleSchedule`) and
# UTF-8 after a zero byte and a 16-bit length (zemismart.ts `screenName`).
CHARS_HEX, CHARS_UTF8, CHARS_LATIN1, CHARS_PREFIXED = 0, 1, 2, 3
HEX_FROM = ('{ const bytes = []; for (let i = 0; i < v.length; i += 4) { bytes.push(Number.parseInt(v.slice(i, i + 4), 16)); } '
            'const hexToBytes = Uint8Array.from(bytes); return new TextDecoder("utf-8").decode(hexToBytes); }')
HEX_TO = ('{ const utf8bytes = new TextEncoder().encode(v); return Array.from(utf8bytes, (utf8bytes) => '
          'utf8bytes.toString(16).padStart(4, "0")).join(""); }')
HEX_TO_TRUNC = ('{ const truncated = v.slice(0, len); const utf8bytes = new TextEncoder().encode(truncated); return '
                'Array.from(utf8bytes, (utf8bytes) => utf8bytes.toString(16).padStart(4, "0")).join(""); }')
UTF8_FROM = ('{ const data = Object.values(v); const uint8Array = new Uint8Array(data); const decoder = new TextDecoder("utf-8"); '
             'const decodedString = decoder.decode(uint8Array); return decodedString; }')
UTF8_TO = ('{ const stringValue = String(v ?? ""); const limitedString = stringValue.slice(0, {N}); const encoder = new TextEncoder(); '
           'const uint8Array = encoder.encode(limitedString); const numberArray = Array.from(uint8Array); return numberArray; }')
LATIN1_FROM = 'Object.values(v) .map((code) => String.fromCharCode(code)) .join("")'
LATIN1_TO = ('{ const stringValue = String(v ?? ""); const limitedString = stringValue.slice(0, {N}); return '
             'limitedString.split("").map((char) => char.charCodeAt(0)); }')
PREFIXED_FROM = ('{ const buffer = Buffer.from(Object.values(v) as number[]); if (buffer.length >= 3 && buffer[0] === 0x00) { '
                 'const declaredLength = buffer.readUInt16BE(1); return buffer .subarray(3, 3 + declaredLength) .toString("utf8") '
                 '.replace(/\\0+$/g, ""); } return buffer.toString("utf8").replace(/\\0+$/g, ""); }')
PREFIXED_TO = ('{ const bytes = Array.from(Buffer.from(String(v ?? ""), "utf8")); return [0x00, (bytes.length >> 8) & 0xff, '
               'bytes.length & 0xff, ...bytes]; }')


def literal(template):
    """A regular expression matching `template` literally, `{N}` capturing a whole number."""
    return re.compile(re.escape(template).replace(re.escape('{N}'), r'(\d+)'))


def chars(parts):
    """`{from, to}` of a text kept as bytes, as a `chars` conversion, or None."""
    if set(parts) != {'from', 'to'}:
        return None
    fn_from, fn_to = arrow(parts['from']), arrow(parts['to'])
    if not (fn_from and fn_to):
        return None
    read = rename(fn_from[1], fn_from[0])
    write = rename(fn_to[1], fn_to[0])
    if read == HEX_FROM and write == HEX_TO:
        return {'kind': 'chars', 'encoding': CHARS_HEX, 'max': 0, 'write': 'string'}
    # `nameTrunc`'s length parameter defaults to 8.
    if read == HEX_FROM and write == HEX_TO_TRUNC and fn_to[0][2:] == ['len'] and re.search(r'len = 8\b', parts['to']):
        return {'kind': 'chars', 'encoding': CHARS_HEX, 'max': 8, 'write': 'string'}
    m = literal(UTF8_TO).fullmatch(write)
    if read == UTF8_FROM and m:
        return {'kind': 'chars', 'encoding': CHARS_UTF8, 'max': int(m.group(1)), 'write': 'raw'}
    m = literal(LATIN1_TO).fullmatch(write)
    if read == LATIN1_FROM and m:
        return {'kind': 'chars', 'encoding': CHARS_LATIN1, 'max': int(m.group(1)), 'write': 'raw'}
    if read == PREFIXED_FROM and write == PREFIXED_TO:
        return {'kind': 'chars', 'encoding': CHARS_PREFIXED, 'max': 0, 'write': 'raw'}
    return None


def local_member(expr, text):
    """The source of a device file's local converter `obj.member` (`convLocal.name`), or None."""
    m = re.fullmatch(r'(\w+)\.(\w+)', expr)
    if not m or m.group(1) in ('tuya', 'utils'):
        return None
    start = re.search(r'^const %s(?:: [\w.<>]+)? = \{' % re.escape(m.group(1)), text, re.M)
    if not start:
        return None
    end = closing(text, start.end() - 1)
    body = text[start.end():end]
    member = re.search(r'^    %s: ' % re.escape(m.group(2)), body, re.M)
    if not member:
        return None
    value_start = member.end()
    # The member's value runs to the next member at the same indentation; comment lines
    # between members are not part of it.
    rest = body[value_start:]
    following = re.search(r'^    \w+: ', rest, re.M)
    value = rest[:following.start()] if following else rest
    value = re.sub(r'^\s*//.*$', '', value, flags=re.M)
    return squash(value.rstrip().rstrip(','))


def exposed_values(definition, name):
    """The values an enum expose names for a property (`.enum("x", ea.SET, ["start"])`)."""
    m = re.search(r'\.enum\(\s*"%s"\s*,\s*ea\.\w+\s*,\s*\[([^\]]*)\]' % re.escape(name), definition)
    return re.findall(r'"([^"]*)"', m.group(1)) if m else []


def inline(expr, name, definition, constants, elements, settable=False):
    """An object-literal converter `{from, to}` as a conversion (with `write` set from its
    `to`), the marker 'none' for a nameless converter that decodes nothing, or None. The
    importer offers writes only for properties the definition exposes as settable, so the
    `to` of a property that is not (`settable` false) needs no transcription."""
    parts = members(expr, elements)
    if parts is None or set(parts) - {'from', 'to'}:
        return None
    read = write = None
    if 'from' in parts:
        if parts['from'].startswith('tuya.valueConverterBasic.lookup('):
            m = re.fullmatch(r'tuya\.valueConverterBasic\.lookup\((\{.*\})\)\.from', squash(parts['from']))
            entries = lookup_list(m.group(1)) if m else None
            if entries is None:
                return None
            read = {'kind': 'lookup', 'entries': entries}
        else:
            fn = arrow(parts['from'])
            if fn is None:
                return None
            params, body = fn
            body = rename(body, params)
            if not params and body == 'undefined':
                return 'none' if 'to' not in parts else None
            if not params and re.fullmatch(r'"(\w+)"', body):
                read = {'kind': 'static_read', 'value': body.strip('"')}
            elif name is None:
                subs = many(body)
                if subs is None:
                    return None
                read = {'kind': 'many', 'subs': subs}
            else:
                read = read_shape(body, constants) or bits(body) or fields(body)
                if read is None:
                    return None
    if 'to' in parts:
        fn = arrow(parts['to'])
        if fn is None:
            return None
        params, body = fn
        body = rename(body, params)
        if read is None:
            # Write-only: a constant enum for every value the expose offers.
            m = re.fullmatch(r'tuya\.enum\((\d+)\)', body)
            values = exposed_values(definition, name or '')
            if not params and m and values:
                return {'kind': 'lookup', 'entries': [[v, int(m.group(1))] for v in values], 'write': 'enum', 'only_write': True}
            return None
        if read['kind'] == 'static_read':
            return None
        if not settable:
            return {**read, 'write': None}
        write = write_shape(body, read)
        # A setter that sends its own datapoint as a Boolean (`sendDataPointBool(ep, dp, v === "heat")`).
        own = re.fullmatch(r'\{ (?:const (\w+) = meta\.device\.endpoints\[0\]; )?await tuya\.sendDataPointBool\('
                           r'(meta\.device\.endpoints\[0\]|\w+), (\d+), v === "([^"]+)"(?:, "dataRequest", 1)?\); \}', body)
        if own and own.group(2) not in ('meta.device.endpoints[0]', own.group(1)):
            own = None
        if write is None and own and read['kind'] == 'lookup' and own.group(4) == read['entries'][0][0]:
            write = {**read, 'write': 'bool', 'dp': int(own.group(3))}
        if write is None:
            return None
        return write
    if read['kind'] == 'static_read':
        return None
    return {**read, 'write': None}
