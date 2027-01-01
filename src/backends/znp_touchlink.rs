//! Touchlink on Z-Stack: `AF_INTER_PAN_CTL` moves the radio (1 sets a channel, 0 restores the
//! network channel) and names endpoint 12 as the Inter-PAN endpoint (2), registered first with
//! the Touchlink profile; `AF_DATA_REQUEST_EXT` sends to PAN 0xFFFF and endpoint 0xFE, and
//! answers arrive as `AF_INCOMING_MSG_EXT`. Command layouts as documented by MIT-licensed
//! zigbee-herdsman `src/adapter/z-stack/{adapter/zStackAdapter,adapter/endpoints,znp/definition}.ts`
//! at 4320ae9 (no code copied). Firmware built without INTER_PAN answers the control command
//! with an MT RPC error and reports Touchlink unavailable.
use super::{
    protocol::Failure,
    touchlink::InterPan,
    znp_session::Session,
    znp_wire::{AF, AREQ, Frame},
};
use crate::touchlink::{Destination, Heard};
use std::sync::Arc;
use tokio::{
    sync::{broadcast, watch},
    time::Instant,
};

const DATA_REQUEST_EXT: u8 = 0x02;
const INTER_PAN_CTL: u8 = 0x10;
const INCOMING_MSG_EXT: u8 = 0x82;
/// The host's Inter-PAN endpoint.
pub const ENDPOINT: u8 = 12;
/// Z-Stack needs a moment after leaving Inter-PAN mode before it serves the network again
/// (zigbee-herdsman waits this long).
const SETTLE: std::time::Duration = std::time::Duration::from_secs(3);

