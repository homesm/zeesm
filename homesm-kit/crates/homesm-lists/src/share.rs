//! What sharing a description, a recipe or a card with the marketplace holds to, as far as the
//! module for described devices and the core both need it (docs/contracts/marketplace.md,
//! "Sharing from the app"): the codes, a place in the file, the scan for what only looks
//! like a secret, a private address or a person's data, the look-alike and reserved-word
//! rules for a community item's texts, and the item's name made from a file's id.
//!
//! The marketplace's own check is another program, held to the same rules by the shared
//! cases in `contracts/share-cases/`.

use std::net::Ipv6Addr;

use crate::catalogue::{holds_reserved_word, is_marked_latin};

/// The largest file that is shared: 60 KiB, so that it fits into GitHub's form, which
/// takes 65,536 characters.
pub const FILE_MAX_BYTES: usize = 60 * 1024;
/// The most refusals, and the most marks, an answer holds.
pub const FOUND_MAX: usize = 100;
/// The longest an item's name made from its file may be, in characters.
pub const NAME_MAX_CHARS: usize = 60;
/// The longest a setting's title may be, in characters.
pub const SETTING_TITLE_MAX_CHARS: usize = 60;
/// The longest a setting's explanation may be, in characters.
pub const SETTING_EXPLANATION_MAX_CHARS: usize = 300;
/// The longest run of token characters that is not yet marked is one less.
pub const LONG_TOKEN_MIN: usize = 20;

/// The codes of what is refused and what is marked. An interface shows its own text for
/// each; the list is in docs/contracts/marketplace.md.
pub mod code {
    pub const TOO_LARGE: &str = "too_large";
    pub const SCHEMA: &str = "schema";
    pub const PROTOCOL_NOT_OPEN: &str = "protocol_not_open";
    pub const HOST_WRITTEN_OUT: &str = "host_written_out";
    pub const THIS_MACHINE: &str = "this_machine";
    pub const ADDRESS_PUT_TOGETHER: &str = "address_put_together";
    pub const ADDRESS_NOT_ENTERED: &str = "address_not_entered";
    pub const PORT_NOT_ALLOWED: &str = "port_not_allowed";
    pub const TOPIC_NOT_ENTERED: &str = "topic_not_entered";
    pub const TOPIC_WILDCARD: &str = "topic_wildcard";
    pub const PASSWORD_ELSEWHERE: &str = "password_elsewhere";
    pub const PASSWORD_DEFAULT: &str = "password_default";
    pub const MODULE_SERVICE: &str = "module_service";
    pub const SECRET_WRITTEN_OUT: &str = "secret_written_out";
    pub const RESERVED_WORD: &str = "reserved_word";
    pub const LOOKALIKE: &str = "lookalike";
    pub const BUILT_IN_ID: &str = "built_in_id";
    pub const INSTALLED_ITEM_ID: &str = "installed_item_id";
    pub const NAME_TOO_LONG: &str = "name_too_long";
    pub const SETTING_TITLE_TOO_LONG: &str = "setting_title_too_long";
    pub const SETTING_EXPLANATION_TOO_LONG: &str = "setting_explanation_too_long";
    pub const ID_SHAPE: &str = "id_shape";

    pub const NAMES_DEVICE: &str = "names_device";
    pub const NAMES_SERVICE: &str = "names_service";
    pub const NAMES_PLACE: &str = "names_place";
    pub const NAMES_ZONE: &str = "names_zone";
    pub const NAMES_PERSON: &str = "names_person";
    pub const NAMES_RULE: &str = "names_rule";
    pub const NAMES_ROUTINE: &str = "names_routine";
    pub const NAMES_SCENE: &str = "names_scene";
    pub const NAMES_WEBHOOK: &str = "names_webhook";
    pub const NAMES_RECIPE: &str = "names_recipe";
    pub const LABELS: &str = "labels";
    pub const QUIET_HOURS: &str = "quiet_hours";
    pub const RECIPE_ANSWERS: &str = "recipe_answers";
    pub const WEB_REQUEST_HEADER: &str = "web_request_header";

