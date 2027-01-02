//! Seeded mutation properties for the parsers of untrusted input: radio and coordinator
//! frames, device payloads and their converters, host-stack MAC/NWK/APS frames, backups and
//! archives, configuration and profile text.
//!
//! The property every target shares: whatever the bytes, the parser returns a value or an
//! error, never panics, finishes within its time bound on a thread with the daemon's 2 MiB
//! stack, and keeps its output within what its input can describe. Inputs are mutations of
//! valid seeds (bit flips, interesting values, truncation, insertion, duplication, length
//! fields) and random bytes; JSON inputs also get structural mutations. Every case derives
//! from a fixed seed, so a failure names the case and input that reproduce it.
use super::*;
use rand::{Rng, SeedableRng, rngs::StdRng};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    time::Duration as Elapsed,
};

const CASES: usize = 10_000;
/// The longest any one target may take for all its cases on a debug build.
const BOUND: Elapsed = Elapsed::from_secs(240);
const INTERESTING: [u8; 8] = [0x00, 0x01, 0x02, 0x7f, 0x80, 0xfe, 0xff, 0x20];

fn insert(out: &mut Vec<u8>, at: usize, bytes: &[u8]) {
    let tail = out.split_off(at);
    out.extend_from_slice(bytes);
    out.extend(tail);
}
/// FNV-1a: each target's cases come from a seed of its own name.
fn seed_of(name: &str) -> u64 {
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}
struct Mutator(StdRng);
impl Mutator {
    fn new(name: &str) -> Self {
        Self(StdRng::seed_from_u64(seed_of(name)))
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { self.0.random_range(0..n) }
    }
    fn random(&mut self, max: usize) -> Vec<u8> {
        let length = self.below(max + 1);
        (0..length).map(|_| self.0.random()).collect()
    }
    /// One to four mutations of `seed`, at most `limit` bytes long.
    fn bytes(&mut self, seed: &[u8], limit: usize) -> Vec<u8> {
        let mut out = seed.to_vec();
        for _ in 0..1 + self.below(4) {
            let at = self.below(out.len() + 1);
            match self.below(9) {
                0 if !out.is_empty() => {
                    let i = self.below(out.len());
                    out[i] ^= 1 << self.below(8);
                }
                1 if !out.is_empty() => {
                    let i = self.below(out.len());
                    out[i] = INTERESTING[self.below(INTERESTING.len())];
                }
                2 => out.truncate(at),
                3 => {
                    let extra = self.random(8);
                    insert(&mut out, at, &extra);
                }
                4 if !out.is_empty() => {
                    let end = (at + 1 + self.below(16)).min(out.len());
                    out.drain(at.min(end)..end);
                }
                5 if !out.is_empty() => {
                    let start = self.below(out.len());
                    let end = (start + 1 + self.below(32)).min(out.len());
                    let chunk = out[start..end].to_vec();
                    for _ in 0..1 + self.below(4) {
                        insert(&mut out, at, &chunk);
                    }
                }
                6 if out.len() >= 2 => {
                    // Length and count fields: little or big endian extremes.
                    let i = self.below(out.len() - 1);
                    let value: u16 =
                        [0, 1, 0x7fff, 0x8000, 0xffff, out.len() as u16 + 1][self.below(6)];
                    let bytes = if self.0.random() {
                        value.to_le_bytes()
                    } else {
                        value.to_be_bytes()
                    };
                    out[i..i + 2].copy_from_slice(&bytes);
                }
                7 => out = self.random(64),
                _ => {
                    let extra: u8 = self.0.random();
                    out.insert(at, extra);
                }
            }
        }
        out.truncate(limit);
        out
    }
    /// Text mutation: byte mutations kept as valid UTF-8 plus line and token edits.
    fn text(&mut self, seed: &str, limit: usize) -> String {
        if self.0.random_ratio(1, 3) {
            let mut lines: Vec<String> = seed.lines().map(str::to_owned).collect();
            const TOKENS: [&str; 12] = [
                "[[", "]]", "[", "]", "{", "}", "=", "\"", "'''", "\\u", "0x", "é",
            ];
            for _ in 0..1 + self.below(3) {
                let at = self.below(lines.len() + 1);
                match self.below(4) {
                    0 if !lines.is_empty() => {
                        lines.remove(at.min(lines.len() - 1));
                    }
                    1 if !lines.is_empty() => {
                        let line = lines[at.min(lines.len() - 1)].clone();
                        lines.insert(at, line);
                    }
                    2 if !lines.is_empty() => {
                        let i = at.min(lines.len() - 1);
                        let token = TOKENS[self.below(TOKENS.len())];
                        let position = self.below(lines[i].len() + 1);
                        if lines[i].is_char_boundary(position) {
                            lines[i].insert_str(position, token);
                        }
                    }
                    _ => {
                        let token = TOKENS[self.below(TOKENS.len())];
                        lines.insert(at, format!("{token}key{token} = {token}"));
                    }
                }
            }
            let mut text = lines.join("\n");
            let mut end = limit.min(text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            return text;
        }
        String::from_utf8_lossy(&self.bytes(seed.as_bytes(), limit)).into_owned()
    }
    /// A structural mutation of a JSON document: replaced, removed or repeated members and
    /// values of the wrong type, size or nesting.
    fn json(&mut self, seed: &Value) -> Value {
        let mut value = seed.clone();
        for _ in 0..1 + self.below(3) {
            self.json_node(&mut value, 0);
        }
        value
    }
    fn json_node(&mut self, value: &mut Value, depth: usize) {
        let children = match value {
            Value::Object(map) => map.len(),
            Value::Array(items) => items.len(),
            _ => 0,
        };
        if children > 0 && depth < 8 && self.0.random_ratio(3, 4) {
            let index = self.below(children);
            match value {
                Value::Object(map) => {
                    let key = map.keys().nth(index).cloned().unwrap();
                    if self.0.random_ratio(1, 6) {
                        map.remove(&key);
                    } else {
                        self.json_node(map.get_mut(&key).unwrap(), depth + 1);
                    }
                }
                Value::Array(items) => {
                    if self.0.random_ratio(1, 6) {
                        let item = items[index].clone();
                        for _ in 0..self.below(64) {
                            items.push(item.clone());
                        }
                    } else {
                        self.json_node(&mut items[index], depth + 1);
                    }
                }
                _ => unreachable!(),
            }
            return;
        }
        let replacement = match self.below(14) {
            0 => Value::Null,
            1 => json!(self.0.random::<bool>()),
            2 => json!(u64::MAX),
            3 => json!(-1),
            4 => json!(1e308),
            5 => json!(0.5),
            6 => json!(""),
            7 => json!("é".repeat(1 + self.below(300))),
            8 => json!(hex::encode(self.random(40))),
            9 => json!({}),
            10 => json!([]),
            11 => {
                let mut deep = json!(0);
                for _ in 0..1 + self.below(200) {
                    deep = json!([deep]);
                }
                deep
            }
            12 => json!(self.0.random::<u32>()),
            _ => match &*value {
                Value::String(text) => json!(self.text(text, 256)),
                other => json!(other.to_string()),
            },
        };
        *value = replacement;
    }
}

/// Run `work` on a thread with the daemon's 2 MiB stack and fail when it does not finish
/// within the bound: a hang fails the test instead of stalling the suite.
fn bounded(name: &'static str, work: impl FnOnce() + Send + 'static) {
    let (done, finished) = std::sync::mpsc::channel();
    let worker = std::thread::Builder::new()
        .name(name.into())
        .stack_size(2 << 20)
        .spawn(move || {
            work();
            done.send(()).expect("the watchdog waits for the result");
        })
        .unwrap();
    match finished.recv_timeout(BOUND) {
        Ok(()) => worker.join().unwrap(),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            std::panic::resume_unwind(worker.join().unwrap_err())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            panic!("{name}: the parser did not finish its cases within {BOUND:?}")
        }
    }
}
fn message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}
/// `CASES` inputs from `next`, each checked by `check`; a panic names its case and input.
fn property<I: std::fmt::Debug>(
    name: &'static str,
    cases: usize,
    mut next: impl FnMut(&mut Mutator, usize) -> I,
    mut check: impl FnMut(&I),
) {
    let mut mutator = Mutator::new(name);
    for case in 0..cases {
        let input = next(&mut mutator, case);
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| check(&input))) {
            panic!(
                "{name}: case {case} panicked ({}) on input {input:?}",
                message(panic.as_ref())
            );
        }
    }
}
/// A mutation of one of `seeds`, or random bytes for one case in eight.
fn pick(m: &mut Mutator, case: usize, seeds: &[Vec<u8>], limit: usize) -> Vec<u8> {
    if case % 8 == 7 || seeds.is_empty() {
        m.random(limit.min(512))
    } else {
        m.bytes(&seeds[case % seeds.len()], limit)
    }
}
#[derive(Debug)]
struct Hex(Vec<u8>);
impl Hex {
    fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

#[test]
fn zcl_frames_and_their_attribute_records_never_panic_and_stay_bounded() {
    bounded("zcl", || {
        let seeds = vec![
            // Report attributes: int16 temperature.
            vec![0x18, 0x01, 0x0a, 0x00, 0x00, 0x29, 0x10, 0x09],
            // Read attributes response: status, character string.
            vec![
                0x18, 0x02, 0x01, 0x04, 0x00, 0x00, 0x42, 0x04, b'L', b'U', b'M', b'I',
            ],
            // Discover attributes response.
            vec![0x18, 0x03, 0x0d, 0x01, 0x00, 0x00, 0x20, 0x01, 0x00, 0x21],
            // Discover commands response.
            vec![0x18, 0x04, 0x12, 0x01, 0x00, 0x01, 0x02],
            // Manufacturer-specific report: octet string.
            vec![
                0x1c, 0x5f, 0x11, 0x05, 0x0a, 0xf7, 0xff, 0x41, 0x05, 1, 2, 3, 4, 5,
            ],
            // Array of uint8 and a structure.
            vec![0x18, 0x06, 0x0a, 0x01, 0x00, 0x48, 0x20, 0x02, 0x00, 1, 2],
            vec![
                0x18, 0x07, 0x0a, 0x02, 0x00, 0x4c, 0x02, 0x00, 0x20, 5, 0x21, 1, 0,
            ],
            // Long character string, float, 48-bit integer and a cluster command.
            vec![
                0x18, 0x08, 0x0a, 0x05, 0x00, 0x44, 0x03, 0x00, b'a', b'b', b'c',
            ],
            vec![0x18, 0x09, 0x0a, 0x00, 0x00, 0x39, 0x00, 0x00, 0x80, 0x3f],
            vec![0x18, 0x0a, 0x0a, 0x00, 0x00, 0x2d, 1, 2, 3, 4, 5, 6],
            vec![0x01, 0x0b, 0x02],
        ];
        for seed in &seeds {
            assert!(
                zeesm::backends::zcl::parse(seed).is_ok(),
                "seed {seed:02x?}"
            );
        }
        property(
            "zcl",
            CASES * 2,
            |m, case| Hex::new(pick(m, case, &seeds, 300)),
            |input| {
                let Ok(packet) = zeesm::backends::zcl::parse(&input.0) else {
                    return;
                };
                let bound = input.0.len();
                for cluster in [0x0000, 0x0006, 0x0402, 0x0702, 0x0b04, 0xfcc0, 0xef00] {
                    if let Ok(values) =
                        zeesm::backends::zcl::observation_attributes(cluster, &packet)
                    {
                        assert!(values.len() <= bound);
                        for (attribute, value) in &values {
                            let _ = zeesm::zcl_types::decode(cluster, *attribute, value);
                        }
                    }
                }
                if let Ok(values) = zeesm::backends::zcl::attributes(&packet) {
                    assert!(values.len() <= bound);
                }
                if let Ok(values) = zeesm::backends::zcl::typed_attributes(&packet) {
                    assert!(values.len() <= bound);
                }
                if let Ok(values) = zeesm::backends::zcl::read_statuses(&packet) {
                    assert!(values.len() <= bound);
                }
                if let Ok(values) = zeesm::backends::zcl::identity_bytes(&packet) {
                    assert!(values.values().map(Vec::len).sum::<usize>() <= bound);
                }
                if let Ok((_, values)) = zeesm::backends::zcl::discovered_attributes(&packet) {
                    assert!(values.len() <= bound);
                }
                if let Ok((_, values)) = zeesm::backends::zcl::discovered_commands(&packet) {
                    assert!(values.len() <= bound);
                }
                let _ = zeesm::support::Zcl::parse(&input.0);
            },
        );
    });
}

#[test]
fn tuya_datapoints_and_every_imported_converter_never_panic() {
    bounded("tuya", || {
        let seeds = vec![
            vec![0x00, 0x01, 0x01, 0x01, 0x00, 0x01, 0x01],
            vec![0x00, 0x02, 0x02, 0x02, 0x00, 0x04, 0x00, 0x00, 0x01, 0x10],
            vec![0x00, 0x03, 0x03, 0x03, 0x00, 0x03, b'a', b'b', b'c'],
            vec![0x00, 0x04, 0x04, 0x04, 0x00, 0x01, 0x02],
            vec![0x00, 0x05, 0x05, 0x05, 0x00, 0x02, 0x01, 0x80],
            vec![0x00, 0x06, 0x06, 0x00, 0x00, 0x08, 1, 2, 3, 4, 5, 6, 7, 8],
            vec![
                0x00, 0x07, 0x01, 0x01, 0x00, 0x01, 0x00, 0x02, 0x02, 0x00, 0x04, 0xff, 0xff, 0xff,
                0xf6,
            ],
        ];
        let devices = zeesm::tuya::devices();
        for seed in &seeds {
            assert!(
                !zeesm::tuya::parse(seed).unwrap().is_empty(),
                "seed {seed:02x?}"
            );
        }
        property(
            "tuya",
            CASES * 2,
            |m, case| (Hex::new(pick(m, case, &seeds, 400)), m.below(devices.len())),
            |(input, device)| {
                use zeesm::tuya::DatapointExt;
                let Ok(datapoints) = zeesm::tuya::parse(&input.0) else {
                    return;
                };
                assert!(datapoints.len() <= 32);
                let device = &devices[*device];
                for (dp, value) in &datapoints {
                    for datapoint in device.datapoints.get() {
                        if datapoint.dp == *dp || *dp % 4 == 0 {
                            let _ = datapoint.decode_all(value);
                            let _ = datapoint.decode(value);
                        }
                    }
                }
            },
        );
    });
}

#[test]
fn manufacturer_attribute_converters_never_panic_on_device_values() {
    bounded("vendor", || {
        let fingerprints = zeesm::vendor::fingerprints();
        let w100 = {
            let text = "P0_M1_T22.5_S2_D0";
            let mut frame = vec![
                0xaa,
                0x71,
                0x1f,
                0x44,
                0,
                0,
                0x05,
                0x41,
                0x1c,
                0x08,
                0x44,
                text.len() as u8,
            ];
            frame.extend(text.as_bytes());
            frame
        };
        // Xiaomi's attribute-report TLV: tag, type, value.
        let tlv = vec![
            0x01, 0x21, 0xd1, 0x0b, 0x03, 0x28, 0x1e, 0x05, 0x21, 0x01, 0x00, 0x64, 0x10, 0x01,
        ];
        let seeds = vec![w100, tlv];
        property(
            "vendor",
            CASES * 2,
            |m, case| {
                let bytes = pick(m, case, &seeds, 200);
                let (model, manufacturer, _) = &fingerprints[m.below(fingerprints.len())];
                let value = match m.below(6) {
                    0 => json!({"hex": hex::encode(&bytes)}),
                    1 => json!(m.0.random::<i64>()),
                    2 => json!(m.0.random::<f64>() * 1e6),
                    3 => json!(m.0.random::<bool>()),
                    4 => json!(String::from_utf8_lossy(&bytes)),
                    _ => json!(bytes),
                };
                let attribute: u16 = [0x00f7, 0xfff2, 0x0005, 0x0247, 0x0000, 0xff01][m.below(6)];
                (
                    model.get(),
                    manufacturer.get(),
                    attribute,
                    value,
                    Hex::new(bytes),
                )
            },
            |(model, manufacturer, attribute, value, bytes)| {
                let _ = zeesm::vendor::tlv(&bytes.0);
                let Some(vendor) = zeesm::vendor::matching(manufacturer, model) else {
                    return;
                };
                for cluster in [0xfcc0, 0x0000, 0xfc11, 0x0b04] {
                    let _ = vendor.decode(1, cluster, *attribute, value);
                }
                let lumi = zeesm::vendor::matching("LUMI", "lumi.sensor_ht.agl001").unwrap();
                let _ = lumi.decode(
                    1,
                    0xfcc0,
                    *attribute,
                    &json!({"hex": hex::encode(&bytes.0)}),
                );
            },
        );
    });
}

#[test]
fn green_power_and_button_payloads_never_panic() {
    bounded("green-power", || {
        let primitives = [
            zeesm::green_power::PRIMITIVE,
            zeesm::green_power::ENOCEAN_PTM216Z.primitive,
            "unknown",
        ];
        let seeds = vec![
            vec![0x22],
            vec![105, 5],
            // GP Notification and Commissioning Notification ZCL frames from a proxy.
            vec![
                0x11, 0x01, 0x00, 0x00, 0x00, 0x34, 0x12, 0x70, 0x01, 1, 0, 0, 0, 0x22, 0x00,
            ],
            vec![
                0x11, 0x02, 0x04, 0x08, 0x00, 0x34, 0x12, 0x70, 0x01, 1, 0, 0, 0, 0xe0, 0x0b, 0x02,
                0x85, 0xf2, 0xc9, 0x25, 0x01, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
            ],
        ];
        property(
            "green-power",
            CASES,
            |m, case| {
                (
                    Hex::new(pick(m, case, &seeds, 160)),
                    m.below(3),
                    m.0.random::<u8>(),
                )
            },
            |(input, primitive, command)| {
                let _ = zeesm::green_power::decode(primitives[*primitive], *command, &input.0);
                let _ = zeesm::vendor_ikea::arrow(*command, &input.0);
                #[cfg(any(feature = "radio-znp", feature = "radio-ezsp", feature = "radio-zhs"))]
                let _ = zeesm::backends::green_power::tunneled(&input.0, Default::default());
                #[cfg(feature = "radio-ezsp")]
                {
                    let _ = zeesm::backends::ezsp_session::green_power_frame(&input.0);
                    for version in [8, 13] {
                        let _ =
                            zeesm::backends::ezsp_session::green_power_tunneled(version, &input.0);
                    }
                }
            },
        );
    });
}

#[test]
fn firmware_images_requests_install_codes_and_language_packs_never_panic() {
    bounded("ota", || {
        let mut header = vec![0u8; 56];
        header[0..4].copy_from_slice(&0x0bee_f11e_u32.to_le_bytes());
        header[4..6].copy_from_slice(&0x0100_u16.to_le_bytes());
        header[6..8].copy_from_slice(&56_u16.to_le_bytes());
        header[10..12].copy_from_slice(&0x117c_u16.to_le_bytes());
        header[14..18].copy_from_slice(&0x0100_0000_u32.to_le_bytes());
        header[18..20].copy_from_slice(&2_u16.to_le_bytes());
        header[20..30].copy_from_slice(b"fixture fw");
        let mut image = header.clone();
        image.extend([0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 1, 2, 3, 4]);
        let total = image.len() as u32;
        image[52..56].copy_from_slice(&total.to_le_bytes());
        let seeds = vec![
            image,
            vec![0x00, 0x7c, 0x11, 0x00, 0x00, 1, 0, 0, 1],
            vec![0x01, 0x7c, 0x11, 0x00, 0x00, 1, 0, 0, 1, 2, 0],
            vec![0x00, 0x7c, 0x11, 0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 64],
            vec![
                0x00, 0x7c, 0x11, 0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 64, 0, 1, 10, 0,
            ],
            b"83FED3407A939723A5C639B26916D505C3B5".to_vec(),
            br#"{"locale":"de","name":"Deutsch","messages":{"Save":"Speichern"}}"#.to_vec(),
        ];
        property(
            "ota",
            CASES * 2,
            |m, case| Hex::new(pick(m, case, &seeds, 400)),
            |input| {
                let bytes = &input.0;
                if let Ok((_, length)) = zeesm::ota::parse_header(bytes, bytes.len() as u64) {
                    assert!(length <= bytes.len());
                }
                let _ = zeesm::ota::validate_data(bytes);
                let _ = zeesm::ota::parse_query(bytes);
                let _ = zeesm::ota::parse_block(bytes);
                let _ = zeesm::ota::parse_page(bytes);
                let _ = zeesm::ota::parse_end(bytes);
                let text = String::from_utf8_lossy(bytes);
                let _ = zeesm::install_code::parse(&text, None);
                let _ = zeesm::install_code::parse(&text, Some("0x00158d0001020304"));
                let _ = zeesm::install_code::parse_ieee(&text);
                let _ = zeesm::ui_languages::validate_pack(bytes, "de");
            },
        );
    });
}

#[cfg(feature = "radio-zhs")]
mod host_stack {
    use super::*;
    use zigbee_host_stack::{
        aps, dlk, engine, gp, hdlc, mac, nwk, rcp,
        security::{DEFAULT_TC_LINK_KEY, KEY_ID_DATA, Key},
        spinel,
    };

