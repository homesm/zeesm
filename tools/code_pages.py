#!/usr/bin/env python3
"""Show which parts of a running zeesm own its resident program code.

    python tools/code_pages.py --pid PID [--depth N] [--json OUT] [--pdb FILE]

It reads which pages of the program's code are resident in the process (Windows: QueryWorkingSet;
Linux: /proc/PID/maps and /proc/PID/pagemap), reads the program's symbols, and splits each resident
page's bytes among the functions that lie in it. Bytes that no symbol covers go to "(no symbol)".
The table lists the resident MiB of each owner, its share of the resident code and the size of its
code in the program; owners with less than 1 KiB resident share one line, and --json lists all.

Owners: a Rust function belongs to the path of its demangled name (legacy `_ZN` and v0 `_R`
symbols); `<A as B>::f` belongs to A's path (B's when A is a primitive or a generic parameter).
--depth 1 (the default) groups by crate, 2 and 3 by the first two or three path segments, such as
`zeesm::backends::znp`. Generic code belongs to the crate that defines it, whichever crate it was
instantiated for: `core::ptr::drop_in_place<zeesm::...>` is core. C code belongs to its library,
taken from the object or archive it came from when the symbols name it (Windows PDB), otherwise
from well-known name prefixes (sqlite3, ZSTD_/HUF_/FSE_, aws_lc_, ring_core_, libc and MinGW
runtime names); C names that match none of them go to "(other C)".

Symbols:
- Windows: a build that keeps its symbols (`packaging/build_windows.py --symbols`). The COFF symbol
  table is used when the program has one; the zig linker of the release builder writes the symbols
  to a PDB instead, which is read from beside the program (`<program>.pdb`, or the file named in
  the program's CodeView record) or from --pdb, and must carry the program's GUID and age. A PDB
  names exported functions only: functions that link-time optimisation made local have no name,
  so their bytes go to the crate or library whose object file the linker took them from, shown as
  "(unnamed)" at depth 2 and 3 and counted in the "unnamed" column. Function starts without a name
  come from the exception table (.pdata).
- Linux: the ELF .symtab of /proc/PID/exe (STT_FUNC symbols), for example a release built with
  CARGO_PROFILE_RELEASE_STRIP=false.
A stripped program has no symbols, and the tool stops.

Resident code pages are file-backed and shared: the system can drop them and read them again, and
other processes running the same file share them. One page can hold code of several owners, and
library code (tokio, std, serde) serves every part of zeesm, so its owner is not the service that
ran it. See docs/building.md#code-pages.
"""
import argparse, bisect, collections, json, os, re, struct, sys, time
from pathlib import Path

PAGE = 4096
MAX_STREAMS = 1 << 16          # PDB streams
MAX_WS_ATTEMPTS = 8            # QueryWorkingSet buffer growth
MAX_NESTING = 128              # demangler recursion
TOP_SYMBOLS = 10               # per owner in --json
SMALL_BYTES = 1024             # owners with less resident code share one line of the table
NO_SYMBOL = '(no symbol)'
UNPARSED = '(unparsed Rust symbol)'
OTHER_C = '(other C)'


class SymbolError(Exception):
    """The program's symbols are missing, damaged or do not belong to it."""


class Unparsed(ValueError):
    """A Rust symbol the demangler cannot read."""


class Blob:
    """Bounded reads from a file."""

    def __init__(self, path, name=None):
        self.path = Path(name or path)  # the name messages use
        self.f = open(path, 'rb')
        self.size = os.fstat(self.f.fileno()).st_size

    def at(self, offset, length):
        if offset < 0 or length < 0 or offset + length > self.size:
            raise SymbolError(f'{self.path}: read of {length} bytes at {offset} is outside the file ({self.size} bytes)')
        self.f.seek(offset)
        data = self.f.read(length)
        if len(data) != length:
            raise SymbolError(f'{self.path}: short read at {offset}')
        return data

    def close(self):
        self.f.close()


def cstr_end(data, offset, what):
    """(text, offset after its NUL) of a NUL-terminated name."""
    end = data.find(b'\0', offset)
    if end < 0:
        raise SymbolError(f'unterminated name in {what}')
    return data[offset:end].decode('utf-8', 'backslashreplace'), end + 1


def cstr(data, offset, what):
    return cstr_end(data, offset, what)[0]


# ---------------------------------------------------------------- Rust demangling

LEGACY_ESCAPES = {'SP': '@', 'BP': '*', 'RF': '&', 'LT': '<', 'GT': '>', 'LP': '(', 'RP': ')', 'C': ','}
HASH_SEGMENT = re.compile(r'h[0-9a-f]{16}')


def is_rust(name):
    """Legacy Rust names end their path with the hash segment, which C++ names under the same _ZN prefix lack."""
    if re.match(r'_{1,2}ZN\d', name):
        return re.search(r'17h[0-9a-f]{16}E', name) is not None
    return re.match(r'_{1,2}R[CMXYNIB0-9]', name) is not None


def legacy_segment(raw):
    out, i = [], 1 if raw.startswith('_$') else 0
    while i < len(raw):
        if raw[i] == '$':
            end = raw.find('$', i + 1)
            if end < 0:
                raise Unparsed(f'unterminated escape in {raw!r}')
            code = raw[i + 1:end]
            if code in LEGACY_ESCAPES:
                out.append(LEGACY_ESCAPES[code])
            elif re.fullmatch(r'u[0-9a-f]{1,6}', code):
                out.append(chr(int(code[1:], 16)))
            else:
                raise Unparsed(f'unknown escape ${code}$')
            i = end + 1
        elif raw.startswith('..', i):
            out.append('::')
            i += 2
        else:
            out.append(raw[i])
            i += 1
    return ''.join(out)


def demangle_legacy(name):
    """`_ZN` length-prefixed segments `E` [suffix] -> path text without the hash."""
    i = name.index('ZN') + 2
    segments = []
    while True:
        if i >= len(name):
            raise Unparsed('missing E')
        if name[i] == 'E':
            break
        digits = re.match(r'\d+', name[i:i + 8])
        if not digits:
            raise Unparsed(f'no segment length at {i}')
        length, i = int(digits.group()), i + len(digits.group())
        if length == 0 or i + length > len(name):
            raise Unparsed('segment length out of range')
        segments.append(name[i:i + length])
        i += length
    if segments and HASH_SEGMENT.fullmatch(segments[-1]):
        segments.pop()
    if not segments:
        raise Unparsed('no path')
    return '::'.join(legacy_segment(s) for s in segments)


