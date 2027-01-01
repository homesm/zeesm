//! Touchlink as an initiator: scan, identify and reset to factory new (Touchlink
//! commissioning cluster 0x1000, profile 0xC05E), and the Philips Hue reset by serial number.
//! Every frame is an Inter-PAN message sent on the channel the target uses, so a procedure
//! takes the coordinator off its network's channel and always returns it there. Nothing here
//! listens outside a procedure the user asked for: the gateway never acts as a Touchlink
//! target and ignores Inter-PAN frames it did not wait for.
//!
//! Frame layouts follow the Zigbee Cluster Library Touchlink cluster and the IEEE 802.15.4
//! data frame; the channel order, scan request fields and Hue reset command were checked
//! against MIT-licensed zigbee-herdsman `src/controller/touchlink.ts` and
//! zigbee-herdsman-converters `src/converters/actions.ts` (facts only, no code copied).
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const SCAN: &str = "network.touchlink.scan";
pub const IDENTIFY: &str = "network.touchlink.identify";
pub const RESET: &str = "network.touchlink.reset";
pub const HUE_RESET: &str = "network.touchlink.hue_reset";
pub const ACTIONS: [&str; 4] = [SCAN, IDENTIFY, RESET, HUE_RESET];
/// The Touchlink profile of Inter-PAN frames.
pub const PROFILE: u16 = 0xc05e;
/// The Touchlink commissioning cluster.
pub const CLUSTER: u16 = 0x1000;
/// Signify (Philips), whose manufacturer-specific command 0 on the Touchlink cluster resets a
/// Hue light named by its serial number.
pub const SIGNIFY: u16 = 0x100b;
/// Primary channels first (11, 15, 20, 25), then the others in ascending order.
pub const CHANNELS: [u8; 16] = [
    11, 15, 20, 25, 12, 13, 14, 16, 17, 18, 19, 21, 22, 23, 24, 26,
];
/// How long a scan listens for responses on one channel.
pub const LISTEN: Duration = Duration::from_millis(500);
/// Pause between the Hue reset broadcasts on successive channels, so the band is not flooded.
pub const HUE_INTERVAL: Duration = Duration::from_secs(1);
/// Wait after a reset before the follow-up scan that checks the target is factory new.
pub const VERIFY_DELAY: Duration = Duration::from_secs(1);
/// Devices one scan reports; later answers are counted as `truncated`.
pub const MAX_RESULTS: usize = 32;
/// Serial numbers one Hue reset names.
pub const MAX_SERIALS: usize = 16;
/// Each attempt to return the radio to its network's channel, independent of the operation
/// deadline, which may already have passed.
pub const RESTORE_TIMEOUT: Duration = Duration::from_secs(5);
pub const RESTORE_ATTEMPTS: usize = 3;
/// Touchlink operations started per network within [`RATE_WINDOW`].
pub const RATE_LIMIT: usize = 6;
pub const RATE_WINDOW: Duration = Duration::from_secs(60);
/// Identify time when a request names none, in seconds (as `device.identify`).
pub const IDENTIFY_DEFAULT: u16 = 10;
/// A cancelled procedure's failure code; the operation ends `cancelled`.
pub const CANCELLED: &str = "touchlink_cancelled";
/// The firmware has no Inter-PAN support (for example Z-Stack built without INTER_PAN).
pub const UNAVAILABLE: &str = "touchlink_unavailable";
/// The target did not answer a scan request on the named channel; nothing else was sent.
pub const NOT_FOUND: &str = "touchlink_target_not_found";
/// The radio may still be on a Touchlink channel.
pub const NOT_RESTORED: &str = "channel_not_restored";

