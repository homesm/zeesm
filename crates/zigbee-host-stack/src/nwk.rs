//! Zigbee PRO NWK frames, NWK commands and network-key frame security.
use crate::security::{self, Key};

pub const BROADCAST_ALL: u16 = 0xffff;
pub const BROADCAST_RX_ON: u16 = 0xfffd;
pub const BROADCAST_ROUTERS: u16 = 0xfffc;
pub const PROTOCOL_VERSION: u16 = 2;

pub const CMD_ROUTE_REQUEST: u8 = 0x01;
pub const CMD_ROUTE_REPLY: u8 = 0x02;
pub const CMD_NETWORK_STATUS: u8 = 0x03;
pub const CMD_LEAVE: u8 = 0x04;
pub const CMD_ROUTE_RECORD: u8 = 0x05;
pub const CMD_REJOIN_REQUEST: u8 = 0x06;
pub const CMD_REJOIN_RESPONSE: u8 = 0x07;
pub const CMD_LINK_STATUS: u8 = 0x08;
pub const CMD_NETWORK_REPORT: u8 = 0x09;
pub const CMD_NETWORK_UPDATE: u8 = 0x0a;
pub const CMD_END_DEVICE_TIMEOUT_REQUEST: u8 = 0x0b;
pub const CMD_END_DEVICE_TIMEOUT_RESPONSE: u8 = 0x0c;
/// Network Commissioning Request and Response (Zigbee PRO 2023 3.4.14, 3.4.15): joining or
/// rejoining with TLVs that describe the device.
pub const CMD_COMMISSIONING_REQUEST: u8 = 0x0e;
pub const CMD_COMMISSIONING_RESPONSE: u8 = 0x0f;
/// Network Commissioning Types (Table 3-60).
pub const COMMISSIONING_INITIAL_JOIN: u8 = 0x00;
pub const COMMISSIONING_REJOIN: u8 = 0x01;
/// Network Commissioning Response status: the requested address conflicts; the device retries
/// with the address the response names (3.4.15.2.1.2).
pub const COMMISSIONING_ADDRESS_CONFLICT: u8 = 0xf0;

/// Leave command options (Zigbee PRO 3.4.4.3.1): the recipient should rejoin, the leave is a
/// request to the recipient.
pub const LEAVE_REJOIN: u8 = 0x20;
pub const LEAVE_REQUEST: u8 = 0x40;

/// Link Status command options (3.4.8.3.1): this frame is the first, or the last, of the list.
pub const LINK_STATUS_FIRST_FRAME: u8 = 0x20;
pub const LINK_STATUS_LAST_FRAME: u8 = 0x40;

/// End Device Timeout Response status values (3.4.12.3.1).
pub const TIMEOUT_SUCCESS: u8 = 0x00;
pub const TIMEOUT_INCORRECT_VALUE: u8 = 0x01;
/// Parent information: the parent takes a MAC data poll as keepalive (3.4.12.3.2).
pub const PARENT_MAC_DATA_POLL_KEEPALIVE: u8 = 0x01;
/// The largest Requested Timeout enumeration value (3.4.11.3.1).
pub const TIMEOUT_MAX: u8 = 14;
/// nwkEndDeviceTimeoutDefault: the timeout of a child that never asked for one (256 minutes).
pub const TIMEOUT_DEFAULT: u8 = 8;
/// Milliseconds of a Requested Timeout enumeration value: 10 seconds, then 2^n minutes.
pub fn timeout_ms(value: u8) -> u64 {
    match value.min(TIMEOUT_MAX) {
        0 => 10_000,
        n => (1u64 << n) * 60_000,
    }
}

/// Network status codes (Zigbee PRO Table 3-49) this stack acts on.
pub const STATUS_NO_ROUTE: u8 = 0x00;
pub const STATUS_NON_TREE_LINK_FAILURE: u8 = 0x02;
pub const STATUS_SOURCE_ROUTE_FAILURE: u8 = 0x0b;
pub const STATUS_MANY_TO_ONE_ROUTE_FAILURE: u8 = 0x0c;
pub const STATUS_ADDRESS_CONFLICT: u8 = 0x0d;

/// Relays a source route may list (nwkMaxSourceRoute).
pub const MAX_RELAYS: usize = 12;

