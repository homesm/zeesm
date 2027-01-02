pub use super::aps::{Device, Sequences, deadline};
use super::{
    aps::{self, Aps, Transmission, Transport},
    espzb_link::Link,
    espzb_wire::Frame,
    pairing::Pairing,
    protocol::{Failure, Manager, standard_cause},
};
use crate::install_code::{InstallCode, SIZES, Secret};
use anyhow::{Result, bail};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::{
    sync::{broadcast, watch},
    time::Instant,
};
pub type Session = aps::Session<Espzb>;
pub struct Espzb {
    pub link: Link,
    addresses: Mutex<BTreeMap<u16, String>>,
    limit: usize,
}
impl std::ops::Deref for Espzb {
    type Target = Link;
    fn deref(&self) -> &Link {
        &self.link
    }
}
impl Espzb {
    pub fn new(link: Link, limit: usize) -> Self {
        Self {
            link,
            addresses: Mutex::new(BTreeMap::new()),
            limit: limit.saturating_add(1),
        }
    }
    pub fn remember(&self, address: u16, ieee: &str) {
        let mut table = self.addresses.lock().unwrap();
        table.retain(|_, v| v != ieee);
        if table.len() < self.limit || table.contains_key(&address) {
            table.insert(address, ieee.to_owned());
        }
    }
    pub async fn resolve(&self, ieee: &str) -> Result<u16> {
        let bytes = u64::from_str_radix(ieee.trim_start_matches("0x"), 16)?.to_le_bytes();
        let value = self.successful(0x2d, bytes.to_vec(), deadline()).await?;
        let address = u16::from_le_bytes(
            value
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid ESPZB short address"))?,
        );
        if address >= 0xfff8
            || self
                .successful(0x2c, address.to_le_bytes().to_vec(), deadline())
                .await?
                != bytes
        {
            bail!("ESPZB address mapping is inconsistent");
        }
        self.remember(address, ieee);
        Ok(address)
    }
    pub fn decode(&self, f: &Frame) -> Result<Option<Aps>> {
        if f.id == 6 {
            if f.data.len() < 11 {
                bail!("truncated ESPZB device announcement");
            }
            let address = u16::from_le_bytes(f.data[..2].try_into()?);
            let ieee = u64::from_le_bytes(f.data[2..10].try_into()?);
            if address >= 0xfff8 || [0, u64::MAX].contains(&ieee) {
                bail!("invalid ESPZB announcement identity");
            }
            let mut payload = vec![f.sequence];
            payload.extend(&f.data[..11]);
            return Ok(Some(Aps {
                ieee: format!("0x{ieee:016x}"),
                address,
                source: 0,
                destination: 0,
                cluster: 0x13,
                profile: 0,
                unicast: false,
                payload,
                link: crate::radio::Link::default(),
                secured: None,
            }));
        }
        if f.id != 0x301 {
            return Ok(None);
        }
        let p = &f.data;
        if p.len() < 36 || p[0] != 5 || p[25] != 0 || ![1, 2, 3].contains(&p[1]) {
            bail!("invalid ESPZB indication");
        }
        let len = u32::from_le_bytes(p[32..36].try_into()?) as usize;
        if len > 127 || p.len() < 36 + len {
            bail!("invalid ESPZB indication length");
        }
        let profile = u16::from_le_bytes(p[21..23].try_into()?);
        let cluster = u16::from_le_bytes(p[23..25].try_into()?);
        let data = &p[36..36 + len];
        let (address, mut ieee) = match p[11] {
            2 => (u16::from_le_bytes(p[12..14].try_into()?), None),
            3 => {
                let ieee = format!("0x{:016x}", u64::from_le_bytes(p[12..20].try_into()?));
                let table = self.addresses.lock().unwrap();
                let Some((&address, _)) = table.iter().find(|(_, v)| **v == ieee) else {
                    return Ok(None);
                };
                (address, Some(ieee))
            }
            _ => bail!("unsupported ESPZB indication address mode"),
        };
        if address >= 0xfff8 {
            bail!("invalid ESPZB indication source");
        }
        if ieee.is_none()
            && profile == 0
            && cluster == 0x13
            && p[10] == 0
            && p[20] == 0
            && data.len() >= 12
            && data[1..3] == address.to_le_bytes()
        {
            ieee = Some(format!(
                "0x{:016x}",
                u64::from_le_bytes(data[3..11].try_into()?)
            ));
        }
        let ieee = ieee.or_else(|| self.addresses.lock().unwrap().get(&address).cloned());
        let Some(ieee) = ieee else {
            return Ok(None);
        };
        Ok(Some(Aps {
            ieee,
            address,
            source: p[20],
            destination: p[10],
            cluster,
            profile,
            unicast: p[1] != 1,
            payload: data.to_vec(),
            link: indication_link(self.link.info.capabilities, p),
            // The indication's securityStatus values are not established for this NCP.
            secured: None,
        }))
    }
}
/// LQI_FROM_RSSI: the indication's `lqi` is a 0-255 link quality and `rssi` the signed
/// dBm of the last hop.
const LQI_FROM_RSSI: u32 = 1 << 9;
/// Last-hop reception of APS_DATA_INDICATION: `lqi` at byte 27 and `rssi` at byte 28,
/// where 127 means unknown. Protocol 1.0 firmware puts the SDK's raw hardware LQI (not a
/// 0-255 scale) at byte 27 and leaves byte 28 reserved, so both count only when the NCP
/// advertises LQI_FROM_RSSI (layout and capability as documented by the pinned ESPZB NCP
/// PROTOCOL.md sections 5.3 and 6.1; no code copied).
fn indication_link(capabilities: u32, p: &[u8]) -> crate::radio::Link {
    if capabilities & LQI_FROM_RSSI == 0 {
        return crate::radio::Link::default();
    }
    crate::radio::Link {
        lqi: p.get(27).copied(),
        rssi: p.get(28).map(|v| *v as i8).filter(|v| *v != 127),
    }
}
impl Transport for Espzb {
    type Frame = Frame;
    fn name(&self) -> &'static str {
        "espzb"
    }
    fn subscribe(&self) -> broadcast::Receiver<Arc<Frame>> {
        self.link.subscribe()
    }
    fn health(&self) -> watch::Receiver<bool> {
        self.link.health()
    }
    fn incoming(&self, f: &Frame) -> Result<Option<Aps>> {
        self.decode(f)
    }
    async fn transmit(&self, r: Transmission, expires: Instant) -> Result<(), Failure> {
        if r.address >= 0xfff8 || r.payload.len() > 127 {
            return Err(Failure::rejected(
                "ESPZB destination or payload outside bounds",
            ));
        }
        let expected = u64::from_str_radix(r.ieee.trim_start_matches("0x"), 16)
            .map_err(Failure::rejected)?
            .to_le_bytes();
        let actual = self
            .successful(0x2c, r.address.to_le_bytes().to_vec(), expires)
            .await
            .map_err(Failure::rejected)?;
        if actual != expected {
            return Err(Failure::rejected("ESPZB destination identity changed"));
        }
        self.remember(r.address, &r.ieee);
        let source = if r.profile == 0 { 0 } else { 1 };
        let mut data = vec![0; 31];
        data[..2].copy_from_slice(&r.address.to_le_bytes());
        data[8] = r.endpoint;
        data[9] = source;
        data[10] = 2;
        data[11..13].copy_from_slice(&r.profile.to_le_bytes());
        data[13..15].copy_from_slice(&r.cluster.to_le_bytes());
        // txOptions: security (0x01) and APS acknowledgement (0x04) on every unicast, so
        // APS-secured replies need no other option.
        data[15] = 5;
        data[27..31].copy_from_slice(&(r.payload.len() as u32).to_le_bytes());
        data.extend(r.payload);
        self.confirmed(data, r.address, r.endpoint, source, expires)
            .await
    }
    async fn broadcast(
        &self,
        address: u16,
        cluster: u16,
        payload: Vec<u8>,
        expires: Instant,
    ) -> Result<(), Failure> {
        if address < 0xfff8 || payload.is_empty() || payload.len() > 100 {
            return Err(Failure::rejected("ESPZB broadcast outside bounds"));
        }
        // ZDO request from endpoint 0 to endpoint 0 with NWK security only: no APS security
        // or acknowledgement on a broadcast.
        let mut data = vec![0; 31];
        data[..2].copy_from_slice(&address.to_le_bytes());
        data[10] = 2;
        data[13..15].copy_from_slice(&cluster.to_le_bytes());
        data[27..31].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        data.extend(payload);
        self.confirmed(data, address, 0, 0, expires).await
    }
}
impl Espzb {
    /// One APS data request, then its confirmation for this destination and endpoints.
    async fn confirmed(
        &self,
        data: Vec<u8>,
        address: u16,
        endpoint: u8,
        source: u8,
        expires: Instant,
    ) -> Result<(), Failure> {
        let mut frames = self.link.subscribe();
        let mut health = self.link.health();
        let reply = self
            .link
            .request(0x300, data, expires)
            .await
            .map_err(Failure::unknown)?;
        let status = *reply
            .data
            .first()
            .ok_or_else(|| Failure::unknown("ESPZB APS response lacks status"))?;
        if status != 0 {
            self.link.release(&reply);
            return Err(Failure::rejected(format!(
                "ESPZB APS admission rejected: {status:02x}"
            )));
        }
        let result=tokio::time::timeout_at(expires,async{loop{if !*health.borrow(){return Err(Failure::unknown("ESPZB link closed"));}tokio::select!{
            f=frames.recv()=>{let f=f.map_err(Failure::unknown)?;if f.id!=0x302||f.sequence!=reply.sequence {continue;}
                let p=&f.data;if p.len()<21||p[0]!=4||p[1]!=2||p[2..4]!=address.to_le_bytes()||p[10]!=endpoint||p[11]!=source||p[17..21]!=[0,0,0,0]{return Err(Failure::unknown("ESPZB APS confirmation identity mismatch"));}
                if p[16]!=0{super::protocol::log_undelivered(address,standard_cause(p[16]),Some(super::protocol::CoordinatorStatus{value:p[16].into(),name:super::status_names::zigbee(p[16])}));return Err(Failure::unknown(format!("ESPZB APS delivery failed: {:02x}",p[16])).because(standard_cause(p[16])));}return Ok(());
            },_ =health.changed()=>{if !*health.borrow(){return Err(Failure::unknown("ESPZB link closed"));}}
        }}}).await.map_err(Failure::unknown)?;
        if result.is_ok() {
            self.link.release(&reply);
        }
        result
    }
}
impl Pairing for Session {
    /// EXT_IC_ADD (0x0E10): the device's IEEE address, the code type (0 to 3 for 6-, 8-,
    /// 12- and 16-byte codes) and the code with its CRC, which the NCP hashes. Payload as
    /// documented by the ESPZB 1.x protocol at a33545c, no code copied.
    async fn install_code(&self, code: &InstallCode, expires: Instant) -> Result<(), Failure> {
        let Secret::Code(bytes) = &code.secret else {
            return Err(Failure::rejected(crate::install_code::NO_LINK_KEYS));
        };
        let Some(kind) = SIZES.iter().position(|size| size + 2 == bytes.len()) else {
            return Err(Failure::rejected("invalid install code"));
        };
        let mut data = Vec::with_capacity(9 + bytes.len());
        data.extend(code.ieee.to_le_bytes());
        data.push(kind as u8);
        data.extend_from_slice(bytes);
        self.link
            .successful(0x0e10, data, expires)
            .await
            .map_err(Failure::unknown)?;
        Ok(())
    }
    /// NETWORK_PERMIT_JOINING opens only the NCP itself; routers open through the
    /// broadcast.
    async fn local_window(&self, seconds: u8, expires: Instant) -> Result<(), Failure> {
        self.link
            .successful(5, vec![seconds], expires)
            .await
            .map_err(Failure::unknown)?;
        Ok(())
    }
}
impl Session {
    pub async fn execute(
        &self,
        command: &crate::radio::Command,
    ) -> Result<serde_json::Value, Failure> {
        use crate::radio::Event;
        use serde_json::json;
        match command.request.action.as_str() {
            "network.permit_join" => super::pairing::permit_join(self, command).await,
            "network.channel.set" => {
                let channel = command.request.arguments["channel"]
                    .as_u64()
                    .filter(|c| (11..=26).contains(c))
                    .ok_or_else(|| Failure::rejected("channel must be 11..26"))?
                    as u8;
                let read = |deadline| async move {
                    self.link
                        .successful(0x13, vec![], deadline)
                        .await
                        .map_err(Failure::unknown)?
                        .first()
                        .copied()
                        .filter(|c| (11..=26).contains(c))
                        .ok_or_else(|| Failure::unknown("invalid ESPZB channel readback"))
                };
                let previous = read(command.deadline).await?;
                if previous == channel {
                    return Ok(
                        json!({"previous_channel":previous,"channel":channel,"nwk_update_id":null,"broadcasts":0,"verified":true,"source":"espzb"}),
                    );
                }
                // The NCP broadcasts Mgmt_NWK_Update_req as network manager and moves itself;
                // it exposes no update ID, so the request starts from 1.
                self.link
                    .successful(0x0e30, vec![channel, 1], command.deadline)
                    .await
                    .map_err(Failure::rejected)?;
                self.events
                    .send(Event::Transmitted {
                        id: command.id,
                        network: self.network,
                    })
                    .await
                    .map_err(Failure::unknown)?;
                loop {
                    let observed = read(command.deadline).await?;
                    if observed == channel {
                        return Ok(
                            json!({"previous_channel":previous,"channel":observed,"nwk_update_id":null,"broadcasts":1,"verified":true,"rejoin_impact":"Devices that missed the broadcast, typically sleeping end devices, keep the old channel until they rejoin or are re-paired","source":"espzb"}),
                        );
                    }
                    if tokio::time::Instant::now() + std::time::Duration::from_millis(500)
                        >= command.deadline
                    {
                        return Err(Failure::unknown(format!(
                            "coordinator still reports channel {observed} after the change request"
                        )));
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }
            }
            "diagnostics.scan" => {
                let channel = self
                    .link
                    .successful(0x13, vec![], command.deadline)
                    .await
                    .map_err(Failure::rejected)?;
                Ok(
                    json!({"source":"espzb","channel":channel.first(),"known_devices":self.devices.lock().unwrap().len()}),
                )
            }
            action if crate::touchlink::ACTIONS.contains(&action) => {
                // Nothing else goes on the air while the radio is off the network's channel.
                let _pause = self.pause(command.deadline).await?;
                let radio = super::espzb_touchlink::Radio {
                    link: &self.link.link,
                };
                super::touchlink::execute(&radio, command, self.network, &self.events).await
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
    fn indications_report_reception_only_with_the_rssi_derived_lqi_capability() {
        let mut p = vec![0u8; 36];
        p[27] = 219;
        p[28] = (-45i8) as u8;
        p[29] = 10;
        assert_eq!(
            indication_link(LQI_FROM_RSSI, &p),
            crate::radio::Link {
                lqi: Some(219),
                rssi: Some(-45),
            }
        );
        p[28] = 127;
        assert_eq!(indication_link(LQI_FROM_RSSI, &p).rssi, None);
        // Protocol 1.0 sends the raw hardware LQI, which is not a 0-255 link quality.
        assert_eq!(indication_link(0, &p), crate::radio::Link::default());
    }
}