/// Drivers with a Touchlink implementation; deCONZ and XBee publish no Inter-PAN commands.
pub fn backend(backend: &str) -> bool {
    matches!(backend, "ezsp" | "ember" | "znp" | "espzb" | "zhs")
}
/// Dangerous requests: they reset devices outside the network. MQTT runs them only while
/// `[mqtt].destructive_requests` is on; the web UI asks before each one.
pub fn destructive(action: &str) -> bool {
    matches!(action, RESET | HUE_RESET)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub ieee: u64,
    pub channel: u8,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Scan,
    Identify {
        target: Target,
        duration: u16,
    },
    /// Without a target, the first device that answers a scan, in channel order.
    Reset {
        target: Option<Target>,
    },
    HueReset {
        serials: Vec<u32>,
        extended_pan_id: u64,
    },
}
fn ieee(value: &Value) -> Result<u64, String> {
    value
        .as_str()
        .and_then(|v| v.strip_prefix("0x"))
        .filter(|v| v.len() == 16 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        .and_then(|v| u64::from_str_radix(v, 16).ok())
        .filter(|v| ![0, u64::MAX].contains(v))
        .ok_or_else(|| "ieee must be 0x and 16 hexadecimal digits".into())
}
fn channel(value: &Value) -> Result<u8, String> {
    value
        .as_u64()
        .filter(|c| (11..=26).contains(c))
        .map(|c| c as u8)
        .ok_or_else(|| "channel must be 11..26".into())
}
fn target(arguments: &Value) -> Result<Target, String> {
    Ok(Target {
        ieee: ieee(&arguments["ieee"])?,
        channel: channel(&arguments["channel"])?,
    })
}
/// A Hue serial number: the six hexadecimal digits printed on the light.
pub fn serial(text: &str) -> Option<u32> {
    (text.len() == 6 && text.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u32::from_str_radix(text, 16).ok())
        .flatten()
}
/// The typed request of a Touchlink operation. Admission validates the schema first; the
/// radio session parses again, so a request is never interpreted from unchecked JSON.
pub fn parse(action: &str, arguments: &Value) -> Result<Request, String> {
    let fields = arguments
        .as_object()
        .ok_or_else(|| "arguments must be an object".to_owned())?;
    let only = |allowed: &[&str]| {
        if fields.keys().all(|k| allowed.contains(&k.as_str())) {
            Ok(())
        } else {
            Err(format!("{action} accepts only {}", allowed.join(", ")))
        }
    };
    match action {
        SCAN => {
            only(&[])?;
            Ok(Request::Scan)
        }
        IDENTIFY => {
            only(&["ieee", "channel", "duration"])?;
            let duration = match fields.get("duration") {
                None => IDENTIFY_DEFAULT,
                Some(v) => v
                    .as_u64()
                    .filter(|v| *v <= 60)
                    .map(|v| v as u16)
                    .ok_or_else(|| "duration must be 0..60 seconds".to_owned())?,
            };
            Ok(Request::Identify {
                target: target(arguments)?,
                duration,
            })
        }
        RESET => {
            only(&["ieee", "channel"])?;
            if fields.is_empty() {
                return Ok(Request::Reset { target: None });
            }
            Ok(Request::Reset {
                target: Some(target(arguments)?),
            })
        }
        HUE_RESET => {
            only(&["serial_numbers", "extended_pan_id"])?;
            let list = fields
                .get("serial_numbers")
                .and_then(Value::as_array)
                .filter(|l| !l.is_empty() && l.len() <= MAX_SERIALS)
                .ok_or_else(|| format!("serial_numbers must list 1..{MAX_SERIALS} serials"))?;
            let mut serials = Vec::with_capacity(list.len());
            for value in list {
                let serial = value.as_str().and_then(serial).ok_or_else(|| {
                    "each serial number is six hexadecimal digits, as printed on the light"
                        .to_owned()
                })?;
                if serials.contains(&serial) {
                    return Err("serial numbers must be unique".into());
                }
                serials.push(serial);
            }
            let extended_pan_id = ieee(&arguments["extended_pan_id"])
                .map_err(|_| "extended_pan_id must be 0x and 16 hexadecimal digits".to_owned())?;
            Ok(Request::HueReset {
                serials,
                extended_pan_id,
            })
        }
        _ => Err("not a Touchlink action".into()),
    }
}

/// An Inter-PAN destination: every Touchlink device in range, or one by IEEE address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Broadcast,
    Ieee(u64),
}
const CLIENT_COMMAND: u8 = 0x11;
/// Scan request: transaction, Zigbee information (coordinator, receiver on when idle) and
/// Touchlink information (address assignment, link initiator).
pub fn scan_request(sequence: u8, transaction: u32) -> Vec<u8> {
    let mut f = vec![CLIENT_COMMAND, sequence, 0x00];
    f.extend(transaction.to_le_bytes());
    f.extend([0x04, 0x12]);
    f
}
/// Identify request: `seconds` 0 stops identifying.
pub fn identify_request(sequence: u8, transaction: u32, seconds: u16) -> Vec<u8> {
    let mut f = vec![CLIENT_COMMAND, sequence, 0x06];
    f.extend(transaction.to_le_bytes());
    f.extend(seconds.to_le_bytes());
    f
}
pub fn reset_request(sequence: u8, transaction: u32) -> Vec<u8> {
    let mut f = vec![CLIENT_COMMAND, sequence, 0x07];
    f.extend(transaction.to_le_bytes());
    f
}
/// The Signify reset request: manufacturer-specific, client to server, no default response,
/// sequence 0, command 0; extended PAN ID, serial count and the serial numbers.
pub fn hue_reset_request(extended_pan_id: u64, serials: &[u32]) -> Vec<u8> {
    let mut f = vec![0x15];
    f.extend(SIGNIFY.to_le_bytes());
    f.extend([0, 0]);
    f.extend(extended_pan_id.to_le_bytes());
    f.push(serials.len() as u8);
    for serial in serials {
        f.extend(serial.to_le_bytes());
    }
    f
}

