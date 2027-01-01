pub use super::aps::{Aps, Device, Sequences, deadline};
use super::{
    aps::{self, Transmission, Transport},
    pairing::Pairing,
    protocol::{Failure, Manager},
    xbee_link::Link,
    xbee_wire::Frame,
};
use crate::install_code::{InstallCode, Secret};
use crate::radio::Undelivered;
use anyhow::{Result, bail};
use std::sync::Arc;
use tokio::{
    sync::{broadcast, watch},
    time::Instant,
};
pub type Session = aps::Session<XBee>;
pub struct XBee(pub Link);
impl std::ops::Deref for XBee {
    type Target = Link;
    fn deref(&self) -> &Link {
        &self.0
    }
}
pub fn incoming(frame: &Frame) -> Result<Option<Aps>> {
    let p = &frame.data;
    if p[0] != 0x91 {
        return Ok(None);
    }
    if p.len() < 18 {
        bail!("truncated explicit receive frame");
    }
    Ok(Some(Aps {
        ieee: format!("0x{:016x}", u64::from_be_bytes(p[1..9].try_into()?)),
        address: u16::from_be_bytes([p[9], p[10]]),
        source: p[11],
        destination: p[12],
        cluster: u16::from_be_bytes([p[13], p[14]]),
        profile: u16::from_be_bytes([p[15], p[16]]),
        unicast: p[17] & 2 == 0,
        payload: p[18..].to_vec(),
        // Explicit receive frames carry neither link quality nor signal strength.
        link: crate::radio::Link::default(),
        // Receive options are not decoded for APS security.
        secured: None,
    }))
}