    const PAN: u16 = 0x1a62;
    const KEY: Key = [0x5a; 16];
    const COORDINATOR: u64 = 0x00124b0000000001;
    const ROUTER: u64 = 0x00158d0000000001;
    const ROUTER_SHORT: u16 = 0x1234;

    fn mac_data(sequence: u8, payload: Vec<u8>) -> Vec<u8> {
        mac::Frame {
            kind: mac::Kind::Data,
            pending: false,
            ack_request: true,
            sequence,
            destination_pan: Some(PAN),
            destination: mac::Address::Short(0),
            source_pan: None,
            source: mac::Address::Short(ROUTER_SHORT),
            payload,
        }
        .encode()
    }
    fn nwk_header(command: bool, sequence: u8) -> nwk::Header {
        nwk::Header {
            command,
            discover_route: 0,
            secure: true,
            destination: 0,
            source: ROUTER_SHORT,
            radius: 30,
            sequence,
            destination_ieee: None,
            source_ieee: Some(ROUTER),
            end_device_initiator: false,
            source_route: None,
        }
    }
    fn aps_data(
        counter: u8,
        profile: u16,
        cluster: u16,
        endpoint: u8,
        payload: Vec<u8>,
    ) -> aps::Frame {
        aps::Frame {
            kind: aps::Kind::Data,
            delivery: aps::DELIVERY_UNICAST,
            ack_request: false,
            destination_endpoint: Some(endpoint),
            group: None,
            cluster,
            profile,
            source_endpoint: endpoint,
            counter,
            payload,
        }
    }
    /// APS frames a router may send the coordinator: ZDO requests and announcements, ZCL,
    /// Trust Center commands, the last secured with the default link key. `counter` is the
    /// APS counter and `secured` the APS security frame counter: a repeated one is a
    /// duplicate or a replay, which the coordinator rightly drops.
    fn aps_seeds(counter: u8, secured: u32) -> Vec<Vec<u8>> {
        let command = |payload: Vec<u8>| aps::Frame {
            kind: aps::Kind::Command,
            delivery: aps::DELIVERY_UNICAST,
            ack_request: false,
            destination_endpoint: None,
            group: None,
            cluster: 0,
            profile: 0,
            source_endpoint: 0,
            counter,
            payload,
        };
        let mut update = vec![aps::CMD_UPDATE_DEVICE];
        update.extend(0x00158d0000000002_u64.to_le_bytes());
        update.extend(0x5678_u16.to_le_bytes());
        update.push(aps::UPDATE_UNSECURED_JOIN);
        vec![
            aps_data(counter, 0, 0x0005, 0, vec![1, 0x00, 0x00]).encode(),
            aps_data(counter, 0, 0x0013, 0, {
                let mut announce = vec![2];
                announce.extend(ROUTER_SHORT.to_le_bytes());
                announce.extend(ROUTER.to_le_bytes());
                announce.push(0x8e);
                announce
            })
            .encode(),
            aps_data(counter, 0, 0x0004, 0, vec![3, 0x00, 0x00, 1]).encode(),
            aps_data(
                counter,
                0x0104,
                0x0006,
                1,
                vec![0x18, 4, 0x0a, 0, 0, 0x10, 1],
            )
            .encode(),
            aps_data(
                counter,
                0xa1e0,
                0x0021,
                242,
                vec![0x11, 5, 0x00, 0, 0, 0x34, 0x12, 0x70, 0x01],
            )
            .encode(),
            command(update).encode(),
            command(vec![aps::CMD_REQUEST_KEY, aps::KEY_TYPE_TC_LINK]).encode_secured(
                &DEFAULT_TC_LINK_KEY,
                KEY_ID_DATA,
                secured,
                ROUTER,
            ),
            command(vec![aps::CMD_VERIFY_KEY, aps::KEY_TYPE_TC_LINK]).encode(),
        ]
    }
    /// NWK command payloads: route request, route record, link status, network status,
    /// PAN update and leave.
    fn nwk_command_seeds() -> Vec<Vec<u8>> {
        vec![
            vec![0x01, 0x08, 0x01, 0x00, 0x00, 0x01],
            vec![0x05, 0x02, 0x34, 0x12, 0x78, 0x56],
            vec![0x08, 0x62, 0x00, 0x00, 0x11, 0x34, 0x12, 0x33],
            nwk::network_status(0x0d, 0x1234),
            nwk::pan_update(0xdddd_dddd_dddd_dddd, 1, 0x2b3c),
            vec![0x04, 0x40],
            vec![0x0b, 0x00],
        ]
    }

