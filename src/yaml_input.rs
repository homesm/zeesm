//! A bounded reader for the YAML that Zigbee2MQTT's configuration files use, read as
//! untrusted input: one document of block mappings and sequences, flow sequences and
//! mappings, plain, single- and double-quoted scalars, literal and folded block scalars and
//! comments. Anchors, aliases, tags, complex keys, directives, several documents, quoted
//! scalars that span lines and tab indentation are refused, never guessed at. Scalars stay
//! text; the caller interprets them. Errors name a line number only, never content, as the
//! files hold keys and passwords.
use anyhow::{Result, bail, ensure};

/// At most this many bytes are read.
pub const LIMIT: usize = 1024 * 1024;
const DEPTH: usize = 32;
const NODES: usize = 200_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    /// Scalar text and whether it was written plain (unquoted), which decides how it is
    /// interpreted: only plain scalars are numbers, booleans or null.
    Scalar(String, bool),
    Sequence(Vec<Node>),
    /// Entries in their written order; keys are unique.
    Mapping(Vec<(String, Node)>),
}
impl Node {
    /// The value under `key` of a mapping.
    pub fn get(&self, key: &str) -> Option<&Node> {
        match self {
            Self::Mapping(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Scalar(text, true) if matches!(text.as_str(), "" | "~" | "null" | "Null" | "NULL"))
    }
    /// The text of a scalar that is not null.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Scalar(text, _) if !self.is_null() => Some(text),
            _ => None,
        }
    }
    /// A plain integer: decimal, `0x` hexadecimal or `0o` octal, with an optional sign.
    pub fn integer(&self) -> Option<i64> {
        let Self::Scalar(text, true) = self else {
            return None;
        };
        let (negative, digits) = match text.as_bytes().first() {
            Some(b'-') => (true, &text[1..]),
            Some(b'+') => (false, &text[1..]),
            _ => (false, text.as_str()),
        };
        let value = if let Some(hex) = digits.strip_prefix("0x") {
            i64::from_str_radix(hex, 16).ok()?
        } else if let Some(octal) = digits.strip_prefix("0o") {
            i64::from_str_radix(octal, 8).ok()?
        } else if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            digits.parse().ok()?
        } else {
            return None;
        };
        Some(if negative { -value } else { value })
    }
    pub fn boolean(&self) -> Option<bool> {
        match self {
            Self::Scalar(text, true) => match text.as_str() {
                "true" | "True" | "TRUE" => Some(true),
                "false" | "False" | "FALSE" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }
}

struct Line {
    indent: usize,
    /// Content after the indentation, without a comment or trailing spaces; empty for blank
    /// and comment-only lines.
    text: String,
    /// Content after the indentation as written, for block scalars.
    raw: String,
    number: usize,
}

/// Strips a comment: `#` at the start or after a space, outside quotes.
fn uncomment(text: &str) -> &str {
    let bytes = text.as_bytes();
    let (mut single, mut double, mut escaped) = (false, false, false);
    for (i, &b) in bytes.iter().enumerate() {
        if double {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                double = false;
            }
            continue;
        }
        if single {
            if b == b'\'' {
                single = false;
            }
            continue;
        }
        match b {
            b'"' if i == 0 || matches!(bytes[i - 1], b' ' | b'[' | b'{' | b',' | b':' | b'-') => {
                double = true
            }
            b'\'' if i == 0 || matches!(bytes[i - 1], b' ' | b'[' | b'{' | b',' | b':' | b'-') => {
                single = true
            }
            b'#' if i == 0 || bytes[i - 1] == b' ' => return text[..i].trim_end(),
            _ => {}
        }
    }
    text.trim_end()
}

struct Parser {
    lines: Vec<Line>,
    at: usize,
    nodes: usize,
}