/// A source route subframe: relays from the one nearest the destination to the one nearest
/// the originator; `index` names the relay that forwards the frame next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRoute {
    pub index: u8,
    pub relays: Vec<u16>,
}
impl SourceRoute {
    /// The route an originator sends: the first hop is the relay nearest the originator.
    pub fn new(relays: Vec<u16>) -> Self {
        Self {
            index: relays.len().saturating_sub(1) as u8,
            relays,
        }
    }
    pub fn first_hop(&self) -> Option<u16> {
        self.relays.get(usize::from(self.index)).copied()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub command: bool,
    pub discover_route: u8,
    pub secure: bool,
    pub destination: u16,
    pub source: u16,
    pub radius: u8,
    pub sequence: u8,
    pub destination_ieee: Option<u64>,
    pub source_ieee: Option<u64>,
    pub end_device_initiator: bool,
    pub source_route: Option<SourceRoute>,
}
impl Header {
    fn control(&self) -> u16 {
        u16::from(self.command)
            | PROTOCOL_VERSION << 2
            | u16::from(self.discover_route & 3) << 6
            | u16::from(self.secure) << 9
            | u16::from(self.source_route.is_some()) << 10
            | u16::from(self.destination_ieee.is_some()) << 11
            | u16::from(self.source_ieee.is_some()) << 12
            | u16::from(self.end_device_initiator) << 13
    }
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend(self.control().to_le_bytes());
        out.extend(self.destination.to_le_bytes());
        out.extend(self.source.to_le_bytes());
        out.extend([self.radius, self.sequence]);
        if let Some(ieee) = self.destination_ieee {
            out.extend(ieee.to_le_bytes());
        }
        if let Some(ieee) = self.source_ieee {
            out.extend(ieee.to_le_bytes());
        }
        if let Some(route) = &self.source_route {
            out.extend([route.relays.len() as u8, route.index]);
            for relay in &route.relays {
                out.extend(relay.to_le_bytes());
            }
        }
    }
    /// Decode a header; multicast frames are refused (not used by this role).
    pub fn decode(data: &[u8]) -> Option<(Self, usize)> {
        let control = u16::from_le_bytes(data.get(..2)?.try_into().ok()?);
        let kind = control & 3;
        if kind > 1 || (control >> 2) & 0x0f != PROTOCOL_VERSION || control & 1 << 8 != 0 {
            return None;
        }
        let mut at = 8;
        let read = |at: &mut usize| -> Option<u64> {
            let v = u64::from_le_bytes(data.get(*at..*at + 8)?.try_into().ok()?);
            *at += 8;
            Some(v)
        };
        let destination_ieee = if control & 1 << 11 != 0 {
            Some(read(&mut at)?)
        } else {
            None
        };
        let source_ieee = if control & 1 << 12 != 0 {
            Some(read(&mut at)?)
        } else {
            None
        };
        let source_route = if control & 1 << 10 != 0 {
            let count = usize::from(*data.get(at)?);
            let index = *data.get(at + 1)?;
            if count > MAX_RELAYS || (count > 0 && usize::from(index) >= count) {
                return None;
            }
            let relays = data
                .get(at + 2..at + 2 + 2 * count)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            at += 2 + 2 * count;
            Some(SourceRoute { index, relays })
        } else {
            None
        };
        Some((
            Self {
                command: kind == 1,
                discover_route: ((control >> 6) & 3) as u8,
                secure: control & 1 << 9 != 0,
                destination: u16::from_le_bytes(data.get(2..4)?.try_into().ok()?),
                source: u16::from_le_bytes(data.get(4..6)?.try_into().ok()?),
                radius: *data.get(6)?,
                sequence: *data.get(7)?,
                destination_ieee,
                source_ieee,
                end_device_initiator: control & 1 << 13 != 0,
                source_route,
            },
            at,
        ))
    }
}

