//! Touchlink on EmberZNet: the host builds each Inter-PAN MAC frame and sends it with
//! `sendRawMessage`, moves the radio with `setLogicalAndRadioChannel` and receives Touchlink
//! frames through `macFilterMatchMessageHandler` (or `macPassthroughMessageHandler`) while a
//! host MAC filter for Touchlink answers is set. Frame IDs and callback layouts as documented
//! by MIT-licensed zigbee-herdsman `src/adapter/ember/ezsp/{ezsp,enums}.ts` and
//! `adapter/emberAdapter.ts` at 4320ae9 (no code copied); the filter bits as Silicon Labs
//! documents `EmberMacFilterMatchData` (EmberZNet 6.7 API reference, Ember Common Data Types).
//! The raw completion, the filter-match layout of EZSP 19 and the filter were checked on
//! EmberZNet 9.1.1.
use super::{
    ezsp_link::{Frame, Link},
    protocol::Failure,
    touchlink::InterPan,
};
use crate::touchlink::{Destination, Heard};
use std::sync::Arc;
use tokio::{
    sync::{broadcast, watch},
    time::Instant,
};

/// sendRawMessage with priority and CCA (`sendRawMessageExtended` before EZSP 14).
const SEND_RAW_MESSAGE: u16 = 0x0051;
const SET_LOGICAL_AND_RADIO_CHANNEL: u16 = 0x00b9;
const GET_NETWORK_PARAMETERS: u16 = 0x0028;
const GET_EUI64: u16 = 0x0026;
const MAC_FILTER_MATCH: u16 = 0x0046;
const MAC_PASSTHROUGH: u16 = 0x0097;
const RAW_TRANSMIT_COMPLETE: u16 = 0x0098;
const SET_VALUE: u16 = 0x00ab;
/// EZSP_VALUE_MAC_FILTER_LIST: the raw MAC frames the NCP passes to the host.
const MAC_FILTER_LIST: u8 = 0x09;
/// The one host filter EmberZNet 9.1.1 accepts (a second one is refused with
/// SL_STATUS_INVALID_PARAMETER): an enabled filter (0x0000) for frames to the broadcast PAN
/// (0x0002) from another PAN (0x0004), addressed to this radio's IEEE address (0x0020) from an
/// IEEE address (0x0000), as EmberZNet's `EmberMacFilterMatchData` bits define them. This is
/// how a Touchlink target answers a scan. It matched on hardware where variants of the PAN
/// and destination bits did not.
const TOUCHLINK_FILTER: u16 = 0x0026;
/// EmberTransmitPriority NORMAL.
const PRIORITY_NORMAL: u8 = 1;
/// The packet information of EZSP 14 and later: sender short and long address, binding and
/// address index, LQI, RSSI and a timestamp.
const PACKET_INFO: usize = 18;