    #[test]
    fn host_stack_frame_decoders_never_panic_and_stay_bounded() {
        bounded("host-stack-frames", || {
            let mut seeds = vec![];
            let mut psdu_seeds = vec![
                vec![0x03, 0x08, 0x5a, 0xff, 0xff, 0xff, 0xff, 0x07],
                vec![
                    0x00, 0xc0, 0x01, 0x62, 0x1a, 0x00, 0x00, 0xff, 0xcf, 0x00, 0x00, 0x22, 0x84,
                    0xdd, 0xdd, 0xdd, 0xdd, 0xdd, 0xdd, 0xdd, 0xdd, 0xff, 0xff, 0xff, 0x00,
                ],
            ];
            for (i, aps) in aps_seeds(1, 9).into_iter().enumerate() {
                let header = nwk_header(false, i as u8);
                let auxiliary = nwk::Auxiliary {
                    counter: i as u32 + 1,
                    source: ROUTER,
                    key_sequence: 0,
                };
                let frame = nwk::encode(&header, Some(auxiliary), &KEY, &aps);
                assert_eq!(nwk::decode(&frame, &KEY, 0).unwrap().payload, aps);
                assert!(aps::parse(&aps).is_some(), "seed {aps:02x?}");
                let psdu = mac_data(i as u8, frame.clone());
                assert_eq!(mac::Frame::decode(&psdu).unwrap().payload, frame);
                psdu_seeds.push(psdu);
                seeds.push(frame);
                seeds.push(aps);
            }
            for payload in nwk_command_seeds() {
                seeds.push(payload);
            }
            let tlvs = {
                let mut out = vec![];
                dlk::encode(0x00, &[1, 2, 3, 4], &mut out);
                dlk::encode(0x40, &[0x11; 32], &mut out);
                out
            };
            seeds.push(tlvs);
            seeds.push(spinel::command(1, 6, Some(0x71), &[1, 2, 3]));
            seeds.push(vec![
                0x8c, 0x30, 0x34, 0x12, 0x70, 0x01, 0x05, 0x00, 0x00, 0x00, 0x22, 1, 2, 3, 4,
            ]);
            let seeds: Vec<Vec<u8>> = seeds.into_iter().chain(psdu_seeds).collect();
            property(
                "host-stack-frames",
                CASES * 3,
                |m, case| Hex::new(pick(m, case, &seeds, 200)),
                |input| {
                    let bytes = &input.0;
                    let bound = bytes.len();
                    if let Some(frame) = mac::Frame::decode(bytes) {
                        assert!(frame.payload.len() <= bound);
                        let _ = mac::beacon_extended_pan_id(&frame.payload);
                    }
                    let _ = mac::beacon_extended_pan_id(bytes);
                    if let Some((header, at)) = nwk::Header::decode(bytes) {
                        assert!(at <= bound);
                        assert!(
                            header
                                .source_route
                                .as_ref()
                                .is_none_or(|r| r.relays.len() <= nwk::MAX_RELAYS)
                        );
                    }
                    let previous: Key = [0x33; 16];
                    if let Ok(decoded) = nwk::decode_with(bytes, &[(&KEY, 0), (&previous, 1)]) {
                        assert!(decoded.payload.len() <= bound);
                    }
                    let _ = nwk::RouteRequest::decode(bytes);
                    let _ = nwk::RouteReply::decode(bytes);
                    if let Some(relays) = nwk::route_record(bytes) {
                        assert!(relays.len() <= bound);
                    }
                    if let Some(links) = nwk::link_status(bytes) {
                        assert!(links.len() <= bound);
                    }
                    let _ = nwk::pan_conflict_report(bytes);
                    if let Some(parsed) = aps::parse(bytes) {
                        let _ = parsed.open(&DEFAULT_TC_LINK_KEY, ROUTER);
                    }
                    if let Some(frame) = spinel::parse(bytes) {
                        let _ = spinel::raw_received(frame.value);
                        let _ = spinel::energy_scan_result(frame.value);
                    }
                    let _ = spinel::get_uint(bytes);
                    let _ = gp::decode(bytes, 7);
                    if let Some(tlvs) = dlk::parse(bytes) {
                        assert!(tlvs.len() <= 16);
                    }
                    let mut decoder = hdlc::Decoder::default();
                    for byte in hdlc::encode(bytes).into_iter().chain(bytes.iter().copied()) {
                        let _ = decoder.push(byte);
                    }
                    let mut driver = rcp::Driver::default();
                    let mut events = vec![];
                    driver.receive(&hdlc::encode(bytes), &mut events);
                    driver.receive(bytes, &mut events);
                    assert!(events.len() <= 2 * bound + 2);
                },
            );
        });
    }

