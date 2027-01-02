"""Pointer-free table output for the crates/zeesm-tables generators.

Strings become byte ranges in one text block (`Str::new(start, end)`) and slices become index
ranges in one flat array per element type (`List::new(start, end)`), so the generated statics
contain no references: a position-independent build relocates nothing in them and their pages
stay clean, shared and read only when used.
"""


def literal(text):
    """A Rust string literal for `text`."""
    out = []
    for ch in text:
        if ch == '\\':
            out.append('\\\\')
        elif ch == '"':
            out.append('\\"')
        elif ch == '\n':
            out.append('\\n')
        elif ch == '\r':
            out.append('\\r')
        elif ch == '\t':
            out.append('\\t')
        elif ord(ch) < 0x20 or ord(ch) == 0x7f:
            out.append('\\u{%x}' % ord(ch))
        else:
            out.append(ch)
    return '"' + ''.join(out) + '"'


class Text:
    """One text block; equal strings share one range."""

    def __init__(self):
        self.parts, self.size, self.ranges = [], 0, {}

    def __call__(self, value):
        if value not in self.ranges:
            start = self.size
            self.parts.append(value)
            self.size += len(value.encode('utf-8'))
            self.ranges[value] = (start, self.size)
        start, end = self.ranges[value]
        return f'Str::new({start}, {end})'

    def rust(self):
        return f"pub const TEXT: &str = {literal(''.join(self.parts))};"


class Pool:
    """One flat array of `ty` entries; an equal run of entries is stored once."""

    def __init__(self, name, ty):
        self.name, self.ty, self.items, self.runs = name, ty, [], {}

    def __call__(self, entries):
        entries = list(entries)
        if not entries:
            return 'List::new(0, 0)'
        key = tuple(entries)
        if key not in self.runs:
            start = len(self.items)
            self.items += entries
            self.runs[key] = (start, len(self.items))
        start, end = self.runs[key]
        return f'List::new({start}, {end})'

    def rust(self):
        lines = [f'static {self.name}: [{self.ty}; {len(self.items)}] = [']
        lines += [f'    {item},' for item in self.items]
        lines.append('];')
        lines.append(f"impl Pooled for {self.ty} {{ fn pool() -> &'static [Self] {{ &{self.name} }} }}")
        return lines