def matching_close(text, start):
    """Index of the '>' closing the '<' at start ('->' does not close)."""
    depth = 0
    for i in range(start, len(text)):
        c = text[i]
        if c in '<([{':
            depth += 1
        elif c in ')]}' or (c == '>' and text[i - 1:i] != '-'):
            depth -= 1
            if depth == 0:
                if c != '>':
                    raise Unparsed(f'unbalanced brackets in {text!r}')
                return i
    raise Unparsed(f'unbalanced brackets in {text!r}')


def split_top(text, sep):
    parts, depth, start, i = [], 0, 0, 0
    while i < len(text):
        c = text[i]
        if c in '<([{':
            depth += 1
        elif c in ')]}' or (c == '>' and text[i - 1:i] != '-'):
            depth -= 1
        elif depth == 0 and text.startswith(sep, i):
            parts.append(text[start:i])
            i += len(sep)
            start = i
            continue
        i += 1
    parts.append(text[start:])
    return parts


def without_generics(segment):
    if segment.startswith('<'):
        return segment
    cut = segment.find('<')
    return segment if cut < 0 else segment[:cut]


def type_path(text, level):
    """Path segments of a type written in a demangled name, or None for primitives and generic parameters."""
    t = text.strip()
    for _ in range(MAX_NESTING):
        stripped = re.sub(r"^(?:&(?:'\w+ )?(?:mut )?|\*(?:const|mut) |dyn |impl |\[|\()", '', t)
        if stripped == t:
            break
        t = stripped
    if t.startswith('<'):
        return text_path(t, level + 1)
    head = re.match(r'[A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*', t)
    if not head or '::' not in head.group():
        return None
    return head.group().split('::')


def text_path(path, level=0):
    """Owner path segments of a demangled legacy path."""
    if level > MAX_NESTING:
        raise Unparsed('nesting too deep')
    if not path.startswith('<'):
        return resolve_segments([without_generics(s) for s in split_top(path, '::')], level)
    end = matching_close(path, 0)
    inner, rest = path[1:end], path[end + 1:]
    parts = split_top(inner, ' as ')
    owner = type_path(parts[0], level)
    if owner is None and len(parts) == 2:
        owner = type_path(parts[1], level)
    if owner is None:
        owner = ['<' + inner + '>']
    if rest and not rest.startswith('::'):
        raise Unparsed(f'unexpected text after impl path: {rest[:40]!r}')
    return resolve_segments(owner + [without_generics(s) for s in split_top(rest[2:], '::') if s], level)


def resolve_segments(segments, level):
    """Drop anonymous `_` blocks (serde derives); `<impl X for Y>` and `<impl Y>` continue at Y's path."""
    out = []
    for segment in segments:
        if segment == '_':
            continue
        if segment.startswith('<impl ') and segment.endswith('>'):
            owner = type_path(split_top(segment[6:-1], ' for ')[-1], level)
            if owner is not None:
                out = list(owner)
                continue
        out.append(segment)
    return out


BASE62 = '0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ'
V0_BASIC = set('abcdefhijlmnopstuvxyz')


class V0:
    """Enough of the v0 mangling grammar to find each symbol's owner path."""

    def __init__(self, name):
        inner = name[name.index('R') + 1:].split('.', 1)[0]
        if inner[:1].isdigit():
            raise Unparsed('v0 encoding version')
        self.s, self.depth = inner, 0

    def peek(self, i):
        return self.s[i] if i < len(self.s) else ''

    def nest(self):
        self.depth += 1
        if self.depth > MAX_NESTING:
            raise Unparsed('nesting too deep')

    def b62(self, i):
        if self.peek(i) == '_':
            return 0, i + 1
        value = 0
        while True:
            c = self.peek(i)
            if c == '_':
                return value + 1, i + 1
            if not c or c not in BASE62:
                raise Unparsed(f'bad base-62 number at {i}')
            value, i = value * 62 + BASE62.index(c), i + 1

    def backref(self, i):
        target, j = self.b62(i + 1)
        if target >= i:
            raise Unparsed('forward backref')
        return target, j

    def ident(self, i):
        if self.peek(i) == 's':
            _, i = self.b62(i + 1)
        return self.undisambiguated(i)

    def undisambiguated(self, i):
        punycode = self.peek(i) == 'u'
        i += punycode
        digits = re.match(r'0|[1-9]\d*', self.s[i:i + 8])
        if not digits:
            raise Unparsed(f'no identifier length at {i}')
        length, i = int(digits.group()), i + len(digits.group())
        if self.peek(i) == '_':
            i += 1
        if i + length > len(self.s):
            raise Unparsed('identifier out of range')
        text = self.s[i:i + length]
        return ('punycode:' + text if punycode else text), i + length

    def path(self, i):
        self.nest()
        try:
            tag = self.peek(i)
            if tag == 'C':
                name, i = self.ident(i + 1)
                return [name], i
            if tag == 'N':
                namespace = self.peek(i + 1)
                if not namespace.isalpha():
                    raise Unparsed('bad namespace')
                segments, i = self.path(i + 2)
                name, i = self.ident(i)
                if namespace.isupper():
                    name = '{closure}' if namespace == 'C' else '{shim}' if namespace == 'S' else '{' + namespace + '}'
                return segments + [name], i
            if tag in 'MX':
                if self.peek(i + 1) == 's':
                    _, i = self.b62(i + 2)
                else:
                    i += 1
                impl_segments, i = self.path(i)
                self_segments, i = self.type(i)
                trait_segments = None
                if tag == 'X':
                    trait_segments, i = self.path(i)
                return self_segments or trait_segments or impl_segments, i
            if tag == 'Y':
                self_segments, i = self.type(i + 1)
                trait_segments, i = self.path(i)
                return self_segments or trait_segments, i
            if tag == 'I':
                segments, i = self.path(i + 1)
                return segments, self.generic_args(i)
            if tag == 'B':
                target, j = self.backref(i)
                return self.path(target)[0], j
            raise Unparsed(f'bad path tag {tag!r} at {i}')
        finally:
            self.depth -= 1

    def generic_args(self, i):
        while self.peek(i) != 'E':
            if not self.peek(i):
                raise Unparsed('unterminated generic arguments')
            if self.peek(i) == 'L':
                _, i = self.b62(i + 1)
            elif self.peek(i) == 'K':
                i = self.const(i + 1)
            else:
                _, i = self.type(i)
        return i + 1

    def type(self, i):
        self.nest()
        try:
            tag = self.peek(i)
            if tag in V0_BASIC:
                return None, i + 1
            if tag in 'CMXYNI':
                return self.path(i)
            if tag == 'B':
                target, j = self.backref(i)
                return self.type(target)[0], j
            if tag == 'A':
                segments, i = self.type(i + 1)
                return segments, self.const(i)
            if tag in 'SPO':
                return self.type(i + 1)
            if tag in 'RQ':
                i += 1
                if self.peek(i) == 'L':
                    _, i = self.b62(i + 1)
                return self.type(i)
            if tag == 'T':
                i, first = i + 1, None
                while self.peek(i) != 'E':
                    if not self.peek(i):
                        raise Unparsed('unterminated tuple')
                    segments, i = self.type(i)
                    first = first or segments
                return first, i + 1
            if tag == 'F':
                return None, self.fn_sig(i + 1)
            if tag == 'D':
                i += 1
                if self.peek(i) == 'G':
                    _, i = self.b62(i + 1)
                first = None
                while self.peek(i) != 'E':
                    if not self.peek(i):
                        raise Unparsed('unterminated dyn bounds')
                    segments, i = self.path(i)
                    first = first or segments
                    while self.peek(i) == 'p':
                        _, i = self.undisambiguated(i + 1)
                        _, i = self.type(i)
                i += 1
                if self.peek(i) != 'L':
                    raise Unparsed('dyn without lifetime')
                _, i = self.b62(i + 1)
                return first, i
            raise Unparsed(f'bad type tag {tag!r} at {i}')
        finally:
            self.depth -= 1

    def fn_sig(self, i):
        if self.peek(i) == 'G':
            _, i = self.b62(i + 1)
        if self.peek(i) == 'U':
            i += 1
        if self.peek(i) == 'K':
            i = i + 2 if self.peek(i + 1) == 'C' else self.undisambiguated(i + 1)[1]
        while self.peek(i) != 'E':
            if not self.peek(i):
                raise Unparsed('unterminated fn signature')
            _, i = self.type(i)
        return self.type(i + 1)[1]

    def const(self, i):
        self.nest()
        try:
            tag = self.peek(i)
            if tag == 'B':
                return self.backref(i)[1]
            if tag == 'p':
                return i + 1
            if tag in 'hmtyojaslxnibce':
                i += 1
                if tag in 'aslxni' and self.peek(i) == 'n':
                    i += 1
                return self.hex(i)
            if tag in 'RQ':
                if tag == 'R' and self.peek(i + 1) == 'e':
                    return self.hex(i + 2)
                return self.const(i + 1)
            if tag in 'AT':
                i += 1
                while self.peek(i) != 'E':
                    if not self.peek(i):
                        raise Unparsed('unterminated const')
                    i = self.const(i)
                return i + 1
            if tag == 'V':
                _, i = self.path(i + 1)
                kind = self.peek(i)
                if kind == 'U':
                    return i + 1
                if kind not in 'TS' or not kind:
                    raise Unparsed('bad const variant')
                i += 1
                while self.peek(i) != 'E':
                    if not self.peek(i):
                        raise Unparsed('unterminated const fields')
                    if kind == 'S':
                        _, i = self.ident(i)
                    i = self.const(i)
                return i + 1
            raise Unparsed(f'bad const tag {tag!r} at {i}')
        finally:
            self.depth -= 1

    def hex(self, i):
        while self.peek(i) and self.peek(i) in '0123456789abcdef':
            i += 1
        if self.peek(i) != '_':
            raise Unparsed('unterminated const value')
        return i + 1