    pub const LONG_TOKEN: &str = "long_token";
    pub const PRIVATE_ADDRESS: &str = "private_address";
    pub const MAC_ADDRESS: &str = "mac_address";
    pub const EMAIL_ADDRESS: &str = "email_address";
    pub const LOCAL_HOST_NAME: &str = "local_host_name";
    pub const SECRET_IN_ADDRESS: &str = "secret_in_address";
}

/// The names of a query parameter or a JSON field whose value written out is marked as
/// [`code::SECRET_IN_ADDRESS`], in any case.
pub const SECRET_NAMES: [&str; 10] = [
    "key",
    "apikey",
    "api_key",
    "token",
    "access_token",
    "password",
    "passwd",
    "pwd",
    "secret",
    "auth",
];

/// The endings of a name of a machine on a home network, marked as
/// [`code::LOCAL_HOST_NAME`]: one label, or two.
const LOCAL_ENDINGS: [&[&str]; 7] = [
    &["local"],
    &["lan"],
    &["home"],
    &["internal"],
    &["home", "arpa"],
    &["localdomain"],
    &["fritz", "box"],
];

/// Where something the check found stands in a file: `line` from 1, `column` from 1 and
/// `length` in characters (Unicode code points), and a JSON pointer where it has one.
/// With `schema` from the rule of how a value is written, `sentence` names the rule's
/// sentence that says it: `quotes`, `digits`, `property` or `text`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct Place {
    pub line: u32,
    pub column: u32,
    pub code: String,
    pub length: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sentence: Option<String>,
}

impl Place {
    /// A place the check could not find in the text: line 1, column 1, length 0.
    pub fn unknown(code: &str, at: Option<String>) -> Place {
        Place {
            line: 1,
            column: 1,
            code: code.to_owned(),
            length: 0,
            at,
            sentence: None,
        }
    }
}

/// A text's lines, to turn a byte offset into a line and a column.
pub struct Lines<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    pub fn new(text: &'a str) -> Lines<'a> {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        Lines { text, starts }
    }

    /// The place of the bytes `start..start + len` of the text. A range that is not on the
    /// text's characters is moved back to the character it begins in, and one that runs
    /// over several lines ends with its first.
    pub fn place(&self, code: &str, start: usize, len: usize, at: Option<String>) -> Place {
        let start = floor(self.text, start.min(self.text.len()));
        let line_end = self.text[start..]
            .find('\n')
            .map_or(self.text.len(), |i| start + i);
        let end = floor(self.text, start.saturating_add(len).min(line_end));
        let line = self.starts.partition_point(|s| *s <= start).max(1);
        let begins = self.starts[line - 1];
        let count = |s: &str| u32::try_from(s.chars().count()).unwrap_or(u32::MAX);
        Place {
            line: u32::try_from(line).unwrap_or(u32::MAX),
            column: count(&self.text[begins..start]).saturating_add(1),
            code: code.to_owned(),
            length: count(&self.text[start..end]),
            at,
            sentence: None,
        }
    }
}

fn floor(text: &str, mut i: usize) -> usize {
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Every maximal run of bytes for which `in_run` holds, as (start, end).
fn runs(text: &str, in_run: impl Fn(u8) -> bool) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if in_run(bytes[i]) {
            let start = i;
            while i < bytes.len() && in_run(bytes[i]) {
                i += 1;
            }
            out.push((start, i));
        } else {
            i += 1;
        }
    }
    out
}

/// A run with the bytes of `trim` taken off both its ends.
fn trimmed(text: &str, (mut start, mut end): (usize, usize), trim: &[u8]) -> (usize, usize) {
    let bytes = text.as_bytes();
    while start < end && trim.contains(&bytes[start]) {
        start += 1;
    }
    while end > start && trim.contains(&bytes[end - 1]) {
        end -= 1;
    }
    (start, end)
}

