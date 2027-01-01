//! Install codes: the secret printed on a device, often as a QR code, from which the trust
//! center derives the link key that one device joins with. This module reads the code from
//! untrusted text, checks its length and CRC and keeps it out of stored and returned data.
//! The key itself is derived by the radio (Ember, Z-Stack, XBee, ESPZB) or by the host stack.
//!
//! Accepted text, as documented by zigbee-herdsman's install-code helper at 4320ae9 (MIT)
//! and ZHA's QR-code helper at fc5b094 (Apache-2.0); no code copied:
//! - the code alone: hexadecimal digits, optionally grouped by spaces or dashes;
//! - an IEEE address followed by the code, separated by a space, comma or semicolon;
//! - `$`-separated fields with `Z:` (Aqara: `A:`) for the IEEE address and `I:` for the code,
//!   as printed in Zigbee 3.0 install-code QR payloads (Ubisys, Danfoss, Inovelli, Ledvance,
//!   Enbrighten, Aqara);
//! - `<ieee>|<code>` and `|<ieee>|<code>|` (Consciot, Müller-Licht, Innr, frient);
//! - Philips Hue `HUE:Z:<code> M:<ieee>…`;
//! - Bosch `RB01SG`, 34 characters, the IEEE address, `DLK` and either the code with its CRC
//!   or a 32-character device link key.
use crate::model::OperationRequest;
use age::secrecy::zeroize::Zeroizing;
use serde_json::{Value, json};

/// Longest accepted code text in bytes; printed QR payloads stay well below this.
pub const MAX_TEXT: usize = 256;
/// Install-code sizes in bytes, without the 2-byte CRC.
pub const SIZES: [usize; 4] = [6, 8, 12, 16];

pub const UNSUPPORTED: &str = "This adapter can't pair with install codes.";
pub const LONG_ONLY: &str = "This adapter accepts only 16-byte install codes, which have 36 characters including the 4 check characters.";
pub const NO_LINK_KEYS: &str = "This adapter can't use the device link key in this code. Use the device's install code instead.";
const TOO_LONG: &str = "The code is too long. Enter only the text under the QR code or the code printed on the device.";
const UNREADABLE: &str =
    "The code can't be read. Enter the code printed on the device or the text under its QR code.";
const LENGTH: &str = "The install code has the wrong length. Install codes have 16, 20, 28 or 36 characters, including the last 4 check characters.";
const CHECK: &str = "The install code's check characters don't match. Check that every character was entered correctly.";
const NO_IEEE: &str = "This code doesn't include the device's IEEE address. Enter the IEEE address printed on the device.";
const BAD_IEEE: &str =
    "The IEEE address must have 16 characters from 0-9 and a-f, such as 00124b0001234567.";
const MISMATCH: &str = "The IEEE address doesn't match the one in the code.";

/// What the device's join key comes from.
#[derive(Clone, PartialEq, Eq)]
pub enum Secret {
    /// An install code followed by its CRC: 8, 10, 14 or 18 bytes.
    Code(Zeroizing<Vec<u8>>),
    /// A device link key printed instead of an install code (Bosch "DLK").
    Key(Zeroizing<[u8; 16]>),
}