/// Reads one YAML document.
pub fn parse(input: &[u8]) -> Result<Node> {
    ensure!(input.len() <= LIMIT, "the file exceeds its byte limit");
    let text =
        std::str::from_utf8(input).map_err(|_| anyhow::anyhow!("the file is not UTF-8 text"))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = vec![];
    let mut started = false;
    for (index, raw) in text.split('\n').enumerate() {
        let number = index + 1;
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let content = raw.trim_start_matches(' ');
        let indent = raw.len() - content.len();
        let text = uncomment(content);
        if text.starts_with('\t') {
            bail!("line {number}: tab indentation is not read");
        }
        if indent == 0 && text.starts_with('%') {
            bail!("line {number}: YAML directives are not read");
        }
        if indent == 0 && (text == "---" || text.starts_with("--- ")) {
            ensure!(!started, "line {number}: only one YAML document is read");
            ensure!(
                text == "---",
                "line {number}: content after the document start is not read"
            );
            started = true;
            continue;
        }
        if indent == 0 && text == "..." {
            break;
        }
        if !text.is_empty() {
            started = true;
        }
        lines.push(Line {
            indent,
            text: text.to_owned(),
            raw: content.to_owned(),
            number,
        });
    }
    let mut parser = Parser {
        lines,
        at: 0,
        nodes: 0,
    };
    parser.skip_blank();
    let Some(first) = parser.lines.get(parser.at) else {
        return Ok(Node::Scalar(String::new(), true));
    };
    let indent = first.indent;
    // The document is a block mapping or sequence, or a value on its own: a flow collection
    // (an empty file of settings is written as `{}`) or a scalar.
    let node =
        if item(&first.text) || first.text.starts_with("? ") || key_split(&first.text).is_some() {
            parser.block(indent, 0)?
        } else {
            let (text, number) = (first.text.clone(), first.number);
            parser.at += 1;
            parser.inline(&text, indent, 0, number)?
        };
    parser.skip_blank();
    if let Some(line) = parser.lines.get(parser.at) {
        bail!("line {}: unexpected indentation", line.number);
    }
    Ok(node)
}