pub struct Radio<'a> {
    link: &'a Link,
    pan: u16,
    eui64: u64,
}
impl<'a> Radio<'a> {
    /// The coordinator's PAN ID and EUI64, the source of every Inter-PAN frame.
    pub async fn new(link: &'a Link, expires: Instant) -> Result<Self, Failure> {
        let parameters = link
            .successful(GET_NETWORK_PARAMETERS, vec![], expires)
            .await
            .map_err(Failure::rejected)?;
        let pan = parameters
            .get(9..11)
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .ok_or_else(|| Failure::rejected("invalid EZSP network parameters"))?;
        let eui64 = link
            .request(GET_EUI64, vec![], expires)
            .await
            .map_err(Failure::rejected)?;
        let eui64 = eui64
            .get(..8)
            .and_then(|e| e.try_into().ok())
            .map(u64::from_le_bytes)
            .ok_or_else(|| Failure::rejected("invalid EZSP EUI64"))?;
        Ok(Self { link, pan, eui64 })
    }
    async fn channel(&self, channel: u8, expires: Instant) -> Result<(), Failure> {
        self.link
            .successful(SET_LOGICAL_AND_RADIO_CHANNEL, vec![channel], expires)
            .await
            .map_err(Failure::rejected)?;
        Ok(())
    }
    /// Replaces the NCP's host MAC filters with `filters`.
    async fn filter(&self, filters: &[u16], expires: Instant) -> Result<(), Failure> {
        let mut value = vec![MAC_FILTER_LIST, (filters.len() * 2) as u8];
        value.extend(filters.iter().flat_map(|f| f.to_le_bytes()));
        self.link
            .successful(SET_VALUE, value, expires)
            .await
            .map_err(Failure::rejected)?;
        Ok(())
    }
}
/// The raw MAC frame and reception of a filter-match or passthrough callback.
fn received(version: u8, frame: &Frame) -> Option<(Vec<u8>, Option<u8>, Option<i8>)> {
    let p = frame.data.as_slice();
    let (skip, link) = match (frame.id, version) {
        // Filter index (value from EZSP 18), passthrough type, LQI and RSSI or packet info.
        (MAC_FILTER_MATCH, 13) => (2, Some(2)),
        (MAC_FILTER_MATCH, 14..=17) => (2 + PACKET_INFO, None),
        (MAC_FILTER_MATCH, _) => (3 + PACKET_INFO, None),
        (MAC_PASSTHROUGH, 13) => (1, Some(1)),
        (MAC_PASSTHROUGH, _) => (1 + PACKET_INFO, None),
        _ => return None,
    };
    let (lqi, rssi) = match link {
        Some(offset) => (p.get(offset).copied(), p.get(offset + 1).map(|v| *v as i8)),
        None => {
            // LQI and RSSI sit 12 bytes into the packet information.
            let info = skip - PACKET_INFO + 12;
            (p.get(info).copied(), p.get(info + 1).map(|v| *v as i8))
        }
    };
    let skip = if link.is_some() { skip + 2 } else { skip };
    let length = usize::from(*p.get(skip)?);
    Some((p.get(skip + 1..skip + 1 + length)?.to_vec(), lqi, rssi))
}
/// Whether `echo` is the MAC frame `sent`. The MAC layer assigns the sequence number
/// (byte 2), so it may differ.
fn echoes(echo: &[u8], sent: &[u8]) -> bool {
    echo.len() == sent.len()
        && echo
            .iter()
            .zip(sent)
            .enumerate()
            .all(|(i, (a, b))| i == 2 || a == b)
}
/// The status a `rawTransmitComplete` callback of EZSP 14 or later reports for the MAC frame
/// `sent`, or None when it reports another transmission. The callback echoes the transmitted
/// frame. The EZSP reference lists its length, the frame and a 32-bit status; EmberZNet 9.1.1
/// (EZSP 19) sends the 32-bit status first and the frame without a length (hardware capture,
/// 2026-10-12). Either layout is accepted only when the
/// echo is the frame sent.
fn transmitted(data: &[u8], sent: &[u8]) -> Option<u32> {
    let status = |at: usize| {
        data.get(at..at + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    let length = sent.len();
    if data.len() == 4 + length && echoes(&data[4..], sent) {
        return status(0);
    }
    if data.len() == 1 + length + 4
        && usize::from(data[0]) == length
        && echoes(&data[1..1 + length], sent)
    {
        return status(1 + length);
    }
    None
}
impl InterPan for Radio<'_> {
    type Frame = Frame;
    fn subscribe(&self) -> broadcast::Receiver<Arc<Frame>> {
        self.link.subscribe()
    }
    fn health(&self) -> watch::Receiver<bool> {
        self.link.health()
    }
    fn heard(&self, frame: &Frame) -> Option<Heard> {
        let (mac, lqi, rssi) = received(self.link.version, frame)?;
        let (source, zcl) = crate::touchlink::parse_mac(&mac)?;
        Some(Heard {
            source,
            zcl,
            rssi,
            lqi,
        })
    }
    async fn network_channel(&self, expires: Instant) -> Result<u8, Failure> {
        let parameters = self
            .link
            .successful(GET_NETWORK_PARAMETERS, vec![], expires)
            .await
            .map_err(Failure::rejected)?;
        parameters
            .get(12)
            .copied()
            .filter(|c| (11..=26).contains(c))
            .ok_or_else(|| Failure::rejected("invalid EZSP network channel"))
    }
    /// The NCP drops Inter-PAN frames unless a host MAC filter matches them: EmberZNet 9.1.1
    /// passed no Touchlink scan response to the host with its default settings, nor with
    /// Inter-PAN passthrough flags set, and passed them with [`TOUCHLINK_FILTER`] (hardware
    /// captures, 2026-10-12). The filter is set for the
    /// procedure only.
    async fn prepare(&self, expires: Instant) -> Result<(), Failure> {
        self.filter(&[TOUCHLINK_FILTER], expires)
            .await
            .map_err(|error| {
                Failure::rejected(format!(
                    "This EmberZNet firmware refused the Inter-PAN receive filter Touchlink needs ({error})"
                ))
                .with_code(crate::touchlink::UNAVAILABLE)
            })
    }
    async fn tune(&self, channel: u8, expires: Instant) -> Result<(), Failure> {
        self.channel(channel, expires).await
    }
    async fn restore(&self, channel: u8, expires: Instant) -> Result<(), Failure> {
        self.channel(channel, expires).await?;
        self.filter(&[], expires).await
    }
    /// The NCP reports each raw transmission with `rawTransmitComplete`; a unicast that no
    /// MAC acknowledgement answered fails there. From EZSP 14 the callback echoes the frame,
    /// so only the completion of this frame counts.
    async fn send(
        &self,
        destination: Destination,
        zcl: Vec<u8>,
        expires: Instant,
    ) -> Result<(), Failure> {
        let frame = crate::touchlink::mac_frame(destination, self.pan, self.eui64, &zcl);
        if frame.len() > 125 {
            return Err(Failure::rejected("Inter-PAN frame exceeds the MAC payload"));
        }
        let mut request = Vec::with_capacity(frame.len() + 3);
        request.push(frame.len() as u8);
        request.extend(&frame);
        request.extend([PRIORITY_NORMAL, 1]);
        let mut frames = self.link.subscribe();
        let mut health = self.link.health();
        self.link
            .successful(SEND_RAW_MESSAGE, request, expires)
            .await
            .map_err(Failure::rejected)?;
        let completion = tokio::time::timeout_at(expires, async {
            loop {
                tokio::select! {
                    f = frames.recv() => {
                        let f = f.map_err(Failure::unknown)?;
                        if f.id != RAW_TRANSMIT_COMPLETE {
                            continue;
                        }
                        let mut data = f.data.as_slice();
                        if self.link.version >= 14 {
                            match transmitted(data, &frame) {
                                Some(status) => return Ok(status),
                                None => continue,
                            }
                        }
                        return self.link.status(&mut data).map_err(Failure::unknown);
                    }
                    changed = health.changed() => if changed.is_err() || !*health.borrow() {
                        return Err(Failure::unknown("EZSP link closed"));
                    },
                }
            }
        })
        .await
        .map_err(|_| Failure::unknown("EZSP raw transmission not confirmed"))??;
        if completion != 0 {
            return Err(Failure::rejected(format!(
                "Inter-PAN transmission failed with status {completion:#x}"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(id: u16, data: Vec<u8>) -> Frame {
        Frame { id, data }
    }
    #[test]
    fn raw_completions_report_the_status_of_the_frame_sent() {
        // A scan request broadcast and EmberZNet 9.1.1's completion of it, captured on an
        // EFR32MG24: the 32-bit status, then the frame without a length.
        let sent =
            hex::decode("01c800ffffffffa589563412feff4cf6ec0b000b00105ec011b200bc61bc390412")
                .unwrap();
        let captured = hex::decode(
            "0000000001c800ffffffffa589563412feff4cf6ec0b000b00105ec011b200bc61bc390412",
        )
        .unwrap();
        assert_eq!(transmitted(&captured, &sent), Some(0));
        // An identify request unicast that no MAC acknowledgement answered, captured the same
        // way: SL_STATUS_MAC_NO_ACK_RECEIVED.
        let unicast = hex::decode(
            "21cc00ffff78563412004b120023f3563412feff4cf6ec0b000300105ec0113b06e3eaf9f00100",
        )
        .unwrap();
        let unacknowledged = hex::decode(
            "4000000021cc00ffff78563412004b120023f3563412feff4cf6ec0b000300105ec0113b06e3eaf9f00100",
        )
        .unwrap();
        assert_eq!(transmitted(&unacknowledged, &unicast), Some(0x40));
        assert_eq!(transmitted(&unacknowledged, &sent), None);
        // The layout of the EZSP reference: length, frame, status.
        let mut documented = vec![sent.len() as u8];
        documented.extend(&sent);
        documented.extend(0x0c02u32.to_le_bytes());
        assert_eq!(transmitted(&documented, &sent), Some(0x0c02));
        // The MAC layer may assign another sequence number.
        let mut renumbered = captured.clone();
        renumbered[4 + 2] = 0x77;
        assert_eq!(transmitted(&renumbered, &sent), Some(0));
        // The completion of another frame, or a truncated one, is not this frame's.
        let mut other = captured.clone();
        other[4 + 30] ^= 0xff;
        assert_eq!(transmitted(&other, &sent), None);
        assert_eq!(transmitted(&captured[..captured.len() - 1], &sent), None);
        assert_eq!(transmitted(&[0, 0, 0, 0], &sent), None);
    }
    #[test]
    fn a_captured_filter_match_carries_a_scan_response() {
        // EmberZNet 9.1.1 (EZSP 19) with the Touchlink filter set: a Z-Stack radio's scan
        // response, captured on hardware. Filter value, custom passthrough type, packet
        // information (LQI 216, RSSI -46), then the MAC frame.
        let data = hex::decode(
            "2600100000000000000000000000ffd8d26aa458004501cc55ffff563412feff4cf6ec599c78563412004b12000b000300105ec019a801500f388000050010000100ed5eeeffc000004b1200000b2b1a010001000b5ec010020200",
        )
        .unwrap();
        let (mac, lqi, rssi) = received(19, &frame(MAC_FILTER_MATCH, data)).unwrap();
        assert_eq!((lqi, rssi), (Some(216), Some(-46)));
        let (source, zcl) = crate::touchlink::parse_mac(&mac).unwrap();
        assert_eq!(source, 0x00124b0012345678);
        let response = crate::touchlink::scan_response(&zcl).unwrap();
        assert_eq!(response.transaction, 0x80380f50);
        assert_eq!(response.logical_channel, 11);
        assert_eq!(response.pan_id, 0x1a2b);
        assert_eq!(response.endpoint, Some((11, 0xc05e, 0x0210, 2)));
    }
    #[test]
    fn filter_match_callbacks_carry_the_raw_frame_in_every_layout() {
        let mac = crate::touchlink::mac_frame(
            Destination::Ieee(0x00124b0001abcdef),
            0x1a62,
            0x0017880100abcdef,
            &[0x19, 1, 1],
        );
        // EZSP 13: filter index, passthrough type, LQI 200, RSSI -48, then the frame.
        let mut legacy = vec![0, 0x10, 200, (-48i8) as u8, mac.len() as u8];
        legacy.extend(&mac);
        assert_eq!(
            received(13, &frame(MAC_FILTER_MATCH, legacy)),
            Some((mac.clone(), Some(200), Some(-48)))
        );
        // EZSP 19: a 16-bit filter value, the type and the packet information.
        let mut info = vec![0xfe, 0xff];
        info.extend([0; 8]);
        info.extend([0xff, 0xff, 180, (-60i8) as u8, 0, 0, 0, 0]);
        let mut current = vec![1, 0, 0x10];
        current.extend(&info);
        current.push(mac.len() as u8);
        current.extend(&mac);
        assert_eq!(
            received(19, &frame(MAC_FILTER_MATCH, current)),
            Some((mac.clone(), Some(180), Some(-60)))
        );
        // EZSP 14 to 17: an 8-bit filter index.
        let mut middle = vec![0, 0x10];
        middle.extend(&info);
        middle.push(mac.len() as u8);
        middle.extend(&mac);
        assert_eq!(
            received(14, &frame(MAC_FILTER_MATCH, middle)),
            Some((mac.clone(), Some(180), Some(-60)))
        );
        let mut passthrough = vec![0x01];
        passthrough.extend(&info);
        passthrough.push(mac.len() as u8);
        passthrough.extend(&mac);
        assert_eq!(
            received(19, &frame(MAC_PASSTHROUGH, passthrough)),
            Some((mac.clone(), Some(180), Some(-60)))
        );
        // A truncated callback and other frames are not Touchlink frames.
        let mut short = vec![0, 0x10, 200, 0, mac.len() as u8];
        short.extend(&mac[..10]);
        assert_eq!(received(13, &frame(MAC_FILTER_MATCH, short)), None);
        assert_eq!(received(19, &frame(0x45, vec![0; 40])), None);
    }
}
