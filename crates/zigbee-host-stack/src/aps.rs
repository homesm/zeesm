//! Zigbee APS data, acknowledgement and command frames with APS (link-key) security.
use crate::security::{self, Key};

pub const DELIVERY_UNICAST: u8 = 0;
pub const DELIVERY_BROADCAST: u8 = 2;
pub const DELIVERY_GROUP: u8 = 3;

pub const CMD_TRANSPORT_KEY: u8 = 0x05;
pub const CMD_UPDATE_DEVICE: u8 = 0x06;
pub const CMD_REMOVE_DEVICE: u8 = 0x07;
pub const CMD_REQUEST_KEY: u8 = 0x08;
pub const CMD_SWITCH_KEY: u8 = 0x09;
pub const CMD_TUNNEL: u8 = 0x0e;
pub const CMD_VERIFY_KEY: u8 = 0x0f;
pub const CMD_CONFIRM_KEY: u8 = 0x10;

/// Update Device status values.
pub const UPDATE_SECURED_REJOIN: u8 = 0x00;
pub const UPDATE_UNSECURED_JOIN: u8 = 0x01;
pub const UPDATE_LEFT: u8 = 0x02;
pub const UPDATE_TC_REJOIN: u8 = 0x03;

pub const KEY_TYPE_TC_LINK: u8 = 0x04;
pub const KEY_TYPE_NETWORK: u8 = 0x01;
/// The Basic Authorization Key of a Zigbee Direct Virtual Device (Zigbee Direct 1.1, 6.3.2.1;
/// the Trust Center sends it instead of the network key, Zigbee PRO 2023 4.6.3.2.2.4). The
/// key type value is not in the inspected Zigbee PRO 2023 text; the Direct specification names
/// the neighbouring ephemeral authorization key types 0xB0 and 0xB1, and 0xB2 with the network
/// key's key descriptor (key, sequence number, destination, source) is the value the Wireshark
/// Zigbee APS dissector decodes.
pub const KEY_TYPE_BASIC_AUTHORIZATION: u8 = 0xb2;

/// Fragmentation sub-field of the extended frame control (Zigbee PRO 2.2.5.1.8): the first
/// block of a fragmented transfer, or a later one.
pub const FRAGMENT_FIRST: u8 = 1;
pub const FRAGMENT_LATER: u8 = 2;