impl Parser {
    fn skip_blank(&mut self) {
        while self.lines.get(self.at).is_some_and(|l| l.text.is_empty()) {
            self.at += 1;
        }
    }
    fn count(&mut self, number: usize) -> Result<()> {
        self.nodes += 1;
        ensure!(
            self.nodes <= NODES,
            "line {number}: the file has too many values"
        );
        Ok(())
    }
    /// A block node whose lines start at `indent`.
    fn block(&mut self, indent: usize, depth: usize) -> Result<Node> {
        let line = &self.lines[self.at];
        ensure!(
            depth < DEPTH,
            "line {}: values are nested too deeply",
            line.number
        );
        if item(&line.text) {
            self.sequence(indent, depth)
        } else {
            self.mapping(indent, depth)
        }
    }
    fn sequence(&mut self, indent: usize, depth: usize) -> Result<Node> {
        let mut items = vec![];
        loop {
            self.skip_blank();
            let Some(line) = self.lines.get(self.at) else {
                break;
            };
            // A sequence ends at a shallower line, or at a key of its parent mapping at the
            // same indentation (a sequence written at its key's indentation).
            if line.indent < indent || (line.indent == indent && !item(&line.text)) {
                break;
            }
            let number = line.number;
            ensure!(
                line.indent == indent,
                "line {number}: unexpected indentation"
            );
            let rest = line.text[1..].trim_start().to_owned();
            let offset = line.text.len() - rest.len();
            let raw = line.raw[1..].trim_start().to_owned();
            self.count(number)?;
            if rest.is_empty() {
                self.at += 1;
                items.push(self.nested(indent, depth, number, false)?);
                continue;
            }
            // `- key: value` and `- - item` start a nested block at the item's column.
            if item(&rest) || key_split(&rest).is_some() {
                let line = &mut self.lines[self.at];
                line.indent += offset;
                line.text = rest;
                line.raw = raw;
                let column = line.indent;
                items.push(self.block(column, depth + 1)?);
                continue;
            }
            self.at += 1;
            items.push(self.inline(&rest, indent, depth, number)?);
        }
        Ok(Node::Sequence(items))
    }
    fn mapping(&mut self, indent: usize, depth: usize) -> Result<Node> {
        let mut entries: Vec<(String, Node)> = vec![];
        loop {
            self.skip_blank();
            let Some(line) = self.lines.get(self.at) else {
                break;
            };
            if line.indent < indent {
                break;
            }
            let number = line.number;
            ensure!(
                line.indent == indent,
                "line {number}: unexpected indentation"
            );
            ensure!(
                !line.text.starts_with("? "),
                "line {number}: complex keys are not read"
            );
            let (key, rest) = key_split(&line.text)
                .ok_or_else(|| anyhow::anyhow!("line {number}: a mapping entry is expected"))?;
            let key = scalar_text(key, number)?;
            let rest = rest.to_owned();
            ensure!(
                !entries.iter().any(|(k, _)| *k == key),
                "line {number}: a key appears twice"
            );
            self.count(number)?;
            self.at += 1;
            let value = if rest.is_empty() {
                self.nested(indent, depth, number, true)?
            } else {
                self.inline(&rest, indent, depth, number)?
            };
            entries.push((key, value));
        }
        Ok(Node::Mapping(entries))
    }
    /// The value of an entry or item with nothing after its indicator: a block on the next
    /// lines, for a key also a sequence at the key's own indentation, or null.
    fn nested(&mut self, indent: usize, depth: usize, number: usize, key: bool) -> Result<Node> {
        self.skip_blank();
        let next = self.lines.get(self.at).map(|l| (l.indent, item(&l.text)));
        match next {
            Some((column, _)) if column > indent => self.block(column, depth + 1),
            Some((column, true)) if key && column == indent => self.sequence(indent, depth + 1),
            _ => {
                self.count(number)?;
                Ok(Node::Scalar(String::new(), true))
            }
        }
    }
    /// A value written after its key or item indicator.
    fn inline(&mut self, rest: &str, indent: usize, depth: usize, number: usize) -> Result<Node> {
        let first = rest.as_bytes()[0];
        match first {
            b'&' | b'*' => bail!("line {number}: anchors and aliases are not read"),
            b'!' => bail!("line {number}: tags are not read"),
            b'|' | b'>' => self.block_scalar(rest, indent, number),
            b'[' | b'{' => {
                // A flow collection may continue on following lines until it closes.
                let mut text = rest.to_owned();
                while !balanced(&text) {
                    let next = self.lines.get(self.at).ok_or_else(|| {
                        anyhow::anyhow!("line {number}: a flow collection is not closed")
                    })?;
                    text.push(' ');
                    text.push_str(&next.text);
                    self.at += 1;
                }
                let mut flow = Flow {
                    bytes: text.as_bytes(),
                    at: 0,
                    number,
                };
                let node = flow.value(depth + 1, self)?;
                flow.space();
                ensure!(
                    flow.at == text.len(),
                    "line {number}: unexpected text after a flow collection"
                );
                Ok(node)
            }
            _ => {
                self.count(number)?;
                Ok(Node::Scalar(
                    scalar_text(rest, number)?,
                    !matches!(first, b'"' | b'\''),
                ))
            }
        }
    }
    /// A literal (`|`) or folded (`>`) block scalar with an optional chomping indicator: the
    /// following lines indented deeper than `indent`, at the first one's indentation.
    fn block_scalar(&mut self, header: &str, indent: usize, number: usize) -> Result<Node> {
        let (style, chomp) = (header.as_bytes()[0], &header[1..]);
        ensure!(
            matches!(chomp, "" | "-" | "+"),
            "line {number}: block scalar indicators other than chomping are not read"
        );
        let start = self.at;
        let mut column = None;
        // One past the last line with content.
        let mut end = start;
        while let Some(line) = self.lines.get(self.at) {
            if line.raw.is_empty() {
                self.at += 1;
                continue;
            }
            if line.indent <= indent || line.indent < *column.get_or_insert(line.indent) {
                break;
            }
            self.at += 1;
            end = self.at;
        }
        // Blank lines after the content belong to the block only with keep chomping.
        let trailing = self.at - end;
        let column = column.unwrap_or(indent + 1);
        let texts = self.lines[start..end]
            .iter()
            .map(|l| {
                if l.raw.is_empty() {
                    String::new()
                } else {
                    format!("{}{}", " ".repeat(l.indent - column), l.raw)
                }
            })
            .collect::<Vec<_>>();
        let mut text = if style == b'|' {
            texts.join("\n")
        } else {
            texts.iter().fold(String::new(), |mut out, line| {
                if !out.is_empty() {
                    out.push(if line.is_empty() { '\n' } else { ' ' });
                }
                out.push_str(line);
                out
            })
        };
        match chomp {
            "-" => {}
            "+" => {
                text.push('\n');
                text.push_str(&"\n".repeat(trailing));
            }
            _ => text.push('\n'),
        }
        self.count(number)?;
        Ok(Node::Scalar(text, false))
    }
}