/// One device's install code. `Debug` never shows the code.
#[derive(Clone, PartialEq, Eq)]
pub struct InstallCode {
    pub ieee: u64,
    pub secret: Secret,
}
impl std::fmt::Debug for InstallCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstallCode")
            .field("ieee", &self.ieee_text())
            .field("secret", &"<redacted>")
            .finish()
    }
}
impl InstallCode {
    pub fn ieee_text(&self) -> String {
        format!("0x{:016x}", self.ieee)
    }
    /// The code's size in bytes without its CRC; `None` for a device link key.
    pub fn size(&self) -> Option<usize> {
        match &self.secret {
            Secret::Code(code) => Some(code.len().saturating_sub(2)),
            Secret::Key(_) => None,
        }
    }
    /// The copy the admitted pairing request hands to the radio: the IEEE address and either
    /// the code with its CRC or the device link key, in lowercase hexadecimal.
    pub fn wire(&self) -> Value {
        match &self.secret {
            Secret::Code(code) => json!({"ieee":self.ieee_text(),"code":hex::encode(&code[..])}),
            Secret::Key(key) => json!({"ieee":self.ieee_text(),"key":hex::encode(&key[..])}),
        }
    }
    /// Read the radio's copy back; anything else, including a code whose CRC does not
    /// match, is `None`.
    pub fn from_wire(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let ieee = parse_ieee(object.get("ieee")?.as_str()?)?;
        let secret = match (object.get("code"), object.get("key"), object.len()) {
            (Some(code), None, 2) => {
                let code = Zeroizing::new(hex::decode(code.as_str()?).ok()?);
                check(&code).ok()?;
                Secret::Code(code)
            }
            (None, Some(key), 2) => {
                let bytes = Zeroizing::new(hex::decode(key.as_str()?).ok()?);
                let key: [u8; 16] = bytes.as_slice().try_into().ok()?;
                Secret::Key(Zeroizing::new(key))
            }
            _ => return None,
        };
        Some(Self { ieee, secret })
    }
}

/// The Zigbee install-code CRC: CRC-16 with polynomial x^16+x^12+x^5+1, reflected, initial
/// value 0xFFFF and final XOR 0xFFFF (CRC-16/X-25). Codes carry it little-endian.
pub fn crc(data: &[u8]) -> u16 {
    let mut value = 0xffffu16;
    for byte in data {
        value ^= u16::from(*byte);
        for _ in 0..8 {
            value = if value & 1 != 0 {
                (value >> 1) ^ 0x8408
            } else {
                value >> 1
            };
        }
    }
    !value
}

/// Check a code followed by its CRC: one of the four sizes and a matching CRC.
pub fn check(code: &[u8]) -> Result<(), &'static str> {
    let Some(size) = code.len().checked_sub(2).filter(|s| SIZES.contains(s)) else {
        return Err(LENGTH);
    };
    if crc(&code[..size]).to_le_bytes()[..] != code[size..] {
        return Err(CHECK);
    }
    Ok(())
}

/// An IEEE address written as 16 hexadecimal digits, optionally after `0x`, or as eight
/// colon- or dash-separated pairs. All-zero and all-one addresses are refused.
pub fn parse_ieee(text: &str) -> Option<u64> {
    let text = text.trim();
    let paired = text.len() == 23 && text.bytes().enumerate().all(|(i, b)| pair(i, b));
    let digits: String = if paired {
        text.chars().filter(char::is_ascii_hexdigit).collect()
    } else {
        text.strip_prefix("0x")
            .or_else(|| text.strip_prefix("0X"))
            .unwrap_or(text)
            .to_owned()
    };
    if digits.len() != 16 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(&digits, 16)
        .ok()
        .filter(|v| *v != 0 && *v != u64::MAX)
}
/// Characters of an address written as separated pairs, such as `00:12:4b:…`.
fn pair(index: usize, byte: u8) -> bool {
    if index % 3 == 2 {
        matches!(byte, b':' | b'-')
    } else {
        byte.is_ascii_hexdigit()
    }
}

/// Hexadecimal digits grouped by spaces or dashes, as codes are printed, into bytes.
fn digits(text: &str) -> Result<Zeroizing<Vec<u8>>, &'static str> {
    let mut compact = Zeroizing::new(String::with_capacity(text.len()));
    for c in text.chars() {
        match c {
            ' ' | '\t' | '-' => {}
            c if c.is_ascii_hexdigit() => compact.push(c),
            _ => return Err(UNREADABLE),
        }
    }
    if !compact.len().is_multiple_of(2) {
        return Err(LENGTH);
    }
    hex::decode(compact.as_bytes())
        .map(Zeroizing::new)
        .map_err(|_| UNREADABLE)
}
fn code(text: &str) -> Result<Secret, &'static str> {
    let bytes = digits(text)?;
    check(&bytes)?;
    Ok(Secret::Code(bytes))
}