    /// The whole coordinator engine: frames from a joined router that pass NWK security, so
    /// mutated APS, ZDO, ZCL and Trust Center commands reach their handlers, plus raw
    /// mutated PSDUs. Outputs are answered as the daemon answers them; each frame may cause
    /// only a bounded number of outputs and the device table stays within its limit.
    #[test]
    fn host_stack_engine_handles_hostile_frames_without_panics_or_unbounded_output() {
        bounded("host-stack-engine", || {
            let state = engine::State {
                network: engine::Network {
                    ieee: COORDINATOR,
                    channel: 15,
                    pan_id: PAN,
                    extended_pan_id: 0xdddd_dddd_dddd_dddd,
                    network_key: KEY,
                    key_sequence: 0,
                    tc_link_key: DEFAULT_TC_LINK_KEY,
                    update_id: 0,
                },
                counter_reserved: 0,
                aps_next: 0,
                devices: vec![engine::Device {
                    ieee: ROUTER,
                    short: ROUTER_SHORT,
                    capability: 0x8e,
                    link_key: None,
                    negotiated: false,
                    token: None,
                    child: false,
                    timeout: None,
                    virtual_device: false,
                }],
                unaddressed: vec![],
                incoming: Default::default(),
                aps_incoming: Default::default(),
                channel_change: None,
                pan_change: None,
                key_update: None,
                previous_key: None,
                running: false,
            };
            let limits = engine::Limits::default();
            let devices = limits.devices;
            let mut engine = engine::Engine::new(state, limits, 1_000, 7);
            let mut now = 1_000u64;
            let drain = |running: &mut engine::Engine, now: u64| -> usize {
                let mut outputs = 0usize;
                let mut reached = 0usize;
                while let Some(output) = running.poll() {
                    outputs += 1;
                    assert!(outputs <= 4_096, "one input caused unbounded output");
                    match output {
                        engine::Output::Transmit { token, .. } => {
                            reached += 1;
                            running.handle(
                                now,
                                engine::Input::TransmitDone {
                                    token,
                                    acknowledged: token % 3 != 0,
                                },
                            )
                        }
                        engine::Output::Persist(_) => running.handle(now, engine::Input::Persisted),
                        // Indications, joins, Green Power frames, reports of what it heard.
                        _ => reached += 1,
                    }
                }
                reached
            };
            drain(&mut engine, now);
            engine.handle(
                now,
                engine::Input::Request(engine::Request::PermitJoin { seconds: 254 }),
            );
            engine.handle(
                now,
                engine::Input::Request(engine::Request::Admit { seconds: 254 }),
            );
            drain(&mut engine, now);
            let kinds = aps_seeds(0, 0).len();
            let commands = nwk_command_seeds();
            let raw = [
                vec![0x03, 0x08, 0x5a, 0xff, 0xff, 0xff, 0xff, 0x07],
                mac::Frame {
                    kind: mac::Kind::Command,
                    pending: false,
                    ack_request: true,
                    sequence: 1,
                    destination_pan: Some(PAN),
                    destination: mac::Address::Short(0),
                    source_pan: Some(mac::BROADCAST),
                    source: mac::Address::Extended(0x00158d0000000009),
                    payload: vec![mac::CMD_ASSOCIATION_REQUEST, 0x8e],
                }
                .encode(),
                mac::Frame {
                    kind: mac::Kind::Command,
                    pending: false,
                    ack_request: true,
                    sequence: 2,
                    destination_pan: Some(PAN),
                    destination: mac::Address::Short(0),
                    source_pan: None,
                    source: mac::Address::Short(ROUTER_SHORT),
                    payload: vec![mac::CMD_DATA_REQUEST],
                }
                .encode(),
            ];
            let mut counter = 1u32;
            let mut answered = 0usize;
            let mut exact = 0usize;
            property(
                "host-stack-engine",
                CASES * 2,
                |m, case| {
                    counter += 1;
                    let sequence = case as u8;
                    let psdu = match case % 4 {
                        0 | 1 => {
                            let aps = aps_seeds(case as u8, counter);
                            let seed = m.below(kinds);
                            // One in five requests goes unchanged, so handlers demonstrably
                            // run on what the mutations start from.
                            let payload = if case % 5 == 0 {
                                exact += 1;
                                aps[seed].clone()
                            } else {
                                m.bytes(&aps[seed], 120)
                            };
                            let frame = nwk::encode(
                                &nwk_header(false, sequence),
                                Some(nwk::Auxiliary {
                                    counter,
                                    source: ROUTER,
                                    key_sequence: 0,
                                }),
                                &KEY,
                                &payload,
                            );
                            mac_data(sequence, frame)
                        }
                        2 => {
                            let seed = m.below(commands.len());
                            let payload = m.bytes(&commands[seed], 64);
                            let frame = nwk::encode(
                                &nwk_header(true, sequence),
                                Some(nwk::Auxiliary {
                                    counter,
                                    source: ROUTER,
                                    key_sequence: 0,
                                }),
                                &KEY,
                                &payload,
                            );
                            mac_data(sequence, frame)
                        }
                        _ => {
                            let seed = m.below(raw.len());
                            m.bytes(&raw[seed], 127)
                        }
                    };
                    let advance = m.below(3) == 0;
                    Hex::new(if advance {
                        [vec![1], psdu].concat()
                    } else {
                        [vec![0], psdu].concat()
                    })
                },
                |input| {
                    let (advance, psdu) = input.0.split_first().unwrap();
                    if *advance == 1 {
                        now = engine.next_deadline().clamp(now + 1, now + 3_600_000);
                        engine.handle(now, engine::Input::Tick);
                        answered += drain(&mut engine, now);
                    }
                    engine.handle(
                        now,
                        engine::Input::Received {
                            psdu,
                            lqi: 200,
                            rssi: Some(-50),
                        },
                    );
                    answered += drain(&mut engine, now);
                    assert!(engine.state().devices.len() <= devices);
                },
            );
            // The authenticated frames reached the coordinator's handlers, which acted on them.
            assert!(
                exact > 0 && answered >= exact / 2,
                "only {answered} outputs for {exact} unchanged requests"
            );
        });
    }
}

/// Coordinator serial protocols: EZSP over ASH, Z-Stack MT, deCONZ, XBee API frames and
/// ESPZB. Each reader consumes the bytes until it returns an error or the input ends;
/// every frame needs at least one byte, so the reads are bounded by the input length.
#[cfg(any(
    feature = "radio-ezsp",
    feature = "radio-znp",
    feature = "radio-deconz",
    feature = "radio-xbee",
    feature = "radio-espzb"
))]
#[test]
fn coordinator_serial_frames_never_panic_and_reads_end() {
    bounded("serial", || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let mut seeds: Vec<Vec<u8>> = vec![];
        #[cfg(feature = "radio-ezsp")]
        {
            use zeesm::backends::ash_wire::Frame;
            for (control, data) in [
                (0x00, vec![0x42, 0x21, 0xa8, 0x52]),
                (0x81, vec![]),
                (0xc1, vec![0x0b, 0x02]),
            ] {
                seeds.push(Frame { control, data }.encode().unwrap());
            }
        }
        #[cfg(feature = "radio-znp")]
        {
            use zeesm::backends::znp_wire::{AF, Frame, SRSP, SYS};
            seeds.push(Frame::request(SYS, 0x02, vec![]).encode().unwrap());
            seeds.push(
                Frame {
                    kind: SRSP,
                    subsystem: AF,
                    command: 0x81,
                    payload: vec![
                        0, 0, 6, 0, 0x34, 0x12, 1, 1, 0, 200, 0, 0, 0, 0, 0, 3, 0x18, 1, 0,
                    ],
                }
                .encode()
                .unwrap(),
            );
        }
        #[cfg(feature = "radio-deconz")]
        {
            use zeesm::backends::deconz_wire::Frame;
            seeds.push(Frame::request(0x0d, &[0, 0, 0, 0]).encode().unwrap());
            seeds.push(
                Frame {
                    command: 0x17,
                    sequence: 3,
                    status: 0,
                    payload: vec![0x10, 0x00, 0x22, 0x02],
                }
                .encode()
                .unwrap(),
            );
        }
        #[cfg(feature = "radio-xbee")]
        {
            use zeesm::backends::xbee_wire::Frame;
            for escaped in [false, true] {
                seeds.push(
                    Frame {
                        data: vec![0x08, 0x01, b'N', b'K'],
                    }
                    .encode(escaped)
                    .unwrap(),
                );
                seeds.push(
                    Frame {
                        data: vec![
                            0x91, 0, 0x13, 0xa2, 0, 0x7e, 0x11, 0x7d, 0x13, 0x12, 0x34, 1, 1, 0, 6,
                            1, 4, 1, 0x18, 1,
                        ],
                    }
                    .encode(escaped)
                    .unwrap(),
                );
            }
        }
        #[cfg(feature = "radio-espzb")]
        seeds.push(zeesm::backends::espzb_wire::encode(1, 0x0005, 1, &[1, 2, 3]).unwrap());
        property(
            "serial",
            CASES * 2,
            |m, case| Hex::new(pick(m, case, &seeds, 1_200)),
            |input| {
                let bytes = input.0.as_slice();
                runtime.block_on(async {
                    let read = |name: &str, count: &mut usize| {
                        *count += 1;
                        assert!(*count <= bytes.len() + 1, "{name} read past its input");
                    };
                    #[cfg(feature = "radio-ezsp")]
                    {
                        let (mut reader, mut count) = (bytes, 0);
                        while let Ok(Ok(Some(_))) = tokio::time::timeout(
                            Elapsed::from_secs(1),
                            zeesm::backends::ash_wire::read(&mut reader),
                        )
                        .await
                        {
                            read("ash", &mut count);
                        }
                    }
                    #[cfg(feature = "radio-znp")]
                    {
                        let (mut reader, mut count) = (bytes, 0);
                        let mut deframer = zeesm::backends::znp_wire::Deframer::new();
                        while let Ok(Ok(_)) =
                            tokio::time::timeout(Elapsed::from_secs(1), deframer.read(&mut reader))
                                .await
                        {
                            read("znp", &mut count);
                        }
                    }
                    #[cfg(feature = "radio-deconz")]
                    {
                        let (mut reader, mut count) = (bytes, 0);
                        while let Ok(Ok(frame)) = tokio::time::timeout(
                            Elapsed::from_secs(1),
                            zeesm::backends::deconz_wire::read(&mut reader),
                        )
                        .await
                        {
                            let _ = frame.data();
                            read("deconz", &mut count);
                        }
                    }
                    #[cfg(feature = "radio-xbee")]
                    for escaped in [false, true] {
                        let (mut reader, mut count) = (bytes, 0);
                        while let Ok(Ok(_)) = tokio::time::timeout(
                            Elapsed::from_secs(1),
                            zeesm::backends::xbee_wire::read(&mut reader, escaped),
                        )
                        .await
                        {
                            read("xbee", &mut count);
                        }
                    }
                    let _ = read;
                });
                #[cfg(feature = "radio-espzb")]
                {
                    let mut decoder = zeesm::backends::espzb_wire::Decoder::default();
                    for byte in bytes {
                        let _ = decoder.push(*byte);
                    }
                    let _ = zeesm::backends::espzb_link::Info::parse(bytes);
                }
            },
        );
    });
}