/// The APS extended header of a fragmented frame (Zigbee PRO 2.2.5.1.8, 2.2.8.4.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extended {
    /// [`FRAGMENT_FIRST`] or [`FRAGMENT_LATER`].
    pub fragmentation: u8,
    /// A first block carries the number of blocks in the transfer, a later block its own
    /// number; an acknowledgement carries the first block of the window it acknowledges.
    pub block: u8,
    /// Acknowledgements only: bit `i` is set when block `block + i` arrived.
    pub ack_bitfield: Option<u8>,
}
impl Extended {
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.fragmentation & 3);
        out.push(self.block);
        if let Some(bits) = self.ack_bitfield {
            out.push(bits);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Data,
    Command,
    Ack,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: Kind,
    pub delivery: u8,
    pub ack_request: bool,
    pub destination_endpoint: Option<u8>,
    pub group: Option<u16>,
    pub cluster: u16,
    pub profile: u16,
    pub source_endpoint: u8,
    pub counter: u8,
    pub payload: Vec<u8>,
}
impl Frame {
    fn has_addressing(&self) -> bool {
        self.kind != Kind::Command
    }
    fn header(&self, secure: bool, extended: Option<Extended>, out: &mut Vec<u8>) {
        let kind = match self.kind {
            Kind::Data => 0,
            Kind::Command => 1,
            Kind::Ack => 2,
        };
        out.push(
            kind | (self.delivery & 3) << 2
                | u8::from(secure) << 5
                | u8::from(self.ack_request) << 6
                | u8::from(extended.is_some()) << 7,
        );
        if self.has_addressing() {
            if self.delivery == DELIVERY_GROUP {
                out.extend(self.group.unwrap_or(0).to_le_bytes());
            } else {
                out.push(self.destination_endpoint.unwrap_or(0));
            }
            out.extend(self.cluster.to_le_bytes());
            out.extend(self.profile.to_le_bytes());
            out.push(self.source_endpoint);
        }
        out.push(self.counter);
        if let Some(extended) = extended {
            extended.encode(out);
        }
    }
    pub fn encode(&self) -> Vec<u8> {
        self.encode_with(None)
    }
    /// Encode with an extended header (a block of a fragmented transfer or its
    /// acknowledgement).
    pub fn encode_with(&self, extended: Option<Extended>) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.payload.len() + 11);
        self.header(false, extended, &mut out);
        out.extend_from_slice(&self.payload);
        out
    }
    /// Encode with APS security. `key_id` selects the data (link) key, key-transport key or
    /// key-load key; the extended nonce carries the sender's IEEE address.
    pub fn encode_secured(&self, key: &Key, key_id: u8, counter: u32, source: u64) -> Vec<u8> {
        self.encode_secured_with(None, key, key_id, counter, source)
    }
    /// [`Frame::encode_secured`] with an extended header, which the authentication covers.
    pub fn encode_secured_with(
        &self,
        extended: Option<Extended>,
        key: &Key,
        key_id: u8,
        counter: u32,
        source: u64,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.payload.len() + 27);
        self.header(true, extended, &mut out);
        let aux_at = out.len();
        let control = key_id << 3 | 1 << 5;
        out.push(control);
        out.extend(counter.to_le_bytes());
        out.extend(source.to_le_bytes());
        let mut aad = out.clone();
        aad[aux_at] |= security::LEVEL;
        let mut body = self.payload.clone();
        security::seal(
            key,
            &security::nonce(source, counter, control),
            &aad,
            &mut body,
        );
        out.extend(body);
        out
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Secured {
    pub key_id: u8,
    pub counter: u32,
    pub source: Option<u64>,
}
/// Parsed APS frame; for secured frames `payload` remains encrypted until `open` succeeds.
#[derive(Debug, PartialEq, Eq)]
pub struct Parsed {
    pub frame: Frame,
    pub security: Option<Secured>,
    /// The extended header of a fragmented frame or its acknowledgement.
    pub extended: Option<Extended>,
    header: Vec<u8>,
}
pub fn parse(data: &[u8]) -> Option<Parsed> {
    let control = *data.first()?;
    let kind = match control & 3 {
        0 => Kind::Data,
        1 => Kind::Command,
        2 => Kind::Ack,
        _ => return None,
    };
    let delivery = (control >> 2) & 3;
    let mut at = 1;
    let mut frame = Frame {
        kind,
        delivery,
        ack_request: control & 0x40 != 0,
        destination_endpoint: None,
        group: None,
        cluster: 0,
        profile: 0,
        source_endpoint: 0,
        counter: 0,
        payload: vec![],
    };
    // A command acknowledgement (ack format bit) carries no addressing.
    let addressed = kind == Kind::Data || (kind == Kind::Ack && control & 0x10 == 0);
    if addressed {
        if delivery == DELIVERY_GROUP {
            frame.group = Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?));
            at += 2;
        } else {
            frame.destination_endpoint = Some(*data.get(at)?);
            at += 1;
        }
        frame.cluster = u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?);
        frame.profile = u16::from_le_bytes(data.get(at + 2..at + 4)?.try_into().ok()?);
        frame.source_endpoint = *data.get(at + 4)?;
        at += 5;
    }
    frame.counter = *data.get(at)?;
    at += 1;
    // Extended header: the extended frame control, then the block number and, in an
    // acknowledgement, the acknowledged blocks when the frame belongs to a fragmented transfer.
    let mut extended = None;
    if control & 0x80 != 0 {
        let fragmentation = *data.get(at)? & 3;
        at += 1;
        match fragmentation {
            0 => {}
            FRAGMENT_FIRST | FRAGMENT_LATER => {
                let block = *data.get(at)?;
                at += 1;
                let ack_bitfield = if kind == Kind::Ack {
                    let bits = *data.get(at)?;
                    at += 1;
                    Some(bits)
                } else {
                    None
                };
                extended = Some(Extended {
                    fragmentation,
                    block,
                    ack_bitfield,
                });
            }
            _ => return None,
        }
    }
    let mut security = None;
    if control & 0x20 != 0 {
        let sc = *data.get(at)?;
        let extended_nonce = sc & 0x20 != 0;
        let counter = u32::from_le_bytes(data.get(at + 1..at + 5)?.try_into().ok()?);
        let mut next = at + 5;
        let source = if extended_nonce {
            let v = u64::from_le_bytes(data.get(next..next + 8)?.try_into().ok()?);
            next += 8;
            Some(v)
        } else {
            None
        };
        let key_id = (sc >> 3) & 3;
        if key_id == security::KEY_ID_NETWORK {
            next += 1;
        }
        security = Some(Secured {
            key_id,
            counter,
            source,
        });
        frame.payload = data.get(next..)?.to_vec();
        return Some(Parsed {
            frame,
            security,
            extended,
            header: data[..next].to_vec(),
        });
    }
    frame.payload = data[at..].to_vec();
    Some(Parsed {
        frame,
        security,
        extended,
        header: data[..at].to_vec(),
    })
}
impl Parsed {
    /// Authenticate and decrypt; `source` supplies the sender IEEE when the nonce is not extended.
    pub fn open(mut self, key: &Key, source: u64) -> Option<(Frame, Secured)> {
        let secured = self.security.take()?;
        let source = secured.source.unwrap_or(source);
        let aux_at = self.header.len()
            - 5
            - if secured.source.is_some() { 8 } else { 0 }
            - usize::from(secured.key_id == security::KEY_ID_NETWORK);
        let control = self.header[aux_at];
        let mut aad = self.header.clone();
        aad[aux_at] = (control & !0x07) | security::LEVEL;
        let mut payload = std::mem::take(&mut self.frame.payload);
        if !security::open(
            key,
            &security::nonce(source, secured.counter, control),
            &aad,
            &mut payload,
        ) {
            return None;
        }
        self.frame.payload = payload;
        Some((self.frame, secured))
    }
}

