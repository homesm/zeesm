//! IEEE 802.15.4-2006 MAC frames used by a Zigbee coordinator (no MAC-layer security).

pub const BROADCAST: u16 = 0xffff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Address {
    None,
    Short(u16),
    Extended(u64),
}
impl Address {
    fn mode(self) -> u16 {
        match self {
            Self::None => 0,
            Self::Short(_) => 2,
            Self::Extended(_) => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Beacon,
    Data,
    Ack,
    Command,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: Kind,
    pub pending: bool,
    pub ack_request: bool,
    pub sequence: u8,
    pub destination_pan: Option<u16>,
    pub destination: Address,
    pub source_pan: Option<u16>,
    pub source: Address,
    pub payload: Vec<u8>,
}

pub const CMD_ASSOCIATION_REQUEST: u8 = 0x01;
pub const CMD_ASSOCIATION_RESPONSE: u8 = 0x02;
pub const CMD_DATA_REQUEST: u8 = 0x04;
pub const CMD_BEACON_REQUEST: u8 = 0x07;

/// Association capability information.
pub const CAP_DEVICE_TYPE_FFD: u8 = 0x02;
pub const CAP_MAINS_POWER: u8 = 0x04;
pub const CAP_RX_ON_WHEN_IDLE: u8 = 0x08;
pub const CAP_ALLOCATE_ADDRESS: u8 = 0x80;

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        let kind = match self.kind {
            Kind::Beacon => 0,
            Kind::Data => 1,
            Kind::Ack => 2,
            Kind::Command => 3,
        };
        let compression = self.destination_pan.is_some()
            && self.source_pan.is_none()
            && self.source != Address::None;
        let fcf: u16 = kind
            | u16::from(self.pending) << 4
            | u16::from(self.ack_request) << 5
            | u16::from(compression) << 6
            | self.destination.mode() << 10
            | self.source.mode() << 14;
        let mut out = Vec::with_capacity(self.payload.len() + 23);
        out.extend(fcf.to_le_bytes());
        out.push(self.sequence);
        if self.destination != Address::None {
            out.extend(self.destination_pan.unwrap_or(BROADCAST).to_le_bytes());
            put_address(&mut out, self.destination);
        }
        if self.source != Address::None {
            if !compression {
                out.extend(self.source_pan.unwrap_or(BROADCAST).to_le_bytes());
            }
            put_address(&mut out, self.source);
        }
        out.extend_from_slice(&self.payload);
        out
    }
    pub fn decode(psdu: &[u8]) -> Option<Self> {
        let fcf = u16::from_le_bytes(psdu.get(..2)?.try_into().ok()?);
        let kind = match fcf & 7 {
            0 => Kind::Beacon,
            1 => Kind::Data,
            2 => Kind::Ack,
            3 => Kind::Command,
            _ => return None,
        };
        // MAC-layer security and frame versions above 2006 are not used by Zigbee PRO.
        if fcf & 0x08 != 0 || (fcf >> 12) & 3 > 1 {
            return None;
        }
        let compression = fcf & 0x40 != 0;
        let mut at = 3;
        let sequence = *psdu.get(2)?;
        let read_address = |mode: u16, at: &mut usize| -> Option<Address> {
            Some(match mode {
                0 => Address::None,
                2 => {
                    let v = u16::from_le_bytes(psdu.get(*at..*at + 2)?.try_into().ok()?);
                    *at += 2;
                    Address::Short(v)
                }
                3 => {
                    let v = u64::from_le_bytes(psdu.get(*at..*at + 8)?.try_into().ok()?);
                    *at += 8;
                    Address::Extended(v)
                }
                _ => return None,
            })
        };
        let destination_mode = (fcf >> 10) & 3;
        let source_mode = (fcf >> 14) & 3;
        let mut destination_pan = None;
        if destination_mode != 0 {
            destination_pan = Some(u16::from_le_bytes(psdu.get(at..at + 2)?.try_into().ok()?));
            at += 2;
        }
        let destination = read_address(destination_mode, &mut at)?;
        let mut source_pan = None;
        if source_mode != 0 {
            if compression {
                source_pan = None;
            } else {
                source_pan = Some(u16::from_le_bytes(psdu.get(at..at + 2)?.try_into().ok()?));
                at += 2;
            }
        }
        let source = read_address(source_mode, &mut at)?;
        Some(Self {
            kind,
            pending: fcf & 0x10 != 0,
            ack_request: fcf & 0x20 != 0,
            sequence,
            destination_pan,
            destination,
            source_pan: if compression {
                destination_pan
            } else {
                source_pan
            },
            source,
            payload: psdu.get(at..)?.to_vec(),
        })
    }
}
fn put_address(out: &mut Vec<u8>, address: Address) {
    match address {
        Address::None => {}
        Address::Short(v) => out.extend(v.to_le_bytes()),
        Address::Extended(v) => out.extend(v.to_le_bytes()),
    }
}