/// Zigbee2MQTT, ZHA and zigpy coordinator backups and zeesm's own coordinator records:
/// structural mutations of valid documents and mutated JSON text.
#[test]
fn imported_coordinator_backups_never_panic() {
    bounded("coordinator-backups", || {
        let key = |seed: u8| hex::encode([seed; 16]);
        let colon = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join(":")
        };
        // Synthetic key patterns created here; no fixture holds a real network key.
        let z2m = json!({
            "metadata": {"format": "zigpy/open-coordinator-backup", "version": 1,
                "source": "zigbee-herdsman@6.1.0",
                "internal": {"date": "2026-10-12T08:00:00.000Z", "znpVersion": 2}},
            "stack_specific": {"zstack": {"tclk_seed": key(0x31)}},
            "coordinator_ieee": "00124b0012345678", "pan_id": "a62",
            "extended_pan_id": "dddddddddddddddd", "nwk_update_id": 0, "security_level": 5,
            "channel": 15, "channel_mask": [15],
            "network_key": {"key": key(0x11), "sequence_number": 0, "frame_counter": 4000},
            "devices": [
                {"nwk_address": "1f", "ieee_address": "00158d0001020304", "is_child": true,
                 "link_key": {"key": key(0x21), "rx_counter": 3, "tx_counter": 9000}},
                {"nwk_address": "8a2b", "ieee_address": "00158d0001020305", "is_child": false}
            ]
        });
        let coordinator = [0x00, 0x12, 0x4b, 0x00, 0x12, 0x34, 0x56, 0x78];
        let child = [0x00, 0x15, 0x8d, 0x00, 0x01, 0x02, 0x03, 0x04];
        let zigpy = json!({
            "version": 1, "backup_time": "2026-10-12T08:00:00.123456+00:00",
            "network_info": {
                "extended_pan_id": colon(&[0xdd; 8]), "pan_id": "1A62", "nwk_update_id": 2,
                "nwk_manager_id": "0000", "channel": 20, "channel_mask": [20],
                "security_level": 5,
                "network_key": {"key": colon(&[0x11; 16]), "tx_counter": 77, "rx_counter": 0,
                    "seq": 1, "partner_ieee": colon(&[0xff; 8])},
                "tc_link_key": {"key": colon(b"ZigBeeAlliance09"), "tx_counter": 5,
                    "rx_counter": 0, "seq": 0, "partner_ieee": colon(&coordinator)},
                "key_table": [{"key": colon(&[0x21; 16]), "tx_counter": 10, "rx_counter": 4,
                    "seq": 0, "partner_ieee": colon(&child)}],
                "children": [colon(&child)],
                "route_table": {}, "tx_power": null,
                "nwk_addresses": {colon(&child): "001F"},
                "stack_specific": {"ezsp": {"hashed_tclk": key(0x41)}},
                "metadata": {"ezsp": {"stack_version": 13}}, "source": "bellows@0.45.0"
            },
            "node_info": {"nwk": "0000", "ieee": colon(&coordinator),
                "logical_type": "coordinator", "model": "SkyConnect",
                "manufacturer": "Nabu Casa", "version": "7.4.4.0"}
        });
        let documents = [z2m, zigpy];
        for document in &documents {
            zeesm::coordinator_import::Imported::from_bytes(&serde_json::to_vec(document).unwrap())
                .unwrap();
        }
        property(
            "coordinator-backups",
            CASES,
            |m, case| {
                let document = &documents[case % documents.len()];
                if case % 3 == 0 {
                    let text = serde_json::to_string(document).unwrap();
                    Hex::new(m.text(&text, 8_192).into_bytes())
                } else {
                    Hex::new(serde_json::to_vec(&m.json(document)).unwrap())
                }
            },
            |input| {
                let _ = zeesm::coordinator_import::Imported::from_bytes(&input.0);
                let _ = zeesm::coordinator_backup::Backup::read(&mut input.0.as_slice());
                let _ = zeesm::backup_native_ember::Native::read(&mut input.0.as_slice());
            },
        );
    });
}