def rust_path(name):
    """(owner path segments, readable name) of a Rust symbol."""
    if re.match(r'_{1,2}ZN', name):
        text = demangle_legacy(name)
        return text_path(text), text
    segments = [s for s in V0(name).path(0)[0] if s != '_']
    return segments, '::'.join(segments)


# ---------------------------------------------------------------- C owners

C_PREFIXES = [
    (re.compile(r'sqlite'), 'sqlite'),
    (re.compile(r'(ZSTD|ZDICT_|HUF_|FSE_|HIST_|COVER_|POOL_)'), 'zstd'),
    (re.compile(r'aws_lc_'), 'aws-lc'),
    (re.compile(r'ring_core_'), 'ring (native)'),
    (re.compile(r'(rust_|__rust_|__rdl_|__rg_|main$)'), '(Rust runtime, unmangled)'),
    (re.compile(r'(__mingw|_mingw|mingw_|__libc_|__stdio_|__syscall|__pthread|pthread_|_start$|_init$|_fini$|'
                r'__chkstk|___chkstk|_pei386_|__tmainCRTStartup|mainCRTStartup|WinMainCRTStartup|__dyn_tls_|'
                r'_Unwind_|__unw_|unw_|_ZN9libunwind|'
                r'(__do_global_dtors_aux|register_tm_clones|deregister_tm_clones|frame_dummy|'
                r'mem(cpy|move|set|cmp|chr)|str(len|cmp|ncmp|chr|rchr|cpy|ncpy|dup)|malloc|free|calloc|realloc|'
                r'aligned_alloc|posix_memalign|abort|exit|atexit|realpath|fcntl|sysconf|getenv)$)'), '(C runtime)'),
]
# BoringSSL-family names that ring and aws-lc both carry without their library prefix.
BORINGSSL_FAMILY = re.compile(r'(OPENSSL_|BORINGSSL_|CRYPTO_|bn_|ec_|fiat_|x25519_|ecp_nistz256_|aes_|gcm_|chacha20_|'
                              r'poly1305_|sha256_|sha512_|LIMBS_|limbs_)')


def c_owner(name, boringssl_library):
    for pattern, owner in C_PREFIXES:
        if pattern.match(name):
            return owner
    if boringssl_library and BORINGSSL_FAMILY.match(name):
        return boringssl_library
    return OTHER_C


def boringssl_library(names):
    """The one BoringSSL-derived library whose prefixed names the program carries, if exactly one."""
    found = {owner for name in names for prefix, owner in (('aws_lc_', 'aws-lc'), ('ring_core_', 'ring (native)'))
             if name.startswith(prefix)}
    return found.pop() if len(found) == 1 else None


C_RUNTIME_FILE = re.compile(r'(crt\w*\.(obj|o)|(lib)?(mingw\w*|msvcrt\w*|ucrt\w*|moldname|gcc\w*|c|m|pthread|'
                            r'winpthread|unwind)\.(lib|a))$', re.I)
NATIVE_CRATES = {'libsqlite3_sys': 'sqlite', 'zstd_sys': 'zstd', 'aws_lc_sys': 'aws-lc'}