const MAC_DATA: u16 = 0x0001;
const MAC_ACK_REQUEST: u16 = 0x0020;
const MAC_DESTINATION_SHORT: u16 = 0x0800;
const MAC_DESTINATION_LONG: u16 = 0x0c00;
const MAC_SOURCE_LONG: u16 = 0xc000;
/// The NWK frame control of an Inter-PAN frame (stub NWK header).
const STUB_NWK: u16 = 0x000b;
const INTERPAN_APS: u8 = 0x03;
const APS_DELIVERY: u8 = 0x0c;
const APS_BROADCAST: u8 = 0x08;
const APS_GROUP: u8 = 0x0c;
/// A complete Inter-PAN MAC data frame without its checksum, for radios that send raw MAC
/// frames (EmberZNet `sendRawMessage`): destination PAN 0xFFFF, the broadcast address or an
/// acknowledged IEEE address, the sender's PAN and IEEE address, the stub NWK header, then the
/// Inter-PAN APS header (unicast or broadcast) and the ZCL frame. The radio sets the MAC
/// sequence number.
pub fn mac_frame(destination: Destination, source_pan: u16, source: u64, zcl: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(32 + zcl.len());
    let (control, aps) = match destination {
        Destination::Broadcast => (MAC_DATA | MAC_DESTINATION_SHORT | MAC_SOURCE_LONG, 0x08),
        Destination::Ieee(_) => (
            MAC_DATA | MAC_DESTINATION_LONG | MAC_SOURCE_LONG | MAC_ACK_REQUEST,
            0x00,
        ),
    };
    f.extend(control.to_le_bytes());
    f.push(0);
    f.extend(0xffffu16.to_le_bytes());
    match destination {
        Destination::Broadcast => f.extend(0xffffu16.to_le_bytes()),
        Destination::Ieee(ieee) => f.extend(ieee.to_le_bytes()),
    }
    f.extend(source_pan.to_le_bytes());
    f.extend(source.to_le_bytes());
    f.extend(STUB_NWK.to_le_bytes());
    f.push(INTERPAN_APS | aps);
    f.extend(CLUSTER.to_le_bytes());
    f.extend(PROFILE.to_le_bytes());
    f.extend_from_slice(zcl);
    f
}
/// A received Touchlink frame: the sender's IEEE address, its ZCL bytes and the reception
/// quality where the radio reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heard {
    pub source: u64,
    pub zcl: Vec<u8>,
    pub rssi: Option<i8>,
    pub lqi: Option<u8>,
}
/// The Touchlink frame in a raw Inter-PAN MAC frame, or `None` for anything else (another
/// profile or cluster, a short source address, a malformed header).
pub fn parse_mac(frame: &[u8]) -> Option<(u64, Vec<u8>)> {
    let control = u16::from_le_bytes(frame.get(..2)?.try_into().ok()?) & !MAC_ACK_REQUEST;
    let destination = match control {
        c if c == MAC_DATA | MAC_DESTINATION_SHORT | MAC_SOURCE_LONG => 2,
        c if c == MAC_DATA | MAC_DESTINATION_LONG | MAC_SOURCE_LONG => 8,
        _ => return None,
    };
    // Sequence and destination PAN, then the destination and the source PAN.
    let mut p = frame.get(3 + 2 + destination + 2..)?;
    let source = u64::from_le_bytes(p.get(..8)?.try_into().ok()?);
    p = &p[8..];
    if u16::from_le_bytes(p.get(..2)?.try_into().ok()?) != STUB_NWK {
        return None;
    }
    let aps = *p.get(2)?;
    if aps & !APS_DELIVERY != INTERPAN_APS {
        return None;
    }
    p = &p[3..];
    if aps & APS_DELIVERY == APS_GROUP {
        p = p.get(2..)?;
    } else if aps & APS_DELIVERY != 0 && aps & APS_DELIVERY != APS_BROADCAST {
        return None;
    }
    let cluster = u16::from_le_bytes(p.get(..2)?.try_into().ok()?);
    let profile = u16::from_le_bytes(p.get(2..4)?.try_into().ok()?);
    (cluster == CLUSTER && profile == PROFILE && ![0, u64::MAX].contains(&source))
        .then(|| (source, p[4..].to_vec()))
}