/// Whether a line starts a block sequence item.
fn item(text: &str) -> bool {
    text == "-" || text.starts_with("- ")
}

/// Splits `key: value` (or `key:` at the end) at the first `:` followed by a space or the end,
/// outside quotes. `None` when the text is no mapping entry.
fn key_split(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    let end = match bytes.first()? {
        b'"' | b'\'' => {
            let quote = bytes[0];
            let mut i = 1;
            loop {
                let b = *bytes.get(i)?;
                if quote == b'"' && b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == quote {
                    if quote == b'\'' && bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    break i + 1;
                }
                i += 1;
            }
        }
        b'[' | b'{' => return None,
        _ => 0,
    };
    let colon = (end..bytes.len())
        .find(|&i| bytes[i] == b':' && bytes.get(i + 1).is_none_or(|b| *b == b' '))?;
    let key = text[..colon].trim_end();
    if key.is_empty() || (end > 0 && colon != end && !text[end..colon].trim().is_empty()) {
        return None;
    }
    Some((key, text[colon + 1..].trim_start()))
}

/// The text of a one-line scalar: quoted ones unescaped, plain ones as written.
fn scalar_text(text: &str, number: usize) -> Result<String> {
    let bytes = text.as_bytes();
    match bytes.first() {
        Some(b'\'') => {
            ensure!(
                text.len() >= 2 && text.ends_with('\''),
                "line {number}: a quoted value must end on its line"
            );
            let inner = &text[1..text.len() - 1];
            ensure!(
                !inner.replace("''", "").contains('\''),
                "line {number}: a quoted value must end on its line"
            );
            Ok(inner.replace("''", "'"))
        }
        Some(b'"') => {
            let mut out = String::new();
            let mut chars = text[1..].chars();
            loop {
                match chars.next() {
                    None => bail!("line {number}: a quoted value must end on its line"),
                    Some('"') => break,
                    Some('\\') => out.push(match chars.next() {
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some('r') => '\r',
                        Some('0') => '\0',
                        Some('"') => '"',
                        Some('\\') => '\\',
                        Some('/') => '/',
                        Some(' ') => ' ',
                        Some('u') => {
                            let hex: String = chars.by_ref().take(4).collect();
                            ensure!(hex.len() == 4, "line {number}: invalid escape");
                            u32::from_str_radix(&hex, 16)
                                .ok()
                                .and_then(char::from_u32)
                                .ok_or_else(|| anyhow::anyhow!("line {number}: invalid escape"))?
                        }
                        _ => bail!("line {number}: invalid escape"),
                    }),
                    Some(c) => out.push(c),
                }
            }
            ensure!(
                chars.as_str().trim().is_empty(),
                "line {number}: unexpected text after a quoted value"
            );
            Ok(out)
        }
        _ => {
            ensure!(
                !matches!(
                    bytes.first(),
                    Some(b'&' | b'*' | b'!' | b'|' | b'>' | b'%' | b'@' | b'`')
                ),
                "line {number}: this value form is not read"
            );
            ensure!(
                !text.contains(": ") && !text.ends_with(':'),
                "line {number}: a value containing \": \" needs quotes"
            );
            Ok(text.to_owned())
        }
    }
}