/// Zigbee beacon payload fields the coordinator advertises.
pub struct Beacon {
    pub association_permit: bool,
    pub extended_pan_id: u64,
    pub update_id: u8,
    pub router_capacity: bool,
    pub end_device_capacity: bool,
}
impl Beacon {
    /// MAC beacon payload: superframe specification, GTS and pending fields, then the
    /// Zigbee beacon payload (protocol 0, stack profile 2, protocol version 2).
    pub fn payload(&self) -> Vec<u8> {
        let superframe: u16 = 0x0fff | 1 << 14 | u16::from(self.association_permit) << 15;
        let mut out = superframe.to_le_bytes().to_vec();
        out.extend([0, 0, 0x00, 0x22]);
        out.push(u8::from(self.router_capacity) << 2 | u8::from(self.end_device_capacity) << 7);
        out.extend(self.extended_pan_id.to_le_bytes());
        out.extend([0xff, 0xff, 0xff, self.update_id]);
        out
    }
}

/// The extended PAN ID a Zigbee PRO beacon advertises: the MAC beacon payload's superframe
/// specification, GTS and pending-address fields are skipped, then the Zigbee beacon payload
/// must name protocol 0 and stack profile 2.
pub fn beacon_extended_pan_id(payload: &[u8]) -> Option<u64> {
    let gts = *payload.get(2)?;
    let mut at = 3;
    let descriptors = usize::from(gts & 7);
    if descriptors > 0 {
        at += 1 + 3 * descriptors;
    }
    let pending = *payload.get(at)?;
    at += 1 + 2 * usize::from(pending & 7) + 8 * usize::from((pending >> 4) & 7);
    let zigbee = payload.get(at..at + 15)?;
    if zigbee[0] != 0 || zigbee[1] & 0x0f != 2 {
        return None;
    }
    Some(u64::from_le_bytes(zigbee[3..11].try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beacons_name_their_extended_pan_id() {
        let beacon = Beacon {
            association_permit: false,
            extended_pan_id: 0x0102_0304_0506_0708,
            update_id: 3,
            router_capacity: true,
            end_device_capacity: false,
        };
        assert_eq!(
            beacon_extended_pan_id(&beacon.payload()),
            Some(0x0102_0304_0506_0708)
        );
        // Pending short and extended addresses come before the Zigbee payload.
        let mut pending = beacon.payload();
        pending[3] = 0x11;
        pending.splice(4..4, [0xaa; 10]);
        assert_eq!(
            beacon_extended_pan_id(&pending),
            Some(0x0102_0304_0506_0708)
        );
        // Another protocol or stack profile, or a truncated payload, names none.
        let mut other = beacon.payload();
        other[5] = 0x21;
        assert_eq!(beacon_extended_pan_id(&other), None);
        assert_eq!(beacon_extended_pan_id(&beacon.payload()[..12]), None);
    }

    #[test]
    fn frames_round_trip_with_pan_compression() {
        let frame = Frame {
            kind: Kind::Data,
            pending: false,
            ack_request: true,
            sequence: 7,
            destination_pan: Some(0x1a62),
            destination: Address::Short(0x1234),
            source_pan: None,
            source: Address::Short(0),
            payload: vec![1, 2, 3],
        };
        let bytes = frame.encode();
        assert_eq!(&bytes[..3], &[0x61, 0x88, 7]);
        let decoded = Frame::decode(&bytes).unwrap();
        assert_eq!(decoded.source_pan, Some(0x1a62));
        assert_eq!(decoded.payload, [1, 2, 3]);
        assert_eq!(decoded.destination, Address::Short(0x1234));
    }

    #[test]
    fn beacon_request_and_association_commands_decode() {
        // Beacon request: command, broadcast destination, no source.
        let request = Frame::decode(&[0x03, 0x08, 0x5a, 0xff, 0xff, 0xff, 0xff, 0x07]).unwrap();
        assert_eq!(request.kind, Kind::Command);
        assert_eq!(request.source, Address::None);
        assert_eq!(request.payload, [CMD_BEACON_REQUEST]);
        let association = Frame {
            kind: Kind::Command,
            pending: false,
            ack_request: true,
            sequence: 1,
            destination_pan: Some(0x1a62),
            destination: Address::Short(0),
            source_pan: Some(BROADCAST),
            source: Address::Extended(0x0011_2233_4455_6677),
            payload: vec![CMD_ASSOCIATION_REQUEST, 0x8e],
        };
        let decoded = Frame::decode(&association.encode()).unwrap();
        assert_eq!(decoded, association);
        assert!(Frame::decode(&[0x0b, 0x88, 0]).is_none());
    }

    #[test]
    fn beacon_payload_advertises_permit_and_extended_pan() {
        let beacon = Beacon {
            association_permit: true,
            extended_pan_id: 0xdddd_dddd_dddd_dddd,
            update_id: 0,
            router_capacity: true,
            end_device_capacity: true,
        };
        let payload = beacon.payload();
        assert_eq!(&payload[..2], &[0xff, 0xcf]);
        assert_eq!(payload[5], 0x22);
        assert_eq!(payload[6], 0x84);
        assert_eq!(payload.len(), 19);
    }
}