type Found = (Option<u64>, Secret);
/// The IEEE address and code a known label format names; `None` when the text has none.
fn labelled(text: &str) -> Option<Result<Found, &'static str>> {
    if let Some(rest) = text.strip_prefix("RB01SG") {
        return Some(bosch(rest));
    }
    if let Some(rest) = text.strip_prefix("HUE:Z:") {
        return Some(hue(rest));
    }
    if text.contains('$') {
        return Some(fields(text));
    }
    if text.contains('|') {
        return Some(piped(text));
    }
    None
}
/// Bosch: 34 characters of product data, the IEEE address, `DLK`, then the code with its
/// CRC or a 16-byte device link key.
fn bosch(rest: &str) -> Result<Found, &'static str> {
    if !rest.is_ascii() || rest.len() < 34 + 16 + 3 {
        return Err(UNREADABLE);
    }
    let ieee = parse_ieee(&rest[34..50]).ok_or(BAD_IEEE)?;
    let value = rest[50..].strip_prefix("DLK").ok_or(UNREADABLE)?;
    if value.len() == 32 {
        let bytes = digits(value)?;
        let key: [u8; 16] = bytes.as_slice().try_into().map_err(|_| UNREADABLE)?;
        return Ok((Some(ieee), Secret::Key(Zeroizing::new(key))));
    }
    Ok((Some(ieee), code(value)?))
}
/// Philips Hue: the code, then ` M:` and the IEEE address, then further fields.
fn hue(rest: &str) -> Result<Found, &'static str> {
    let (install, tail) = rest.split_once(" M:").ok_or(UNREADABLE)?;
    let ieee = tail.get(..16).and_then(parse_ieee).ok_or(BAD_IEEE)?;
    Ok((Some(ieee), code(install)?))
}
/// `$`-separated `key:value` fields: `Z` or `A` holds the IEEE address and `I` the code.
fn fields(text: &str) -> Result<Found, &'static str> {
    let (mut address, mut install) = (None, None);
    for field in text.split('$') {
        match field.split_once(':') {
            Some(("Z" | "A", value)) if address.is_none() => address = Some(value),
            Some(("I", value)) => install = Some(value),
            _ => {}
        }
    }
    let ieee = match address {
        Some(value) => Some(parse_ieee(value).ok_or(BAD_IEEE)?),
        None => None,
    };
    Ok((ieee, code(install.ok_or(UNREADABLE)?)?))
}
/// `<ieee>|<code>`, optionally enclosed in `|`.
fn piped(text: &str) -> Result<Found, &'static str> {
    let inner = text.strip_prefix('|').unwrap_or(text);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let (address, install) = inner.split_once('|').ok_or(UNREADABLE)?;
    if install.contains('|') {
        return Err(UNREADABLE);
    }
    Ok((Some(parse_ieee(address).ok_or(BAD_IEEE)?), code(install)?))
}
/// An IEEE address at the start of the text, followed by a separator, and the remaining text.
fn leading_ieee(text: &str) -> Option<(u64, &str)> {
    const SEPARATORS: [char; 4] = [' ', '\t', ',', ';'];
    // `0x` and 16 digits, eight separated pairs, or 16 digits.
    [18usize, 23, 16].into_iter().find_map(|length| {
        let tail = text.get(length..)?;
        if !tail.starts_with(SEPARATORS) {
            return None;
        }
        let ieee = parse_ieee(&text[..length])?;
        Some((ieee, tail.trim_start_matches(SEPARATORS)))
    })
}