/// Transport-Key command payload carrying the network key to a joining device.
pub fn transport_network_key(key: &Key, sequence: u8, destination: u64, source: u64) -> Vec<u8> {
    let mut out = vec![CMD_TRANSPORT_KEY, KEY_TYPE_NETWORK];
    out.extend_from_slice(key);
    out.push(sequence);
    out.extend(destination.to_le_bytes());
    out.extend(source.to_le_bytes());
    out
}

/// Transport-Key command payload carrying a Zigbee Direct Virtual Device its Basic
/// Authorization Key and the sequence number of the network key it was derived from.
pub fn transport_basic_authorization_key(
    key: &Key,
    sequence: u8,
    destination: u64,
    source: u64,
) -> Vec<u8> {
    let mut out = vec![CMD_TRANSPORT_KEY, KEY_TYPE_BASIC_AUTHORIZATION];
    out.extend_from_slice(key);
    out.push(sequence);
    out.extend(destination.to_le_bytes());
    out.extend(source.to_le_bytes());
    out
}

/// Switch-Key command payload (Zigbee PRO 4.4.10.5): make the network key with this sequence
/// number the active one.
pub fn switch_key(sequence: u8) -> Vec<u8> {
    vec![CMD_SWITCH_KEY, sequence]
}

/// Tunnel command payload: the destination device and the complete APS-secured frame its
/// parent router hands to it.
pub fn tunnel(destination: u64, frame: &[u8]) -> Vec<u8> {
    let mut out = vec![CMD_TUNNEL];
    out.extend(destination.to_le_bytes());
    out.extend_from_slice(frame);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data_frame() -> Frame {
        Frame {
            kind: Kind::Data,
            delivery: DELIVERY_UNICAST,
            ack_request: true,
            destination_endpoint: Some(1),
            group: None,
            cluster: 6,
            profile: 0x0104,
            source_endpoint: 1,
            counter: 77,
            payload: vec![0x01, 0x05, 0x01],
        }
    }

    #[test]
    fn data_frames_round_trip() {
        let frame = data_frame();
        let bytes = frame.encode();
        assert_eq!(bytes[0], 0x40);
        let parsed = parse(&bytes).unwrap();
        assert_eq!(parsed.frame, frame);
        assert_eq!(parsed.security, None);
        let mut group = frame.clone();
        group.delivery = DELIVERY_GROUP;
        group.group = Some(0x0042);
        group.destination_endpoint = None;
        group.ack_request = false;
        assert_eq!(parse(&group.encode()).unwrap().frame, group);
    }

    #[test]
    fn transport_key_is_secured_with_the_key_transport_key() {
        let source = 0x00124b00aabbccdd;
        let network_key = [0x11; 16];
        let command = Frame {
            kind: Kind::Command,
            delivery: DELIVERY_UNICAST,
            ack_request: false,
            destination_endpoint: None,
            group: None,
            cluster: 0,
            profile: 0,
            source_endpoint: 0,
            counter: 3,
            payload: transport_network_key(&network_key, 0, 0x1122, source),
        };
        let kt = security::key_transport_key(&security::DEFAULT_TC_LINK_KEY);
        let bytes = command.encode_secured(&kt, security::KEY_ID_TRANSPORT, 5, source);
        assert_eq!(bytes[0], 0x21);
        let parsed = parse(&bytes).unwrap();
        assert_eq!(
            parsed.security.as_ref().unwrap().key_id,
            security::KEY_ID_TRANSPORT
        );
        let (opened, secured) = parse(&bytes).unwrap().open(&kt, 0).unwrap();
        assert_eq!(secured.counter, 5);
        assert_eq!(opened.payload[0], CMD_TRANSPORT_KEY);
        assert_eq!(&opened.payload[2..18], &network_key);
        assert!(
            parse(&bytes)
                .unwrap()
                .open(&security::DEFAULT_TC_LINK_KEY, 0)
                .is_none()
        );
    }

    #[test]
    fn secured_data_with_the_link_key() {
        let key = [0x42; 16];
        let frame = data_frame();
        let bytes = frame.encode_secured(&key, security::KEY_ID_DATA, 9, 1);
        let (opened, _) = parse(&bytes).unwrap().open(&key, 0).unwrap();
        assert_eq!(opened.payload, frame.payload);
        assert_eq!(parse(&[0x80, 0]), None);
    }

    #[test]
    fn fragments_and_their_acknowledgements_carry_the_extended_header() {
        let first = Extended {
            fragmentation: FRAGMENT_FIRST,
            block: 4,
            ack_bitfield: None,
        };
        let frame = data_frame();
        let bytes = frame.encode_with(Some(first));
        // Frame control with the extended header bit, addressing, counter, then the extended
        // frame control and the number of blocks.
        assert_eq!(bytes[0], 0xc0);
        assert_eq!(&bytes[8..10], &[FRAGMENT_FIRST, 4]);
        let parsed = parse(&bytes).unwrap();
        assert_eq!(parsed.extended, Some(first));
        assert_eq!(parsed.frame, frame);
        // A later block, APS-secured: the authentication covers the extended header.
        let later = Extended {
            fragmentation: FRAGMENT_LATER,
            block: 2,
            ack_bitfield: None,
        };
        let key = [0x42; 16];
        let mut secured = frame.encode_secured_with(Some(later), &key, KEY_ID, 9, 1);
        let parsed = parse(&secured).unwrap();
        assert_eq!(parsed.extended, Some(later));
        let (opened, _) = parsed.open(&key, 0).unwrap();
        assert_eq!(opened.payload, frame.payload);
        secured[9] ^= 1;
        assert!(parse(&secured).unwrap().open(&key, 0).is_none());
        // The acknowledgement of block 2 names it and the blocks that arrived.
        let mut ack = frame.clone();
        ack.kind = Kind::Ack;
        ack.payload.clear();
        let acknowledged = Extended {
            fragmentation: FRAGMENT_LATER,
            block: 2,
            ack_bitfield: Some(0x01),
        };
        let parsed = parse(&ack.encode_with(Some(acknowledged))).unwrap();
        assert_eq!(parsed.extended, Some(acknowledged));
        assert_eq!(parsed.frame.kind, Kind::Ack);
        // Reserved fragmentation values and truncated extended headers are refused; an
        // extended header that marks no fragmentation is one byte long.
        let mut reserved = frame.encode_with(Some(first));
        reserved[8] = 3;
        assert_eq!(parse(&reserved), None);
        assert_eq!(parse(&bytes[..9]), None);
        let mut plain = frame.encode();
        plain[0] |= 0x80;
        plain.insert(8, 0);
        let parsed = parse(&plain).unwrap();
        assert_eq!(parsed.extended, None);
        assert_eq!(parsed.frame.payload, frame.payload);
    }
    const KEY_ID: u8 = security::KEY_ID_DATA;
}