impl Transport for XBee {
    type Frame = Frame;
    fn name(&self) -> &'static str {
        "xbee"
    }
    fn subscribe(&self) -> broadcast::Receiver<Arc<Frame>> {
        self.0.subscribe()
    }
    fn health(&self) -> watch::Receiver<bool> {
        self.0.health()
    }
    fn incoming(&self, frame: &Frame) -> Result<Option<Aps>> {
        incoming(frame)
    }
    async fn broadcast(
        &self,
        address: u16,
        cluster: u16,
        payload: Vec<u8>,
        expires: Instant,
    ) -> Result<(), Failure> {
        // Explicit addressing to the 64-bit broadcast address, ZDO endpoint. Every device
        // takes the unknown 16-bit address; a narrower broadcast names its 16-bit address
        // in both fields (addressing as documented by zigpy-xbee at 1b81d91, GPL-3.0, no
        // code copied).
        let mut data = vec![0x11, 0];
        if address == 0xffff {
            data.extend(0xffffu64.to_be_bytes());
            data.extend(0xfffeu16.to_be_bytes());
        } else {
            data.extend(u64::from(address).to_be_bytes());
            data.extend(address.to_be_bytes());
        }
        data.extend([0, 0]);
        data.extend(cluster.to_be_bytes());
        data.extend(0u16.to_be_bytes());
        data.extend([0, 0]);
        data.extend(payload);
        let reply = self
            .0
            .request(data, expires)
            .await
            .map_err(Failure::unknown)?;
        if reply.data.get(5) != Some(&0) {
            return Err(Failure::rejected(format!(
                "XBee broadcast status {:?}",
                reply.data.get(5)
            )));
        }
        Ok(())
    }
    async fn network_channel(&self, expires: Instant) -> Result<(u8, Option<u8>), Failure> {
        let channel = self
            .0
            .at(*b"CH", &[], expires)
            .await
            .map_err(Failure::unknown)?;
        match channel.as_slice() {
            [channel] if (11..=26).contains(channel) => Ok((*channel, None)),
            _ => Err(Failure::unknown("invalid XBee channel readback")),
        }
    }
    /// Restrict the coordinator's scan channels to the new channel, as reference hosts do.
    async fn move_channel(
        &self,
        channel: u8,
        _update_id: u8,
        expires: Instant,
    ) -> Result<(), Failure> {
        self.0
            .at(*b"SC", &(1u16 << (channel - 11)).to_be_bytes(), expires)
            .await
            .map_err(Failure::rejected)?;
        Ok(())
    }
    async fn transmit(&self, r: Transmission, expires: Instant) -> Result<(), Failure> {
        let ieee =
            u64::from_str_radix(r.ieee.trim_start_matches("0x"), 16).map_err(Failure::rejected)?;
        let mut data = vec![0x11, 0];
        data.extend(ieee.to_be_bytes());
        data.extend(r.address.to_be_bytes());
        data.extend([if r.profile == 0 { 0 } else { 1 }, r.endpoint]);
        data.extend(r.cluster.to_be_bytes());
        data.extend(r.profile.to_be_bytes());
        // Broadcast radius, then transmit options: APS encryption is 0x20 (as documented
        // by zigpy-xbee at 1b81d91, GPL-3.0, no code copied).
        data.extend([0, if r.aps_security { 0x20 } else { 0 }]);
        data.extend(r.payload);
        let reply = self
            .0
            .request(data, expires)
            .await
            .map_err(Failure::unknown)?;
        if reply.data[5] != 0 {
            super::protocol::log_undelivered(
                r.address,
                cause(reply.data[5]),
                Some(super::protocol::CoordinatorStatus {
                    value: reply.data[5].into(),
                    name: super::status_names::xbee(reply.data[5]),
                }),
            );
            return Err(
                Failure::unknown(format!("XBee APS delivery status {}", reply.data[5]))
                    .because(cause(reply.data[5])),
            );
        }
        Ok(())
    }
}
/// The cause of a failed Transmit Status under XBee delivery status values (as documented by
/// zigpy-xbee at 1b81d91, GPL-3.0, facts only).
fn cause(status: u8) -> Undelivered {
    match status {
        // MAC ACK failure, network ACK failure.
        0x01 | 0x21 => Undelivered::NoAck,
        // CCA failure.
        0x02 => Undelivered::ChannelBusy,
        // Address not found, route not found.
        0x24 | 0x25 => Undelivered::NoRoute,
        // The end device did not poll for its indirect message in time.
        0x03 => Undelivered::Expired,
        // Lack of free buffers, timers and so on; resource depletion.
        0x2c | 0x32 => Undelivered::CoordinatorBusy,
        _ => Undelivered::Other,
    }
}
impl Pairing for Session {
    /// Register Joining Device (0x24): the device's 64-bit address, the reserved 16-bit
    /// address 0xFFFE, key options (0 a link key, 1 an install code with its CRC, which the
    /// firmware hashes) and the key; the firmware answers 0xA4 with a status byte. Frame as
    /// documented by zigpy-xbee at 1b81d91 (GPL-3.0), no code copied.
    async fn install_code(&self, code: &InstallCode, expires: Instant) -> Result<(), Failure> {
        let (options, bytes) = match &code.secret {
            Secret::Code(bytes) => (1, bytes.as_slice()),
            Secret::Key(key) => (0, key.as_slice()),
        };
        let mut data = Vec::with_capacity(13 + bytes.len());
        data.extend([0x24, 0]);
        data.extend(code.ieee.to_be_bytes());
        data.extend(0xfffeu16.to_be_bytes());
        data.push(options);
        data.extend_from_slice(bytes);
        let reply = self
            .link
            .request(data, expires)
            .await
            .map_err(Failure::unknown)?;
        if reply.data.get(2) != Some(&0) {
            return Err(Failure::rejected("XBee refused the install code"));
        }
        Ok(())
    }
    /// `NJ`, the coordinator's own node join time.
    async fn local_window(&self, seconds: u8, expires: Instant) -> Result<(), Failure> {
        // Closing first ensures a repeated duration applies a changed NJ value.
        self.link
            .at(*b"NJ", &[0], expires)
            .await
            .map_err(Failure::unknown)?;
        if seconds > 0 {
            self.link
                .at(*b"NJ", &[seconds], expires)
                .await
                .map_err(Failure::unknown)?;
        }
        Ok(())
    }
}
impl Session {
    pub async fn execute(
        &self,
        command: &crate::radio::Command,
    ) -> Result<serde_json::Value, Failure> {
        use serde_json::json;
        match command.request.action.as_str() {
            "network.permit_join" => super::pairing::permit_join(self, command).await,
            "diagnostics.scan" => {
                let channel = self
                    .link
                    .at(*b"CH", &[], command.deadline)
                    .await
                    .map_err(Failure::rejected)?;
                Ok(
                    json!({"source":"xbee","channel":channel.first(),"known_devices":self.devices.lock().unwrap().len()}),
                )
            }
            "network.channel.set" => self.change_channel(command).await,
            crate::channel_scan::ACTION => {
                let duration = crate::channel_scan::duration(&command.request.arguments)
                    .map_err(Failure::rejected)?
                    .min(super::xbee_formation::MAX_SCAN_DURATION);
                let (current, _) = self.link.network_channel(command.deadline).await?;
                let readings =
                    super::xbee_formation::energy(&self.link, duration, command.deadline)
                        .await
                        .map_err(Failure::rejected)?;
                Ok(crate::channel_scan::report(
                    "xbee",
                    &readings,
                    Some(current),
                    duration,
                ))
            }
            _ => Manager::new(self).execute(command).await,
        }
    }
}

impl super::dispatch::Execute for Session {
    fn execute_command(
        &self,
        command: &crate::radio::Command,
    ) -> impl std::future::Future<
        Output = std::result::Result<serde_json::Value, super::protocol::Failure>,
    > + Send {
        self.execute(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transmit_statuses_name_their_delivery_failure() {
        for (status, expected) in [
            (0x01, Undelivered::NoAck),
            (0x21, Undelivered::NoAck),
            (0x02, Undelivered::ChannelBusy),
            (0x25, Undelivered::NoRoute),
            (0x03, Undelivered::Expired),
            (0x2c, Undelivered::CoordinatorBusy),
            (0x22, Undelivered::Other),
        ] {
            assert_eq!(cause(status), expected, "0x{status:02x}");
        }
    }
    #[test]
    fn explicit_receive_frames_carry_no_reception_values() {
        let mut data = vec![0x91];
        data.extend(0x00124b0000000001u64.to_be_bytes());
        // Address, endpoints, cluster, profile and receive options, then an On/Off report.
        data.extend([0x12, 0x34, 1, 1, 0, 6, 0x01, 0x04, 0x01]);
        data.extend([0x18, 7, 0x0a, 0, 0, 0x10, 1]);
        let aps = incoming(&Frame { data }).unwrap().unwrap();
        assert_eq!((aps.address, aps.cluster, aps.profile), (0x1234, 6, 0x0104));
        assert_eq!(aps.link, crate::radio::Link::default());
    }
}
