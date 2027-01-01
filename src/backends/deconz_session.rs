pub use super::aps::{Aps, Device, Sequences, deadline};
use super::{
    aps::{self, Transmission, Transport},
    deconz_link::Link,
    deconz_wire::Frame,
    pairing::Pairing,
    protocol::{Failure, Manager, standard_cause},
    zcl,
};
use anyhow::{Context, Result, bail};
use std::sync::Arc;
use tokio::{
    sync::{broadcast, watch},
    time::Instant,
};
pub type Session = aps::Session<Deconz>;
pub struct Deconz(pub Link);
impl std::ops::Deref for Deconz {
    type Target = Link;
    fn deref(&self) -> &Link {
        &self.0
    }
}
fn take<const N: usize>(data: &mut &[u8]) -> Result<[u8; N]> {
    let result = data
        .get(..N)
        .context("truncated deCONZ APS field")?
        .try_into()?;
    *data = &data[N..];
    Ok(result)
}
pub fn incoming(frame: &Frame) -> Result<Option<Aps>> {
    if frame.command != 0x17 || frame.status != 0 {
        return Ok(None);
    }
    let mut data = frame.data()?;
    take::<1>(&mut data)?;
    let destination_mode = take::<1>(&mut data)?[0];
    let unicast = match destination_mode {
        1 | 2 => {
            let address = u16::from_le_bytes(take::<2>(&mut data)?);
            destination_mode == 2 && address < 0xfff8
        }
        3 => {
            let address = u64::from_le_bytes(take::<8>(&mut data)?);
            ![0, u64::MAX].contains(&address)
        }
        _ => bail!("invalid deCONZ destination mode"),
    };
    let destination = take::<1>(&mut data)?[0];
    let mode = take::<1>(&mut data)?[0];
    if mode != 4 {
        bail!("deCONZ response omitted requested IEEE/network address pair");
    }
    let address = u16::from_le_bytes(take(&mut data)?);
    let ieee = format!("0x{:016x}", u64::from_le_bytes(take(&mut data)?));
    let source = take::<1>(&mut data)?[0];
    let profile = u16::from_le_bytes(take(&mut data)?);
    let cluster = u16::from_le_bytes(take(&mut data)?);
    let len = u16::from_le_bytes(take(&mut data)?) as usize;
    // Bytes after the trailer described below are ignored, as with newer EZSP firmware.
    if len > 127 || data.len() < len + 4 {
        bail!("invalid deCONZ APS payload length");
    }
    let payload = data[..len].to_vec();
    // After the ASDU: two reserved bytes, the last-hop LQI, four reserved bytes and, in the
    // longer form, the signed last-hop RSSI in dBm (layout as documented by zigpy-deconz,
    // GPL-3.0, facts only, no code copied).
    let trailer = &data[len..];
    let link = crate::radio::Link {
        lqi: trailer.get(2).copied(),
        rssi: trailer.get(7).map(|v| *v as i8),
    };
    // The data indication carries no APS security status that this backend decodes.
    Ok(Some(Aps {
        ieee,
        address,
        source,
        destination,
        cluster,
        profile,
        unicast,
        payload,
        link,
        secured: None,
    }))
}
impl Transport for Deconz {
    type Frame = Frame;
    fn name(&self) -> &'static str {
        "deconz"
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
        let id = *payload
            .first()
            .ok_or_else(|| Failure::rejected("missing ZDO sequence"))?;
        // APS request to a NWK broadcast address, ZDO endpoint, without APS acknowledgement.
        let mut data = vec![id, 0, 2];
        data.extend(address.to_le_bytes());
        data.push(0);
        data.extend(0u16.to_le_bytes());
        data.extend(cluster.to_le_bytes());
        data.push(0);
        data.extend((payload.len() as u16).to_le_bytes());
        data.extend(payload);
        data.extend([0, 30]);
        let response = self
            .0
            .request(Frame::request(0x12, &data), expires)
            .await
            .map_err(Failure::unknown)?;
        if response.status != 0 {
            return Err(Failure::rejected(format!(
                "deCONZ rejected the broadcast: {}",
                response.status
            )));
        }
        Ok(())
    }
    async fn network_channel(&self, expires: Instant) -> Result<(u8, Option<u8>), Failure> {
        let channel = self
            .0
            .parameter(0x1c, &[], expires)
            .await
            .map_err(Failure::unknown)?;
        let update = self
            .0
            .parameter(0x24, &[], expires)
            .await
            .map_err(Failure::unknown)?;
        match (channel.as_slice(), update.as_slice()) {
            ([channel], [update]) if (11..=26).contains(channel) => Ok((*channel, Some(*update))),
            _ => Err(Failure::unknown("invalid deCONZ channel parameters")),
        }
    }
    /// The firmware applies a new channel mask and update ID when the network reconnects.
    async fn move_channel(
        &self,
        channel: u8,
        update_id: u8,
        expires: Instant,
    ) -> Result<(), Failure> {
        self.0
            .set_parameter(0x0a, &(1u32 << channel).to_le_bytes(), expires)
            .await
            .map_err(Failure::rejected)?;
        self.0
            .set_parameter(0x24, &[update_id], expires)
            .await
            .map_err(Failure::unknown)?;
        for state in [0u8, 2] {
            let response = self
                .0
                .request(
                    Frame {
                        command: 0x08,
                        sequence: 0,
                        status: 0,
                        payload: vec![state],
                    },
                    expires,
                )
                .await
                .map_err(Failure::unknown)?;
            if response.status != 0 {
                return Err(Failure::unknown("deCONZ refused the network state change"));
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        Ok(())
    }
    async fn transmit(&self, r: Transmission, expires: Instant) -> Result<(), Failure> {
        let id = if r.profile == 0 {
            *r.payload
                .first()
                .ok_or_else(|| Failure::rejected("missing ZDO sequence"))?
        } else {
            zcl::parse(&r.payload).map_err(Failure::rejected)?.sequence
        };
        let ieee =
            u64::from_str_radix(r.ieee.trim_start_matches("0x"), 16).map_err(Failure::rejected)?;
        let source = if r.profile == 0 { 0 } else { 1 };
        let mut data = vec![id, 0, 3];
        data.extend(ieee.to_le_bytes());
        data.push(r.endpoint);
        data.extend(r.profile.to_le_bytes());
        data.extend(r.cluster.to_le_bytes());
        data.push(source);
        data.extend((r.payload.len() as u16).to_le_bytes());
        data.extend(r.payload);
        // Transmit options: APS acknowledgement, plus APS (link-key) security when asked
        // (0x01, as documented by zigpy-deconz at 7547a5e, GPL-3.0, facts only), radius 30.
        data.extend([if r.aps_security { 5 } else { 4 }, 30]);
        let mut frames = self.0.subscribe();
        let mut health = self.0.health();
        let response = self
            .0
            .request(Frame::request(0x12, &data), expires)
            .await
            .map_err(Failure::unknown)?;
        if response.status != 0 {
            return Err(Failure::rejected(format!(
                "deCONZ rejected APS admission: {}",
                response.status
            )));
        }
        if response.data().map_err(Failure::unknown)?.get(1) != Some(&id) {
            return Err(Failure::unknown("deCONZ APS admission identifier mismatch"));
        }
        tokio::time::timeout_at(expires,async{loop{if !*health.borrow(){return Err(Failure::unknown("deCONZ link closed"));}tokio::select!{
            f=frames.recv()=>{
                let f=f.map_err(Failure::unknown)?;if f.command!=4||f.status!=0{continue;}let p=f.data().map_err(Failure::unknown)?;if p.get(1)!=Some(&id){continue;}
                if p.len()<14||p[2]!=3||p[3..11]!=ieee.to_le_bytes()||p[11]!=r.endpoint||p[12]!=source{return Err(Failure::unknown("deCONZ APS confirmation address mismatch"));}
                if p[13]!=0{super::protocol::log_undelivered(r.address,standard_cause(p[13]),Some(super::protocol::CoordinatorStatus{value:p[13].into(),name:super::status_names::zigbee(p[13])}));return Err(Failure::unknown(format!("deCONZ APS delivery status {}",p[13])).because(standard_cause(p[13])));}return Ok(());
            },
            _=health.changed()=>{if !*health.borrow(){return Err(Failure::unknown("deCONZ link closed"));}}
        }}}).await.map_err(Failure::unknown)?
    }
}
impl Pairing for Session {
    /// The firmware's permit-join parameter: the coordinator's own association window.
    async fn local_window(&self, seconds: u8, expires: Instant) -> Result<(), Failure> {
        self.link
            .set_parameter(0x21, &[seconds], expires)
            .await
            .map_err(Failure::unknown)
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
                    .parameter(0x1c, &[], command.deadline)
                    .await
                    .map_err(Failure::rejected)?;
                Ok(
                    json!({"source":"deconz","channel":channel.first(),"known_devices":self.devices.lock().unwrap().len()}),
                )
            }
            "network.channel.set" => self.change_channel(command).await,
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
    fn indication(trailer: &[u8]) -> Frame {
        let report = [0x18, 7, 0x0a, 0, 0, 0x10, 1];
        // Device state, NWK destination 0x0000 endpoint 1, NWK and IEEE source.
        let mut data = vec![0x22, 2, 0, 0, 1, 4, 0x34, 0x12];
        data.extend(0x00124b0000000001u64.to_le_bytes());
        data.push(1);
        data.extend(0x0104u16.to_le_bytes());
        data.extend(6u16.to_le_bytes());
        data.extend((report.len() as u16).to_le_bytes());
        data.extend(report);
        data.extend(trailer);
        Frame::request(0x17, &data)
    }
    #[test]
    fn data_indications_carry_last_hop_lqi_and_rssi_when_present() {
        let aps = incoming(&indication(&[0, 0, 200, 0, 0, 0, 0, 216]))
            .unwrap()
            .unwrap();
        assert_eq!((aps.address, aps.cluster), (0x1234, 6));
        assert_eq!(
            aps.link,
            crate::radio::Link {
                lqi: Some(200),
                rssi: Some(-40),
            }
        );
        // The short form carries the LQI only.
        let aps = incoming(&indication(&[0, 0, 150, 0])).unwrap().unwrap();
        assert_eq!(
            aps.link,
            crate::radio::Link {
                lqi: Some(150),
                rssi: None,
            }
        );
        // Bytes after the long trailer are ignored; a trailer shorter than the short form
        // is refused.
        let aps = incoming(&indication(&[0, 0, 200, 0, 0, 0, 0, 216, 2]))
            .unwrap()
            .unwrap();
        assert_eq!((aps.payload.len(), aps.link.rssi), (7, Some(-40)));
        assert!(incoming(&indication(&[0, 0, 150])).is_err());
    }
}