/// Read an install code from untrusted text, with the IEEE address given separately when the
/// text does not contain it. Errors are plain messages that never repeat the input.
pub fn parse(text: &str, ieee: Option<&str>) -> Result<InstallCode, &'static str> {
    if text.len() > MAX_TEXT {
        return Err(TOO_LONG);
    }
    // Scanned payloads may end in a line break; control characters other than tabs are not
    // code text.
    let text = text.trim();
    if text.chars().any(|c| c.is_control() && c != '\t') {
        return Err(UNREADABLE);
    }
    let given = match ieee.map(str::trim).filter(|v| !v.is_empty()) {
        Some(value) => Some(parse_ieee(value).ok_or(BAD_IEEE)?),
        None => None,
    };
    let (found, secret) = match labelled(text) {
        Some(result) => result?,
        None => match code(text) {
            Ok(secret) => (None, secret),
            Err(error) => match leading_ieee(text) {
                Some((address, rest)) => (Some(address), code(rest)?),
                None => return Err(error),
            },
        },
    };
    let ieee = match (found, given) {
        (Some(found), Some(given)) if found != given => return Err(MISMATCH),
        (Some(address), _) | (None, Some(address)) => address,
        (None, None) => return Err(NO_IEEE),
    };
    Ok(InstallCode { ieee, secret })
}

