//! Spinel commands and properties used to drive an IEEE 802.15.4 radio co-processor.
//!
//! Numeric identifiers are protocol facts from the Spinel specification as implemented by
//! OpenThread RCP firmware. Behavior against physical RCP firmware is not yet validated.

pub const CMD_RESET: u32 = 1;
pub const CMD_PROP_VALUE_GET: u32 = 2;
pub const CMD_PROP_VALUE_SET: u32 = 3;
pub const CMD_PROP_VALUE_INSERT: u32 = 4;
pub const CMD_PROP_VALUE_REMOVE: u32 = 5;
pub const CMD_PROP_VALUE_IS: u32 = 6;
pub const CMD_PROP_VALUE_INSERTED: u32 = 7;
pub const CMD_PROP_VALUE_REMOVED: u32 = 8;

pub const PROP_LAST_STATUS: u32 = 0;
pub const PROP_PROTOCOL_VERSION: u32 = 1;
pub const PROP_NCP_VERSION: u32 = 2;
pub const PROP_CAPS: u32 = 5;
pub const PROP_HWADDR: u32 = 8;
pub const PROP_PHY_ENABLED: u32 = 0x20;
pub const PROP_PHY_CHAN: u32 = 0x21;
pub const PROP_PHY_CCA_THRESHOLD: u32 = 0x24;
pub const PROP_PHY_TX_POWER: u32 = 0x25;
/// Scan state: 0 idle, 2 energy scan. An OpenThread RCP scans one channel per request and
/// reports it idle again after the result.
pub const PROP_MAC_SCAN_STATE: u32 = 0x30;
/// Channels to scan, one byte each; an OpenThread RCP takes exactly one.
pub const PROP_MAC_SCAN_MASK: u32 = 0x31;
/// Milliseconds per scanned channel, unsigned 16-bit little endian.
pub const PROP_MAC_SCAN_PERIOD: u32 = 0x32;
/// Unsolicited energy scan result: channel (u8) and the strongest RSSI heard (i8, dBm).
pub const PROP_MAC_ENERGY_SCAN_RESULT: u32 = 0x39;
pub const SCAN_STATE_IDLE: u8 = 0;
pub const SCAN_STATE_ENERGY: u8 = 2;
pub const PROP_MAC_15_4_LADDR: u32 = 0x34;
pub const PROP_MAC_15_4_SADDR: u32 = 0x35;
pub const PROP_MAC_15_4_PANID: u32 = 0x36;
pub const PROP_MAC_RAW_STREAM_ENABLED: u32 = 0x37;
pub const PROP_MAC_RX_ON_WHEN_IDLE_MODE: u32 = 0x3b;
pub const PROP_MAC_SRC_MATCH_ENABLED: u32 = 0x1303;
pub const PROP_MAC_SRC_MATCH_SHORT_ADDRESSES: u32 = 0x1304;
pub const PROP_MAC_SRC_MATCH_EXTENDED_ADDRESSES: u32 = 0x1305;
pub const PROP_STREAM_RAW: u32 = 0x71;
pub const PROP_RCP_API_VERSION: u32 = 0xb0;

pub const STATUS_OK: u32 = 0;
pub const STATUS_NO_ACK: u32 = 17;
pub const STATUS_CCA_FAILURE: u32 = 18;
pub const STATUS_RESET_BEGIN: u32 = 112;
pub const STATUS_RESET_END: u32 = 128;

/// Header byte: flag `10`, interface 0, transaction ID (0 is unsolicited).
pub fn header(tid: u8) -> u8 {
    0x80 | (tid & 0x0f)
}

/// Packed unsigned integer: little-endian 7-bit groups with continuation bit.
pub fn put_uint(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}
pub fn get_uint(data: &[u8]) -> Option<(u32, &[u8])> {
    let mut value = 0u32;
    for (index, byte) in data.iter().enumerate().take(4) {
        value |= u32::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return Some((value, &data[index + 1..]));
        }
    }
    None
}

pub fn command(tid: u8, command: u32, property: Option<u32>, value: &[u8]) -> Vec<u8> {
    let mut out = vec![header(tid)];
    put_uint(&mut out, command);
    if let Some(property) = property {
        put_uint(&mut out, property);
    }
    out.extend_from_slice(value);
    out
}

#[derive(Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    pub tid: u8,
    pub command: u32,
    pub property: u32,
    pub value: &'a [u8],
}
pub fn parse(frame: &[u8]) -> Option<Frame<'_>> {
    let (&head, rest) = frame.split_first()?;
    if head & 0xc0 != 0x80 || head & 0x30 != 0 {
        return None;
    }
    let (command, rest) = get_uint(rest)?;
    let (property, value) = get_uint(rest)?;
    Some(Frame {
        tid: head & 0x0f,
        command,
        property,
        value,
    })
}

/// How the RCP sends each frame: channel-access attempts (CSMA backoffs, 0-5 under IEEE
/// 802.15.4) and retries of a frame that was not acknowledged (0-7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transmit {
    pub csma_backoffs: u8,
    pub frame_retries: u8,
}
impl Default for Transmit {
    fn default() -> Self {
        Self {
            csma_backoffs: 4,
            frame_retries: 3,
        }
    }
}