fn is_private_v4(octets: [u8; 4]) -> bool {
    let [a, b, ..] = octets;
    a == 10
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 169 && b == 254)
        || (a == 100 && (64..=127).contains(&b))
}

fn ipv4(part: &str) -> Option<[u8; 4]> {
    let mut octets = [0u8; 4];
    let mut count = 0;
    for piece in part.split('.') {
        if count == 4 || piece.is_empty() || piece.len() > 3 || !piece.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        octets[count] = piece.parse().ok()?;
        count += 1;
    }
    (count == 4).then_some(octets)
}

/// A hardware address written with separators: 6 or 8 pairs of hexadecimal digits split by
/// `:` or `-` (a MAC address, or a Zigbee or Thread device's 64-bit one), or three groups of
/// 4 split by `.`.
fn is_mac(part: &str) -> bool {
    let bytes = part.as_bytes();
    let hex = |b: &[u8]| b.iter().all(u8::is_ascii_hexdigit);
    if bytes.len() == 14 {
        return bytes[4] == b'.'
            && bytes[9] == b'.'
            && hex(&bytes[..4])
            && hex(&bytes[5..9])
            && hex(&bytes[10..]);
    }
    if bytes.len() != 17 && bytes.len() != 23 {
        return false;
    }
    let sep = bytes[2];
    (sep == b':' || sep == b'-')
        && bytes.iter().enumerate().all(|(i, b)| {
            if i % 3 == 2 {
                *b == sep
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

/// A hardware address written without separators: `0x` and 16 hexadecimal digits (a Zigbee
/// device's address as it is usually written), or 12 or 16 hexadecimal digits that hold
/// both a digit and a letter.
fn is_bare_mac(run: &str) -> bool {
    if let Some(digits) = run.strip_prefix("0x").or_else(|| run.strip_prefix("0X")) {
        return digits.len() == 16 && digits.bytes().all(|b| b.is_ascii_hexdigit());
    }
    (run.len() == 12 || run.len() == 16)
        && run.bytes().all(|b| b.is_ascii_hexdigit())
        && run.bytes().any(|b| b.is_ascii_digit())
        && run.bytes().any(|b| b.is_ascii_alphabetic())
}

fn is_label(label: &str) -> bool {
    !label.is_empty() && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// What only looks like a secret, a private address or a person's data, from one scan over
/// the raw text, comments included, in the order of the text. Every one is answered; the
/// caller keeps the first [`FOUND_MAX`].
pub fn marks(text: &str) -> Vec<Place> {
    let lines = Lines::new(text);
    let mut found: Vec<(usize, usize, &'static str)> = Vec::new();
    let token = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'_' | b'=' | b'-');
    for (s, e) in runs(text, token) {
        let run = &text[s..e];
        // The bytes of a picture or a font inside a card are no token.
        if e - s >= LONG_TOKEN_MIN
            && !text[..s].ends_with(";base64,")
            && run.bytes().any(|b| b.is_ascii_alphabetic())
            && run.bytes().any(|b| b.is_ascii_digit())
        {
            found.push((s, e, code::LONG_TOKEN));
        }
    }
    for run in runs(text, |b| b.is_ascii_digit() || b == b'.') {
        let (s, e) = trimmed(text, run, b".");
        if ipv4(&text[s..e]).is_some_and(is_private_v4) {
            found.push((s, e, code::PRIVATE_ADDRESS));
        }
    }
    for (s, e) in runs(text, |b| b.is_ascii_hexdigit() || b == b':') {
        let run = &text[s..e];
        if (run.contains("::") || run.matches(':').count() == 7)
            && let Ok(ip) = run.parse::<Ipv6Addr>()
        {
            let first = ip.segments()[0];
            if first & 0xffc0 == 0xfe80 || first & 0xfe00 == 0xfc00 {
                found.push((s, e, code::PRIVATE_ADDRESS));
            }
        }
    }
    for run in runs(text, |b| b.is_ascii_hexdigit() || b == b':' || b == b'-') {
        let (s, e) = trimmed(text, run, b":-");
        if is_mac(&text[s..e]) {
            found.push((s, e, code::MAC_ADDRESS));
        }
    }
    for run in runs(text, |b| b.is_ascii_hexdigit() || b == b'.') {
        let (s, e) = trimmed(text, run, b".");
        if is_mac(&text[s..e]) {
            found.push((s, e, code::MAC_ADDRESS));
        }
    }
    for (s, e) in runs(text, |b| b.is_ascii_alphanumeric()) {
        if is_bare_mac(&text[s..e]) {
            found.push((s, e, code::MAC_ADDRESS));
        }
    }
    let bytes = text.as_bytes();
    for (at, _) in text.match_indices('@') {
        let mut s = at;
        while s > 0 && (bytes[s - 1].is_ascii_alphanumeric() || b"._%+-".contains(&bytes[s - 1])) {
            s -= 1;
        }
        let mut e = at + 1;
        while e < bytes.len() && (bytes[e].is_ascii_alphanumeric() || bytes[e] == b'.' || bytes[e] == b'-') {
            e += 1;
        }
        let (_, e) = trimmed(text, (at + 1, e), b".");
        let domain = &text[at + 1..e];
        if s < at && domain.split('.').count() >= 2 && domain.split('.').all(is_label) {
            found.push((s, e, code::EMAIL_ADDRESS));
        }
    }
    for run in runs(text, |b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
        let (s, e) = trimmed(text, run, b".-");
        let name = &text[s..e];
        let labels: Vec<&str> = name.split('.').collect();
        let lower: Vec<String> = labels.iter().map(|l| l.to_ascii_lowercase()).collect();
        let ends = |ending: &[&str]| {
            lower.len() > ending.len()
                && lower[lower.len() - ending.len()..]
                    .iter()
                    .zip(ending)
                    .all(|(a, b)| a == b)
        };
        let fritz = lower == ["fritz", "box"];
        if labels.len() >= 2
            && labels.iter().all(|l| is_label(l))
            && (fritz || LOCAL_ENDINGS.iter().any(|ending| ends(ending)))
        {
            found.push((s, e, code::LOCAL_HOST_NAME));
        }
    }
    found.extend(secrets_written_out(text));
    found.sort_unstable();
    found.dedup();
    found
        .into_iter()
        .map(|(s, e, c)| lines.place(c, s, e - s, None))
        .collect()
}

/// A value written out for a query parameter (`?key=…`, `&token=…`), a JSON field
/// (`"apikey": "…"`) or a YAML key (`token: abc123`, `{apikey: abc123}`, as a body of a
/// description is usually written) of one of the [`SECRET_NAMES`], as (start, end) of the
/// value. A value that begins with `{` (a setting, an expression or an object) is not
/// written out, nor a YAML value that holds a `{setting}`, nor the word of a sign-in
/// (`auth: basic`).
fn secrets_written_out(text: &str) -> Vec<(usize, usize, &'static str)> {
    let bytes = text.as_bytes();
    let named = |name: &str| SECRET_NAMES.iter().any(|n| n.eq_ignore_ascii_case(name));
    let name_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut out = Vec::new();
    // A query parameter: after `?` or `&`, a name, `=`, and its value up to the next `&`,
    // `#`, quote, space or brace.
    for (i, _) in text.match_indices(['?', '&']) {
        let mut e = i + 1;
        while e < bytes.len() && name_byte(bytes[e]) {
            e += 1;
        }
        if e == i + 1 || bytes.get(e) != Some(&b'=') || !named(&text[i + 1..e]) {
            continue;
        }
        let start = e + 1;
        let mut end = start;
        while end < bytes.len() && !b"&#\"' \t\r\n{}<>`".contains(&bytes[end]) {
            end += 1;
        }
        if end > start && bytes.get(start) != Some(&b'{') {
            out.push((start, end, code::SECRET_IN_ADDRESS));
        }
    }
    // A JSON field: a name between double quotes, `:`, and a value that is a text or a bare
    // word or number.
    for (i, _) in text.match_indices('"') {
        let mut e = i + 1;
        while e < bytes.len() && name_byte(bytes[e]) {
            e += 1;
        }
        if e == i + 1 || bytes.get(e) != Some(&b'"') || !named(&text[i + 1..e]) {
            continue;
        }
        // Only when this quote opens the name: the one before it is no letter of a name.
        if i > 0 && (name_byte(bytes[i - 1]) || bytes[i - 1] == b'\\') {
            continue;
        }
        let mut v = e + 1;
        while v < bytes.len() && matches!(bytes[v], b' ' | b'\t') {
            v += 1;
        }
        if bytes.get(v) != Some(&b':') {
            continue;
        }
        v += 1;
        while v < bytes.len() && matches!(bytes[v], b' ' | b'\t') {
            v += 1;
        }
        let (start, end) = if bytes.get(v) == Some(&b'"') {
            let start = v + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'"' && bytes[end] != b'\n' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            (start, end.min(bytes.len()))
        } else {
            let mut end = v;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || b"+-._".contains(&bytes[end])) {
                end += 1;
            }
            // A bare `true`, `false` or `null` is no secret.
            if matches!(&text[v..end], "true" | "false" | "null") {
                continue;
            }
            (v, end)
        };
        if end > start && bytes.get(start) != Some(&b'{') {
            out.push((start, end, code::SECRET_IN_ADDRESS));
        }
    }
    out.extend(yaml_secrets(text));
    out
}

/// A YAML key of one of the [`SECRET_NAMES`], plain or in single quotes, at the start of a
/// line, after `- `, or in a flow mapping after `{` or `,`; then `:`, a space, and a value
/// that is a plain scalar or a quoted text. As (start, end) of the value.
fn yaml_secrets(text: &str) -> Vec<(usize, usize, &'static str)> {
    let bytes = text.as_bytes();
    let named = |name: &str| SECRET_NAMES.iter().any(|n| n.eq_ignore_ascii_case(name));
    let name_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let blank = |b: u8| b == b' ' || b == b'\t';
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !name_byte(bytes[i]) || (i > 0 && (name_byte(bytes[i - 1]) || bytes[i - 1] == b'"')) {
            i += 1;
            continue;
        }
        let mut e = i;
        while e < bytes.len() && name_byte(bytes[e]) {
            e += 1;
        }
        let (name_start, name_end) = (i, e);
        i = e;
        // A key in single quotes: the quotes around it.
        let quoted = name_start > 0 && bytes[name_start - 1] == b'\'' && bytes.get(name_end) == Some(&b'\'');
        let before = if quoted { name_start - 1 } else { name_start };
        let after = if quoted { name_end + 1 } else { name_end };
        // What stands before the key: the line's indentation, `- `, `{` or `,`.
        let mut b = before;
        while b > 0 && blank(bytes[b - 1]) {
            b -= 1;
        }
        let led = b == 0
            || matches!(bytes[b - 1], b'\n' | b'{' | b',')
            || (bytes[b - 1] == b'-' && (b == 1 || matches!(bytes[b - 2], b' ' | b'\t' | b'\n')));
        if !led || !named(&text[name_start..name_end]) || bytes.get(after) != Some(&b':') {
            continue;
        }
        let mut v = after + 1;
        if !bytes.get(v).copied().is_some_and(blank) {
            continue;
        }
        while v < bytes.len() && blank(bytes[v]) {
            v += 1;
        }
        let (start, end) = match bytes.get(v) {
            Some(q @ (b'"' | b'\'')) => {
                let start = v + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end] != *q && bytes[end] != b'\n' {
                    end += if *q == b'"' && bytes[end] == b'\\' { 2 } else { 1 };
                }
                (start, end.min(bytes.len()))
            }
            Some(_) => {
                let mut end = v;
                while end < bytes.len()
                    && !matches!(bytes[end], b',' | b'}' | b']' | b'\n' | b'\r')
                    && !(bytes[end] == b'#' && blank(bytes[end - 1]))
                {
                    end += 1;
                }
                while end > v && blank(bytes[end - 1]) {
                    end -= 1;
                }
                (v, end)
            }
            None => continue,
        };
        let value = &text[start..end];
        let word = matches!(
            value.to_ascii_lowercase().as_str(),
            "true"
                | "false"
                | "null"
                | "~"
                | "yes"
                | "no"
                | "on"
                | "off"
                | "none"
                | "basic"
                | "bearer"
                | "header"
        );
        if end > start && !word && !value.contains('{') && !value.starts_with(['[', '|', '>', '&', '*', '!'])
        {
            out.push((start, end, code::SECRET_IN_ADDRESS));
        }
    }
    out
}

/// A control character, or one that hides or changes the direction or the joining of what
/// is read.
pub fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            u32::from(c),
            0x00AD
                | 0x061C
                | 0x115F..=0x1160
                | 0x17B4..=0x17B5
                | 0x180B..=0x180F
                | 0x200B..=0x200F
                | 0x2028..=0x202F
                | 0x2060..=0x206F
                | 0x3164
                | 0xFE00..=0xFE0F
                | 0xFEFF
                | 0xFFA0
                | 0xFFF9..=0xFFFB
                | 0x1D173..=0x1D17A
                | 0xE0000..=0xE0FFF
        )
}