/// zeesm's encrypted archives: mutated ciphertext exercises the age header and stream; a
/// mutated plaintext archive (compressed TAR with manifest and members), encrypted to the
/// test identity, reaches the member readers and the logical snapshot decoder.
#[test]
fn encrypted_archives_and_their_members_never_panic() {
    bounded("archives", || {
        use sha2::Digest;
        use std::io::{Read, Write};
        let identity = zeesm::backup_archive::generate_identity();
        let recipient = identity.to_public();
        let members: Vec<(&str, Vec<u8>)> = vec![
            (
                "application.cbor",
                vec![0xa2, 0x61, 0x61, 0x01, 0x61, 0x62, 0x80],
            ),
            (
                "coordinator.json",
                b"{\"metadata\":{\"format\":\"zigpy/open-coordinator-backup\",\"version\":1}}"
                    .to_vec(),
            ),
            ("catalog.json", b"{}".to_vec()),
            ("identity-map.json", b"[]".to_vec()),
        ];
        let manifest = json!({"kind":"zeesm-backup","schema_version":1,
            "created_at":"2026-10-03T00:00:00Z","network_id":"fdc49662-98a4-47ed-a3ed-8dbd045c3e2d",
            "source_backend":"emulator","source_firmware":"fixture/1",
            "coordinator_ieee":"0x00124b0000000001","security_state_complete":false,
            "exclusions":["api_credentials","browser_sessions","tls_private_keys","radio_security"],"files":members.iter().map(|(name, bytes)| json!({"path":name,
                "length":bytes.len(),"sha256":hex::encode(sha2::Sha256::digest(bytes))})).collect::<Vec<_>>()});
        let tar = |members: &[(String, Vec<u8>)]| {
            let mut out = vec![];
            {
                let mut builder = tar::Builder::new(&mut out);
                for (name, bytes) in members {
                    let mut header = tar::Header::new_ustar();
                    header.set_mode(0o600);
                    header.set_size(bytes.len() as u64);
                    header.set_entry_type(tar::EntryType::Regular);
                    header.set_path(name).unwrap();
                    header.set_cksum();
                    builder.append(&header, bytes.as_slice()).unwrap();
                }
                builder.finish().unwrap();
            }
            out
        };
        let encrypt = |plain: &[u8]| {
            let mut out = vec![];
            let mut writer =
                age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
                    .unwrap()
                    .wrap_output(&mut out)
                    .unwrap();
            writer.write_all(plain).unwrap();
            writer.finish().unwrap();
            out
        };
        let entries: Vec<(String, Vec<u8>)> = std::iter::once((
            "manifest.json".to_owned(),
            serde_json::to_vec(&manifest).unwrap(),
        ))
        .chain(members.iter().map(|(n, b)| ((*n).to_owned(), b.clone())))
        .collect();
        let plain = tar(&entries);
        let valid = encrypt(&zstd::stream::encode_all(plain.as_slice(), 1).unwrap());
        let (_, read) =
            zeesm::backup_archive::read(valid.as_slice(), &identity, |name, _| Ok(name.to_owned()))
                .unwrap();
        assert_eq!(read.len(), members.len());
        property(
            "archives",
            CASES / 4,
            |m, case| match case % 4 {
                0 => Hex::new(m.bytes(&valid, valid.len() + 64)),
                1 => {
                    // Mutated compressed stream.
                    let compressed = zstd::stream::encode_all(plain.as_slice(), 1).unwrap();
                    Hex::new(encrypt(&m.bytes(&compressed, compressed.len() + 64)))
                }
                2 => {
                    // Mutated TAR with valid compression.
                    let mutated = m.bytes(&plain, plain.len() + 1_024);
                    Hex::new(encrypt(
                        &zstd::stream::encode_all(mutated.as_slice(), 1).unwrap(),
                    ))
                }
                _ => {
                    // A valid container whose manifest or members are structurally mutated.
                    let mut changed = entries.clone();
                    let i = m.below(changed.len());
                    changed[i].1 = if i == 0 {
                        serde_json::to_vec(&m.json(&manifest)).unwrap()
                    } else {
                        m.bytes(&changed[i].1, 512)
                    };
                    Hex::new(encrypt(
                        &zstd::stream::encode_all(tar(&changed).as_slice(), 1).unwrap(),
                    ))
                }
            },
            |input| {
                let _ = zeesm::backup_archive::read(input.0.as_slice(), &identity, |name, r| {
                    let mut bytes = vec![];
                    r.take(64 * 1024).read_to_end(&mut bytes)?;
                    match name {
                        "application.cbor" => {
                            let _ =
                                zeesm::backup_application::Snapshot::read(&mut bytes.as_slice());
                        }
                        "coordinator.json" => {
                            let _ = zeesm::coordinator_backup::Backup::read(&mut bytes.as_slice());
                        }
                        _ => {}
                    }
                    Ok(bytes.len())
                });
                let _ = zeesm::backup_bundle::read(input.0.as_slice(), &identity);
            },
        );
        // The logical snapshot decoder on its own: mutated CBOR.
        property(
            "snapshot-cbor",
            CASES,
            |m, case| Hex::new(pick(m, case, &[members[0].1.clone()], 512)),
            |input| {
                let _ = zeesm::backup_application::Snapshot::read(&mut input.0.as_slice());
            },
        );
    });
}