/// Raw transmit request: PSDU without FCS plus OpenThread transmit metadata. The RCP
/// computes the FCS, so two placeholder bytes complete the PSDU length.
pub fn raw_transmit(psdu: &[u8], channel: u8, settings: Transmit) -> Vec<u8> {
    let mut out = Vec::with_capacity(psdu.len() + 20);
    out.extend(((psdu.len() + 2) as u16).to_le_bytes());
    out.extend_from_slice(psdu);
    out.extend([0, 0]);
    // channel, CSMA backoffs, frame retries, CSMA enabled, header updated, retransmission,
    // security processed, transmit delay, delay base time and the channel to receive on
    // afterwards, which stays the network's channel.
    out.extend([
        channel,
        settings.csma_backoffs,
        settings.frame_retries,
        1,
        0,
        0,
        1,
    ]);
    out.extend([0; 8]);
    out.push(channel);
    out
}

/// An energy scan result value: the scanned channel and the strongest signal heard on it.
pub fn energy_scan_result(value: &[u8]) -> Option<(u8, i8)> {
    match value {
        [channel, rssi] if (11..=26).contains(channel) => Some((*channel, *rssi as i8)),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Received<'a> {
    /// PSDU without the two FCS bytes.
    pub psdu: &'a [u8],
    pub rssi: i8,
    pub lqi: Option<u8>,
}
/// Parse a received raw frame and the metadata fields this stack uses.
pub fn raw_received(value: &[u8]) -> Option<Received<'_>> {
    let length = usize::from(u16::from_le_bytes(value.get(..2)?.try_into().ok()?));
    if !(5..=129).contains(&length) {
        return None;
    }
    let frame = value.get(2..2 + length)?;
    let rest = &value[2 + length..];
    let rssi = rest.first().copied().unwrap_or(127) as i8;
    // rssi, noise floor, flags (u16), then a length-prefixed PHY struct: channel, LQI, time.
    let lqi = rest
        .get(4..6)
        .and_then(|len| (u16::from_le_bytes([len[0], len[1]]) >= 2).then(|| rest.get(7)))
        .flatten()
        .copied();
    Some(Received {
        psdu: &frame[..length - 2],
        rssi,
        lqi,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_integers_and_commands_round_trip() {
        for value in [0, 1, 127, 128, 0x1303, 0x0fff_ffff] {
            let mut out = vec![];
            put_uint(&mut out, value);
            assert_eq!(get_uint(&out), Some((value, &[][..])));
        }
        let mut out = vec![];
        put_uint(&mut out, 0x1303);
        assert_eq!(out, [0x83, 0x26]);
        let frame = command(
            3,
            CMD_PROP_VALUE_SET,
            Some(PROP_MAC_SRC_MATCH_ENABLED),
            &[1],
        );
        assert_eq!(
            parse(&frame),
            Some(Frame {
                tid: 3,
                command: CMD_PROP_VALUE_SET,
                property: PROP_MAC_SRC_MATCH_ENABLED,
                value: &[1]
            })
        );
        assert_eq!(parse(&[0x40, 6, 0]), None);
    }

    #[test]
    fn raw_frames_carry_psdu_and_metadata() {
        let tx = raw_transmit(&[1, 2, 3], 15, Transmit::default());
        assert_eq!(&tx[..7], &[5, 0, 1, 2, 3, 0, 0]);
        assert_eq!(tx[7], 15);
        assert_eq!(tx[8..10], [4, 3], "default backoffs and retries");
        let busy = Transmit {
            csma_backoffs: 5,
            frame_retries: 7,
        };
        assert_eq!(raw_transmit(&[1, 2, 3], 15, busy)[8..10], [5, 7]);
        assert_eq!(tx.len(), 7 + 7 + 8 + 1);
        assert_eq!(
            tx[tx.len() - 1],
            15,
            "receive on the same channel afterwards"
        );
        let mut rx = vec![7, 0, 9, 8, 7, 6, 5, 0xaa, 0xbb, 0xd6, 0x9c, 0, 0];
        rx.extend([10, 0, 15, 200]);
        rx.extend([0; 8]);
        let parsed = raw_received(&rx).unwrap();
        assert_eq!(parsed.psdu, &[9, 8, 7, 6, 5]);
        assert_eq!(parsed.rssi, -42);
        assert_eq!(parsed.lqi, Some(200));
        assert_eq!(raw_received(&[200, 0]), None);
    }

    #[test]
    fn energy_scan_results_name_a_zigbee_channel_and_a_signed_level() {
        assert_eq!(energy_scan_result(&[15, 0xd3]), Some((15, -45)));
        assert_eq!(energy_scan_result(&[26, 0x80]), Some((26, -128)));
        assert_eq!(
            energy_scan_result(&[10, 0xd3]),
            None,
            "not a 2.4 GHz Zigbee channel"
        );
        assert_eq!(energy_scan_result(&[15]), None);
        assert_eq!(energy_scan_result(&[15, 0xd3, 0]), None);
    }
}
