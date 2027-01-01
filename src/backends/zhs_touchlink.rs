//! Touchlink on ZigbeeHostStack. The host builds every Inter-PAN MAC frame itself (IEEE
//! 802.15.4 data frame to PAN 0xFFFF, the stub NWK header 0x000B, the Inter-PAN APS header and
//! the ZCL frame of the Touchlink cluster) and the radio task sends it with Spinel STREAM_RAW
//! on the channel Touchlink moved the radio to, receiving on that channel afterwards. While
//! Touchlink runs, the radio task holds the network's own transmissions, hands Inter-PAN
//! frames it hears to this driver and ignores everything else it hears off the network's
//! channel; it returns to the network's channel at the end and confirms it by the radio's
//! answer, or sets the radio up again from the start.
use super::{
    aps::Transport,
    protocol::Failure,
    touchlink::InterPan,
    zhs_session::{Control, Frame, InterPanControl, Zhs},
};
use crate::touchlink::{Destination, Heard};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU8, Ordering},
};
use tokio::{
    sync::{broadcast, watch},
    time::Instant,
};

/// The largest MAC frame without its checksum (aMaxPHYPacketSize 127).
const MAX_PSDU: usize = 125;

pub struct Radio<'a> {
    link: &'a Zhs,
    /// The PAN identifier and IEEE address Inter-PAN frames come from, from `prepare`.
    identity: OnceLock<(u16, u64)>,
    /// MAC sequence numbers of Inter-PAN frames; the host sets them for raw transmissions.
    sequence: AtomicU8,
}
impl<'a> Radio<'a> {
    pub fn new(link: &'a Zhs) -> Self {
        Self {
            link,
            identity: OnceLock::new(),
            sequence: AtomicU8::new(rand::random()),
        }
    }
    async fn control<T>(
        &self,
        control: impl FnOnce(tokio::sync::oneshot::Sender<Result<T, String>>) -> InterPanControl,
        expires: Instant,
    ) -> Result<T, Failure> {
        self.link
            .ask(|reply| Control::InterPan(control(reply)), expires)
            .await?
            .map_err(Failure::rejected)
    }
}
/// The frame, its MAC sequence number set; `None` for a frame longer than the radio sends.
fn frame(
    destination: Destination,
    pan: u16,
    ieee: u64,
    zcl: &[u8],
    sequence: u8,
) -> Option<Vec<u8>> {
    let mut psdu = crate::touchlink::mac_frame(destination, pan, ieee, zcl);
    psdu[2] = sequence;
    (psdu.len() <= MAX_PSDU).then_some(psdu)
}
impl InterPan for Radio<'_> {
    type Frame = Frame;
    fn subscribe(&self) -> broadcast::Receiver<Arc<Frame>> {
        self.link.frames.subscribe()
    }
    fn health(&self) -> watch::Receiver<bool> {
        self.link.alive.clone()
    }
    fn heard(&self, frame: &Frame) -> Option<Heard> {
        let Frame::InterPan { psdu, lqi, rssi } = frame else {
            return None;
        };
        let (source, zcl) = crate::touchlink::parse_mac(psdu)?;
        Some(Heard {
            source,
            zcl,
            rssi: *rssi,
            lqi: Some(*lqi),
        })
    }
    async fn network_channel(&self, expires: Instant) -> Result<u8, Failure> {
        Ok(Transport::network_channel(self.link, expires).await?.0)
    }
    async fn prepare(&self, expires: Instant) -> Result<(), Failure> {
        let identity = self.control(InterPanControl::Begin, expires).await?;
        self.identity
            .set(identity)
            .map_err(|_| Failure::rejected("Touchlink was prepared twice"))
    }
    async fn tune(&self, channel: u8, expires: Instant) -> Result<(), Failure> {
        self.control(|reply| InterPanControl::Tune { channel, reply }, expires)
            .await
    }
    /// The radio task bounds the move by the radio's answer; a radio that does not confirm it
    /// is reset and set up again, so a failure here is never a claim the channel is right.
    async fn restore(&self, _channel: u8, expires: Instant) -> Result<(), Failure> {
        self.control(InterPanControl::End, expires)
            .await
            .map_err(|e| Failure::unknown(e.message))
    }
    async fn send(
        &self,
        destination: Destination,
        zcl: Vec<u8>,
        expires: Instant,
    ) -> Result<(), Failure> {
        let &(pan, ieee) = self
            .identity
            .get()
            .ok_or_else(|| Failure::rejected("Touchlink was not prepared"))?;
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let psdu = frame(destination, pan, ieee, &zcl, sequence)
            .ok_or_else(|| Failure::rejected("Inter-PAN frame exceeds the MAC payload"))?;
        self.control(|reply| InterPanControl::Send { psdu, reply }, expires)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inter_pan_frames_carry_the_sequence_and_round_trip_through_the_parser() {
        let zcl = crate::touchlink::scan_request(9, 0x1234_5678);
        let psdu = frame(
            Destination::Broadcast,
            0x1a62,
            0x0012_4b00_0000_0001,
            &zcl,
            0x42,
        )
        .unwrap();
        assert_eq!(psdu[2], 0x42);
        // Broadcast to PAN and address 0xFFFF, from the coordinator's PAN and IEEE address,
        // with the stub NWK header and the broadcast Inter-PAN APS header.
        assert_eq!(&psdu[3..7], &[0xff, 0xff, 0xff, 0xff]);
        assert_eq!(&psdu[7..9], &0x1a62u16.to_le_bytes());
        assert_eq!(&psdu[17..20], &[0x0b, 0x00, 0x0b]);
        let (source, parsed) = crate::touchlink::parse_mac(&psdu).unwrap();
        assert_eq!((source, parsed), (0x0012_4b00_0000_0001, zcl));
        // A unicast asks for a MAC acknowledgement and names the target's IEEE address.
        let unicast = frame(
            Destination::Ieee(0x0017_8801_00ab_cdef),
            0x1a62,
            0x0012_4b00_0000_0001,
            &crate::touchlink::reset_request(1, 7),
            0,
        )
        .unwrap();
        assert_eq!(
            u16::from_le_bytes([unicast[0], unicast[1]]) & 0x0020,
            0x0020
        );
        assert_eq!(&unicast[5..13], &0x0017_8801_00ab_cdefu64.to_le_bytes());
        // A frame longer than the radio sends is refused.
        assert!(frame(Destination::Broadcast, 1, 2, &[0; 110], 0).is_none());
    }
}
