//! Touchlink on an ESPZB NCP through the Inter-PAN extension of ESPZB protocol 1.2
//! (capability bit 10, INTER_PAN): EXT_INTERPAN_START moves the radio to a channel and
//! forwards Touchlink frames as EXT_INTERPAN_INDICATION, EXT_INTERPAN_SEND transmits one frame
//! and confirms it with EXT_INTERPAN_SEND_DONE under the request's sequence number, and
//! EXT_INTERPAN_STOP returns to the network's channel. The NCP also returns by itself ten
//! seconds after the last Inter-PAN command or when the host connection closes.
use super::{espzb_link::Link, espzb_wire::Frame, protocol::Failure, touchlink::InterPan};
use crate::touchlink::{Destination, Heard};
use std::sync::Arc;
use tokio::{
    sync::{broadcast, watch},
    time::Instant,
};

pub const START: u16 = 0x0e50;
pub const SEND: u16 = 0x0e51;
pub const STOP: u16 = 0x0e52;
pub const INDICATION: u16 = 0x0e53;
pub const SEND_DONE: u16 = 0x0e54;
/// EXT_GET_INFO capability: the Inter-PAN commands above.
pub const INTER_PAN: u32 = 1 << 10;
const CHANNEL_GET: u16 = 0x0013;

pub struct Radio<'a> {
    pub link: &'a Link,
}
/// EXT_INTERPAN_INDICATION: source IEEE address and PAN, destination mode, cluster, profile,
/// RSSI, link quality, then the length-prefixed ZCL frame.
pub fn indication(frame: &Frame) -> Option<Heard> {
    if frame.id != INDICATION {
        return None;
    }
    let p = &frame.data;
    let source = u64::from_le_bytes(p.get(..8)?.try_into().ok()?);
    let cluster = u16::from_le_bytes([*p.get(11)?, *p.get(12)?]);
    let profile = u16::from_le_bytes([*p.get(13)?, *p.get(14)?]);
    let length = usize::from(*p.get(17)?);
    let zcl = p.get(18..18 + length)?.to_vec();
    (cluster == crate::touchlink::CLUSTER
        && profile == crate::touchlink::PROFILE
        && ![0, u64::MAX].contains(&source))
    .then(|| Heard {
        source,
        zcl,
        rssi: Some(p[15] as i8).filter(|r| *r != 127),
        lqi: Some(p[16]),
    })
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
        indication(frame)
    }
    async fn network_channel(&self, expires: Instant) -> Result<u8, Failure> {
        self.link
            .successful(CHANNEL_GET, vec![], expires)
            .await
            .map_err(Failure::rejected)?
            .first()
            .copied()
            .filter(|c| (11..=26).contains(c))
            .ok_or_else(|| Failure::rejected("invalid ESPZB channel"))
    }
    async fn prepare(&self, _expires: Instant) -> Result<(), Failure> {
        if self.link.info.capabilities & INTER_PAN == 0 {
            return Err(Failure::rejected(
                "This ESPZB NCP firmware has no Inter-PAN support for Touchlink",
            )
            .with_code(crate::touchlink::UNAVAILABLE));
        }
        Ok(())
    }
    async fn tune(&self, channel: u8, expires: Instant) -> Result<(), Failure> {
        self.link
            .successful(START, vec![channel], expires)
            .await
            .map_err(Failure::rejected)?;
        Ok(())
    }
    async fn restore(&self, _channel: u8, expires: Instant) -> Result<(), Failure> {
        self.link
            .successful(STOP, vec![], expires)
            .await
            .map_err(Failure::rejected)?;
        Ok(())
    }
    async fn send(
        &self,
        destination: Destination,
        zcl: Vec<u8>,
        expires: Instant,
    ) -> Result<(), Failure> {
        if zcl.len() > 100 {
            return Err(Failure::rejected("Inter-PAN frame exceeds its bound"));
        }
        let mut data = Vec::with_capacity(14 + zcl.len());
        match destination {
            Destination::Broadcast => {
                data.push(2);
                data.extend(0xffffu16.to_le_bytes());
                data.extend([0; 6]);
            }
            Destination::Ieee(ieee) => {
                data.push(3);
                data.extend(ieee.to_le_bytes());
            }
        }
        data.extend(crate::touchlink::CLUSTER.to_le_bytes());
        data.extend(crate::touchlink::PROFILE.to_le_bytes());
        data.push(zcl.len() as u8);
        data.extend(zcl);
        let mut frames = self.link.subscribe();
        let mut health = self.link.health();
        let reply = self
            .link
            .request(SEND, data, expires)
            .await
            .map_err(Failure::rejected)?;
        let status = *reply
            .data
            .first()
            .ok_or_else(|| Failure::rejected("ESPZB Inter-PAN response lacks status"))?;
        if status != 0 {
            self.link.release(&reply);
            return Err(Failure::rejected(format!(
                "ESPZB refused the Inter-PAN frame: {status:02x}"
            )));
        }
        let done = tokio::time::timeout_at(expires, async {
            loop {
                tokio::select! {
                    f = frames.recv() => {
                        let f = f.map_err(Failure::unknown)?;
                        if f.id == SEND_DONE && f.sequence == reply.sequence {
                            return f.data.first().copied().ok_or_else(|| Failure::unknown("empty ESPZB Inter-PAN confirmation"));
                        }
                    }
                    changed = health.changed() => if changed.is_err() || !*health.borrow() {
                        return Err(Failure::unknown("ESPZB link closed"));
                    },
                }
            }
        })
        .await
        .map_err(|_| Failure::unknown("ESPZB Inter-PAN transmission not confirmed"))??;
        self.link.release(&reply);
        if done != 0 {
            return Err(Failure::rejected(format!(
                "Inter-PAN transmission failed with MAC status {done:#04x}"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn indications_carry_the_sender_and_its_touchlink_frame() {
        let zcl = [0x19, 1, 1, 7];
        let mut data = 0x0017880100abcdefu64.to_le_bytes().to_vec();
        data.extend(0x5a5au16.to_le_bytes());
        data.push(3);
        data.extend(0x1000u16.to_le_bytes());
        data.extend(0xc05eu16.to_le_bytes());
        data.extend([(-52i8) as u8, 196, zcl.len() as u8]);
        data.extend(zcl);
        let mut frame = Frame {
            kind: 2,
            id: INDICATION,
            sequence: 0,
            data: data.into(),
        };
        assert_eq!(
            indication(&frame),
            Some(Heard {
                source: 0x0017880100abcdef,
                zcl: zcl.to_vec(),
                rssi: Some(-52),
                lqi: Some(196)
            })
        );
        frame.data[15] = 127;
        assert_eq!(indication(&frame).unwrap().rssi, None);
        frame.data[13] = 0x04;
        assert_eq!(indication(&frame), None);
        frame.data[13] = 0x5e;
        frame.data.truncate(20);
        assert_eq!(indication(&frame), None);
    }
}