/// A Touchlink scan response (server to client, command 0x01) with the fields a scan
/// reports. Device data is untrusted: only fixed-size numbers are read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanResponse {
    pub transaction: u32,
    pub zigbee_information: u8,
    pub touchlink_information: u8,
    pub extended_pan_id: u64,
    pub network_update_id: u8,
    pub logical_channel: u8,
    pub pan_id: u16,
    pub network_address: u16,
    pub sub_devices: u8,
    /// Endpoint, profile, device ID and version, sent when there is one sub-device.
    pub endpoint: Option<(u8, u16, u16, u8)>,
}
pub fn scan_response(zcl: &[u8]) -> Option<ScanResponse> {
    let [control, _sequence, command] = *zcl.get(..3)? else {
        return None;
    };
    // Cluster-specific, server to client, not manufacturer-specific.
    if control & 0x03 != 1 || control & 0x04 != 0 || control & 0x08 == 0 || command != 0x01 {
        return None;
    }
    let p = &zcl[3..];
    if p.len() < 29 {
        return None;
    }
    let u16_at = |i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
    let sub_devices = p[27];
    let endpoint =
        (sub_devices == 1 && p.len() >= 36).then(|| (p[29], u16_at(30), u16_at(32), p[34]));
    Some(ScanResponse {
        transaction: u32::from_le_bytes(p[..4].try_into().ok()?),
        zigbee_information: p[5],
        touchlink_information: p[6],
        extended_pan_id: u64::from_le_bytes(p[13..21].try_into().ok()?),
        network_update_id: p[21],
        logical_channel: p[22],
        pan_id: u16_at(23),
        network_address: u16_at(25),
        sub_devices,
        endpoint,
    })
}
impl ScanResponse {
    pub fn factory_new(&self) -> bool {
        self.touchlink_information & 0x01 != 0
    }
    /// One scan result: where it was heard and what it reported.
    pub fn describe(&self, heard: &Heard, channel: u8) -> Value {
        let logical = match self.zigbee_information & 0x03 {
            0 => "coordinator",
            1 => "router",
            2 => "end_device",
            _ => "unknown",
        };
        let (endpoint, profile, device, version) = match self.endpoint {
            Some((e, p, d, v)) => (json!(e), json!(p), json!(d), json!(v)),
            None => (Value::Null, Value::Null, Value::Null, Value::Null),
        };
        json!({"ieee":format!("0x{:016x}",heard.source),"channel":channel,"rssi_dbm":heard.rssi,"lqi":heard.lqi,
            "factory_new":self.factory_new(),"logical_type":logical,"rx_on_when_idle":self.zigbee_information&0x04!=0,
            "pan_id":self.pan_id,"extended_pan_id":format!("0x{:016x}",self.extended_pan_id),"network_address":self.network_address,
            "network_update_id":self.network_update_id,"logical_channel":self.logical_channel,"sub_devices":self.sub_devices,
            "endpoint":endpoint,"profile_id":profile,"device_id":device,"device_version":version})
    }
}