/// Route request options: many-to-one from a concentrator with a route record table.
pub const ROUTE_REQUEST_MANY_TO_ONE: u8 = 1 << 3;
const ROUTE_REQUEST_DESTINATION_IEEE: u8 = 1 << 5;
const ROUTE_REPLY_ORIGINATOR_IEEE: u8 = 1 << 4;
const ROUTE_REPLY_RESPONDER_IEEE: u8 = 1 << 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteRequest {
    pub options: u8,
    pub id: u8,
    pub destination: u16,
    pub path_cost: u8,
    pub destination_ieee: Option<u64>,
}
impl RouteRequest {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![
            CMD_ROUTE_REQUEST,
            self.options & !ROUTE_REQUEST_DESTINATION_IEEE,
        ];
        out[1] |= if self.destination_ieee.is_some() {
            ROUTE_REQUEST_DESTINATION_IEEE
        } else {
            0
        };
        out.push(self.id);
        out.extend(self.destination.to_le_bytes());
        out.push(self.path_cost);
        if let Some(ieee) = self.destination_ieee {
            out.extend(ieee.to_le_bytes());
        }
        out
    }
    /// Parse a route request command payload, starting at its command identifier.
    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.first() != Some(&CMD_ROUTE_REQUEST) {
            return None;
        }
        let options = *payload.get(1)?;
        Some(Self {
            options,
            id: *payload.get(2)?,
            destination: u16::from_le_bytes(payload.get(3..5)?.try_into().ok()?),
            path_cost: *payload.get(5)?,
            destination_ieee: if options & ROUTE_REQUEST_DESTINATION_IEEE != 0 {
                Some(u64::from_le_bytes(payload.get(6..14)?.try_into().ok()?))
            } else {
                None
            },
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteReply {
    pub id: u8,
    pub originator: u16,
    pub responder: u16,
    pub path_cost: u8,
    pub originator_ieee: Option<u64>,
    pub responder_ieee: Option<u64>,
}
impl RouteReply {
    /// Parse a route reply command payload, starting at its command identifier.
    pub fn decode(payload: &[u8]) -> Option<Self> {
        if payload.first() != Some(&CMD_ROUTE_REPLY) {
            return None;
        }
        let options = *payload.get(1)?;
        let mut at = 8;
        let mut ieee = |present: bool| -> Option<Option<u64>> {
            if !present {
                return Some(None);
            }
            let value = u64::from_le_bytes(payload.get(at..at + 8)?.try_into().ok()?);
            at += 8;
            Some(Some(value))
        };
        let originator_ieee = ieee(options & ROUTE_REPLY_ORIGINATOR_IEEE != 0)?;
        let responder_ieee = ieee(options & ROUTE_REPLY_RESPONDER_IEEE != 0)?;
        Some(Self {
            id: *payload.get(2)?,
            originator: u16::from_le_bytes(payload.get(3..5)?.try_into().ok()?),
            responder: u16::from_le_bytes(payload.get(5..7)?.try_into().ok()?),
            path_cost: *payload.get(7)?,
            originator_ieee,
            responder_ieee,
        })
    }
    pub fn encode(&self) -> Vec<u8> {
        let options = if self.originator_ieee.is_some() {
            ROUTE_REPLY_ORIGINATOR_IEEE
        } else {
            0
        } | if self.responder_ieee.is_some() {
            ROUTE_REPLY_RESPONDER_IEEE
        } else {
            0
        };
        let mut out = vec![CMD_ROUTE_REPLY, options, self.id];
        out.extend(self.originator.to_le_bytes());
        out.extend(self.responder.to_le_bytes());
        out.push(self.path_cost);
        for ieee in [self.originator_ieee, self.responder_ieee]
            .into_iter()
            .flatten()
        {
            out.extend(ieee.to_le_bytes());
        }
        out
    }
}
/// The relays a route record lists, from the one nearest its originator onwards.
pub fn route_record(payload: &[u8]) -> Option<Vec<u16>> {
    if payload.first() != Some(&CMD_ROUTE_RECORD) {
        return None;
    }
    let count = usize::from(*payload.get(1)?);
    if count > MAX_RELAYS {
        return None;
    }
    Some(
        payload
            .get(2..2 + 2 * count)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect(),
    )
}
/// A link status entry: a neighbor router and the costs of the links to and from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    pub neighbor: u16,
    pub incoming_cost: u8,
    pub outgoing_cost: u8,
}
/// Parse a link status command payload.
pub fn link_status(payload: &[u8]) -> Option<Vec<Link>> {
    if payload.first() != Some(&CMD_LINK_STATUS) {
        return None;
    }
    let count = usize::from(*payload.get(1)? & 0x1f);
    Some(
        payload
            .get(2..2 + 3 * count)?
            .as_chunks::<3>()
            .0
            .iter()
            .map(|c| Link {
                neighbor: u16::from_le_bytes([c[0], c[1]]),
                incoming_cost: c[2] & 7,
                outgoing_cost: (c[2] >> 4) & 7,
            })
            .collect(),
    )
}
/// Network Report command (3.4.9) with the PAN identifier conflict report: the extended PAN
/// ID of the reporting network and the PAN IDs its sender heard around it.
pub fn pan_conflict_report(payload: &[u8]) -> Option<(u64, Vec<u16>)> {
    if payload.first() != Some(&CMD_NETWORK_REPORT) {
        return None;
    }
    let options = *payload.get(1)?;
    // Report command identifier 0: PAN identifier conflict.
    if options >> 5 != 0 {
        return None;
    }
    let count = usize::from(options & 0x1f);
    let extended_pan_id = u64::from_le_bytes(payload.get(2..10)?.try_into().ok()?);
    let pans = payload
        .get(10..10 + 2 * count)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some((extended_pan_id, pans))
}
/// Network Update command (3.4.10) announcing a new PAN identifier with its update ID.
pub fn pan_update(extended_pan_id: u64, update_id: u8, pan_id: u16) -> Vec<u8> {
    // One update information entry; update command identifier 0: PAN identifier update.
    let mut out = vec![CMD_NETWORK_UPDATE, 1];
    out.extend(extended_pan_id.to_le_bytes());
    out.push(update_id);
    out.extend(pan_id.to_le_bytes());
    out
}
/// Network Status command payload (3.4.3) about `destination`.
pub fn network_status(code: u8, destination: u16) -> Vec<u8> {
    let mut out = vec![CMD_NETWORK_STATUS, code];
    out.extend(destination.to_le_bytes());
    out
}

/// Zigbee link cost (1 best to 7 worst) from the link quality of received frames.
pub fn link_cost(lqi: u8) -> u8 {
    match lqi {
        200.. => 1,
        160..=199 => 2,
        120..=159 => 3,
        90..=119 => 4,
        60..=89 => 5,
        30..=59 => 6,
        _ => 7,
    }
}

/// Auxiliary security header for NWK frames: network key with extended nonce.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Auxiliary {
    pub counter: u32,
    pub source: u64,
    pub key_sequence: u8,
}
/// Security control transmitted over the air: level field 0, network key, extended nonce.
const NWK_CONTROL: u8 = security::KEY_ID_NETWORK << 3 | 1 << 5;
impl Auxiliary {
    const LENGTH: usize = 14;
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(NWK_CONTROL);
        out.extend(self.counter.to_le_bytes());
        out.extend(self.source.to_le_bytes());
        out.push(self.key_sequence);
    }
    fn decode(data: &[u8]) -> Option<Self> {
        let control = *data.first()?;
        if control & 0x18 != security::KEY_ID_NETWORK << 3 || control & 0x20 == 0 {
            return None;
        }
        Some(Self {
            counter: u32::from_le_bytes(data.get(1..5)?.try_into().ok()?),
            source: u64::from_le_bytes(data.get(5..13)?.try_into().ok()?),
            key_sequence: *data.get(13)?,
        })
    }
}