def object_owner(module, objfile):
    """(owner, is_rust) of an object file the PDB lists as a module."""
    base = re.split(r'[\\/]', module)[-1]
    archive = re.split(r'[\\/]', objfile)[-1]
    rust = re.search(r'\.([A-Za-z0-9_]+)\.[0-9a-f]+-cgu\.\d+\.rcgu\.o', base)
    if rust:
        return rust.group(1), True
    if re.fullmatch(r'[^.]+-[0-9a-f]+\.[a-z0-9]+\.rcgu\.o', base):
        return '(Rust allocator shim)', False
    if module == '* Linker *':
        return '(linker)', False
    if module.startswith('Import:') or re.fullmatch(r'(lib)?windows\.[0-9.]+\.(a|lib)', archive):
        return '(import thunks)', False
    crate = re.fullmatch(r'lib(.+)-[0-9a-f]+\.rlib', archive)
    if crate:
        return NATIVE_CRATES.get(crate.group(1), crate.group(1) + ' (native)'), False
    if re.fullmatch(r'(lib)?compiler_rt\.(lib|a)', archive):
        return '(compiler-rt)', False
    if C_RUNTIME_FILE.fullmatch(archive) or C_RUNTIME_FILE.fullmatch(base):
        return '(C runtime)', False
    return f'(other native: {base})', False


# ---------------------------------------------------------------- PE and PDB