/// Running procedures by operation ID, each with its cancellation flag. At most one runs per
/// network, so the list stays as small as the number of running networks.
static RUNNING: Mutex<Vec<(Uuid, bool)>> = Mutex::new(Vec::new());
/// A running procedure; dropping it unregisters the operation. The radio dispatcher registers
/// a Touchlink command before its operation is reported running, so a cancellation reaches
/// it while the session still waits for the air and readies the radio.
pub struct Running(Uuid);
pub fn begin(operation: Uuid) -> Running {
    RUNNING.lock().unwrap().push((operation, false));
    Running(operation)
}
impl Running {
    pub fn cancelled(&self) -> bool {
        cancelled(self.0)
    }
}
/// Whether `operation` is registered as a running procedure.
pub fn registered(operation: Uuid) -> bool {
    RUNNING
        .lock()
        .unwrap()
        .iter()
        .any(|(id, _)| *id == operation)
}
/// Whether the running procedure `operation` was asked to stop.
pub fn cancelled(operation: Uuid) -> bool {
    RUNNING
        .lock()
        .unwrap()
        .iter()
        .any(|(id, cancelled)| *id == operation && *cancelled)
}
impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.lock().unwrap().retain(|(id, _)| *id != self.0);
    }
}
/// Ask a running procedure to stop at its next step; it returns the radio to the network's
/// channel first. False when the operation is not running.
pub fn cancel(operation: Uuid) -> bool {
    let mut running = RUNNING.lock().unwrap();
    match running.iter_mut().find(|(id, _)| *id == operation) {
        Some(entry) => {
            entry.1 = true;
            true
        }
        None => false,
    }
}

/// Recent Touchlink starts per network for the admission rate limit.
#[derive(Default)]
pub struct Starts(BTreeMap<Uuid, VecDeque<Instant>>);
impl Starts {
    /// Record a start, or the time until one is allowed again.
    pub fn admit(&mut self, network: Uuid, now: Instant) -> Result<(), Duration> {
        self.0.retain(|_, starts| {
            while starts
                .front()
                .is_some_and(|t| now.duration_since(*t) >= RATE_WINDOW)
            {
                starts.pop_front();
            }
            !starts.is_empty()
        });
        let starts = self.0.entry(network).or_default();
        if starts.len() >= RATE_LIMIT {
            let oldest = starts.front().copied().unwrap_or(now);
            return Err(RATE_WINDOW.saturating_sub(now.duration_since(oldest)));
        }
        starts.push_back(now);
        Ok(())
    }
}