fn combining(c: char) -> bool {
    matches!(
        u32::from(c),
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F
    )
}

/// Whether a text of a community item holds a look-alike or hidden character: a control
/// character, one that hides or changes direction or joining, a combining mark, or a letter
/// or digit outside ASCII that is not one of the Latin letters U+00C0 to U+024F (less ×, ÷,
/// ı, ĸ, Ł and ł).
pub fn lookalike(text: &str) -> bool {
    text.chars()
        .any(|c| hidden(c) || combining(c) || (c.is_alphanumeric() && !c.is_ascii() && !is_marked_latin(c)))
}

/// Whether a text of several words holds one of the reserved words, as a label's rules
/// find one (docs/contracts/marketplace.md, "Labels and trust").
pub fn reserved_word(text: &str) -> bool {
    holds_reserved_word(text)
}

/// The name part of an item's id made from a file's id: each `.` and `-` written as `_`.
/// None when it does not then fit the marketplace's pattern: a lower-case letter, then at
/// most 63 lower-case letters, digits and underscores.
pub fn item_name(id: &str) -> Option<String> {
    let name: String = id
        .chars()
        .map(|c| if c == '.' || c == '-' { '_' } else { c })
        .collect();
    let ok = name.len() <= 64
        && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    ok.then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(text: &str) -> Vec<(String, u32, u32, u32)> {
        marks(text)
            .into_iter()
            .map(|p| (p.code, p.line, p.column, p.length))
            .collect()
    }

    #[test]
    fn what_is_marked_and_where() {
        let text = "a: 1\n# at 192.168.1.20 and 8.8.8.8\nkey: Ab3dEf7hIj9kLm1nOp2q\n";
        assert_eq!(
            codes(text),
            [
                ("private_address".into(), 2, 6, 12),
                ("long_token".into(), 3, 6, 20),
                // A key written out under a YAML key of a secret's name.
                ("secret_in_address".into(), 3, 6, 20),
            ]
        );
        // Columns count characters, not bytes.
        assert_eq!(codes("é 10.0.0.1"), [("private_address".into(), 1, 3, 8)]);
        for (text, code) in [
            ("172.20.1.1", "private_address"),
            ("100.64.0.9", "private_address"),
            ("169.254.3.4", "private_address"),
            ("fe80::1", "private_address"),
            ("fd12:3456::7", "private_address"),
            ("aa:bb:cc:dd:ee:ff", "mac_address"),
            ("AA-BB-CC-DD-EE-01", "mac_address"),
            ("00:15:8d:00:01:a2:b3:c4", "mac_address"),
            ("ieee: 0x00158d0001a2b3c4", "mac_address"),
            ("mac=a4cf12b3c4d5", "mac_address"),
            ("00158d0001a2b3c4", "mac_address"),
            ("aabb.ccdd.ee01", "mac_address"),
            ("ann.smith@example.org", "email_address"),
            ("printer.local", "local_host_name"),
            ("nas.Home", "local_host_name"),
            ("db.internal", "local_host_name"),
            ("nas.home.arpa", "local_host_name"),
            ("pi.localdomain", "local_host_name"),
            ("fritz.box", "local_host_name"),
            ("repeater.FRITZ.BOX", "local_host_name"),
            ("/api?key=abc123", "secret_in_address"),
            ("/cm?user=admin&Password=joker", "secret_in_address"),
            ("{\"apikey\": \"d41d8cd9\"}", "secret_in_address"),
            ("{\"access_token\": 12345}", "secret_in_address"),
            ("body: {token: abc123}", "secret_in_address"),
            // text-spaces: meant
            ("    body:\n      apikey: d41d8cd9\n", "secret_in_address"),
            ("body: {'password': \"joker\", on: true}", "secret_in_address"),
            ("  - Secret: s3cr3t # the device's\n", "secret_in_address"),
        ] {
            assert!(codes(text).iter().any(|c| c.0 == code), "{text}");
        }
        // Not marked: public addresses, versions inside a longer run, short tokens, words.
        for text in [
            "8.8.8.8",
            "1.10.0.0.1",
            "172.32.0.1",
            "turn_on_the_light_now_please",
            "Ab3dEf7hIj",
            "aa:bb:cc:dd:ee",
            "aa:bb-cc:dd:ee:ff",
            "123456789012",
            "deadbeefcafe",
            "0x1234",
            "v1.2.3",
            "{host}.local",
            "user@",
            "12:30:00",
            "2001:db8::1",
            "home.arpa",
            "box",
            "/api?key={key}",
            "/api?key=",
            "/api?monkey=abc",
            "{\"apikey\": \"{api_key}\"}",
            "{\"token\": {\"$arg\": \"t\"}}",
            "{\"auth\": true}",
            "{\"keys\": \"abc\"}",
            "auth: basic",
            "auth: header",
            "  password: \"{password}\"",
            "  password: {type: string, format: password, title: Password}",
            "  password:\n    type: string", // text-spaces: meant
            "  key: \"Token {api_key}\"",
            "  token: {\"$arg\": \"t\"}",
            "  monkey: abc123",
            "  title: \"token: abc\"",
        ] {
            assert!(codes(text).is_empty(), "{text}: {:?}", codes(text));
        }
    }

    #[test]
    fn look_alike_and_reserved_words() {
        for ok in ["Café", "Wärmepumpe", "Plug 2", "°C and € and —", "Žarnica"] {
            assert!(!lookalike(ok), "{ok}");
        }
        for bad in [
            "\u{0430}pple",
            "\u{FF21}cme",
            "x\u{00B2}",
            "Pl\u{200B}ug",
            "e\u{0301}",
            "ł",
            "line\nbreak",
        ] {
            assert!(lookalike(bad), "{bad:?}");
        }
        assert!(reserved_word("Tested plug"));
        assert!(reserved_word("HomeSMplug"));
        assert!(!reserved_word("Smart home smoke detector"));
    }

    #[test]
    fn an_item_s_name_from_an_id() {
        assert_eq!(item_name("acme.plug_one").as_deref(), Some("acme_plug_one"));
        assert_eq!(item_name("porch_light").as_deref(), Some("porch_light"));
        assert_eq!(item_name("2pin.plug"), None);
        assert_eq!(item_name(&"a".repeat(65)), None);
    }
}