/// Configuration documents (also accepted from API principals with configuration
/// authority), local profiles (from principals with profile authority) and catalog
/// profiles, including nesting deeper than the daemon's stack allows to recurse.
#[test]
fn configuration_and_profile_text_never_panics_or_exhausts_the_stack() {
    bounded("toml", || {
        let configuration = "schema_version = 1\ndata_dir = \"/var/lib/zeesm\"\n\n[api]\nlisten = \"127.0.0.1:8787\"\nunix_socket = \"\"\n\n[ui]\nenabled = true\n\n[mqtt]\nenabled = false\nbase_topics = {}\n\n[[networks]]\nid = \"fdc49662-98a4-47ed-a3ed-8dbd045c3e2d\"\nname = \"Home\"\nbackend = \"emulator\"\ntransport = \"tcp:127.0.0.1:1\"\nmode = \"attach\"\nautostart = false\n";
        let local = "schema_version = 1\nid = \"local.example.switch\"\nversion = \"1.0.0\"\nruntime_api = 1\nvendor = \"Example\"\nmodel = \"Switch\"\nmappings = []\n\n[[matches]]\nmanufacturer = \"Example\"\nmodel = \"SW1\"\nendpoint = 1\ninput_clusters = [0, 6]\n\n[[components]]\nkey = \"settings\"\ncapabilities = [\"zeesm.attributes@1\"]\n\n[[attributes]]\ncomponent = \"settings\"\nendpoint = 1\ncluster = 0xFC00\nattribute = 1\ndata_type = 0x20\nproperty = \"mode\"\naccess = \"read_write\"\n";
        let catalog = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("profiles/standard-humidity.toml"),
        )
        .unwrap();
        // Deep nesting within the 64 KiB source bounds: arrays, inline tables and dotted keys.
        let depth = 20_000;
        let deep = [
            format!(
                "{}{}",
                "x = ".to_owned() + &"[".repeat(depth),
                "]".repeat(depth)
            ),
            format!(
                "x = {}1{}",
                "{a = ".repeat(depth / 2),
                "}".repeat(depth / 2)
            ),
            format!("{} = 1", vec!["a"; depth / 2].join(".")),
            format!("[{}]", vec!["a"; depth / 2].join(".")),
        ];
        for document in &deep {
            let _ = zeesm::configuration::parse(document);
            let _ = zeesm::local_profiles::parse(document);
            let _ = zeesm::profiles::Profile::parse(document);
        }
        assert!(zeesm::configuration::decode(configuration).is_ok());
        zeesm::local_profiles::parse(local).unwrap();
        zeesm::profiles::Profile::parse(&catalog).unwrap();
        let seeds = [configuration, local, catalog.as_str()];
        property(
            "toml",
            CASES,
            |m, case| m.text(seeds[case % seeds.len()], 16 * 1024),
            |text| {
                let _ = zeesm::configuration::parse(text);
                let _ = zeesm::local_profiles::parse(text);
                let _ = zeesm::profiles::Profile::parse(text);
            },
        );
    });
}