class Pe:
    IMAGE_SCN_MEM_EXECUTE = 0x20000000

    def __init__(self, path):
        self.blob = Blob(path)
        head = self.blob.at(0, min(self.blob.size, 4096))
        if head[:2] != b'MZ':
            raise SymbolError(f'{path} is not a PE file')
        pe = struct.unpack_from('<I', head, 0x3c)[0]
        if self.blob.at(pe, 4) != b'PE\0\0':
            raise SymbolError(f'{path} has no PE signature')
        _, nsections, _, self.symtab, self.nsymbols, opt_size, _ = struct.unpack('<HHIIIHH', self.blob.at(pe + 4, 20))
        opt = self.blob.at(pe + 24, opt_size)
        if struct.unpack_from('<H', opt, 0)[0] != 0x20b:
            raise SymbolError(f'{path} is not a 64-bit PE')
        self.size_of_image = struct.unpack_from('<I', opt, 56)[0]
        ndirs = struct.unpack_from('<I', opt, 108)[0]
        self.dirs = [struct.unpack_from('<II', opt, 112 + 8 * k) for k in range(min(ndirs, 16))]
        self.section_table = self.blob.at(pe + 24 + opt_size, 40 * nsections)
        # The file header and section table; the loader rewrites ImageBase in the optional header in memory.
        self.header_spans = [(pe + 4, pe + 24), (pe + 24 + opt_size, pe + 24 + opt_size + 40 * nsections)]
        self._strings = None
        self.sections = []
        for k in range(nsections):
            raw = self.section_table[40 * k:40 * k + 40]
            vsize, va, rsize, rptr = struct.unpack_from('<IIII', raw, 8)
            flags = struct.unpack_from('<I', raw, 36)[0]
            self.sections.append({'index': k + 1, 'name': self.section_name(raw[:8]), 'va': va, 'vsize': vsize,
                                  'rsize': rsize, 'rptr': rptr, 'code': bool(flags & self.IMAGE_SCN_MEM_EXECUTE)})
        self.code = [s for s in self.sections if s['code']]
        if not self.code:
            raise SymbolError(f'{path} has no executable section')

    def section_name(self, raw):
        name = raw.rstrip(b'\0').decode('ascii', 'backslashreplace')
        if not name.startswith('/'):
            return name
        if not name[1:].isdigit() or not self.symtab:
            raise SymbolError(f'section name {name!r} refers to no string table')
        return self.string(int(name[1:]))

    def string(self, offset):
        if self._strings is None:
            base = self.symtab + 18 * self.nsymbols
            self._strings = self.blob.at(base, struct.unpack('<I', self.blob.at(base, 4))[0])
        if not 4 <= offset < len(self._strings):
            raise SymbolError(f'string table offset {offset} outside its {len(self._strings)} bytes')
        return cstr(self._strings, offset, 'COFF string table')

    def rva_data(self, rva, length):
        for s in self.sections:
            if s['va'] <= rva and rva + length <= s['va'] + s['rsize']:
                return self.blob.at(s['rptr'] + rva - s['va'], length)
        raise SymbolError(f'RVA {rva:#x}+{length} is not in the file')

    def coff_starts(self):
        """{rva: [names]} of the COFF symbol table's symbols in code sections."""
        code = {s['index']: s for s in self.code}
        starts = collections.defaultdict(list)
        table = self.blob.at(self.symtab, 18 * self.nsymbols)
        i = 0
        while i < self.nsymbols:
            raw = table[18 * i:18 * i + 18]
            value, section, kind, storage, naux = struct.unpack_from('<IhHBB', raw, 8)
            i += 1 + naux
            section_definition = storage == 3 and naux > 0 and kind == 0
            if section not in code or storage not in (2, 3, 105) or section_definition:
                continue
            name = self.string(struct.unpack_from('<I', raw, 4)[0]) if raw[:4] == b'\0\0\0\0' else \
                raw[:8].rstrip(b'\0').decode('utf-8', 'backslashreplace')
            if name.startswith('.'):
                continue
            starts[code[section]['va'] + value].append(name)
        return starts

    def function_starts(self):
        """Function start RVAs from the exception table (.pdata)."""
        if len(self.dirs) <= 3 or not self.dirs[3][1]:
            return []
        rva, size = self.dirs[3]
        data = self.rva_data(rva, size - size % 12)
        return [struct.unpack_from('<I', data, 12 * k)[0] for k in range(len(data) // 12)]

    def codeview(self):
        """(guid, age, pdb name) from the debug directory, or None."""
        if len(self.dirs) <= 6 or not self.dirs[6][1]:
            return None
        rva, size = self.dirs[6]
        table = self.rva_data(rva, size - size % 28)
        for k in range(len(table) // 28):
            kind, length, _, pointer = struct.unpack_from('<IIII', table, 28 * k + 12)
            if kind == 2:
                record = self.blob.at(pointer, length)
                if record[:4] != b'RSDS':
                    raise SymbolError('CodeView record is not RSDS')
                return record[4:20], struct.unpack_from('<I', record, 20)[0], cstr(record, 24, 'CodeView record')
        return None


class Pdb:
    MAGIC = b'Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0'

    def __init__(self, path):
        self.blob = Blob(path)
        head = self.blob.at(0, 56)
        if head[:32] != self.MAGIC:
            raise SymbolError(f'{path} is not an MSF 7.0 PDB')
        self.block, _, nblocks, dir_bytes, _, map_block = struct.unpack_from('<6I', head, 32)
        if self.block not in (512, 1024, 2048, 4096) or nblocks * self.block > self.blob.size:
            raise SymbolError(f'{path}: inconsistent MSF block layout')
        if self.blocks(dir_bytes) > self.block // 4:
            raise SymbolError(f'{path}: stream directory of {dir_bytes} bytes does not fit one block map')
        dir_blocks = struct.unpack_from(f'<{self.blocks(dir_bytes)}I', self.blob.at(map_block * self.block, self.block))
        directory = self.read_blocks(dir_blocks, dir_bytes)
        count = struct.unpack_from('<I', directory, 0)[0]
        if count > MAX_STREAMS:
            raise SymbolError(f'{path}: {count} streams')
        sizes = struct.unpack_from(f'<{count}I', directory, 4)
        pos, self.streams = 4 + 4 * count, []
        for size in sizes:
            if size == 0xFFFFFFFF:
                self.streams.append((0, ()))
                continue
            n = self.blocks(size)
            self.streams.append((size, struct.unpack_from(f'<{n}I', directory, pos)))
            pos += 4 * n

    def blocks(self, size):
        return (size + self.block - 1) // self.block

    def read_blocks(self, blocks, size):
        return b''.join(self.blob.at(b * self.block, self.block) for b in blocks)[:size]

    def stream(self, index):
        if index >= len(self.streams):
            raise SymbolError(f'PDB stream {index} does not exist')
        size, blocks = self.streams[index]
        return self.read_blocks(blocks, size)

    def guid_age(self):
        info = self.stream(1)
        return info[12:28], struct.unpack_from('<I', info, 8)[0]

    def read(self, pe):
        """({rva: [names]}, [(start rva, end rva, owner, is_rust)]) for the code sections."""
        dbi = self.stream(3)
        symrec, = struct.unpack_from('<H', dbi, 20)
        mod_size, contrib_size = struct.unpack_from('<ii', dbi, 24)
        sections = {s['index']: s for s in pe.sections}
        code = {s['index'] for s in pe.code}
        modules, off, end = [], 64, 64 + mod_size
        while off < end:
            stream, sym_bytes = struct.unpack_from('<HI', dbi, off + 34)
            name, after = cstr_end(dbi, off + 64, 'module name')
            objfile, after = cstr_end(dbi, after, 'object name')
            modules.append((name, objfile, stream, sym_bytes))
            off = (after + 3) & ~3
        owners = [object_owner(m[0], m[1]) for m in modules]
        contrib = dbi[end:end + contrib_size]
        version = struct.unpack_from('<I', contrib, 0)[0]
        entry = {0xF12EBA2D: 28, 0xF13151E4: 32}.get(version)
        if entry is None:
            raise SymbolError(f'unknown section contribution version {version:#x}')
        chunks = []
        for o in range(4, len(contrib) - entry + 1, entry):
            section, _, offset, size, _, module = struct.unpack_from('<HHiiIH', contrib, o)
            if section in code and size > 0:
                if module >= len(owners):
                    raise SymbolError(f'section contribution names module {module} of {len(owners)}')
                start = sections[section]['va'] + offset
                chunks.append((start, start + size) + owners[module])
        starts = collections.defaultdict(list)
        records = self.stream(symrec)
        for kind, data in self.records(records, 0, len(records)):
            if kind == 0x110E:  # S_PUB32: flags, offset, segment, name
                offset, segment = struct.unpack_from('<IH', data, 4)
                if segment in code:
                    starts[sections[segment]['va'] + offset].append(cstr(data, 10, 'public symbol'))
        for _, _, stream, sym_bytes in modules:
            if stream == 0xFFFF or sym_bytes <= 4:
                continue
            data = self.stream(stream)
            for kind, rec in self.records(data, 4, min(sym_bytes, len(data))):
                if kind in (0x110F, 0x1110, 0x1146, 0x1147):  # S_LPROC32, S_GPROC32 and their _ID forms
                    offset, segment = struct.unpack_from('<IH', rec, 28)
                    if segment in code:
                        starts[sections[segment]['va'] + offset].append(cstr(rec, 35, 'procedure symbol'))
        return starts, sorted(chunks)

    @staticmethod
    def records(data, start, end):
        o = start
        while o + 4 <= end:
            length, kind = struct.unpack_from('<HH', data, o)
            if length < 2 or o + 2 + length > end:
                raise SymbolError(f'symbol record at {o} runs past its stream')
            yield kind, data[o + 4:o + 2 + length]
            o += 2 + length


def find_pdb(exe, pe, explicit):
    view = pe.codeview()
    if view is None:
        raise SymbolError(f'{exe} has no CodeView record and no COFF symbols: build it with symbols '
                          '(packaging/build_windows.py --symbols)')
    guid, age, recorded = view
    candidates = [explicit] if explicit else [exe.with_suffix('.pdb'), exe.parent / Path(recorded.replace('\\', '/')).name]
    for path in candidates:
        if path.is_file():
            pdb = Pdb(path)
            if pdb.guid_age() != (guid, age):
                raise SymbolError(f'{path} belongs to another build (GUID/age differ from {exe.name})')
            return pdb, path
    raise SymbolError(f'{exe} has no COFF symbols and no PDB at {", ".join(str(c) for c in candidates)}: '
                      'build it with packaging/build_windows.py --symbols and keep the .pdb beside the program')


def windows_process(pid):
    """(exe path, image size, header bytes, [(rva page, shared)])."""
    import ctypes, ctypes.wintypes as wt
    if ctypes.sizeof(ctypes.c_void_p) != 8:
        raise SystemExit('run this with 64-bit Python')

    class ModuleInfo(ctypes.Structure):
        _fields_ = [('base', ctypes.c_void_p), ('size', wt.DWORD), ('entry', ctypes.c_void_p)]

    k32, psapi = ctypes.WinDLL('kernel32', use_last_error=True), ctypes.WinDLL('psapi', use_last_error=True)
    k32.OpenProcess.argtypes, k32.OpenProcess.restype = [wt.DWORD, wt.BOOL, wt.DWORD], wt.HANDLE
    k32.CloseHandle.argtypes = [wt.HANDLE]
    k32.ReadProcessMemory.argtypes = [wt.HANDLE, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t,
                                      ctypes.POINTER(ctypes.c_size_t)]
    psapi.EnumProcessModules.argtypes = [wt.HANDLE, ctypes.POINTER(wt.HMODULE), wt.DWORD, ctypes.POINTER(wt.DWORD)]
    psapi.GetModuleFileNameExW.argtypes = [wt.HANDLE, wt.HMODULE, wt.LPWSTR, wt.DWORD]
    psapi.GetModuleInformation.argtypes = [wt.HANDLE, wt.HMODULE, ctypes.POINTER(ModuleInfo), wt.DWORD]
    psapi.QueryWorkingSet.argtypes = [wt.HANDLE, ctypes.c_void_p, wt.DWORD]

    def fail(call):
        raise OSError(ctypes.get_last_error(), f'{call} failed for pid {pid}')

    handle = k32.OpenProcess(0x0400 | 0x0010, False, pid)  # PROCESS_QUERY_INFORMATION | PROCESS_VM_READ
    if not handle:
        fail('OpenProcess')
    try:
        module, needed = wt.HMODULE(), wt.DWORD()
        if not psapi.EnumProcessModules(handle, ctypes.byref(module), ctypes.sizeof(module), ctypes.byref(needed)):
            fail('EnumProcessModules')
        name = ctypes.create_unicode_buffer(32768)
        if not psapi.GetModuleFileNameExW(handle, module, name, len(name)):
            fail('GetModuleFileNameExW')
        info = ModuleInfo()
        if not psapi.GetModuleInformation(handle, module, ctypes.byref(info), ctypes.sizeof(info)):
            fail('GetModuleInformation')
        header, read = ctypes.create_string_buffer(PAGE), ctypes.c_size_t()
        if not k32.ReadProcessMemory(handle, info.base, header, PAGE, ctypes.byref(read)) or read.value != PAGE:
            fail('ReadProcessMemory')
        size = 1 << 20
        for _ in range(MAX_WS_ATTEMPTS):
            buffer = ctypes.create_string_buffer(size)
            if psapi.QueryWorkingSet(handle, buffer, size):
                count = struct.unpack_from('<Q', buffer, 0)[0]
                if 8 + 8 * count > size:
                    raise RuntimeError('QueryWorkingSet reported more entries than its buffer holds')
                entries = struct.unpack_from(f'<{count}Q', buffer, 8)
                break
            if ctypes.get_last_error() != 24:  # ERROR_BAD_LENGTH
                fail('QueryWorkingSet')
            size = max(2 * size, 8 + 8 * (struct.unpack_from('<Q', buffer, 0)[0] + 65536))
        else:
            raise RuntimeError(f'the working set kept outgrowing the buffer after {MAX_WS_ATTEMPTS} attempts')
    finally:
        k32.CloseHandle(handle)
    base = info.base
    pages = [((e & ~0xFFF) - base, bool(e >> 8 & 1)) for e in entries if base <= (e & ~0xFFF) < base + info.size]
    return Path(name.value), info.size, header.raw, pages


def windows(pid, pdb_path):
    exe, image_size, header, pages = windows_process(pid)
    pe = Pe(exe)
    try:
        if image_size != pe.size_of_image or any(header[lo:hi] != pe.blob.at(lo, hi - lo) for lo, hi in pe.header_spans):
            raise SymbolError(f'{exe} on disk differs from the image running as pid {pid}')
        names = pe.coff_starts() if pe.nsymbols else None
        chunks, source, symbols_file = [], 'COFF symbol table', exe
        if not names:
            pdb, symbols_file = find_pdb(exe, pe, pdb_path)
            try:
                names, chunks = pdb.read(pe)
            finally:
                pdb.blob.close()
            source = 'PDB'
        if not names:
            raise SymbolError(f'{symbols_file} names no function: build the program with symbols')
        starts = set(names) | set(pe.function_starts())
        code = [(s['name'], s['va'], s['va'] + s['vsize']) for s in pe.code]
    finally:
        pe.blob.close()
    intervals = extents(names, starts, chunks, code)
    resident = {rva: shared for rva, shared in pages}
    return {'platform': 'windows', 'binary': exe, 'binary_bytes': exe.stat().st_size, 'symbols_source': source,
            'symbols_file': symbols_file, 'code': code, 'resident': resident, 'intervals': intervals, 'chunks': chunks}


def extents(names, starts, chunks, code):
    """[(start, end, name)]: each named start runs to the next start, object boundary or section end."""
    bounds = sorted(set(starts) | {c[0] for c in chunks} | {c[1] for c in chunks} | {e for _, _, e in code})
    intervals = []
    for start, labels in names.items():
        k = bisect.bisect_right(bounds, start)
        if k == len(bounds):
            raise SymbolError(f'symbol {labels[0]} at {start:#x} lies past the code sections')
        intervals.extend((start, bounds[k], label) for label in labels)
    return intervals


# ---------------------------------------------------------------- ELF and Linux

def elf_symbols(blob):
    """(program headers, code sections [(name, start, end)], [(start, end, name)]) of an ELF64 file."""
    head = blob.at(0, 64)
    if head[:4] != b'\x7fELF':
        raise SymbolError(f'{blob.path} is not an ELF file')
    if head[4] != 2 or head[5] != 1:
        raise SymbolError(f'{blob.path} is not a 64-bit little-endian ELF file')
    phoff, shoff = struct.unpack_from('<QQ', head, 32)
    phentsize, phnum, shentsize, shnum, shstrndx = struct.unpack_from('<HHHHH', head, 54)
    if shoff == 0:
        raise SymbolError(f'{blob.path} has no section headers')
    first = struct.unpack('<IIQQQQIIQQ', blob.at(shoff, 64))
    shnum = shnum or first[5]
    shstrndx = first[6] if shstrndx == 0xFFFF else shstrndx
    phnum = first[7] if phnum == 0xFFFF else phnum
    segments = [struct.unpack('<IIQQQQQQ', blob.at(phoff + k * phentsize, 56)) for k in range(phnum)]
    sections = [struct.unpack('<IIQQQQIIQQ', blob.at(shoff + k * shentsize, 64)) for k in range(shnum)]
    shstr = blob.at(sections[shstrndx][4], sections[shstrndx][5])
    named = [(cstr(shstr, s[0], 'section names'),) + s for s in sections]
    code_index = {k for k, s in enumerate(sections) if s[2] & 0x4 and s[1] != 8}  # SHF_EXECINSTR, not NOBITS
    code = [(named[k][0], sections[k][3], sections[k][3] + sections[k][5]) for k in sorted(code_index)]
    symtab = [k for k, s in enumerate(sections) if s[1] == 2]  # SHT_SYMTAB
    if not symtab:
        raise SymbolError(f'{blob.path} has no symbol table (stripped): build it with CARGO_PROFILE_RELEASE_STRIP=false')
    table = sections[symtab[0]]
    strings = blob.at(sections[table[6]][4], sections[table[6]][5])
    shndx_tables = [s for s in sections if s[1] == 18 and s[6] == symtab[0]]  # SHT_SYMTAB_SHNDX
    shndx = blob.at(shndx_tables[0][4], shndx_tables[0][5]) if shndx_tables else None
    data = blob.at(table[4], table[5])
    entry = table[9] or 24
    funcs = []
    for k in range(len(data) // entry):
        name_off, info, _, index, value, size = struct.unpack_from('<IBBHQQ', data, k * entry)
        if info & 0xF != 2:  # STT_FUNC
            continue
        if index == 0xFFFF:
            if shndx is None:
                raise SymbolError('symbol uses an extended section index without SHT_SYMTAB_SHNDX')
            index = struct.unpack_from('<I', shndx, 4 * k)[0]
        if index in code_index:
            funcs.append((value, size, cstr(strings, name_off, 'symbol names')))
    if not funcs:
        raise SymbolError(f'{blob.path} has no function symbols in its code sections')
    starts = sorted({v for v, _, _ in funcs} | {e for _, _, e in code})
    intervals = []
    for value, size, name in funcs:
        if size == 0:
            k = bisect.bisect_right(starts, value)
            size = (starts[k] if k < len(starts) else value) - value
        if size:
            intervals.append((value, value + size, name))
    return segments, code, intervals


def linux(pid):
    exe_link = f'/proc/{pid}/exe'
    exe = os.readlink(exe_link)
    maps = []
    with open(f'/proc/{pid}/maps') as f:
        for line in f:
            fields = line.split(None, 5)
            if len(fields) == 6 and fields[5].rstrip('\n') == exe and 'x' in fields[1]:
                start, end = (int(x, 16) for x in fields[0].split('-'))
                maps.append((start, end, int(fields[2], 16)))
    if not maps:
        raise SymbolError(f'pid {pid} has no executable mapping of {exe}')
    page = os.sysconf('SC_PAGE_SIZE')
    blob = Blob(exe_link, exe)
    try:
        segments, code, intervals = elf_symbols(blob)
    finally:
        blob.close()
    resident, mapped, rss = {}, [], smaps_rss(pid, maps)
    with open(f'/proc/{pid}/pagemap', 'rb') as f:
        for start, end, offset in maps:
            # the executable PT_LOAD segment (PF_X) whose file range holds the mapping's offset
            load = [s for s in segments if s[0] == 1 and s[1] & 1 and s[2] - s[2] % page <= offset < s[2] + s[5]]
            if len(load) != 1:
                raise SymbolError(f'mapping at file offset {offset:#x} matches {len(load)} PT_LOAD segments')
            link = load[0][3] - load[0][2] + offset  # p_vaddr - p_offset + mapping offset
            count = (end - start) // page
            f.seek(start // page * 8)
            data = f.read(8 * count)
            if len(data) != 8 * count:
                raise OSError(f'short read from /proc/{pid}/pagemap')
            for k, value in enumerate(struct.unpack(f'<{count}Q', data)):
                if value >> 63:
                    resident[link + k * page] = None
            mapped.append(('mapping', link, link + (end - start)))
    return {'platform': 'linux', 'binary': Path(exe), 'binary_bytes': os.stat(exe_link).st_size, 'symbols_source': 'ELF .symtab',
            'symbols_file': Path(exe), 'code': code, 'mapped': mapped, 'resident': resident, 'intervals': intervals,
            'chunks': [], 'page_size': page, 'smaps_rss_bytes': rss}


def smaps_rss(pid, maps):
    starts, total, current = {s for s, _, _ in maps}, 0, None
    with open(f'/proc/{pid}/smaps') as f:
        for line in f:
            head = line.split(None, 1)[0]
            if '-' in head and not head.endswith(':'):
                current = int(head.split('-')[0], 16)
            elif head == 'Rss:' and current in starts:
                total += int(line.split()[1]) * 1024
    return total


# ---------------------------------------------------------------- attribution

class Owners:
    def __init__(self, depth, all_names):
        self.depth, self.cache = depth, {}
        self.boringssl = boringssl_library(all_names)
        self.unparsed = collections.Counter()

    def named(self, name, obj):
        """(owner, readable name) of a named symbol; obj is (owner, is_rust) of its object file or None."""
        key = (name, obj)
        if key not in self.cache:
            if is_rust(name):
                try:
                    segments, readable = rust_path(name)
                    owner = '::'.join(segments[:self.depth])
                except Unparsed:
                    owner, readable = UNPARSED, name
            elif obj is not None:
                owner, readable = (obj[0] + ('' if self.depth == 1 or not obj[1] else '::' + name)), name
            else:
                owner, readable = c_owner(name, self.boringssl), name
            self.cache[key] = owner, readable
        return self.cache[key]

    def unnamed(self, obj):
        if obj is None:
            return NO_SYMBOL
        return obj[0] if self.depth == 1 or not obj[1] else obj[0] + '::(unnamed)'


def attribute(found, depth):
    page = found.get('page_size', PAGE)
    intervals, chunks = found['intervals'], found['chunks']
    owners = Owners(depth, {n for _, _, n in intervals})
    events = collections.defaultdict(list)
    for start, end, name in intervals:
        events[start].append((1, name))
        events[end].append((-1, name))
    sections = sorted((lo, hi) for _, lo, hi in found['code'])
    points = sorted(set(events) | {c[0] for c in chunks} | {c[1] for c in chunks} | {b for span in sections for b in span})
    resident = found['resident']
    code_spans = found.get('mapped') or found['code']
    resident_pages = sorted(p for p in resident if any(lo - lo % page <= p < hi for _, lo, hi in code_spans))
    pages = set(resident_pages)
    stats = collections.defaultdict(lambda: {'resident': 0.0, 'unnamed': 0.0, 'code': 0.0})
    symbols = collections.defaultdict(float)
    covered = 0.0
    active, chunk_index = collections.Counter(), 0
    unparsed_names = set()

    def add(owner, label, length, lo, hi, unnamed):
        res = 0
        for p in range(lo - lo % page, hi, page):
            if p in pages:
                res += min(hi, p + page) - max(lo, p)
        share = res * length
        entry = stats[owner]
        entry['resident'] += share
        entry['code'] += (hi - lo) * length
        if unnamed:
            entry['unnamed'] += share
        if share:
            symbols[(owner, label)] += share
        return share

    for k, point in enumerate(points[:-1]):
        for delta, name in events.get(point, ()):
            active[name] += delta
            if active[name] == 0:
                del active[name]
        nxt = points[k + 1]
        while chunk_index < len(chunks) and chunks[chunk_index][1] <= point:
            chunk_index += 1
        obj = chunks[chunk_index][2:4] if chunk_index < len(chunks) and chunks[chunk_index][0] <= point else None
        if active:
            weight = 1.0 / len(active)
            for name in active:
                owner, readable = owners.named(name, obj)
                if owner == UNPARSED:
                    unparsed_names.add(name)
                covered += add(owner, readable, weight, point, nxt, False)
        elif obj is not None:
            covered += add(owners.unnamed(obj), '(unnamed functions)', 1.0, point, nxt, True)
        elif any(lo <= point < hi for lo, hi in sections):
            covered += add(NO_SYMBOL, NO_SYMBOL, 1.0, point, nxt, False)
    # what remains lies on resident pages outside the code sections (a section's last page, other bytes of a mapping)
    total = len(resident_pages) * page
    if total - covered > 0.5:
        stats[NO_SYMBOL]['resident'] += total - covered
    return resident_pages, stats, symbols, unparsed_names


def report(found, depth, pid):
    page = found.get('page_size', PAGE)
    resident_pages, stats, symbols, unparsed = attribute(found, depth)
    total = len(resident_pages) * page
    code_bytes = sum(e - s for _, s, e in found['code'])
    mib = 1 << 20
    print(f"{found['binary'].name} (pid {pid}, {found['platform']}), symbols from {found['symbols_source']}: "
          f"{found['symbols_file']}")
    for name, start, end in found['code']:
        print(f'  code section {name}: {(end - start) / mib:.2f} MiB ({end - start:,} bytes)')
    for _, start, end in found.get('mapped', ()):
        print(f'  executable mapping: {(end - start) / mib:.2f} MiB')
    shared = [found['resident'][p] for p in resident_pages]
    split = f', {shared.count(True)} shared, {shared.count(False)} private' if None not in shared else ''
    print(f'  resident code: {total / mib:.2f} MiB ({len(resident_pages):,} pages of {page} bytes{split})')
    if 'smaps_rss_bytes' in found:
        print(f"  smaps Rss of the executable mapping: {found['smaps_rss_bytes'] / mib:.2f} MiB")
    rows = sorted(stats.items(), key=lambda kv: (-kv[1]['resident'], kv[0]))
    any_unnamed = any(v['unnamed'] for _, v in rows)
    group = {1: 'crate'}.get(depth, f'first {depth} path segments')
    print(f'\nresident code by owner ({group}):')
    print(f"  {'resident MiB':>12} {'share':>6} " + (f"{'unnamed':>8} " if any_unnamed else '') + f"{'code MiB':>9}  owner")
    small = [v for _, v in rows if v['resident'] < SMALL_BYTES]
    for owner, v in rows:
        if v['resident'] < SMALL_BYTES:
            continue
        share = v['resident'] / total * 100 if total else 0.0
        unnamed = f"{v['unnamed'] / mib:8.3f} " if any_unnamed else ''
        print(f"  {v['resident'] / mib:12.3f} {share:5.1f}% {unnamed}{v['code'] / mib:9.3f}  {owner}")
    if small:
        print(f"  {sum(v['resident'] for v in small) / mib:12.3f} {'':>6} " + (f"{'':>8} " if any_unnamed else '')
              + f"{sum(v['code'] for v in small) / mib:9.3f}  {len(small)} more owners with less than 1 KiB resident each "
              '(--json lists them)')
    print(f"  {total / mib:12.3f} 100.0% " + (f"{sum(v['unnamed'] for v in stats.values()) / mib:8.3f} " if any_unnamed else '')
          + f'{code_bytes / mib:9.3f}  total')
    if any_unnamed:
        print('\nunnamed: resident code of functions without a symbol name, attributed to the crate or library of '
              'the object file the linker took them from.')
    if unparsed:
        v = stats[UNPARSED]
        print(f'{len(unparsed)} Rust symbols could not be demangled ({v["code"] / mib:.3f} MiB of code, '
              f'{v["resident"] / mib:.3f} MiB resident): listed as {UNPARSED}.')
    top = collections.defaultdict(list)
    for (owner, label), value in symbols.items():
        top[owner].append((value, label))
    owners_json = []
    for owner, v in rows:
        best = sorted(top[owner], key=lambda x: (-x[0], x[1]))[:TOP_SYMBOLS]
        owners_json.append({'owner': owner, 'resident_bytes': round(v['resident']),
                            'share': round(v['resident'] / total, 6) if total else 0.0,
                            'unnamed_resident_bytes': round(v['unnamed']), 'code_bytes': round(v['code']),
                            'top_symbols': [{'name': label, 'resident_bytes': round(value)} for value, label in best]})
    return {'tool': 'tools/code_pages.py', 'measured_at': time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime()),
            'pid': pid, 'platform': found['platform'], 'binary': str(found['binary']), 'binary_bytes': found['binary_bytes'],
            'symbols_source': found['symbols_source'], 'symbols_file': str(found['symbols_file']), 'depth': depth,
            'page_size': page, 'code_sections': [{'name': n, 'start': s, 'bytes': e - s} for n, s, e in found['code']],
            'code_bytes': code_bytes, 'resident_code_bytes': total, 'resident_code_pages': len(resident_pages),
            'shared_pages': shared.count(True) if None not in shared else None,
            'private_pages': shared.count(False) if None not in shared else None,
            'smaps_rss_bytes': found.get('smaps_rss_bytes'),
            'named_symbols': len({n for _, _, n in found['intervals']}),
            'unparsed_rust_symbols': {'count': len(unparsed), 'code_bytes': round(stats[UNPARSED]['code']) if unparsed else 0,
                                      'resident_bytes': round(stats[UNPARSED]['resident']) if unparsed else 0},
            'owners': owners_json}


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--pid', type=int, required=True, help='the running zeesm process')
    p.add_argument('--depth', type=int, default=1, help='path segments that name an owner (1 = crate)')
    p.add_argument('--json', type=Path, help='write the full result here')
    p.add_argument('--pdb', type=Path, help='Windows: the PDB of the program, when it is not beside the program')
    a = p.parse_args()
    if a.depth < 1:
        p.error('--depth must be 1 or more')
    try:
        if sys.platform == 'win32':
            found = windows(a.pid, a.pdb)
        elif sys.platform.startswith('linux'):
            if a.pdb:
                p.error('--pdb is for Windows programs')
            found = linux(a.pid)
        else:
            raise SystemExit(f'{sys.platform} is not supported: run this on Windows or Linux')
        result = report(found, a.depth, a.pid)
    except (SymbolError, OSError) as e:
        raise SystemExit(f'error: {e}') from e
    if a.json:
        a.json.write_text(json.dumps(result, indent=1) + '\n', encoding='utf-8')


if __name__ == '__main__':
    main()