/// Build a NWK frame, securing the payload with the network key when the header says so.
pub fn encode(header: &Header, auxiliary: Option<Auxiliary>, key: &Key, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 40);
    header.encode(&mut out);
    let Some(auxiliary) = auxiliary.filter(|_| header.secure) else {
        out.extend_from_slice(payload);
        return out;
    };
    let aux_at = out.len();
    auxiliary.encode(&mut out);
    // Authentication covers the header with the actual security level patched in.
    let mut aad = out.clone();
    aad[aux_at] |= security::LEVEL;
    let nonce = security::nonce(auxiliary.source, auxiliary.counter, NWK_CONTROL);
    let mut body = payload.to_vec();
    security::seal(key, &nonce, &aad, &mut body);
    out.extend(body);
    out
}

#[derive(Debug, PartialEq, Eq)]
pub struct Decoded {
    pub header: Header,
    pub auxiliary: Option<Auxiliary>,
    pub payload: Vec<u8>,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Malformed,
    /// Authentication failed or the key sequence is unknown.
    Security,
}
/// Parse and, if secured, authenticate and decrypt a NWK frame with the network key.
pub fn decode(data: &[u8], key: &Key, key_sequence: u8) -> Result<Decoded, Error> {
    decode_with(data, &[(key, key_sequence)])
}
/// [`decode`] with whichever of `keys` (key and its sequence number) the frame's auxiliary
/// header names: while a network key is being replaced, the active key, the one distributed
/// next and the one it replaced are in use at once.
pub fn decode_with(data: &[u8], keys: &[(&Key, u8)]) -> Result<Decoded, Error> {
    let (header, at) = Header::decode(data).ok_or(Error::Malformed)?;
    if !header.secure {
        return Ok(Decoded {
            header,
            auxiliary: None,
            payload: data[at..].to_vec(),
        });
    }
    let auxiliary =
        Auxiliary::decode(data.get(at..).ok_or(Error::Malformed)?).ok_or(Error::Malformed)?;
    let Some(&(key, _)) = keys.iter().find(|(_, s)| *s == auxiliary.key_sequence) else {
        return Err(Error::Security);
    };
    let body_at = at + Auxiliary::LENGTH;
    let mut aad = data.get(..body_at).ok_or(Error::Malformed)?.to_vec();
    aad[at] = (aad[at] & !0x07) | security::LEVEL;
    let nonce = security::nonce(auxiliary.source, auxiliary.counter, data[at]);
    let mut payload = data[body_at..].to_vec();
    if !security::open(key, &nonce, &aad, &mut payload) {
        return Err(Error::Security);
    }
    Ok(Decoded {
        header,
        auxiliary: Some(auxiliary),
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(secure: bool) -> Header {
        Header {
            command: false,
            discover_route: 1,
            secure,
            destination: 0x0000,
            source: 0x4f21,
            radius: 30,
            sequence: 9,
            destination_ieee: None,
            source_ieee: Some(0x00124b0001020304),
            end_device_initiator: false,
            source_route: None,
        }
    }

    #[test]
    fn secured_frames_authenticate_and_reject_tampering_and_old_keys() {
        let key = [7u8; 16];
        let aux = Auxiliary {
            counter: 41,
            source: 0x00124b0001020304,
            key_sequence: 0,
        };
        let frame = encode(&header(true), Some(aux), &key, b"aps payload");
        assert_eq!(frame[0] & 3, 0);
        assert_eq!(frame[1] & 0x02, 0x02);
        let decoded = decode(&frame, &key, 0).unwrap();
        assert_eq!(decoded.payload, b"aps payload");
        assert_eq!(decoded.auxiliary, Some(aux));
        assert_eq!(decoded.header, header(true));
        let mut tampered = frame.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert_eq!(decode(&tampered, &key, 0), Err(Error::Security));
        assert_eq!(decode(&frame, &key, 1), Err(Error::Security));
        assert_eq!(decode(&frame, &[8; 16], 0), Err(Error::Security));
        // With several keys the frame's key sequence number selects one; a wrong key under
        // the right number still fails.
        let next = [9u8; 16];
        assert_eq!(
            decode_with(&frame, &[(&next, 1), (&key, 0)])
                .unwrap()
                .payload,
            b"aps payload"
        );
        assert_eq!(
            decode_with(&frame, &[(&next, 1), (&next, 0)]),
            Err(Error::Security)
        );
        assert_eq!(decode_with(&frame, &[(&next, 1)]), Err(Error::Security));
    }

    #[test]
    fn unsecured_frames_and_malformed_headers() {
        let frame = encode(&header(false), None, &[0; 16], &[1, 2]);
        assert_eq!(decode(&frame, &[0; 16], 0).unwrap().payload, [1, 2]);
        assert_eq!(decode(&[0x08, 0], &[0; 16], 0), Err(Error::Malformed));
        let mut multicast = frame;
        multicast[1] |= 1;
        assert_eq!(decode(&multicast, &[0; 16], 0), Err(Error::Malformed));
    }

    #[test]
    fn source_routes_round_trip_and_start_at_the_relay_nearest_the_originator() {
        let mut routed = header(true);
        routed.destination = 0x1234;
        routed.source = 0;
        routed.source_route = Some(SourceRoute::new(vec![0x2222, 0x3333]));
        let route = routed.source_route.as_ref().unwrap();
        assert_eq!(route.index, 1);
        assert_eq!(route.first_hop(), Some(0x3333));
        let key = [7u8; 16];
        let aux = Auxiliary {
            counter: 2,
            source: 0x00124b0001020304,
            key_sequence: 0,
        };
        let frame = encode(&routed, Some(aux), &key, b"x");
        assert_ne!(frame[1] & 0x04, 0, "source route flag");
        let decoded = decode(&frame, &key, 0).unwrap();
        assert_eq!(decoded.header, routed);
        assert_eq!(decoded.payload, b"x");
        // An index beyond the relay list is malformed.
        let mut broken = routed.clone();
        broken.source_route = Some(SourceRoute {
            index: 2,
            relays: vec![0x2222, 0x3333],
        });
        let frame = encode(&broken, None, &key, b"x");
        assert!(Header::decode(&frame).is_none());
    }

    #[test]
    fn routing_commands_parse_and_encode() {
        let request = RouteRequest {
            options: ROUTE_REQUEST_MANY_TO_ONE,
            id: 7,
            destination: BROADCAST_ROUTERS,
            path_cost: 0,
            destination_ieee: None,
        };
        let bytes = request.encode();
        assert_eq!(bytes, [CMD_ROUTE_REQUEST, 0x08, 7, 0xfc, 0xff, 0]);
        assert_eq!(RouteRequest::decode(&bytes), Some(request));
        let reply = RouteReply {
            id: 7,
            originator: 0x1234,
            responder: 0,
            path_cost: 3,
            originator_ieee: None,
            responder_ieee: Some(0x00124b0001020304),
        };
        assert_eq!(
            reply.encode()[..8],
            [CMD_ROUTE_REPLY, 0x20, 7, 0x34, 0x12, 0, 0, 3]
        );
        assert_eq!(RouteReply::decode(&reply.encode()), Some(reply.clone()));
        let both = RouteReply {
            originator_ieee: Some(0x0011_2233_4455_6677),
            ..reply.clone()
        };
        assert_eq!(RouteReply::decode(&both.encode()), Some(both.clone()));
        assert_eq!(RouteReply::decode(&both.encode()[..20]), None);
        assert_eq!(RouteReply::decode(&bytes), None);
        // Network report of a PAN identifier conflict, network update and status.
        let report = [
            CMD_NETWORK_REPORT,
            0x02,
            1,
            2,
            3,
            4,
            5,
            6,
            7,
            8,
            0x62,
            0x1a,
            0x34,
            0x12,
        ];
        assert_eq!(
            pan_conflict_report(&report),
            Some((0x0807_0605_0403_0201, vec![0x1a62, 0x1234]))
        );
        assert_eq!(pan_conflict_report(&report[..12]), None);
        let mut other = report;
        other[1] = 0x22;
        assert_eq!(pan_conflict_report(&other), None, "another report type");
        assert_eq!(
            pan_update(0x0807_0605_0403_0201, 4, 0xbeef),
            [CMD_NETWORK_UPDATE, 1, 1, 2, 3, 4, 5, 6, 7, 8, 4, 0xef, 0xbe]
        );
        assert_eq!(
            network_status(STATUS_ADDRESS_CONFLICT, 0x1234),
            [CMD_NETWORK_STATUS, 0x0d, 0x34, 0x12]
        );
        assert_eq!(timeout_ms(0), 10_000);
        assert_eq!(timeout_ms(3), 8 * 60_000);
        assert_eq!(timeout_ms(TIMEOUT_DEFAULT), 256 * 60_000);
        assert_eq!(timeout_ms(14), 16_384 * 60_000);
        assert_eq!(
            route_record(&[CMD_ROUTE_RECORD, 2, 0x22, 0x22, 0x33, 0x33]),
            Some(vec![0x2222, 0x3333])
        );
        assert_eq!(route_record(&[CMD_ROUTE_RECORD, 2, 0x22]), None);
        assert_eq!(
            link_status(&[CMD_LINK_STATUS, 0x61, 0, 0, 0x31]),
            Some(vec![Link {
                neighbor: 0,
                incoming_cost: 1,
                outgoing_cost: 3
            }])
        );
        assert_eq!(link_cost(255), 1);
        assert_eq!(link_cost(0), 7);
    }
}