/// Operations that changed nothing a reply could confirm: a Hue reset, and a reset whose
/// follow-up scan heard nothing from the target. They carry `transmitted` evidence only.
pub fn transmitted_only(action: &str, result: &Value) -> bool {
    action == HUE_RESET || (action == RESET && result["factory_new"].is_null())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requests_are_parsed_strictly_with_bounded_lists() {
        assert_eq!(parse(SCAN, &json!({})), Ok(Request::Scan));
        assert!(parse(SCAN, &json!({"channel":11})).is_err());
        let target = Target {
            ieee: 0x0017880100abcdef,
            channel: 20,
        };
        assert_eq!(
            parse(IDENTIFY, &json!({"ieee":"0x0017880100abcdef","channel":20})),
            Ok(Request::Identify {
                target,
                duration: IDENTIFY_DEFAULT
            })
        );
        assert_eq!(
            parse(
                IDENTIFY,
                &json!({"ieee":"0x0017880100abcdef","channel":20,"duration":0})
            ),
            Ok(Request::Identify {
                target,
                duration: 0
            })
        );
        for invalid in [
            json!({"ieee":"0x0017880100abcdef","channel":27}),
            json!({"ieee":"0x0017880100abcdef","channel":10}),
            json!({"ieee":"0017880100abcdef00","channel":20}),
            json!({"ieee":"0xffffffffffffffff","channel":20}),
            json!({"ieee":"0x0017880100abcdef","channel":20,"duration":61}),
            json!({"ieee":"0x0017880100abcdef"}),
        ] {
            assert!(parse(IDENTIFY, &invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            parse(RESET, &json!({})),
            Ok(Request::Reset { target: None })
        );
        assert!(parse(RESET, &json!({"channel":20})).is_err());
        assert_eq!(
            parse(
                HUE_RESET,
                &json!({"serial_numbers":["A1b2C3","000001"],"extended_pan_id":"0x00124b0000abcdef"})
            ),
            Ok(Request::HueReset {
                serials: vec![0xa1b2c3, 1],
                extended_pan_id: 0x00124b0000abcdef
            })
        );
        let many: Vec<String> = (0..=MAX_SERIALS).map(|i| format!("{i:06x}")).collect();
        for invalid in [
            json!({"serial_numbers":[],"extended_pan_id":"0x00124b0000abcdef"}),
            json!({"serial_numbers":["a1b2c"],"extended_pan_id":"0x00124b0000abcdef"}),
            json!({"serial_numbers":["a1b2cg"],"extended_pan_id":"0x00124b0000abcdef"}),
            json!({"serial_numbers":["a1b2c3","A1B2C3"],"extended_pan_id":"0x00124b0000abcdef"}),
            json!({"serial_numbers":many,"extended_pan_id":"0x00124b0000abcdef"}),
            json!({"serial_numbers":["a1b2c3"]}),
        ] {
            assert!(parse(HUE_RESET, &invalid).is_err(), "{invalid}");
        }
    }
    #[test]
    fn frames_follow_the_touchlink_and_signify_layouts() {
        assert_eq!(
            scan_request(7, 0x11223344),
            [0x11, 7, 0, 0x44, 0x33, 0x22, 0x11, 0x04, 0x12]
        );
        assert_eq!(
            identify_request(1, 0x01020304, 0xffff),
            [0x11, 1, 6, 4, 3, 2, 1, 0xff, 0xff]
        );
        assert_eq!(reset_request(2, 5), [0x11, 2, 7, 5, 0, 0, 0]);
        let hue = hue_reset_request(0x1122334455667788, &[0xa1b2c3]);
        assert_eq!(
            hue,
            [
                0x15, 0x0b, 0x10, 0, 0, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 1, 0xc3,
                0xb2, 0xa1, 0
            ]
        );
    }
    #[test]
    fn inter_pan_mac_frames_round_trip_and_foreign_frames_are_ignored() {
        let zcl = scan_request(0, 9);
        let broadcast = mac_frame(Destination::Broadcast, 0x1a62, 0x00124b0001abcdef, &zcl);
        assert_eq!(&broadcast[..7], [0x01, 0xc8, 0, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(&broadcast[7..9], [0x62, 0x1a]);
        assert_eq!(&broadcast[17..24], [0x0b, 0, 0x0b, 0x00, 0x10, 0x5e, 0xc0]);
        assert_eq!(
            parse_mac(&broadcast),
            Some((0x00124b0001abcdef, zcl.clone()))
        );
        let unicast = mac_frame(
            Destination::Ieee(0x0017880100abcdef),
            0x1a62,
            0x00124b0001abcdef,
            &zcl,
        );
        assert_eq!(&unicast[..2], [0x21, 0xcc]);
        assert_eq!(&unicast[5..13], 0x0017880100abcdefu64.to_le_bytes());
        assert_eq!(unicast[25], 0x03);
        assert_eq!(parse_mac(&unicast), Some((0x00124b0001abcdef, zcl)));
        // Another profile, a short source address and a truncated frame are not Touchlink.
        let mut other = broadcast.clone();
        other[22] = 0x04;
        other[23] = 0x01;
        assert_eq!(parse_mac(&other), None);
        let mut short = broadcast.clone();
        short[1] = 0x88;
        assert_eq!(parse_mac(&short), None);
        assert_eq!(parse_mac(&broadcast[..20]), None);
        let mut nwk = broadcast;
        nwk[17] = 0x08;
        assert_eq!(parse_mac(&nwk), None);
    }
    fn response(transaction: u32, information: u8, sub_devices: u8) -> Vec<u8> {
        let mut z = vec![0x19, 3, 0x01];
        z.extend(transaction.to_le_bytes());
        z.extend([0, 0x05, information]);
        z.extend(0u16.to_le_bytes());
        z.extend(0x55u32.to_le_bytes());
        z.extend(0x00124b00ffee0011u64.to_le_bytes());
        z.extend([2, 20]);
        z.extend(0x5a5au16.to_le_bytes());
        z.extend(0x1234u16.to_le_bytes());
        z.extend([sub_devices, 0]);
        if sub_devices == 1 {
            z.extend([11]);
            z.extend(0xc05eu16.to_le_bytes());
            z.extend(0x0210u16.to_le_bytes());
            z.extend([2, 0]);
        }
        z
    }
    #[test]
    fn scan_responses_report_identity_and_factory_new_state() {
        let r = scan_response(&response(77, 0x13, 1)).unwrap();
        assert_eq!(r.transaction, 77);
        assert!(r.factory_new());
        assert_eq!((r.pan_id, r.network_address), (0x5a5a, 0x1234));
        assert_eq!(r.endpoint, Some((11, 0xc05e, 0x0210, 2)));
        let heard = Heard {
            source: 0x0017880100abcdef,
            zcl: vec![],
            rssi: Some(-48),
            lqi: Some(220),
        };
        let v = r.describe(&heard, 20);
        assert_eq!(v["ieee"], "0x0017880100abcdef");
        assert_eq!(v["logical_type"], "router");
        assert_eq!(v["rx_on_when_idle"], true);
        assert_eq!(v["device_id"], 0x0210);
        let without = scan_response(&response(77, 0x12, 2)).unwrap();
        assert!(!without.factory_new());
        assert_eq!(without.endpoint, None);
        // A request, a manufacturer-specific frame and a truncated response are refused.
        assert!(scan_response(&scan_request(0, 1)).is_none());
        let mut manufacturer = response(77, 0x13, 1);
        manufacturer[0] |= 0x04;
        assert!(scan_response(&manufacturer).is_none());
        assert!(scan_response(&response(77, 0x13, 0)[..30]).is_none());
    }
    #[test]
    fn cancellation_reaches_only_a_running_procedure() {
        let id = Uuid::new_v4();
        assert!(!cancel(id));
        let running = begin(id);
        assert!(!running.cancelled());
        assert!(cancel(id));
        assert!(running.cancelled());
        drop(running);
        assert!(!cancel(id));
    }
    #[test]
    fn starts_are_limited_per_network_within_the_window() {
        let mut starts = Starts::default();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let now = Instant::now();
        for _ in 0..RATE_LIMIT {
            assert_eq!(starts.admit(a, now), Ok(()));
        }
        let wait = starts.admit(a, now + Duration::from_secs(10)).unwrap_err();
        assert_eq!(wait, Duration::from_secs(50));
        assert_eq!(starts.admit(b, now), Ok(()));
        assert_eq!(starts.admit(a, now + RATE_WINDOW), Ok(()));
    }
}