pub struct Radio<'a> {
    pub session: &'a Session,
}
impl Radio<'_> {
    async fn control(&self, payload: Vec<u8>, expires: Instant) -> Result<(), Failure> {
        let reply = self
            .session
            .link
            .request(AF, INTER_PAN_CTL, payload, expires)
            .await
            .map_err(|error| {
                Failure::rejected(format!(
                    "This Z-Stack firmware has no Inter-PAN support for Touchlink ({error})"
                ))
                .with_code(crate::touchlink::UNAVAILABLE)
            })?;
        match reply.payload.first() {
            Some(0) => Ok(()),
            status => Err(Failure::rejected(format!(
                "Z-Stack refused the Inter-PAN request (status {status:?})"
            ))),
        }
    }
}
/// The Touchlink frame of an AF_INCOMING_MSG_EXT from an IEEE-addressed sender: group,
/// cluster, address mode, address, source endpoint and PAN, destination endpoint, broadcast
/// flag, link quality, security, timestamp, sequence, 16-bit length and the data.
pub fn incoming(frame: &Frame) -> Option<Heard> {
    if (frame.kind, frame.subsystem, frame.command) != (AREQ, AF, INCOMING_MSG_EXT) {
        return None;
    }
    let p = &frame.payload;
    let cluster = u16::from_le_bytes([*p.get(2)?, *p.get(3)?]);
    if cluster != crate::touchlink::CLUSTER || *p.get(4)? != 3 {
        return None;
    }
    let source = u64::from_le_bytes(p.get(5..13)?.try_into().ok()?);
    let length = usize::from(u16::from_le_bytes([*p.get(25)?, *p.get(26)?]));
    let zcl = p.get(27..27 + length)?.to_vec();
    (![0, u64::MAX].contains(&source)).then_some(Heard {
        source,
        zcl,
        rssi: None,
        lqi: Some(p[18]),
    })
}
impl InterPan for Radio<'_> {
    type Frame = Frame;
    fn subscribe(&self) -> broadcast::Receiver<Arc<Frame>> {
        self.session.link.subscribe()
    }
    fn health(&self) -> watch::Receiver<bool> {
        self.session.link.health()
    }
    fn heard(&self, frame: &Frame) -> Option<Heard> {
        incoming(frame)
    }
    async fn network_channel(&self, expires: Instant) -> Result<u8, Failure> {
        self.session.channel(expires).await
    }
    /// AF_REGISTER of endpoint 12 with the Touchlink profile (an earlier host session's
    /// registration is the same), then the Inter-PAN endpoint registration.
    async fn prepare(&self, expires: Instant) -> Result<(), Failure> {
        let mut endpoint = vec![ENDPOINT];
        endpoint.extend(crate::touchlink::PROFILE.to_le_bytes());
        endpoint.extend([0x05, 0x00, 0, 0, 0, 0]);
        let registered = self
            .session
            .link
            .request(AF, 0, endpoint, expires)
            .await
            .map_err(Failure::rejected)?;
        if !matches!(registered.payload.first(), Some(&0 | &0xb8)) {
            return Err(Failure::rejected(
                "Z-Stack refused the Touchlink endpoint registration",
            ));
        }
        self.control(vec![2, ENDPOINT], expires).await
    }
    async fn tune(&self, channel: u8, expires: Instant) -> Result<(), Failure> {
        self.control(vec![1, channel], expires).await
    }
    async fn restore(&self, _channel: u8, expires: Instant) -> Result<(), Failure> {
        self.control(vec![0], expires).await?;
        tokio::time::sleep(SETTLE.min(expires.saturating_duration_since(Instant::now()))).await;
        Ok(())
    }
    async fn send(
        &self,
        destination: Destination,
        zcl: Vec<u8>,
        expires: Instant,
    ) -> Result<(), Failure> {
        let (mode, address) = match destination {
            Destination::Broadcast => (2, 0xffffu64),
            Destination::Ieee(ieee) => (3, ieee),
        };
        let sequence = self.session.transaction(expires).await?;
        let mut payload = vec![mode];
        payload.extend(address.to_le_bytes());
        payload.push(0xfe);
        payload.extend(0xffffu16.to_le_bytes());
        payload.push(ENDPOINT);
        payload.extend(crate::touchlink::CLUSTER.to_le_bytes());
        payload.extend([sequence, 0, 30]);
        payload.extend((zcl.len() as u16).to_le_bytes());
        payload.extend(zcl);
        let reply = self
            .session
            .link
            .request(AF, DATA_REQUEST_EXT, payload, expires)
            .await
            .map_err(Failure::rejected)?;
        if reply.payload.first() != Some(&0) {
            return Err(Failure::rejected("Z-Stack refused the Inter-PAN frame"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extended_incoming_messages_from_ieee_senders_are_touchlink_frames() {
        let zcl = [0x19, 1, 1, 9, 9];
        let mut p = vec![0, 0];
        p.extend(0x1000u16.to_le_bytes());
        p.push(3);
        p.extend(0x0017880100abcdefu64.to_le_bytes());
        p.push(0xfe);
        p.extend(0x5a5au16.to_le_bytes());
        p.extend([ENDPOINT, 0, 190, 0]);
        p.extend(0u32.to_le_bytes());
        p.push(0);
        p.extend((zcl.len() as u16).to_le_bytes());
        p.extend(zcl);
        let mut frame = Frame {
            kind: AREQ,
            subsystem: AF,
            command: INCOMING_MSG_EXT,
            payload: p,
        };
        assert_eq!(
            incoming(&frame),
            Some(Heard {
                source: 0x0017880100abcdef,
                zcl: zcl.to_vec(),
                rssi: None,
                lqi: Some(190)
            })
        );
        // A short-addressed sender, another cluster and a truncated payload are ignored.
        frame.payload[4] = 2;
        assert_eq!(incoming(&frame), None);
        frame.payload[4] = 3;
        frame.payload[2] = 6;
        assert_eq!(incoming(&frame), None);
        frame.payload[2] = 0;
        frame.payload.pop();
        assert_eq!(incoming(&frame), None);
    }
}
