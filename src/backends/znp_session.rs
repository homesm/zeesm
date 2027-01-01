pub use super::protocol::Failure;
use super::{
    zcl,
    znp_link::Link,
    znp_wire::{self as wire, AF, AREQ, Frame, UTIL, ZDO},
};
use crate::install_code::{InstallCode, Secret};
use crate::radio::{Descriptor, Event, Undelivered};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::broadcast;
use uuid::Uuid;
#[derive(Clone)]
pub struct Device {
    pub ieee: String,
    pub descriptor: Option<Descriptor>,
}
pub struct Session {
    pub link: Link,
    pub network: Uuid,
    pub events: crate::radio::events::Sender,
    pub devices: Mutex<BTreeMap<u16, Device>>,
    slots: Arc<Mutex<Slots>>,
    /// ZDO exchanges: one at a time per device, up to the AF in-flight bound in all.
    zdo: super::turns::Turns,
    pub green_power: Arc<super::green_power::Sink>,
    /// Shared by every exchange with devices; Touchlink takes it alone while the radio is
    /// off the network's channel.
    air: tokio::sync::RwLock<()>,
    /// AF data requests outstanding at once, each from its AF_DATA_REQUEST until its
    /// AF_DATA_CONFIRM or deadline: the product's limit, shared by commands, interviews,
    /// device setup, replies, availability reads and Green Power broadcasts.
    af: tokio::sync::Semaphore,
}
/// ZMemError and ZBufferFull (Z-Stack ZComDef.h): the coordinator had no memory or data
/// buffer for an AF data request, which it did not take.
const MEMORY_ERROR: u8 = 0x10;
const BUFFER_FULL: u8 = 0x11;
/// The cause of a failed AF data request or AF_DATA_CONFIRM under Z-Stack's status values
/// (ZComDef.h), which differ from the Zigbee specification's in the NWK range.
fn cause(status: u8) -> Undelivered {
    match status {
        // ZApsNoAck, ZNwkNoAck, ZMacNoAck.
        0xb7 | 0xcc | 0xe9 => Undelivered::NoAck,
        // ZMacChannelAccessFailure.
        0xe1 => Undelivered::ChannelBusy,
        // ZNwkNoRoute.
        0xcd => Undelivered::NoRoute,
        // ZMacTransactionExpired.
        0xf0 => Undelivered::Expired,
        // ZMemError, ZBufferFull, ZMacMemError, ZApsTableFull, ZNwkTableFull,
        // ZMacTransactionOverFlow.
        MEMORY_ERROR | BUFFER_FULL | 0x13 | 0xb2 | 0xc7 | 0xf1 => Undelivered::CoordinatorBusy,
        _ => Undelivered::Other,
    }
}
/// Logs a frame Z-Stack did not deliver, with its status.
fn undelivered(address: u16, status: u8) {
    super::protocol::log_undelivered(
        address,
        cause(status),
        Some(super::protocol::CoordinatorStatus {
            value: status.into(),
            name: super::status_names::zstack(status),
        }),
    );
}
/// The pause after the first buffer-shortage answer; it doubles after each further one, up to
/// [`BACKOFF_LIMIT`], within the request's own deadline.
const BACKOFF: Duration = Duration::from_millis(40);
const BACKOFF_LIMIT: Duration = Duration::from_millis(320);
/// An AF data request the coordinator took: its in-flight slot, held until the caller has its
/// AF_DATA_CONFIRM or gives up, and the indications from before it was sent.
struct Sent<'a> {
    slot: tokio::sync::SemaphorePermit<'a>,
    receiver: broadcast::Receiver<Arc<Frame>>,
}
/// AF_REGISTER for the Green Power endpoint 242: Green Power profile, GP Combo Basic device
/// (0x0066), version 0, no latency, the Green Power cluster as server and client. Proxies,
/// including the firmware's own, tunnel GPD frames to it.
pub const GREEN_POWER_ENDPOINT: [u8; 13] = [
    242, 0xe0, 0xa1, 0x66, 0x00, 0, 0, 1, 0x21, 0x00, 1, 0x21, 0x00,
];
/// An AF_INCOMING_MSG carrying a Green Power cluster frame to endpoint 242: the ZCL bytes
/// and the last-hop link quality.
pub fn green_power_tunneled(frame: &Frame) -> Option<(Vec<u8>, crate::radio::Link)> {
    if (frame.kind, frame.subsystem, frame.command) != (AREQ, AF, 0x81) {
        return None;
    }
    let p = &frame.payload;
    let length = usize::from(*p.get(16)?);
    if wire::u16_at(p, 2).ok()? != crate::green_power::CLUSTER
        || p[7] != crate::green_power::ENDPOINT
    {
        return None;
    }
    let link = crate::radio::Link {
        lqi: Some(p[9]),
        rssi: None,
    };
    Some((p.get(17..17 + length)?.to_vec(), link))
}
struct Slots {
    busy: [bool; 256],
    reuse_after: [tokio::time::Instant; 256],
    next: usize,
}
struct Sequence {
    value: u8,
    slots: Arc<Mutex<Slots>>,
}
impl Drop for Sequence {
    fn drop(&mut self) {
        let mut slots = self.slots.lock().unwrap();
        slots.busy[self.value as usize] = false;
        slots.reuse_after[self.value as usize] =
            tokio::time::Instant::now() + Duration::from_secs(5);
    }
}
pub struct Aps {
    pub address: u16,
    pub endpoint: u8,
    pub destination: u8,
    pub unicast: bool,
    pub cluster: u16,
    pub packet: zcl::Packet,
    /// Link quality of the last hop. AF_INCOMING_MSG carries no RSSI, and the chip-specific
    /// mapping Z-Stack applies from RSSI to LQI is not inverted here.
    pub lqi: u8,
    /// SecurityUse: the frame arrived with APS security (as zigpy-znp at 34098a5 reads it;
    /// GPL-3.0, facts only).
    pub secured: bool,
}
pub fn incoming(frame: &Frame) -> Result<Option<Aps>> {
    if (frame.kind, frame.subsystem, frame.command) != (AREQ, AF, 0x81) {
        return Ok(None);
    }
    let p = &frame.payload;
    // Z-Stack 3.x appends the MAC source address and result radius after the data. Nothing
    // after the stated data length is read, so bytes a newer firmware adds there are ignored.
    if p.len() < 17 || p.len() < 17 + p[16] as usize {
        bail!("invalid ZNP incoming APS frame");
    }
    Ok(Some(Aps {
        address: wire::u16_at(p, 4)?,
        endpoint: p[6],
        destination: p[7],
        unicast: wire::u16_at(p, 0)? == 0 && p[8] == 0,
        cluster: wire::u16_at(p, 2)?,
        packet: zcl::parse(&p[17..17 + p[16] as usize])?,
        // Group, cluster, source address, endpoints and broadcast flag precede it.
        lqi: p[9],
        secured: p[10] != 0,
    }))
}
pub fn deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(5)
}
/// Where a successful ZDO response names the request it answers, when MT drops the ZDO
/// sequence, and the value it must hold: `(offset in the response, value)`. Simple_Desc_rsp
/// (source, status, address of interest, length, endpoint) names the endpoint the request
/// (destination, address of interest, endpoint) asked for; Mgmt_Lqi_rsp, Mgmt_Rtg_rsp and
/// Mgmt_Bind_rsp (source, status, entries, start index) the start index of the request
/// (destination, start index). A response with a failure status carries no descriptor or
/// table and is matched by type and source alone.
fn zdo_discriminator(command: u8, payload: &[u8]) -> Option<(usize, u8)> {
    match command {
        0x04 => payload.get(4).map(|endpoint| (6, *endpoint)),
        0x31..=0x33 => payload.get(2).map(|index| (4, *index)),
        _ => None,
    }
}
/// Offset of the network address in ZDO_NWK_ADDR_RSP: after Status and the IEEE address.
pub const NWK_ADDR_RSP_ADDRESS: usize = 9;
impl Session {
    /// `in_flight`: the AF data requests the coordinator's product takes at once
    /// ([`super::znp::concurrency`]).
    pub fn new(
        link: Link,
        network: Uuid,
        events: crate::radio::events::Sender,
        green_power: Arc<super::green_power::Sink>,
        in_flight: usize,
    ) -> Self {
        Self {
            link,
            network,
            events,
            devices: Mutex::new(BTreeMap::new()),
            slots: Arc::new(Mutex::new(Slots {
                busy: [false; 256],
                reuse_after: [tokio::time::Instant::now(); 256],
                next: 0,
            })),
            zdo: super::turns::Turns::new(in_flight),
            green_power,
            air: tokio::sync::RwLock::new(()),
            af: tokio::sync::Semaphore::new(in_flight),
        }
    }
    /// AF_DATA_REQUEST within the session's in-flight bound. The slot is taken before the
    /// request is sent and returned with it; the caller keeps it until the AF_DATA_CONFIRM
    /// or its deadline. A ZMemError or ZBufferFull answer is retried with a doubling pause
    /// while the deadline leaves room for it, and reported when it persists.
    async fn data_request(
        &self,
        payload: &[u8],
        expires: tokio::time::Instant,
    ) -> std::result::Result<Sent<'_>, Failure> {
        let slot = tokio::time::timeout_at(expires, self.af.acquire())
            .await
            .map_err(|_| Failure::rejected("no AF data request slot was free before the deadline"))?
            .map_err(Failure::unknown)?;
        let mut pause = BACKOFF;
        let mut attempts = 0u32;
        loop {
            // Subscribed before sending, so the confirmation cannot pass unseen.
            let receiver = self.link.subscribe();
            attempts += 1;
            let response = self
                .link
                .request_slice(AF, 1, payload, expires)
                .await
                .map_err(Failure::unknown)?;
            // AF_DATA_REQUEST begins with the destination address.
            let destination = payload
                .get(..2)
                .map_or(0, |a| u16::from_le_bytes([a[0], a[1]]));
            match response.payload.first().copied() {
                Some(0) => return Ok(Sent { slot, receiver }),
                Some(status @ (MEMORY_ERROR | BUFFER_FULL)) => {
                    if tokio::time::Instant::now() + pause >= expires {
                        undelivered(destination, status);
                        return Err(Failure::rejected(format!(
                            "Z-Stack had no buffer for the frame before its deadline (status 0x{status:02x} after {attempts} attempts)"
                        )).because(cause(status)));
                    }
                    tracing::debug!(
                        status,
                        attempts,
                        pause_ms = pause.as_millis() as u64,
                        "Z-Stack buffer shortage; AF data request sent again"
                    );
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(BACKOFF_LIMIT);
                }
                Some(status) => {
                    undelivered(destination, status);
                    return Err(Failure::rejected(format!(
                        "AF request rejected by coordinator (status 0x{status:02x})"
                    ))
                    .because(cause(status)));
                }
                None => return Err(Failure::unknown("empty AF data request response")),
            }
        }
    }
    /// A turn on the air for one device exchange; waits while Touchlink holds the radio.
    async fn on_air(
        &self,
        expires: tokio::time::Instant,
    ) -> Result<tokio::sync::RwLockReadGuard<'_, ()>> {
        tokio::time::timeout_at(expires, self.air.read())
            .await
            .context("radio busy with Touchlink until the deadline")
    }
    /// One AF transaction number; its slot rests five seconds before reuse.
    pub async fn transaction(
        &self,
        expires: tokio::time::Instant,
    ) -> std::result::Result<u8, Failure> {
        Ok(self.sequence(expires).await?.value)
    }
    /// Allocate a transaction slot, waiting while all are busy or recently answered
    /// (back-pressure); refuse only when `expires` would pass first.
    async fn sequence(
        &self,
        expires: tokio::time::Instant,
    ) -> std::result::Result<Sequence, Failure> {
        loop {
            let wake = {
                let mut slots = self.slots.lock().unwrap();
                let now = tokio::time::Instant::now();
                if let Some(value) = (0..256)
                    .map(|i| (slots.next + i) % 256)
                    .find(|i| !slots.busy[*i] && slots.reuse_after[*i] <= now)
                {
                    slots.busy[value] = true;
                    slots.next = (value + 1) % 256;
                    return Ok(Sequence {
                        value: value as u8,
                        slots: self.slots.clone(),
                    });
                }
                // Busy slots are released without a deadline: poll briefly.
                (0..256)
                    .filter(|i| !slots.busy[*i])
                    .map(|i| slots.reuse_after[i])
                    .min()
                    .unwrap_or(now)
                    .min(now + std::time::Duration::from_millis(50))
            };
            if wake >= expires {
                return Err(Failure::rejected("Zigbee transaction slots exhausted"));
            }
            tokio::time::sleep_until(wake).await;
        }
    }
    pub async fn wait(
        &self,
        receiver: &mut broadcast::Receiver<Arc<Frame>>,
        expires: tokio::time::Instant,
        predicate: impl Fn(&Frame) -> bool,
    ) -> Result<Arc<Frame>> {
        let mut health = self.link.health();
        tokio::time::timeout_at(expires,async{
            loop{if !*health.borrow(){bail!("ZNP link closed");}tokio::select!{
                frame=receiver.recv()=>{let frame=frame.context("ZNP indication history unavailable")?;if predicate(&frame){return Ok(frame);}},
                _=health.changed()=>{if !*health.borrow(){bail!("ZNP link closed");}},
            }}
        }).await.context("Zigbee response deadline elapsed")?
    }
    pub async fn zdo(
        &self,
        command: u8,
        payload: Vec<u8>,
        response: u8,
        address: u16,
        expires: tokio::time::Instant,
    ) -> Result<Arc<Frame>> {
        let frame = self
            .zdo_response(command, payload, response, address, expires)
            .await?;
        if frame.payload.get(2) != Some(&0) {
            bail!("ZDO response rejected");
        }
        Ok(frame)
    }
    /// The coordinator's address manager entry for an IEEE address: no radio traffic, so
    /// it also finds sleeping children. `None` when the coordinator has no entry.
    pub async fn address_manager_nwk(&self, ieee: &str) -> Result<Option<u16>> {
        let value = u64::from_str_radix(ieee.trim_start_matches("0x"), 16)?;
        let reply = self
            .link
            .request(UTIL, 0x40, value.to_le_bytes().to_vec(), deadline())
            .await?;
        let address = wire::u16_at(&reply.payload, 0)?;
        Ok((reply.payload.len() == 2 && address < 0xfff8).then_some(address))
    }
    /// The IEEE address the coordinator's address manager holds for a short address.
    pub async fn address_manager_ieee(
        &self,
        address: u16,
        expires: tokio::time::Instant,
    ) -> Result<Option<String>> {
        let reply = self
            .link
            .request(UTIL, 0x41, address.to_le_bytes().to_vec(), expires)
            .await?;
        if reply.payload.len() != 8
            || reply.payload.iter().all(|b| *b == 0)
            || reply.payload.iter().all(|b| *b == 0xff)
        {
            return Ok(None);
        }
        Ok(Some(wire::ieee(&reply.payload)?))
    }
    /// Network address request for a known device. Its reply names the device's IEEE
    /// address, so it is matched exactly and needs no exclusive ZDO slot: an absent device
    /// delays neither interviews nor other exchanges. ZDO_NWK_ADDR_RSP (AREQ 0x45 0x80)
    /// starts with Status, IEEE and NWK and, unlike most ZDO callbacks, carries no source
    /// address (zigpy-znp 34098a5 `ZDO.NwkAddrRsp`; see `NWK_ADDR_RSP_ADDRESS`).
    pub async fn network_address(
        &self,
        ieee: &str,
        expires: tokio::time::Instant,
    ) -> Result<Arc<Frame>> {
        let _air = self.on_air(expires).await?;
        let value = u64::from_str_radix(ieee.trim_start_matches("0x"), 16)?;
        let mut receiver = self.link.subscribe();
        let mut request = value.to_le_bytes().to_vec();
        request.extend([0, 0]);
        let reply = self.link.request(ZDO, 0, request, expires).await?;
        if reply.payload.first() != Some(&0) {
            bail!("ZDO request rejected");
        }
        self.wait(&mut receiver, expires, |f| {
            f.kind == AREQ
                && f.subsystem == ZDO
                && f.command == 0x80
                && f.payload.first() == Some(&0)
                && f.payload.len() >= NWK_ADDR_RSP_ADDRESS + 2
                && wire::ieee(&f.payload[1..9]).ok().as_deref() == Some(ieee)
        })
        .await
    }
    /// The ZDO turn of the device at `address`. MT strips the ZDO transaction sequence from
    /// several responses, but every response taken here starts with its source address: one
    /// exchange per device at a time keeps a late answer from being taken for that device's
    /// next request, while a device that does not answer (absent or asleep) delays only its
    /// own exchanges, not the interviews and setup of others.
    async fn zdo_turn(
        &self,
        address: u16,
        expires: tokio::time::Instant,
    ) -> std::result::Result<super::turns::Turn<'_>, Failure> {
        let device = format!("{address:04x}");
        self.zdo.take(Some(&device), expires).await
    }
    async fn zdo_response(
        &self,
        command: u8,
        payload: Vec<u8>,
        response: u8,
        address: u16,
        expires: tokio::time::Instant,
    ) -> Result<Arc<Frame>> {
        let _turn = self
            .zdo_turn(address, expires)
            .await
            .context("ZDO queue deadline elapsed")?;
        let _air = self.on_air(expires).await?;
        let discriminator = zdo_discriminator(command, &payload);
        let mut receiver = self.link.subscribe();
        let reply = self.link.request(ZDO, command, payload, expires).await?;
        if reply.payload.first() != Some(&0) {
            bail!("ZDO request rejected");
        }
        let matches = |f: &Frame| {
            f.kind == AREQ
                && f.subsystem == ZDO
                && f.command == response
                && wire::u16_at(&f.payload, 0).ok() == Some(address)
                && discriminator.is_none_or(|(offset, value)| {
                    f.payload.get(2) != Some(&0) || f.payload.get(offset) == Some(&value)
                })
        };
        // A device that does not answer (absent or asleep) fails only this exchange; the
        // coordinator link stays up. Replies carry no transaction sequence, but they are
        // matched by type, source address and the request's discriminator, so a late answer
        // to an earlier request (another endpoint, another table page) is passed over.
        self.wait(&mut receiver, expires, matches).await
    }
    pub async fn exchange(
        &self,
        address: u16,
        endpoint: u8,
        cluster: u16,
        build: impl FnOnce(u8) -> Vec<u8>,
        expires: tokio::time::Instant,
        operation: Option<Uuid>,
    ) -> std::result::Result<zcl::Packet, Failure> {
        let _air = self.on_air(expires).await.map_err(Failure::rejected)?;
        let sequence = self.sequence(expires).await?;
        let data = build(sequence.value);
        if data.len() < 3 || data.len() > wire::MAX_PAYLOAD - 10 {
            return Err(Failure::rejected("APS payload exceeds ZNP MT budget"));
        }
        let request = zcl::parse(&data).map_err(Failure::rejected)?;
        self.record_out(address, endpoint, cluster, &data);
        let mut payload = address.to_le_bytes().to_vec();
        payload.extend([endpoint, 1]);
        payload.extend(cluster.to_le_bytes());
        payload.extend([sequence.value, 0x10, 30, data.len() as u8]);
        payload.extend(data);
        let Sent { slot, mut receiver } = self.data_request(&payload, expires).await?;
        // The coordinator's buffer is free again at the confirmation.
        let mut slot = Some(slot);
        if let Some(id) = operation {
            self.events
                .send(Event::Transmitted {
                    id,
                    network: self.network,
                })
                .await
                .map_err(Failure::unknown)?;
        }
        let mut confirmed = false;
        let mut result = None;
        while !confirmed || result.is_none() {
            let frame = self
                .wait(&mut receiver, expires, |f| {
                    (f.kind == AREQ
                        && f.subsystem == AF
                        && f.command == 0x80
                        && f.payload.get(1) == Some(&1)
                        && f.payload.get(2) == Some(&sequence.value))
                        || incoming(f).ok().flatten().is_some_and(|a| {
                            a.address == address
                                && a.endpoint == endpoint
                                && a.cluster == cluster
                                && zcl::response_matches(&request, &a.packet)
                        })
                })
                .await
                // Only a delivery the coordinator confirmed makes a missing answer the device's.
                .map_err(|e| {
                    if confirmed {
                        Failure::answer(e)
                    } else {
                        Failure::unknown(e)
                    }
                })?;
            if frame.command == 0x80 {
                match frame.payload.first() {
                    Some(0) => {}
                    Some(&status) => {
                        undelivered(address, status);
                        return Err(Failure::unknown("APS delivery was not confirmed")
                            .because(cause(status)));
                    }
                    None => return Err(Failure::unknown("APS delivery was not confirmed")),
                }
                confirmed = true;
                slot.take();
            } else {
                let packet = incoming(&frame).map_err(Failure::unknown)?.unwrap().packet;
                if packet.frame_type == 0
                    && packet.command == 0x0b
                    && let Some(status) = packet.payload.get(1).filter(|s| **s != 0)
                {
                    return Err(
                        Failure::rejected("device rejected ZCL command").with_status(*status)
                    );
                }
                result = Some(packet);
            }
        }
        Ok(result.unwrap())
    }
    pub async fn interview(&self, address: u16, ieee: String) -> Result<Descriptor> {
        super::protocol::Manager::new(self)
            .interview(address, ieee)
            .await
    }
    pub fn indication(&self, frame: &Frame) -> Result<Option<super::indication::Indication>> {
        let Some(aps) = incoming(frame)? else {
            return Ok(None);
        };
        if aps.destination != 1 {
            return Ok(None);
        }
        let Some((ieee, local_epoch, identity)) =
            self.devices.lock().unwrap().get(&aps.address).map(|d| {
                (
                    d.ieee.clone(),
                    d.descriptor.as_ref().is_some_and(|d| {
                        crate::vendor_lumi_reports::local_epoch(&d.manufacturer, &d.model)
                    }),
                    d.descriptor
                        .as_ref()
                        .map(|d| (d.manufacturer.clone(), d.model.clone())),
                )
            })
        else {
            return Ok(None);
        };
        let link = crate::radio::Link {
            lqi: Some(aps.lqi),
            rssi: None,
        };
        // AF_INCOMING_MSG names no application profile.
        if crate::support::global().any() {
            crate::support::global().frame(
                &ieee,
                true,
                None,
                aps.endpoint,
                aps.cluster,
                &zcl::encode(&aps.packet),
                link,
            );
        }
        let secured = aps.secured;
        let indication = super::indication::Indication::new(
            self.network,
            ieee,
            aps.address,
            aps.endpoint,
            aps.cluster,
            aps.packet,
            aps.unicast,
        )?;
        Ok(indication.map(|indication| {
            let indication = indication
                .heard(link)
                .local_epoch(local_epoch)
                .secured(Some(secured));
            match &identity {
                Some((manufacturer, model)) => indication.tuya_device(manufacturer, model),
                None => indication,
            }
        }))
    }
    /// Keep an outgoing frame of a device being recorded for support.
    fn record_out(&self, address: u16, endpoint: u8, cluster: u16, data: &[u8]) {
        if !crate::support::global().any() {
            return;
        }
        let ieee = self
            .devices
            .lock()
            .unwrap()
            .get(&address)
            .map(|d| d.ieee.clone());
        if let Some(ieee) = ieee {
            crate::support::global().frame(
                &ieee,
                false,
                None,
                endpoint,
                cluster,
                data,
                crate::radio::Link::default(),
            );
        }
    }
    /// One AF data request without a ZCL response, confirmed by APS delivery.
    async fn send(
        &self,
        address: u16,
        endpoint: u8,
        cluster: u16,
        data: Vec<u8>,
        aps_security: bool,
        expires: tokio::time::Instant,
    ) -> Result<()> {
        if data.len() > wire::MAX_PAYLOAD - 10 {
            bail!("APS payload exceeds ZNP MT budget");
        }
        let _air = self.on_air(expires).await?;
        let sequence = self.sequence(expires).await?;
        self.record_out(address, endpoint, cluster, &data);
        let mut payload = address.to_le_bytes().to_vec();
        payload.extend([endpoint, 1]);
        payload.extend(cluster.to_le_bytes());
        // Options: APS acknowledgement, plus APS security (0x40) when asked.
        let options = if aps_security { 0x50 } else { 0x10 };
        payload.extend([sequence.value, options, 30, data.len() as u8]);
        payload.extend(data);
        let Sent {
            slot: _slot,
            mut receiver,
        } = self.data_request(&payload, expires).await?;
        let confirmation = self
            .wait(&mut receiver, expires, |f| {
                (f.kind, f.subsystem, f.command) == (AREQ, AF, 0x80)
                    && f.payload.get(1) == Some(&1)
                    && f.payload.get(2) == Some(&sequence.value)
            })
            .await?;
        match confirmation.payload.first() {
            Some(0) => Ok(()),
            Some(&status) => {
                undelivered(address, status);
                bail!("response APS delivery was not confirmed")
            }
            None => bail!("response APS delivery was not confirmed"),
        }
    }
    pub fn device(&self, ieee: &str) -> std::result::Result<(u16, Descriptor), Failure> {
        self.devices
            .lock()
            .unwrap()
            .iter()
            .find_map(|(address, d)| {
                (d.ieee == ieee)
                    .then(|| d.descriptor.clone().map(|d| (*address, d)))
                    .flatten()
            })
            .ok_or_else(|| {
                Failure::rejected("device has no verified network address and descriptor yet; retry once it has been heard").with_code("device_not_ready")
            })
    }
    pub async fn execute(
        &self,
        command: &crate::radio::Command,
    ) -> std::result::Result<Value, Failure> {
        if let Some(result) = super::green_power::execute(self, &self.green_power, command).await {
            return result;
        }
        match command.request.action.as_str() {
            "network.permit_join" => super::pairing::permit_join(self, command).await,
            "diagnostics.scan" => {
                let response = self
                    .link
                    .request(ZDO, 0x50, vec![], command.deadline)
                    .await
                    .map_err(Failure::rejected)?;
                Ok(
                    json!({"source":"znp","channel":response.payload.get(23),"coordinator_state":response.payload.get(2),"known_devices":self.devices.lock().unwrap().len()}),
                )
            }
            "network.channel.set" => {
                let result = self.change_channel(command).await;
                if let Some(channel) = result.as_ref().ok().and_then(|r| r["channel"].as_u64()) {
                    self.green_power.set_channel(channel as u8);
                }
                result
            }
            crate::channel_scan::ACTION => self.energy_scan(command).await,
            action if crate::touchlink::ACTIONS.contains(&action) => {
                // Device exchanges wait while the radio is off the network's channel.
                let _air = tokio::time::timeout_at(command.deadline, self.air.write())
                    .await
                    .map_err(|_| {
                        Failure::rejected("device exchanges did not finish before the deadline")
                    })?;
                let radio = super::znp_touchlink::Radio { session: self };
                super::touchlink::execute(&radio, command, self.network, &self.events).await
            }
            _ => super::protocol::Manager::new(self).execute(command).await,
        }
    }
    pub async fn channel(
        &self,
        deadline: tokio::time::Instant,
    ) -> std::result::Result<u8, Failure> {
        let info = self
            .link
            .request(ZDO, 0x50, vec![], deadline)
            .await
            .map_err(Failure::unknown)?;
        info.payload
            .get(23)
            .copied()
            .filter(|c| (11..=26).contains(c))
            .ok_or_else(|| Failure::unknown("invalid ZNP network information"))
    }
    /// Z-Stack: MgmtNWKUpdateReq with a scan duration addressed to the coordinator itself;
    /// the stack samples every channel and answers with MgmtNWKUpdateNotify energy values.
    async fn energy_scan(
        &self,
        command: &crate::radio::Command,
    ) -> std::result::Result<Value, Failure> {
        let duration =
            crate::channel_scan::duration(&command.request.arguments).map_err(Failure::rejected)?;
        let current = self.channel(command.deadline).await?;
        let mut request = vec![0, 0, 0x02];
        request.extend(crate::channel_scan::MASK.to_le_bytes());
        request.extend([duration, 1, 0, 0]);
        // The scan's report comes from the coordinator itself.
        let _turn = self
            .zdo_turn(0, command.deadline)
            .await
            .map_err(|_| Failure::rejected("ZDO queue deadline elapsed"))?;
        let mut receiver = self.link.subscribe();
        let reply = self
            .link
            .request(ZDO, 0x37, request, command.deadline)
            .await
            .map_err(Failure::rejected)?;
        if reply.payload.first() != Some(&0) {
            return Err(Failure::rejected("Z-Stack refused the energy scan"));
        }
        let expires = command.deadline.min(
            tokio::time::Instant::now()
                + std::time::Duration::from_millis(
                    crate::channel_scan::expected_ms(duration) + 5000,
                ),
        );
        let notify = self
            .wait(&mut receiver, expires, |f| {
                f.kind == AREQ
                    && f.subsystem == ZDO
                    && f.command == 0xb8
                    && wire::u16_at(&f.payload, 0).ok() == Some(0)
            })
            .await
            .map_err(Failure::rejected)?;
        // Source, status, scanned mask, transmissions, failures, then the energy list.
        let p = &notify.payload;
        if p.get(2) != Some(&0) || p.len() < 12 || p.len() != 12 + p[11] as usize {
            return Err(Failure::rejected("invalid Z-Stack energy scan report"));
        }
        let mask = u32::from_le_bytes(p[3..7].try_into().unwrap());
        let readings: Vec<_> = (0u8..32)
            .filter(|c| mask & (1 << c) != 0)
            .zip(p[12..].iter())
            .map(|(c, e)| (c, crate::channel_scan::Reading::Energy(*e)))
            .collect();
        if readings.is_empty() {
            return Err(Failure::rejected("Z-Stack reported no energy readings"));
        }
        Ok(crate::channel_scan::report(
            "znp",
            &readings,
            Some(current),
            duration,
        ))
    }
    /// Z-Stack: broadcast MgmtNWKUpdateReq to all devices, then address the coordinator
    /// itself; the stack keeps the NWK update ID, so only the channel is read back.
    async fn change_channel(
        &self,
        command: &crate::radio::Command,
    ) -> std::result::Result<Value, Failure> {
        let channel = command.request.arguments["channel"]
            .as_u64()
            .filter(|c| (11..=26).contains(c))
            .ok_or_else(|| Failure::rejected("channel must be 11..26"))?
            as u8;
        let previous = self.channel(command.deadline).await?;
        if previous == channel {
            return Ok(
                json!({"previous_channel":previous,"channel":channel,"nwk_update_id":null,"broadcasts":0,"verified":true,"source":"znp"}),
            );
        }
        let request = |destination: u16, mode: u8| {
            let mut p = destination.to_le_bytes().to_vec();
            p.push(mode);
            p.extend((1u32 << channel).to_le_bytes());
            p.extend([0xfe, 0, 0, 0]);
            p
        };
        for (attempt, (destination, mode)) in std::iter::repeat_n((0xffffu16, 0x0fu8), 5)
            .chain([(0, 0x02)])
            .enumerate()
        {
            let response = self
                .link
                .request(ZDO, 0x37, request(destination, mode), command.deadline)
                .await
                .map_err(Failure::unknown)?;
            if response.payload.first() != Some(&0) {
                return Err(Failure::rejected(
                    "Z-Stack refused the channel change request",
                ));
            }
            if attempt == 0 {
                self.events
                    .send(Event::Transmitted {
                        id: command.id,
                        network: self.network,
                    })
                    .await
                    .map_err(Failure::unknown)?;
            }
            if attempt < 5 {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
        loop {
            let observed = self.channel(command.deadline).await?;
            if observed == channel {
                return Ok(
                    json!({"previous_channel":previous,"channel":observed,"nwk_update_id":null,"broadcasts":5,"verified":true,"rejoin_impact":"Devices that missed the broadcasts, typically sleeping end devices, keep the old channel until they rejoin or are re-paired","source":"znp"}),
                );
            }
            if tokio::time::Instant::now() + std::time::Duration::from_millis(500)
                >= command.deadline
            {
                return Err(Failure::unknown(format!(
                    "coordinator still reports channel {observed} after the change requests"
                )));
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
}
impl super::replies::Replier for Session {
    async fn reply(
        &self,
        r: super::indication::Response,
        expires: tokio::time::Instant,
    ) -> Result<()> {
        self.send(
            r.address,
            r.endpoint,
            r.cluster,
            r.payload,
            r.aps_security,
            expires,
        )
        .await
    }
}

impl super::protocol::NetworkSession for Session {
    async fn notify(
        &self,
        address: u16,
        endpoint: u8,
        cluster: u16,
        build: impl FnOnce(u8) -> Vec<u8> + Send,
        expires: tokio::time::Instant,
    ) -> std::result::Result<(), Failure> {
        let sequence = self.sequence(expires).await?;
        let data = build(sequence.value);
        drop(sequence);
        self.send(address, endpoint, cluster, data, false, expires)
            .await
            .map_err(Failure::unknown)
    }
    fn interviewed(
        &self,
        address: u16,
        descriptor: Descriptor,
    ) -> std::result::Result<(), Failure> {
        let mut devices = self.devices.lock().unwrap();
        let device = devices
            .get_mut(&address)
            .filter(|d| d.ieee == descriptor.ieee)
            .ok_or_else(|| Failure::rejected("device address changed during interview"))?;
        device.descriptor = Some(descriptor);
        Ok(())
    }
    fn undescribed(
        &self,
        address: u16,
        ieee: &str,
        present: bool,
    ) -> std::result::Result<(), Failure> {
        let mut devices = self.devices.lock().unwrap();
        let current = devices
            .get(&address)
            .map(|d| (d.ieee == ieee, d.descriptor.is_none()));
        if !present {
            if current == Some((true, true)) {
                devices.remove(&address);
            }
            return Ok(());
        }
        match current {
            Some((true, _)) => Ok(()),
            Some(_) => Err(Failure::rejected(
                "another device now uses this network address; wake the device so it announces again",
            )),
            None if devices.values().any(|d| d.ieee == ieee) => Err(Failure::rejected(
                "device changed its network address; wait for its interview to finish",
            )),
            None => {
                devices.insert(
                    address,
                    Device {
                        ieee: ieee.into(),
                        descriptor: None,
                    },
                );
                Ok(())
            }
        }
    }
    fn backend_name(&self) -> &'static str {
        "znp"
    }
    fn network_id(&self) -> Uuid {
        self.network
    }
    fn events(&self) -> &crate::radio::events::Sender {
        &self.events
    }
    fn device(&self, ieee: &str) -> std::result::Result<(u16, Descriptor), Failure> {
        Session::device(self, ieee)
    }
    async fn exchange(
        &self,
        address: u16,
        endpoint: u8,
        cluster: u16,
        build: impl FnOnce(u8) -> Vec<u8> + Send,
        expires: tokio::time::Instant,
        operation: Option<Uuid>,
    ) -> std::result::Result<zcl::Packet, Failure> {
        Session::exchange(self, address, endpoint, cluster, build, expires, operation).await
    }
    async fn zdo_request(
        &self,
        request: super::protocol::ZdoRequest,
        expires: tokio::time::Instant,
    ) -> std::result::Result<Vec<u8>, Failure> {
        let command = u8::try_from(request.cluster).map_err(Failure::rejected)?;
        if !matches!(command, 2 | 4 | 5 | 0x21 | 0x22 | 0x31 | 0x33 | 0x34 | 0x36) {
            return Err(Failure::rejected("unsupported normalized ZDO request"));
        }
        // MgmtPermitJoinReq names its 16-bit address mode first.
        let mut payload = if command == 0x36 { vec![2] } else { vec![] };
        payload.extend(request.address.to_le_bytes());
        payload.extend(request.payload);
        if matches!(command, 0x21 | 0x22) {
            // ZDO_BIND_REQ and ZDO_UNBIND_REQ take 23 bytes: destination, source IEEE address,
            // endpoint and cluster, then the destination's address mode, an 8-byte address
            // field and endpoint. A group (mode 1) fills the field with its 2-byte address and
            // zeros; an IEEE address (mode 3) fills it with its endpoint. Anything else is
            // refused, never padded into a request.
            match (payload.get(13), payload.len()) {
                (Some(1), 16) => payload.resize(23, 0),
                (Some(3), 23) => {}
                (mode, length) => {
                    return Err(Failure::rejected(format!(
                        "invalid ZDO binding request: {length} bytes with destination address mode {}",
                        mode.map_or_else(|| "missing".to_owned(), |m| m.to_string())
                    )));
                }
            }
        }
        let response = self
            .zdo_response(command, payload, command + 0x80, request.address, expires)
            .await
            .map_err(Failure::unknown)?;
        match response.payload.get(2) {
            Some(0) => {}
            Some(status) => {
                return Err(Failure::rejected(format!(
                    "device rejected ZDO request with status 0x{status:02x}"
                ))
                .with_status(*status));
            }
            None => return Err(Failure::rejected("device rejected ZDO request")),
        }
        Ok(response.payload[2..].to_vec())
    }
    /// MT exposes ZDO management requests as typed commands; Mgmt_Permit_Joining_req takes
    /// broadcast addressing (mode 0x0F) and gets no response.
    async fn zdo_broadcast(
        &self,
        address: u16,
        cluster: u16,
        payload: Vec<u8>,
        expires: tokio::time::Instant,
    ) -> std::result::Result<(), Failure> {
        if cluster != super::pairing::CLUSTER || address < 0xfff8 || payload.len() != 2 {
            return Err(Failure::rejected("unsupported ZNP ZDO broadcast"));
        }
        let mut body = vec![0x0f];
        body.extend(address.to_le_bytes());
        body.extend(payload);
        let response = self
            .link
            .request(ZDO, 0x36, body, expires)
            .await
            .map_err(Failure::unknown)?;
        if response.payload.first() != Some(&0) {
            return Err(Failure::rejected(
                "Z-Stack refused the permit-joining broadcast",
            ));
        }
        Ok(())
    }
}

impl super::green_power::Radio for Session {
    /// AF_DATA_REQUEST from the Green Power endpoint (whose registration supplies the
    /// profile) to endpoint 242 of every RxOnWhenIdle device, without APS acknowledgement,
    /// confirmed by AF_DATA_CONFIRM.
    async fn green_power_broadcast(
        &self,
        zcl: Vec<u8>,
        expires: tokio::time::Instant,
    ) -> std::result::Result<(), Failure> {
        if zcl.len() > wire::MAX_PAYLOAD - 10 {
            return Err(Failure::rejected("Green Power frame exceeds ZNP MT budget"));
        }
        let endpoint = crate::green_power::ENDPOINT;
        let sequence = self.sequence(expires).await?;
        let mut payload = 0xfffdu16.to_le_bytes().to_vec();
        payload.extend([endpoint, endpoint]);
        payload.extend(crate::green_power::CLUSTER.to_le_bytes());
        payload.extend([sequence.value, 0, 30, zcl.len() as u8]);
        payload.extend(zcl);
        let Sent {
            slot: _slot,
            mut receiver,
        } = self.data_request(&payload, expires).await?;
        let confirmation = self
            .wait(&mut receiver, expires, |f| {
                (f.kind, f.subsystem, f.command) == (AREQ, AF, 0x80)
                    && f.payload.get(1) == Some(&endpoint)
                    && f.payload.get(2) == Some(&sequence.value)
            })
            .await
            .map_err(Failure::unknown)?;
        if confirmation.payload.first() != Some(&0) {
            return Err(Failure::unknown("Green Power broadcast was not sent"));
        }
        Ok(())
    }
}
/// The application configuration subsystem, which carries the BDB commands.
const APP_CNF: u8 = 0x0f;
impl super::pairing::Pairing for Session {
    fn green_power(&self, seconds: u8) {
        self.green_power.set_commissioning(seconds);
    }
    /// APP_CNF BDB_ADD_INSTALLCODE for one IEEE address: format 1 carries an install code
    /// with its CRC, which Z-Stack checks and hashes itself (16-byte codes only), format 2 a
    /// link key. Layout as documented by zigbee-herdsman's Z-Stack adapter at 4320ae9 (MIT)
    /// and zigpy-znp at 34098a5 (GPL-3.0), no code copied.
    async fn install_code(
        &self,
        code: &InstallCode,
        expires: tokio::time::Instant,
    ) -> std::result::Result<(), Failure> {
        let (format, bytes) = match &code.secret {
            Secret::Code(bytes) => (1, bytes.as_slice()),
            Secret::Key(key) => (2, key.as_slice()),
        };
        let mut payload = Vec::with_capacity(9 + bytes.len());
        payload.push(format);
        payload.extend(code.ieee.to_le_bytes());
        payload.extend_from_slice(bytes);
        let reply = self
            .link
            .request(APP_CNF, 4, payload, expires)
            .await
            .map_err(Failure::unknown)?;
        if reply.payload.first() != Some(&0) {
            return Err(Failure::rejected("Z-Stack refused the install code"));
        }
        Ok(())
    }
    /// The coordinator's own window: MgmtPermitJoinReq addressed to itself.
    async fn local_window(
        &self,
        seconds: u8,
        expires: tokio::time::Instant,
    ) -> std::result::Result<(), Failure> {
        self.zdo(0x36, vec![2, 0, 0, seconds, 1], 0xb6, 0, expires)
            .await
            .map_err(Failure::unknown)?;
        Ok(())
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
    use super::super::replies::Replier;
    use super::*;
    use tokio::io::AsyncReadExt;
    #[test]
    fn z_stack_statuses_name_their_delivery_failure() {
        // Z-Stack's NWK no route (0xCD) is the specification's NWK no key, so it maps here.
        for (status, expected) in [
            (0xe9, Undelivered::NoAck),
            (0xb7, Undelivered::NoAck),
            (0xcc, Undelivered::NoAck),
            (0xe1, Undelivered::ChannelBusy),
            (0xcd, Undelivered::NoRoute),
            (0xf0, Undelivered::Expired),
            (MEMORY_ERROR, Undelivered::CoordinatorBusy),
            (BUFFER_FULL, Undelivered::CoordinatorBusy),
            (0xb2, Undelivered::CoordinatorBusy),
            (0xf1, Undelivered::CoordinatorBusy),
            (0x01, Undelivered::Other),
        ] {
            assert_eq!(cause(status), expected, "0x{status:02x}");
        }
    }
    fn check_in_response() -> super::super::indication::Response {
        super::super::indication::Response {
            address: 0x1234,
            ieee: "0x00124b0000000001".into(),
            endpoint: 1,
            cluster: super::super::indication::POLL_CONTROL,
            payload: vec![0x19, 7, 0x00, 0, 0, 0],
            aps_security: false,
        }
    }
    use super::super::protocol::{NetworkSession, ZdoRequest};
    use tokio::io::AsyncWriteExt;
    use wire::SRSP;
    /// The coordinator's end of a session's link.
    struct Coordinator {
        stream: tokio::io::DuplexStream,
        deframer: wire::Deframer,
    }
    impl Coordinator {
        /// The next frame the host wrote, within 5 s.
        async fn next(&mut self) -> Frame {
            tokio::time::timeout(Duration::from_secs(5), self.deframer.read(&mut self.stream))
                .await
                .expect("the host sent no frame")
                .unwrap()
        }
        async fn send(&mut self, kind: u8, subsystem: u8, command: u8, payload: &[u8]) {
            let bytes = wire::encode(kind, subsystem, command, payload).unwrap();
            self.stream.write_all(&bytes).await.unwrap();
        }
        /// The next frame, which must be an AF_DATA_REQUEST.
        async fn data_request(&mut self) -> Frame {
            let request = self.next().await;
            assert_eq!(
                (request.kind, request.subsystem, request.command),
                (wire::SREQ, AF, 1)
            );
            request
        }
        /// AF_DATA_CONFIRM of a request: success, its source endpoint and transaction.
        async fn confirm(&mut self, request: &Frame) {
            self.send(AREQ, AF, 0x80, &[0, request.payload[3], request.payload[6]])
                .await;
        }
        /// Whether no frame arrives within `wait`.
        async fn silent(&mut self, wait: Duration) -> bool {
            tokio::time::timeout(wait, self.deframer.read(&mut self.stream))
                .await
                .is_err()
        }
    }
    /// A session whose AF data requests are bounded to `in_flight`, and its coordinator.
    fn open(
        in_flight: usize,
    ) -> (
        Session,
        Coordinator,
        tokio::sync::mpsc::Receiver<crate::radio::events::Queued>,
    ) {
        let (host, stream) = tokio::io::duplex(4096);
        let (hub, incoming) = crate::radio::events::channel();
        let sink = super::super::green_power::Sink::volatile(Uuid::nil(), 8, 1, 15);
        let session = Session::new(
            Link::open(host),
            Uuid::nil(),
            hub.network(),
            sink,
            in_flight,
        );
        let coordinator = Coordinator {
            stream,
            deframer: wire::Deframer::new(),
        };
        (session, coordinator, incoming)
    }
    /// AF_INCOMING_MSG from 0x1234 endpoint 1 to endpoint 1, link quality 200.
    fn incoming_from_device(cluster: u16, zcl: &[u8]) -> Vec<u8> {
        let mut p = vec![0, 0];
        p.extend(cluster.to_le_bytes());
        p.extend(0x1234u16.to_le_bytes());
        p.extend([1, 1, 0, 200, 0]);
        p.extend(0u32.to_le_bytes());
        p.extend([0, zcl.len() as u8]);
        p.extend(zcl);
        p
    }
    fn later(milliseconds: u64) -> tokio::time::Instant {
        tokio::time::Instant::now() + Duration::from_millis(milliseconds)
    }
    /// ZBufferFull and ZMemError answers are retried with the same request until the
    /// coordinator takes it; the reply then succeeds with its confirmation.
    #[tokio::test]
    async fn a_buffer_shortage_is_retried_within_the_deadline() {
        let (session, mut znp, _events) = open(8);
        let (sent, ()) = tokio::join!(session.reply(check_in_response(), later(2000)), async {
            let first = znp.data_request().await;
            znp.send(SRSP, AF, 1, &[BUFFER_FULL]).await;
            let second = znp.data_request().await;
            znp.send(SRSP, AF, 1, &[MEMORY_ERROR]).await;
            let third = znp.data_request().await;
            assert_eq!(first.payload, second.payload);
            assert_eq!(second.payload, third.payload);
            znp.send(SRSP, AF, 1, &[0]).await;
            znp.confirm(&third).await;
        });
        sent.unwrap();
    }
    /// A shortage that persists is reported before the deadline: the pauses double from 40 ms
    /// to 320 ms, and no attempt is made that the deadline would cut short.
    #[tokio::test]
    async fn a_persistent_buffer_shortage_is_reported_after_bounded_attempts() {
        let (session, mut znp, _events) = open(8);
        let times = Arc::new(Mutex::new(vec![]));
        let seen = times.clone();
        let coordinator = tokio::spawn(async move {
            loop {
                znp.data_request().await;
                seen.lock().unwrap().push(tokio::time::Instant::now());
                znp.send(SRSP, AF, 1, &[BUFFER_FULL]).await;
            }
        });
        let expires = later(1080);
        let error = session
            .reply(check_in_response(), expires)
            .await
            .unwrap_err();
        let failed = tokio::time::Instant::now();
        coordinator.abort();
        assert!(format!("{error:#}").contains("status 0x11"), "{error:#}");
        assert!(failed < expires);
        let times = times.lock().unwrap().clone();
        // Attempts at 0, 40, 120, 280, 600 and 920 ms at the earliest; a seventh would need
        // 1,240 ms.
        assert!((2..=6).contains(&times.len()), "{} attempts", times.len());
        for (gap, pause) in times.windows(2).zip([40, 80, 160, 320, 320]) {
            assert!(gap[1] - gap[0] >= Duration::from_millis(pause));
        }
    }
    /// The in-flight bound holds from AF_DATA_REQUEST to AF_DATA_CONFIRM and is shared by a
    /// command or interview exchange, a reply and a notification: with two slots, the third
    /// request reaches the coordinator only once a confirmation frees one.
    #[tokio::test]
    async fn the_in_flight_bound_is_shared_by_exchanges_replies_and_notifications() {
        let (session, mut znp, _events) = open(2);
        let expires = later(3000);
        let exchange = session.exchange(0x1234, 1, 6, |s| vec![0x01, s, 0x02], expires, None);
        let reply = session.reply(check_in_response(), expires);
        let notify = NetworkSession::notify(
            &session,
            0x1234,
            1,
            0x0019,
            |s| vec![0x19, s, 0x00, 0x00, 0x64],
            expires,
        );
        let (exchanged, replied, notified, ()) = tokio::join!(exchange, reply, notify, async {
            let first = znp.data_request().await;
            znp.send(SRSP, AF, 1, &[0]).await;
            let second = znp.data_request().await;
            znp.send(SRSP, AF, 1, &[0]).await;
            assert!(
                znp.silent(Duration::from_millis(300)).await,
                "a third AF data request was sent while two were unconfirmed"
            );
            znp.confirm(&first).await;
            let third = znp.data_request().await;
            znp.send(SRSP, AF, 1, &[0]).await;
            znp.confirm(&second).await;
            znp.confirm(&third).await;
            // The toggle's Default Response.
            let toggle = [&first, &second, &third]
                .into_iter()
                .find(|r| wire::u16_at(&r.payload, 4).unwrap() == 6)
                .unwrap();
            let response = incoming_from_device(6, &[0x18, toggle.payload[11], 0x0b, 0x02, 0]);
            znp.send(AREQ, AF, 0x81, &response).await;
        });
        assert_eq!(exchanged.unwrap().command, 0x0b);
        replied.unwrap();
        notified.unwrap();
    }
    /// A late Simple_Desc_rsp for another endpoint, or a page of another start index, is passed
    /// over; the answer to the request is taken. A failure carries no endpoint and is taken.
    #[tokio::test]
    async fn stale_zdo_responses_for_another_endpoint_or_page_are_passed_over() {
        let (session, mut znp, _events) = open(8);
        let descriptor = |endpoint: u8| {
            let mut p = vec![
                0x34, 0x12, 0, 0x34, 0x12, 10, endpoint, 0x04, 0x01, 0x00, 0x01,
            ];
            p.extend([0, 1, 6, 0, 0]);
            p
        };
        let request = ZdoRequest {
            ieee: None,
            address: 0x1234,
            cluster: 4,
            payload: vec![0x34, 0x12, 2],
        };
        let (answer, ()) = tokio::join!(session.zdo_request(request, later(2000)), async {
            let request = znp.next().await;
            assert_eq!(request.payload, [0x34, 0x12, 0x34, 0x12, 2]);
            znp.send(SRSP, ZDO, 4, &[0]).await;
            znp.send(AREQ, ZDO, 0x84, &descriptor(1)).await;
            znp.send(AREQ, ZDO, 0x84, &descriptor(2)).await;
        });
        assert_eq!(answer.unwrap()[4], 2);
        let request = ZdoRequest {
            ieee: None,
            address: 0x1234,
            cluster: 4,
            payload: vec![0x34, 0x12, 3],
        };
        let (answer, ()) = tokio::join!(session.zdo_request(request, later(2000)), async {
            znp.next().await;
            znp.send(SRSP, ZDO, 4, &[0]).await;
            // NOT_ACTIVE: no descriptor follows.
            znp.send(AREQ, ZDO, 0x84, &[0x34, 0x12, 0x83, 0x34, 0x12, 0])
                .await;
        });
        assert_eq!(answer.unwrap_err().status, Some(0x83));
        let request = ZdoRequest {
            ieee: None,
            address: 0x1234,
            cluster: 0x33,
            payload: vec![3],
        };
        let (answer, ()) = tokio::join!(session.zdo_request(request, later(2000)), async {
            znp.next().await;
            znp.send(SRSP, ZDO, 0x33, &[0]).await;
            // A page from start index 0, then the one from 3: source, status, entries, start
            // index and no entries.
            znp.send(AREQ, ZDO, 0xb3, &[0x34, 0x12, 0, 4, 0, 0]).await;
            znp.send(AREQ, ZDO, 0xb3, &[0x34, 0x12, 0, 4, 3, 0]).await;
        });
        assert_eq!(answer.unwrap()[2], 3);
    }
    /// A device that does not answer a ZDO request (asleep, as a sensor during its setup)
    /// delays only its own exchanges: a request to another device, such as a joining
    /// device's interview, is sent and answered meanwhile, while the silent device's next
    /// request waits for its turn and is never sent.
    #[tokio::test]
    async fn a_silent_device_delays_only_its_own_zdo_requests() {
        let (session, mut znp, _events) = open(8);
        let active = |address: u16| ZdoRequest {
            ieee: None,
            address,
            cluster: 5,
            payload: address.to_le_bytes().to_vec(),
        };
        let (silent, other, again, ()) = tokio::join!(
            session.zdo_request(active(0x1234), later(1500)),
            session.zdo_request(active(0x5678), later(1000)),
            session.zdo_request(active(0x1234), later(1000)),
            async {
                let first = znp.next().await;
                assert_eq!(first.payload, [0x34, 0x12, 0x34, 0x12]);
                znp.send(SRSP, ZDO, 5, &[0]).await;
                let second = znp.next().await;
                assert_eq!(second.payload, [0x78, 0x56, 0x78, 0x56]);
                znp.send(SRSP, ZDO, 5, &[0]).await;
                // Source, status, address of interest, one active endpoint: 1.
                znp.send(AREQ, ZDO, 0x85, &[0x78, 0x56, 0, 0x78, 0x56, 1, 1])
                    .await;
                assert!(
                    znp.silent(Duration::from_millis(1700)).await,
                    "a second request went to the device that had not answered the first"
                );
            }
        );
        assert_eq!(other.unwrap(), [0, 0x78, 0x56, 1, 1]);
        let silent = silent.unwrap_err();
        assert!(
            silent.message.contains("Zigbee response deadline elapsed"),
            "{}",
            silent.message
        );
        let again = again.unwrap_err();
        assert!(
            again.message.contains("ZDO queue deadline elapsed"),
            "{}",
            again.message
        );
    }
    /// A binding request is 23 bytes for an IEEE destination with its endpoint and 16 padded
    /// to 23 for a group; any other address mode or length is refused before it reaches the
    /// coordinator.
    #[tokio::test]
    async fn a_malformed_binding_request_is_refused() {
        let (session, mut znp, _events) = open(8);
        let mut source = 0x00124b0000000001u64.to_le_bytes().to_vec();
        source.extend([1, 6, 0]);
        let mut group = source.clone();
        group.extend([1, 0x34, 0x12]);
        let mut short_ieee = source.clone();
        short_ieee.extend([3, 1, 2, 3]);
        let mut short_address = source.clone();
        short_address.extend([2, 0x78, 0x56, 1]);
        for (cluster, entry) in [
            (0x21, short_ieee),
            (0x22, short_address),
            (0x21, group[..12].to_vec()),
        ] {
            let request = ZdoRequest {
                ieee: None,
                address: 0x1234,
                cluster,
                payload: entry,
            };
            let refused = session.zdo_request(request, later(2000)).await;
            assert!(
                refused
                    .unwrap_err()
                    .message
                    .contains("invalid ZDO binding request")
            );
        }
        assert!(znp.silent(Duration::from_millis(200)).await);
        let request = ZdoRequest {
            ieee: None,
            address: 0x1234,
            cluster: 0x21,
            payload: group.clone(),
        };
        let (answer, ()) = tokio::join!(session.zdo_request(request, later(2000)), async {
            let request = znp.next().await;
            let mut expected = vec![0x34, 0x12];
            expected.extend(&group);
            expected.resize(23, 0);
            assert_eq!(request.payload, expected);
            znp.send(SRSP, ZDO, 0x21, &[0]).await;
            znp.send(AREQ, ZDO, 0xa1, &[0x34, 0x12, 0]).await;
        });
        assert_eq!(answer.unwrap(), [0]);
    }
    /// Z-Stack replies take the air lock that Touchlink holds alone while the radio is off
    /// the network's channel: a reply meanwhile is not transmitted and fails at its deadline;
    /// once the radio is back, the next reply reaches the coordinator as an AF data request.
    #[tokio::test]
    async fn a_reply_is_not_transmitted_while_touchlink_holds_the_air() {
        let (host, mut znp) = tokio::io::duplex(4096);
        let (hub, _incoming) = crate::radio::events::channel();
        let sink = super::super::green_power::Sink::volatile(Uuid::nil(), 8, 1, 15);
        let session = Session::new(Link::open(host), Uuid::nil(), hub.network(), sink, 8);
        let touchlink = session.air.write().await;
        let expires = tokio::time::Instant::now() + Duration::from_millis(300);
        assert!(session.reply(check_in_response(), expires).await.is_err());
        assert!(tokio::time::Instant::now() >= expires);
        let mut byte = [0];
        assert!(
            tokio::time::timeout(Duration::from_millis(100), znp.read_exact(&mut byte))
                .await
                .is_err(),
            "a reply reached the coordinator while Touchlink held the air"
        );
        drop(touchlink);
        let expires = tokio::time::Instant::now() + Duration::from_millis(300);
        let mut deframer = wire::Deframer::new();
        let (sent, request) = tokio::join!(
            session.reply(check_in_response(), expires),
            deframer.read(&mut znp)
        );
        // Nothing answers it here, so the reply itself fails; it was transmitted.
        assert!(sent.is_err());
        let request = request.unwrap();
        assert_eq!(
            (request.kind, request.subsystem, request.command),
            (wire::SREQ, AF, 1)
        );
        assert_eq!(wire::u16_at(&request.payload, 0).unwrap(), 0x1234);
    }
    #[test]
    fn incoming_messages_carry_the_last_hop_link_quality() {
        // AF_INCOMING_MSG as Z-Stack 3.x sends it: group, cluster, source address, endpoints,
        // broadcast flag, link quality 172, security, timestamp, sequence, length, an On/Off
        // report and the MAC source and radius trailer.
        let mut payload = vec![0, 0, 6, 0, 0x34, 0x12, 1, 1, 0, 172, 0];
        payload.extend(0u32.to_le_bytes());
        let report = [0x18, 7, 0x0a, 0, 0, 0x10, 1];
        payload.extend([0, report.len() as u8]);
        payload.extend(report);
        payload.extend([0x34, 0x12, 0]);
        let mut frame = Frame {
            kind: AREQ,
            subsystem: AF,
            command: 0x81,
            payload,
        };
        let aps = incoming(&frame).unwrap().unwrap();
        assert_eq!((aps.address, aps.cluster, aps.lqi), (0x1234, 6, 172));
        assert_eq!(aps.packet.command, 0x0a);
        assert!(!aps.secured);
        // SecurityUse set: the frame arrived with APS security.
        frame.payload[10] = 1;
        assert!(incoming(&frame).unwrap().unwrap().secured);
        // Bytes after the trailer are ignored; data shorter than its stated length is refused.
        frame.payload.push(2);
        assert_eq!(incoming(&frame).unwrap().unwrap().packet.command, 0x0a);
        frame.payload.truncate(17 + report.len() - 1);
        assert!(incoming(&frame).is_err());
    }
}