/// A digest of code input under a key that exists only in this process: equal input gives
/// an equal digest for retry detection, but a stored digest cannot confirm a guessed code.
pub fn digest(value: &Value) -> String {
    use sha2::{Digest, Sha256};
    use std::sync::OnceLock;
    static KEY: OnceLock<[u8; 32]> = OnceLock::new();
    let key = KEY.get_or_init(rand::random);
    let text = Zeroizing::new(value.to_string());
    hex::encode(
        Sha256::new()
            .chain_update(key)
            .chain_update(text.as_bytes())
            .finalize(),
    )
}
/// The request with its install code replaced by [`digest`], for the stored idempotency
/// hash; `None` when the request carries no code.
pub fn conceal(request: &OperationRequest) -> Option<OperationRequest> {
    let code = request.arguments.get("install_code")?.get("code")?;
    if request.action != "network.permit_join" {
        return None;
    }
    let digest = digest(code);
    let mut concealed = request.clone();
    concealed.arguments["install_code"]["code"] = json!(digest);
    Some(concealed)
}
/// The copy of a pairing request that may be stored: the install code reduced to the
/// device's IEEE address, when the code can be read.
pub fn redact(request: &OperationRequest) -> OperationRequest {
    let mut stored = request.clone();
    if request.action == "network.permit_join"
        && let Some(install) = stored.arguments.get_mut("install_code")
    {
        let code = install["code"].as_str().unwrap_or("");
        let ieee = parse(code, install["ieee"].as_str())
            .ok()
            .map(|code| code.ieee_text());
        *install = json!({"ieee":ieee});
    }
    stored
}
/// Whether a stored pairing request had its install code removed by [`redact`].
pub fn redacted(request: &OperationRequest) -> bool {
    request
        .arguments
        .get("install_code")
        .is_some_and(|install| install.get("code").is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The widely published install-code example: code, CRC C3B5, derived key
    /// 66B6900981E1EE3CA4206B6B861C02BB.
    const CODE: &str = "83FED3407A939723A5C639B26916D505";
    const WITH_CRC: &str = "83FED3407A939723A5C639B26916D505C3B5";
    const WRONG_CRC: &str = "83FED3407A939723A5C639B26916D505C3B4";
    const DEVICE: &str = "00124b00aabbccdd";
    const IEEE: u64 = 0x0012_4b00_aabb_ccdd;

    fn bytes(text: &str) -> Vec<u8> {
        hex::decode(text).unwrap()
    }
    fn code_of(parsed: &InstallCode) -> Vec<u8> {
        match &parsed.secret {
            Secret::Code(code) => code.to_vec(),
            Secret::Key(_) => panic!("expected an install code"),
        }
    }

    #[test]
    fn crc_matches_the_check_value_and_the_published_example() {
        assert_eq!(crc(b"123456789"), 0x906e);
        assert_eq!(crc(&bytes(CODE)).to_le_bytes(), [0xc3, 0xb5]);
        assert_eq!(check(&bytes(WITH_CRC)), Ok(()));
        // Codes of every size, with their CRC.
        for code in [
            "1122334455665A60",
            "11223344556677884AF7",
            "112233445566778899AABBCC518F",
            "17D1856872570CEB7ACB53030C5D6DA368B1",
        ] {
            assert_eq!(check(&bytes(code)), Ok(()), "{code}");
        }
        assert_eq!(check(&bytes(WRONG_CRC)), Err(CHECK));
        assert_eq!(check(&bytes(CODE)), Err(LENGTH));
        let longer = bytes(&format!("{WITH_CRC}00"));
        assert_eq!(check(&longer), Err(LENGTH));
        assert_eq!(check(&[]), Err(LENGTH));
    }

    #[cfg(feature = "radio-zhs")]
    #[test]
    fn the_host_stack_derives_the_published_link_key() {
        let parsed = parse(WITH_CRC, Some(DEVICE)).unwrap();
        let key = zigbee_host_stack::security::install_code_key(&code_of(&parsed));
        assert_eq!(key.to_vec(), bytes("66B6900981E1EE3CA4206B6B861C02BB"));
    }

    #[test]
    fn plain_codes_and_ieee_pairs_are_read() {
        let printed = "83fe d340 7a93 9723-a5c6 39b2 6916 d505 c3b5\n";
        let separate = parse(printed, Some("00:12:4b:00:aa:bb:cc:dd")).unwrap();
        assert_eq!(separate.ieee, IEEE);
        assert_eq!(code_of(&separate), bytes(WITH_CRC));
        assert_eq!(separate.size(), Some(16));
        for text in [
            format!("0x00124b00aabbccdd {WITH_CRC}"),
            format!("00:12:4B:00:AA:BB:CC:DD, {WITH_CRC}"),
            format!("00124B00AABBCCDD;{WITH_CRC}"),
            format!("00124b00aabbccdd\t{WITH_CRC}"),
        ] {
            let pair = parse(&text, None).unwrap();
            assert_eq!(pair, separate, "{text}");
        }
        let short = parse("1122334455665A60", Some("0x00124b00aabbccdd")).unwrap();
        assert_eq!(short.size(), Some(6));
    }

    #[test]
    fn qr_payloads_of_common_labels_are_read() {
        let expected = parse(WITH_CRC, Some(DEVICE)).unwrap();
        let padding = "0".repeat(34);
        for text in [
            format!("Z:00124B00AABBCCDD$I:{WITH_CRC}"),
            format!("MT:1234$Z:00124B00AABBCCDD$I:{WITH_CRC}$D:2024"),
            format!("G$M:lumi.sensor_magnet$A:00124B00AABBCCDD$I:{WITH_CRC}"),
            format!("00124B00AABBCCDD|{WITH_CRC}"),
            format!("|00124B00AABBCCDD|{WITH_CRC}|"),
            format!("HUE:Z:{WITH_CRC} M:00124B00AABBCCDD D:LWB010"),
            format!("RB01SG{padding}00124B00AABBCCDDDLK{WITH_CRC}"),
        ] {
            assert_eq!(parse(&text, None).unwrap(), expected, "{text}");
        }
        // A matching separate IEEE address is accepted, a different one is not.
        let text = format!("Z:00124B00AABBCCDD$I:{WITH_CRC}");
        let given = parse(&text, Some("0x00124b00aabbccdd"));
        assert_eq!(given.unwrap(), expected);
        let other = parse(&text, Some("0x00124b00aabbccde"));
        assert_eq!(other, Err(MISMATCH));
        // A label without the address takes the separate one.
        let fields = format!("M:x$I:{WITH_CRC}");
        assert_eq!(parse(&fields, Some(DEVICE)).unwrap(), expected);
        // Bosch labels may carry a device link key instead of an install code.
        let key = "66B6900981E1EE3CA4206B6B861C02BB";
        let label = format!("RB01SG{padding}00124B00AABBCCDDDLK{key}");
        let bosch = parse(&label, None).unwrap();
        assert_eq!(bosch.ieee, IEEE);
        assert_eq!(bosch.size(), None);
        assert!(matches!(&bosch.secret, Secret::Key(k) if k[..] == bytes(key)[..]));
    }

    #[test]
    fn bad_input_gets_a_plain_message() {
        let ieee = Some(DEVICE);
        assert_eq!(parse(WRONG_CRC, ieee), Err(CHECK));
        assert_eq!(parse(CODE, ieee), Err(LENGTH));
        assert_eq!(parse(&WITH_CRC[1..], ieee), Err(LENGTH));
        assert_eq!(parse(WITH_CRC, None), Err(NO_IEEE));
        assert_eq!(parse(WITH_CRC, Some("00124b00aabbcc")), Err(BAD_IEEE));
        assert_eq!(parse(WITH_CRC, Some("0000000000000000")), Err(BAD_IEEE));
        assert_eq!(parse("Z:00124B00AABBCC$I:00", None), Err(BAD_IEEE));
        assert_eq!(parse("not a code", ieee), Err(UNREADABLE));
        assert_eq!(parse("83FE\u{7}D340", ieee), Err(UNREADABLE));
        assert_eq!(parse("Z:00124B00AABBCCDD$X:1", None), Err(UNREADABLE));
        assert_eq!(parse(&"0".repeat(MAX_TEXT + 1), ieee), Err(TOO_LONG));
    }

    #[test]
    fn the_radio_copy_round_trips_and_debug_output_hides_the_code() {
        let parsed = parse(WITH_CRC, Some(DEVICE)).unwrap();
        let wire = parsed.wire();
        let lower = WITH_CRC.to_lowercase();
        assert_eq!(wire, json!({"ieee":"0x00124b00aabbccdd","code":lower}));
        assert_eq!(InstallCode::from_wire(&wire), Some(parsed.clone()));
        let shown = format!("{parsed:?}");
        assert!(shown.contains("0x00124b00aabbccdd"));
        assert!(!shown.to_lowercase().contains("83fed340"));
        // A changed CRC, an extra field or a short key is refused.
        let mut bad = wire.clone();
        bad["code"] = json!(WRONG_CRC.to_lowercase());
        assert_eq!(InstallCode::from_wire(&bad), None);
        let mut extra = wire.clone();
        extra["key"] = json!("00");
        assert_eq!(InstallCode::from_wire(&extra), None);
        let key = json!({"ieee":"0x00124b00aabbccdd","key":"66b6900981e1ee3ca4206b6b861c02bb"});
        assert_eq!(InstallCode::from_wire(&key).unwrap().size(), None);
        let short = json!({"ieee":"0x00124b00aabbccdd","key":"66b6"});
        assert_eq!(InstallCode::from_wire(&short), None);
    }

    #[test]
    fn stored_copies_keep_only_the_ieee_address() {
        let label = format!("Z:00124B00AABBCCDD$I:{WITH_CRC}");
        let request: OperationRequest = serde_json::from_value(json!({
            "request_id":"6f4c2b0e-7f43-4a51-9a4e-5b2d1c0e9a11",
            "admit_before":"2026-10-06T00:00:00Z",
            "target":{"kind":"network","id":"fdc49662-98a4-47ed-a3ed-8dbd045c3e2d"},
            "action":"network.permit_join","arguments":{"seconds":60,"install_code":{"code":label}}
        }))
        .unwrap();
        let concealed = conceal(&request).unwrap();
        let text = serde_json::to_string(&concealed).unwrap();
        assert!(!text.contains(WITH_CRC));
        // The same code gives the same digest; another code a different one.
        assert_eq!(conceal(&request).unwrap().arguments, concealed.arguments);
        let mut other = request.clone();
        other.arguments["install_code"]["code"] = json!(WRONG_CRC);
        assert_ne!(conceal(&other).unwrap().arguments, concealed.arguments);
        let stored = redact(&request);
        let expected = json!({"seconds":60,"install_code":{"ieee":"0x00124b00aabbccdd"}});
        assert_eq!(stored.arguments, expected);
        assert!(redacted(&stored) && !redacted(&request));
        let mut unreadable = request.clone();
        unreadable.arguments["install_code"] = json!({"code":"x"});
        let kept = redact(&unreadable).arguments["install_code"].clone();
        assert_eq!(kept, json!({"ieee":null}));
        let mut plain = request.clone();
        plain.arguments = json!({"seconds":60});
        assert!(conceal(&plain).is_none());
        assert_eq!(redact(&plain).arguments, plain.arguments);
    }
}