/// Whether every bracket of a flow collection outside quotes is closed.
fn balanced(text: &str) -> bool {
    let (mut depth, mut single, mut double, mut escaped) = (0i32, false, false, false);
    for b in text.bytes() {
        if double {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                double = false;
            }
            continue;
        }
        if single {
            single = b != b'\'';
            continue;
        }
        match b {
            b'"' => double = true,
            b'\'' => single = true,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            _ => {}
        }
    }
    depth <= 0
}

struct Flow<'a> {
    bytes: &'a [u8],
    at: usize,
    number: usize,
}
impl Flow<'_> {
    fn space(&mut self) {
        while self.bytes.get(self.at) == Some(&b' ') {
            self.at += 1;
        }
    }
    fn value(&mut self, depth: usize, parser: &mut Parser) -> Result<Node> {
        let number = self.number;
        ensure!(depth < DEPTH, "line {number}: values are nested too deeply");
        parser.count(number)?;
        self.space();
        match self.bytes.get(self.at) {
            Some(b'[') => {
                self.at += 1;
                let mut items = vec![];
                loop {
                    self.space();
                    if self.bytes.get(self.at) == Some(&b']') {
                        self.at += 1;
                        return Ok(Node::Sequence(items));
                    }
                    items.push(self.value(depth + 1, parser)?);
                    self.space();
                    match self.bytes.get(self.at) {
                        Some(b',') => self.at += 1,
                        Some(b']') => {}
                        _ => bail!("line {number}: a flow sequence is malformed"),
                    }
                }
            }
            Some(b'{') => {
                self.at += 1;
                let mut entries: Vec<(String, Node)> = vec![];
                loop {
                    self.space();
                    if self.bytes.get(self.at) == Some(&b'}') {
                        self.at += 1;
                        return Ok(Node::Mapping(entries));
                    }
                    let key = match self.value(depth + 1, parser)? {
                        Node::Scalar(text, _) => text,
                        _ => bail!("line {number}: complex keys are not read"),
                    };
                    self.space();
                    ensure!(
                        self.bytes.get(self.at) == Some(&b':'),
                        "line {number}: a flow mapping is malformed"
                    );
                    self.at += 1;
                    let value = self.value(depth + 1, parser)?;
                    ensure!(
                        !entries.iter().any(|(k, _)| *k == key),
                        "line {number}: a key appears twice"
                    );
                    entries.push((key, value));
                    self.space();
                    match self.bytes.get(self.at) {
                        Some(b',') => self.at += 1,
                        Some(b'}') => {}
                        _ => bail!("line {number}: a flow mapping is malformed"),
                    }
                }
            }
            Some(b'"' | b'\'') => {
                let quote = self.bytes[self.at];
                let start = self.at;
                self.at += 1;
                loop {
                    match self.bytes.get(self.at) {
                        None => bail!("line {number}: a quoted value must end on its line"),
                        Some(b'\\') if quote == b'"' => self.at += 2,
                        Some(&b) if b == quote => {
                            if quote == b'\'' && self.bytes.get(self.at + 1) == Some(&b'\'') {
                                self.at += 2;
                                continue;
                            }
                            self.at += 1;
                            break;
                        }
                        Some(_) => self.at += 1,
                    }
                }
                let text = std::str::from_utf8(&self.bytes[start..self.at])?;
                Ok(Node::Scalar(scalar_text(text, number)?, false))
            }
            Some(b'&' | b'*') => bail!("line {number}: anchors and aliases are not read"),
            Some(b'!') => bail!("line {number}: tags are not read"),
            _ => {
                let start = self.at;
                while let Some(&b) = self.bytes.get(self.at) {
                    if matches!(b, b',' | b']' | b'}' | b'[' | b'{')
                        || (b == b':'
                            && matches!(
                                self.bytes.get(self.at + 1),
                                None | Some(b' ' | b',' | b']' | b'}')
                            ))
                    {
                        break;
                    }
                    self.at += 1;
                }
                let text = std::str::from_utf8(&self.bytes[start..self.at])?.trim_end();
                Ok(Node::Scalar(text.to_owned(), true))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> Node {
        Node::Scalar(text.into(), true)
    }

    #[test]
    fn zigbee2mqtt_configuration_layouts_are_read() {
        // As Zigbee2MQTT writes the file (js-yaml block style), with comments and quoting.
        let text = "\u{feff}---\n# Home\nversion: 4\nhomeassistant:\n  enabled: true\nmqtt:\n  base_topic: zigbee2mqtt # the topic\n  server: 'mqtt://localhost:1883'\n  password: \"!secret password\"\nserial:\n  port: /dev/ttyACM0\n  adapter: zstack\nadvanced:\n  pan_id: 0x1a62\n  ext_pan_id:\n    - 221\n    - 221\n  channel: 15\n  network_key: [1, 3, 5, 7,\n    9, 11, 13, 15, 0, 2, 4, 6, 8, 10, 12, 13]\ndevices:\n  '0x00158d0001020304':\n    friendly_name: 'Kitchen / sensor'\n    retain: false\n  \"0x00158d0001020305\": {friendly_name: \"Hall # light\", qos: 1}\ngroups:\n  1:\n    friendly_name: Living room\n  '2':\n    friendly_name: \"Caf\\u00e9\"\nlist:\n- a\n- b: c\n  d: e\n- - f\n  - g\nblock: |\n  line one\n    indented\n\n  after a blank\nfolded: >-\n  one\n  two\nempty:\nnull_value: ~\n";
        let doc = parse(text.as_bytes()).unwrap();
        assert_eq!(doc.get("version").unwrap().integer(), Some(4));
        assert_eq!(
            doc.get("homeassistant")
                .unwrap()
                .get("enabled")
                .unwrap()
                .boolean(),
            Some(true)
        );
        let mqtt = doc.get("mqtt").unwrap();
        assert_eq!(mqtt.get("base_topic").unwrap().text(), Some("zigbee2mqtt"));
        assert_eq!(
            mqtt.get("server").unwrap(),
            &Node::Scalar("mqtt://localhost:1883".into(), false)
        );
        assert_eq!(
            mqtt.get("password").unwrap().text(),
            Some("!secret password")
        );
        let advanced = doc.get("advanced").unwrap();
        assert_eq!(advanced.get("pan_id").unwrap().integer(), Some(0x1a62));
        assert_eq!(
            advanced.get("ext_pan_id").unwrap(),
            &Node::Sequence(vec![s("221"), s("221")])
        );
        let key = advanced.get("network_key").unwrap();
        let Node::Sequence(bytes) = key else { panic!() };
        assert_eq!(
            bytes
                .iter()
                .map(|b| b.integer().unwrap())
                .collect::<Vec<_>>(),
            vec![1, 3, 5, 7, 9, 11, 13, 15, 0, 2, 4, 6, 8, 10, 12, 13]
        );
        let devices = doc.get("devices").unwrap();
        assert_eq!(
            devices
                .get("0x00158d0001020304")
                .unwrap()
                .get("friendly_name")
                .unwrap()
                .text(),
            Some("Kitchen / sensor")
        );
        let hall = devices.get("0x00158d0001020305").unwrap();
        assert_eq!(
            hall.get("friendly_name").unwrap().text(),
            Some("Hall # light")
        );
        assert_eq!(hall.get("qos").unwrap().integer(), Some(1));
        let groups = doc.get("groups").unwrap();
        assert_eq!(
            groups
                .get("1")
                .unwrap()
                .get("friendly_name")
                .unwrap()
                .text(),
            Some("Living room")
        );
        assert_eq!(
            groups
                .get("2")
                .unwrap()
                .get("friendly_name")
                .unwrap()
                .text(),
            Some("Café")
        );
        assert_eq!(
            doc.get("list").unwrap(),
            &Node::Sequence(vec![
                s("a"),
                Node::Mapping(vec![("b".into(), s("c")), ("d".into(), s("e"))]),
                Node::Sequence(vec![s("f"), s("g")]),
            ])
        );
        assert_eq!(
            doc.get("block").unwrap(),
            &Node::Scalar("line one\n  indented\n\nafter a blank\n".into(), false)
        );
        assert_eq!(
            doc.get("folded").unwrap(),
            &Node::Scalar("one two".into(), false)
        );
        assert!(doc.get("empty").unwrap().is_null());
        assert!(doc.get("null_value").unwrap().is_null());
    }

    #[test]
    fn plain_scalars_are_interpreted_only_when_unquoted() {
        let doc = parse(b"a: '15'\nb: 15\nc: -0x10\nd: 0o17\ne: 1.5\nf: GENERATE\n").unwrap();
        assert_eq!(doc.get("a").unwrap().integer(), None);
        assert_eq!(doc.get("a").unwrap().text(), Some("15"));
        assert_eq!(doc.get("b").unwrap().integer(), Some(15));
        assert_eq!(doc.get("c").unwrap().integer(), Some(-16));
        assert_eq!(doc.get("d").unwrap().integer(), Some(15));
        assert_eq!(doc.get("e").unwrap().integer(), None);
        assert_eq!(doc.get("f").unwrap().text(), Some("GENERATE"));
    }

    #[test]
    fn unsupported_or_malformed_yaml_is_refused_without_quoting_it() {
        for (text, expected) in [
            ("a: &x 1\nb: *x\n", "anchors"),
            ("network_key: !secret network_key\n", "tags"),
            ("? complex\n: key\n", "complex keys"),
            ("a: 1\n---\nb: 2\n", "one YAML document"),
            ("%YAML 1.2\n---\na: 1\n", "directives"),
            ("a:\n\t- 1\n", "tab"),
            ("a: 1\na: 2\n", "twice"),
            ("a: 'open\n", "end on its line"),
            ("a:\n  b: 1\n   c: 2\n", "indentation"),
            ("a: [1, 2\n", "not closed"),
            ("key: value\nsecret_value_here\n", "mapping entry"),
            ("{a: 1}\nsecret_value_here: 2\n", "indentation"),
        ] {
            let error = format!("{:#}", parse(text.as_bytes()).unwrap_err());
            assert!(error.contains(expected), "{text:?}: {error}");
            assert!(
                !error.contains("secret_value_here") && !error.contains("network_key"),
                "{error}"
            );
        }
        assert!(parse(&[0xff, 0xfe]).is_err());
        assert!(parse(&vec![b'a'; LIMIT + 1]).is_err());
        // Nesting is bounded.
        let deep = (0..40)
            .map(|i| format!("{}k:\n", "  ".repeat(i)))
            .collect::<String>();
        assert!(format!("{:#}", parse(deep.as_bytes()).unwrap_err()).contains("nested"));
        let flow = format!("a: {}{}\n", "[".repeat(40), "]".repeat(40));
        assert!(format!("{:#}", parse(flow.as_bytes()).unwrap_err()).contains("nested"));
    }

    #[test]
    fn empty_documents_and_mappings_after_sequences_are_read() {
        assert!(parse(b"").unwrap().is_null());
        // A document that is one flow collection or one scalar, as an empty settings file is.
        assert_eq!(parse(b"{}\n").unwrap(), Node::Mapping(vec![]));
        assert_eq!(
            parse(b"[1, 2]\n").unwrap(),
            Node::Sequence(vec![s("1"), s("2")])
        );
        assert_eq!(
            parse(b"'text'\n").unwrap(),
            Node::Scalar("text".into(), false)
        );
        assert!(parse(b"# only a comment\n").unwrap().is_null());
        let doc = parse(b"items:\n  - 1\n  - 2\nafter: x\n").unwrap();
        assert_eq!(
            doc.get("items").unwrap(),
            &Node::Sequence(vec![s("1"), s("2")])
        );
        assert_eq!(doc.get("after").unwrap().text(), Some("x"));
        // A sequence at its key's own indentation.
        let doc = parse(b"devices:\n- devices.yaml\n- more.yaml\ngroups: groups.yaml\n").unwrap();
        assert_eq!(
            doc.get("devices").unwrap(),
            &Node::Sequence(vec![s("devices.yaml"), s("more.yaml")])
        );
        assert_eq!(doc.get("groups").unwrap().text(), Some("groups.yaml"));
    }
}
