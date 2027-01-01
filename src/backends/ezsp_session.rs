pub use super::aps::{Aps, Device, Sequences};
/// Outer bound for one EZSP request. The link fails a sent request after 5 seconds without
/// any frame from the NCP; while frames keep arriving (a callback backlog after a reconnect,
/// sent one ASH frame per round trip, takes about 12 seconds for 120 callbacks over a 100 ms
/// VPN link) the request may wait up to this long for its response.
pub fn deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + std::time::Duration::from_secs(30)
}
use super::{
    aps::{self, Transmission, Transport},
    ezsp_link::{Frame, Link},
    pairing::Pairing,
    protocol::{Failure, Manager},
    zcl,
};
use crate::install_code::{InstallCode, Secret};
use crate::radio::Undelivered;
use age::secrecy::zeroize::Zeroizing;
use anyhow::{Context, Result, bail};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::{
    sync::{broadcast, watch},
    time::Instant,
};
pub type Session = aps::Session<Ezsp>;
/// addEndpoint for the host's endpoint 1: Home Automation, configuration tool, version 0;
/// server clusters Keep Alive (a Zigbee 4.0 trust center serves it), OTA Upgrade and Time,
/// which the gateway serves; client clusters Basic, Groups, Scenes, On/Off, Temperature
/// Measurement and Poll Control (whose check-ins it answers). The NCP answers descriptor and
/// match requests from this registration: a device looks for its OTA server with a match
/// request before it asks for an image (an SNZB-02P never asked while the server cluster was
/// missing, SLZB-Ultima3 2026-10-14).
pub const HOST_ENDPOINT: [u8; 26] = [
    1, 0x04, 0x01, 0x05, 0x00, 0, 3, 6, 0x25, 0x00, 0x19, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x04, 0x00,
    0x05, 0x00, 0x06, 0x00, 0x02, 0x04, 0x20, 0x00,
];
/// addEndpoint for the Green Power endpoint 242: Green Power profile, GP Combo Basic device
/// (0x0066), version 0, the Green Power cluster as server and client. Proxies tunnel GPD
/// frames to it.
pub const GREEN_POWER_ENDPOINT: [u8; 12] =
    [242, 0xe0, 0xa1, 0x66, 0x00, 0, 1, 1, 0x21, 0x00, 0x21, 0x00];
/// gpepIncomingMessageHandler: a GPD frame the NCP received itself.
pub const GPEP_INCOMING: u16 = 0x00c5;
/// EMBER_APS_OPTION_ENCRYPTION in an APS frame's options, received or sent (value as
/// documented by bellows and zigbee-herdsman; no code copied).
const APS_ENCRYPTION: u16 = 0x0020;
pub struct Ezsp {
    pub link: Link,
    addresses: Mutex<Addresses>,
    pub green_power: Arc<super::green_power::Sink>,
}
/// How long the NCP's own statement of an address mapping spares the lookupEui64ByNodeId
/// check before a unicast: a burst of commands or an interview needs no lookup, a device heard
/// more often stays confirmed by its own frames, and a mapping no event cleared is checked
/// again at least once a minute.
const CONFIRMED_FOR: std::time::Duration = std::time::Duration::from_secs(60);
/// One network address the gateway holds, and when the NCP last stated it.
struct Mapping {
    ieee: String,
    confirmed: Option<Instant>,
}
/// The gateway's address mapping for EmberZNet unicasts, at most `limit` entries (the
/// network's device limit plus one).
struct Addresses {
    table: BTreeMap<u16, Mapping>,
    limit: usize,
}
/// What the mapping says about a unicast's destination.
#[derive(Debug, PartialEq)]
enum Destination {
    /// The gateway holds another device at the address.
    Other,
    /// The NCP stated this mapping within `CONFIRMED_FOR`: no lookup.
    Confirmed,
    /// Held without a recent confirmation, or not held: the NCP is asked.
    Unconfirmed,
}
impl Addresses {
    fn new(limit: usize) -> Self {
        Self {
            table: BTreeMap::new(),
            limit,
        }
    }
    /// Hold `ieee` at `address`. A device moving to another address, or another device taking
    /// this one, starts unconfirmed; the same mapping keeps its confirmation.
    fn remember(&mut self, address: u16, ieee: &str) -> Option<&mut Mapping> {
        self.table.retain(|at, m| m.ieee != ieee || *at == address);
        if self.table.get(&address).is_some_and(|m| m.ieee != ieee) {
            self.table.remove(&address);
        }
        if self.table.len() >= self.limit && !self.table.contains_key(&address) {
            return None;
        }
        Some(self.table.entry(address).or_insert_with(|| Mapping {
            ieee: ieee.to_owned(),
            confirmed: None,
        }))
    }
    /// The NCP stated the mapping itself: a lookup answer, a trust-center join or rejoin
    /// report, or a device announcement.
    fn confirm(&mut self, address: u16, ieee: &str, now: Instant) {
        if let Some(m) = self.remember(address, ieee) {
            m.confirmed = Some(now);
        }
    }
    /// A frame's sender EUI64 (EZSP 14 and later) as the NCP reported it: it confirms the
    /// mapping the gateway holds, and one naming another device clears that confirmation.
    /// It never changes the mapping itself.
    fn heard(&mut self, address: u16, ieee: u64, now: Instant) {
        if let Some(m) = self.table.get_mut(&address) {
            let held = m
                .ieee
                .strip_prefix("0x")
                .and_then(|hex| u64::from_str_radix(hex, 16).ok());
            m.confirmed = (held == Some(ieee)).then_some(now);
        }
    }
    /// The device left: its mapping is no longer confirmed.
    fn forget(&mut self, ieee: &str) {
        for m in self.table.values_mut().filter(|m| m.ieee == ieee) {
            m.confirmed = None;
        }
    }
    fn destination(&self, address: u16, ieee: &str, now: Instant) -> Destination {
        match self.table.get(&address) {
            Some(m) if m.ieee != ieee => Destination::Other,
            Some(Mapping {
                confirmed: Some(at),
                ..
            }) if now.saturating_duration_since(*at) < CONFIRMED_FOR => Destination::Confirmed,
            _ => Destination::Unconfirmed,
        }
    }
    fn ieee(&self, address: u16) -> Option<String> {
        self.table.get(&address).map(|m| m.ieee.clone())
    }
}
/// A gpepIncomingMessageHandler callback as a GPD frame: GP status, GPD link, MAC sequence,
/// GPD address (application ID, SrcID and filler, endpoint), security level and key type,
/// auto-commissioning, bidirectional information (bit 0 RxAfterTx), security frame
/// counter, GPD command, MIC, proxy table index and the command payload; later versions
/// append packet information, which is ignored. Layout as documented by zigbee-herdsman's
/// Ember adapter at 4320ae9 (MIT), no code copied. IEEE-addressed GPDs are not handled.
pub fn green_power_frame(data: &[u8]) -> Option<super::green_power::Frame> {
    let mut p = data;
    let [_status, link, sequence] = take::<3>(&mut p).ok()?;
    let [application] = take::<1>(&mut p).ok()?;
    if application != 0 {
        return None;
    }
    let source = u32::from_le_bytes(take(&mut p).ok()?);
    let [_, _, _, _, _endpoint, level, key_type, auto, bidirectional] = take::<9>(&mut p).ok()?;
    let counter = u32::from_le_bytes(take(&mut p).ok()?);
    let [command] = take::<1>(&mut p).ok()?;
    let mic = u32::from_le_bytes(take(&mut p).ok()?);
    let [_proxy_index, length] = take::<2>(&mut p).ok()?;
    let payload = p.get(..usize::from(length))?.to_vec();
    Some(super::green_power::Frame {
        source,
        level,
        key_type,
        counter: if level >= 2 { counter } else { sequence.into() },
        command,
        payload,
        auto_commissioning: auto != 0,
        rx_after_tx: bidirectional & 1 != 0,
        origin: super::green_power::Origin::Direct { mic, key_bit: None },
        link: super::green_power::link_byte(link),
    })
}
/// An incomingMessageHandler callback carrying a Green Power cluster frame to endpoint 242,
/// whatever its sender: the ZCL bytes and the last-hop reception.
pub fn green_power_tunneled(version: u8, data: &[u8]) -> Option<(Vec<u8>, crate::radio::Link)> {
    let mut p = data;
    let [kind] = take::<1>(&mut p).ok()?;
    let header = take::<11>(&mut p).ok()?;
    let profile = u16::from_le_bytes([header[0], header[1]]);
    let cluster = u16::from_le_bytes([header[2], header[3]]);
    if kind > 5
        || profile != crate::green_power::PROFILE
        || cluster != crate::green_power::CLUSTER
        || header[5] != crate::green_power::ENDPOINT
    {
        return None;
    }
    // Version 13: LQI, RSSI, sender, binding and address indexes; later versions: sender
    // short and long addresses, binding and address indexes, LQI, RSSI and a timestamp.
    p = p.get(if version == 13 { 6 } else { 18 }..)?;
    let [length] = take::<1>(&mut p).ok()?;
    Some((
        p.get(..usize::from(length))?.to_vec(),
        incoming_link(version, data),
    ))
}
impl std::ops::Deref for Ezsp {
    type Target = Link;
    fn deref(&self) -> &Link {
        &self.link
    }
}
fn take<const N: usize>(data: &mut &[u8]) -> Result<[u8; N]> {
    let value = data
        .get(..N)
        .context("truncated EZSP APS field")?
        .try_into()?;
    *data = &data[N..];
    Ok(value)
}
/// Last-hop LQI and RSSI of an incomingMessageHandler callback. After the message type and
/// APS frame, version 13 sends them first; later versions send them in the packet
/// information after the sender's short and long addresses and binding and address indexes
/// (layouts as documented by zigbee-herdsman, MIT, `ezsp.ts` and `readEmberRxPacketInfo`;
/// no code copied).
fn incoming_link(version: u8, data: &[u8]) -> crate::radio::Link {
    let offset = if version == 13 { 12 } else { 24 };
    match data.get(offset..offset + 2) {
        Some(&[lqi, rssi]) => crate::radio::Link {
            lqi: Some(lqi),
            rssi: Some(rssi as i8),
        },
        _ => crate::radio::Link::default(),
    }
}
/// An incomingMessageHandler callback as an APS indication, or `None` when the sender's IEEE
/// address is unknown. `known` maps a short address the NCP tables confirmed to its IEEE
/// address.
fn incoming(
    version: u8,
    data: &[u8],
    known: impl FnOnce(u16) -> Option<String>,
) -> Result<Option<Aps>> {
    let mut p = data;
    let kind = take::<1>(&mut p)?[0];
    // A many-to-one route request (6) of another concentrator carries nothing for the
    // gateway.
    if kind == 6 {
        return Ok(None);
    }
    if kind > 6 {
        bail!("unknown EZSP incoming message type {kind}");
    }
    let header = take::<11>(&mut p)?;
    let profile = u16::from_le_bytes([header[0], header[1]]);
    let cluster = u16::from_le_bytes([header[2], header[3]]);
    let (address, mut ieee) = if version == 13 {
        take::<2>(&mut p)?;
        let short = u16::from_le_bytes(take(&mut p)?);
        take::<2>(&mut p)?;
        (short, None)
    } else {
        let short = u16::from_le_bytes(take(&mut p)?);
        let long = u64::from_le_bytes(take(&mut p)?);
        take::<8>(&mut p)?;
        (
            short,
            (![0, u64::MAX].contains(&long)).then(|| format!("0x{long:016x}")),
        )
    };
    let len = take::<1>(&mut p)?[0] as usize;
    // EmberZNet 9.1.1 (EZSP 19) sends a byte after the message contents; bellows and
    // zigbee-herdsman read the stated length and ignore what follows, and so does this.
    p = match p.get(..len) {
        Some(message) if address < 0xfff8 => message,
        _ => bail!("invalid EZSP incoming payload or source address"),
    };
    // Legacy callbacks omit EUI64. Announcements carry their own identity; all
    // other legacy frames require a mapping checked against the NCP tables.
    if ieee.is_none()
        && profile == 0
        && cluster == 0x13
        && header[4..6] == [0, 0]
        && p.len() >= 12
        && p[1..3] == address.to_le_bytes()
    {
        ieee = Some(format!(
            "0x{:016x}",
            u64::from_le_bytes(p[3..11].try_into()?)
        ));
    }
    // A device answering a network address request for itself names its own identity: the
    // address in the answer is the sender's (ZDO NWK_addr_rsp: sequence, status, IEEE, NWK).
    if ieee.is_none()
        && profile == 0
        && cluster == 0x8000
        && header[4..6] == [0, 0]
        && p.len() >= 12
        && p[1] == 0
        && p[10..12] == address.to_le_bytes()
    {
        ieee = Some(format!(
            "0x{:016x}",
            u64::from_le_bytes(p[2..10].try_into()?)
        ));
    }
    let ieee = ieee.or_else(|| known(address));
    let Some(ieee) = ieee else {
        return Ok(None);
    };
    Ok(Some(Aps {
        ieee,
        address,
        source: header[4],
        destination: header[5],
        cluster,
        profile,
        unicast: kind <= 1 && header[8..10] == [0, 0],
        payload: p.to_vec(),
        link: incoming_link(version, data),
        secured: Some(u16::from_le_bytes([header[6], header[7]]) & APS_ENCRYPTION != 0),
    }))
}
/// The EUI64 in a lookupEui64ByNodeId answer (status, then the EUI64), or `None` when the
/// NCP's tables hold no device at that address: it answers a failure status then.
fn eui64(version: u8, answer: &[u8]) -> Result<Option<[u8; 8]>> {
    let mut p = answer;
    let status = if version == 13 {
        u32::from(take::<1>(&mut p)?[0])
    } else {
        u32::from_le_bytes(take(&mut p)?)
    };
    if status != 0 {
        return Ok(None);
    }
    Ok(Some(take(&mut p).context("invalid EZSP EUI64 response")?))
}
/// The cause of a failed sendUnicast or messageSentHandler status: EmberStatus for EZSP 13
/// (as documented by bellows at aea9248, GPL-3.0, facts only), sl_status for 14 and later
/// (as documented by zigbee-herdsman at 87d1f6b, MIT, facts only).
fn cause(version: u8, status: u32) -> Undelivered {
    if version == 13 {
        return match status {
            // EMBER_MAC_NO_ACK_RECEIVED, EMBER_DELIVERY_FAILED.
            0x40 | 0x66 => Undelivered::NoAck,
            // EMBER_PHY_TX_CCA_FAIL.
            0x8d => Undelivered::ChannelBusy,
            // EMBER_SOURCE_ROUTE_FAILURE, EMBER_MANY_TO_ONE_ROUTE_FAILURE.
            0xa9 | 0xaa => Undelivered::NoRoute,
            // EMBER_MAC_INDIRECT_TIMEOUT.
            0x42 => Undelivered::Expired,
            // EMBER_NO_BUFFERS, EMBER_MAC_TRANSMIT_QUEUE_FULL,
            // EMBER_MAX_MESSAGE_LIMIT_REACHED.
            0x18 | 0x39 | 0x72 => Undelivered::CoordinatorBusy,
            _ => Undelivered::Other,
        };
    }
    match status {
        // SL_STATUS_MAC_NO_ACK_RECEIVED, SL_STATUS_ZIGBEE_DELIVERY_FAILED.
        0x0040 | 0x0c02 => Undelivered::NoAck,
        // SL_STATUS_CCA_FAILURE.
        0x004c => Undelivered::ChannelBusy,
        // SL_STATUS_ZIGBEE_SOURCE_ROUTE_FAILURE.
        0x0c13 => Undelivered::NoRoute,
        // SL_STATUS_MAC_INDIRECT_TIMEOUT.
        0x0041 => Undelivered::Expired,
        // SL_STATUS_ALLOCATION_FAILED, SL_STATUS_MAC_TRANSMIT_QUEUE_FULL,
        // SL_STATUS_ZIGBEE_MAX_MESSAGE_LIMIT_REACHED.
        0x0019 | 0x0053 | 0x0c03 => Undelivered::CoordinatorBusy,
        _ => Undelivered::Other,
    }
}
/// Logs a frame the NCP did not deliver, with its EmberStatus (EZSP 13) or sl_status.
fn undelivered(version: u8, address: u16, status: u32) {
    let name = if version == 13 {
        u8::try_from(status)
            .ok()
            .and_then(super::status_names::ember)
    } else {
        super::status_names::sl_status(status)
    };
    super::protocol::log_undelivered(
        address,
        cause(version, status),
        Some(super::protocol::CoordinatorStatus {
            value: status,
            name,
        }),
    );
}
/// The delivery status of a messageSentHandler callback that reports this unicast, `None`
/// for another message's: the outgoing type (direct), destination, tag, profile, cluster,
/// endpoints and APS sequence must match. Option bits the stack may add are ignored. EZSP
/// 14 and later send the status first, version 13 after the tag.
fn sent_status(
    version: u8,
    data: &[u8],
    tag: u8,
    address: u16,
    header: &[u8],
) -> Result<Option<u32>> {
    let mut p = data;
    let status = |p: &mut &[u8]| -> Result<u32> {
        Ok(if version == 13 {
            u32::from(take::<1>(p)?[0])
        } else {
            u32::from_le_bytes(take(p)?)
        })
    };
    let mut delivery = 0;
    if version >= 14 {
        delivery = status(&mut p)?;
    }
    let [kind] = take::<1>(&mut p)?;
    let destination = u16::from_le_bytes(take(&mut p)?);
    let aps = take::<11>(&mut p)?;
    let received = if version == 13 {
        u16::from(take::<1>(&mut p)?[0])
    } else {
        u16::from_le_bytes(take(&mut p)?)
    };
    if version == 13 {
        delivery = status(&mut p)?;
    }
    let matches = received == u16::from(tag)
        && kind == 0
        && destination == address
        && header.get(..6) == Some(&aps[..6])
        && header.get(10) == Some(&aps[10]);
    Ok(matches.then_some(delivery))
}
/// The node ID in a lookupNodeIdByEui64 answer. EZSP 14 and later send a status first (as
/// documented by bellows v14 at aea9248; EmberZNet 9.1.1 answered status 0 and the node ID),
/// version 13 the node ID alone. An unknown device has a failure status or a reserved ID.
fn node_id(version: u8, answer: &[u8]) -> Result<u16> {
    let mut p = answer;
    if version >= 14 && u32::from_le_bytes(take(&mut p)?) != 0 {
        bail!("NCP does not know this device address");
    }
    let address = u16::from_le_bytes(take(&mut p).context("invalid EZSP address response")?);
    if address >= 0xfff8 {
        bail!("NCP does not know this device address");
    }
    Ok(address)
}
impl Ezsp {
    pub fn new(link: Link, limit: usize, green_power: Arc<super::green_power::Sink>) -> Self {
        Self {
            link,
            addresses: Mutex::new(Addresses::new(limit.saturating_add(1))),
            green_power,
        }
    }
    /// sendBroadcast: v14 adds a null alias and NWK sequence and widens the tag.
    async fn send_broadcast(
        &self,
        address: u16,
        (profile, cluster, endpoint): (u16, u16, u8),
        tag: u8,
        payload: Vec<u8>,
        expires: Instant,
    ) -> Result<(), Failure> {
        if payload.is_empty() || payload.len() > 82 {
            return Err(Failure::rejected("invalid EZSP broadcast payload"));
        }
        let mut data = vec![];
        if self.version >= 14 {
            data.extend(0xffffu16.to_le_bytes());
        }
        data.extend(address.to_le_bytes());
        if self.version >= 14 {
            data.push(0);
        }
        data.extend(profile.to_le_bytes());
        data.extend(cluster.to_le_bytes());
        data.extend([endpoint, endpoint]);
        data.extend(0u16.to_le_bytes());
        data.extend([0, 0, 0]);
        data.push(30);
        data.push(tag);
        if self.version >= 14 {
            data.push(0);
        }
        data.push(payload.len() as u8);
        data.extend(payload);
        let response = self
            .request(0x36, data, expires)
            .await
            .map_err(Failure::unknown)?;
        let mut reply = response.as_slice();
        let status = self.status(&mut reply).map_err(Failure::unknown)?;
        if status != 0 {
            return Err(Failure::rejected(format!(
                "EZSP broadcast admission failed: {status:08x}"
            )));
        }
        Ok(())
    }
    /// Hold a mapping the gateway learned (its inventory, a tracked device's frame).
    pub fn remember(&self, address: u16, ieee: &str) {
        self.addresses.lock().unwrap().remember(address, ieee);
    }
    /// Hold a mapping the NCP stated itself (a trust-center join or rejoin report, a device
    /// announcement, a lookup answer): unicasts to it skip the lookup for `CONFIRMED_FOR`.
    pub fn confirm(&self, address: u16, ieee: &str) {
        self.addresses
            .lock()
            .unwrap()
            .confirm(address, ieee, Instant::now());
    }
    /// The device left: unicasts to it are checked with the NCP again.
    pub fn forget(&self, ieee: &str) {
        self.addresses.lock().unwrap().forget(ieee);
    }
    /// An incomingMessageHandler callback whose sender EUI64 the NCP reported (EZSP 14 and
    /// later) confirms the mapping the gateway holds for its address, or clears a confirmation
    /// it contradicts.
    pub fn heard(&self, frame: &Frame) {
        if frame.id != 0x45 {
            return;
        }
        if let Some((address, ieee)) = sender(self.version, &frame.data) {
            self.addresses
                .lock()
                .unwrap()
                .heard(address, ieee, Instant::now());
        }
    }
    pub async fn resolve(&self, ieee: &str) -> Result<u16> {
        let bytes = u64::from_str_radix(ieee.trim_start_matches("0x"), 16)?.to_le_bytes();
        let value = self.request(0x60, bytes.to_vec(), deadline()).await?;
        let address = node_id(self.version, &value)?;
        let verify = self
            .successful(0x61, address.to_le_bytes().to_vec(), deadline())
            .await?;
        if verify.get(..8) != Some(&bytes[..]) {
            bail!("NCP address mapping is inconsistent");
        }
        self.confirm(address, ieee);
        Ok(address)
    }
    pub fn decode(&self, frame: &Frame) -> Result<Option<Aps>> {
        if frame.id != 0x45 {
            return Ok(None);
        }
        incoming(self.version, &frame.data, |address| {
            self.addresses.lock().unwrap().ieee(address)
        })
    }
}
/// The sender of an incomingMessageHandler callback as the NCP reported it: its short address
/// and, from EZSP 14 on, its EUI64; `None` on EZSP 13, for a reserved address or an unknown
/// (zero or all-ones) EUI64.
fn sender(version: u8, data: &[u8]) -> Option<(u16, u64)> {
    if version == 13 {
        return None;
    }
    // Message type and APS frame, then the sender's short and long addresses.
    let short = u16::from_le_bytes(data.get(12..14)?.try_into().ok()?);
    let long = u64::from_le_bytes(data.get(14..22)?.try_into().ok()?);
    (super::protocol::device_address(short) && ![0, u64::MAX].contains(&long))
        .then_some((short, long))
}
impl Transport for Ezsp {
    type Frame = Frame;
    fn zdo_sequence_limit(&self) -> usize {
        128
    }
    /// Eight exchanges with different devices at once. An NCP whose APS unicast table is
    /// full refuses the send with a status, which fails only that exchange, untransmitted.
    fn concurrency(&self) -> usize {
        8
    }
    fn name(&self) -> &'static str {
        "ezsp"
    }
    fn subscribe(&self) -> broadcast::Receiver<Arc<Frame>> {
        self.link.subscribe()
    }
    fn health(&self) -> watch::Receiver<bool> {
        self.link.health()
    }
    fn incoming(&self, frame: &Frame) -> Result<Option<Aps>> {
        self.decode(frame)
    }
    async fn broadcast(
        &self,
        address: u16,
        cluster: u16,
        payload: Vec<u8>,
        expires: Instant,
    ) -> Result<(), Failure> {
        let tag = *payload
            .first()
            .ok_or_else(|| Failure::rejected("invalid EZSP broadcast payload"))?;
        self.send_broadcast(address, (0, cluster, 0), tag, payload, expires)
            .await
    }
    async fn network_channel(&self, expires: Instant) -> Result<(u8, Option<u8>), Failure> {
        // getNetworkParameters: node type, then EmberNetworkParameters.
        let p = self
            .successful(0x28, vec![], expires)
            .await
            .map_err(Failure::unknown)?;
        match (p.get(12), p.get(16)) {
            (Some(&channel), Some(&update_id)) if (11..=26).contains(&channel) => {
                Ok((channel, Some(update_id)))
            }
            _ => Err(Failure::unknown("invalid EZSP network parameters")),
        }
    }
    async fn transmit(&self, r: Transmission, expires: Instant) -> Result<(), Failure> {
        if r.address >= 0xfff8 {
            return Err(Failure::rejected(
                "EZSP unicast requires a resolved network address",
            ));
        }
        let expected = u64::from_str_radix(r.ieee.trim_start_matches("0x"), 16)
            .map_err(Failure::rejected)?
            .to_le_bytes();
        // The gateway's own mapping (announcements, trust-center join and rejoin reports,
        // the sender EUI64 of EZSP 14 frames, the inventory) addresses the unicast. Another
        // device it now holds at that address means the address was taken over.
        let destination =
            self.addresses
                .lock()
                .unwrap()
                .destination(r.address, &r.ieee, Instant::now());
        match destination {
            Destination::Other => {
                return Err(Failure::rejected(
                    "another device now uses this network address; wake the device so it announces again",
                ));
            }
            // The NCP stated this mapping within the last minute: no lookup round trip.
            Destination::Confirmed => {}
            // The NCP's tables are small (an address table, the trust-center cache, neighbors
            // and children), so a device several hops away is often in none of them: they only
            // check for a conflict. An address they do not know is sent to as the gateway
            // holds it.
            Destination::Unconfirmed => {
                let answer = self
                    .request(0x61, r.address.to_le_bytes().to_vec(), expires)
                    .await
                    .map_err(Failure::rejected)?;
                match eui64(self.version, &answer).map_err(Failure::rejected)? {
                    Some(held) if held != expected => {
                        return Err(Failure::rejected(
                            "EZSP destination address changed; re-interview required",
                        ));
                    }
                    Some(_) => self.confirm(r.address, &r.ieee),
                    None => {}
                }
            }
        }
        let tag = if r.profile == 0 {
            *r.payload
                .first()
                .ok_or_else(|| Failure::rejected("missing ZDO sequence"))?
        } else {
            zcl::parse(&r.payload).map_err(Failure::rejected)?.sequence
        };
        let source = if r.profile == 0 { 0 } else { 1 };
        let mut header = r.profile.to_le_bytes().to_vec();
        header.extend(r.cluster.to_le_bytes());
        header.extend([source, r.endpoint]);
        // Retry and route discovery, plus APS encryption with the device's link key.
        let options = 0x0140 | if r.aps_security { APS_ENCRYPTION } else { 0 };
        header.extend(options.to_le_bytes());
        header.extend([0, 0, 0]);
        let mut data = vec![0];
        data.extend(r.address.to_le_bytes());
        data.extend(&header);
        data.push(tag);
        if self.version >= 14 {
            data.push(0);
        }
        data.push(r.payload.len() as u8);
        data.extend(r.payload);
        let mut frames = self.subscribe();
        let mut health = self.health();
        let response = self
            .request(0x34, data, expires)
            .await
            .map_err(Failure::unknown)?;
        let mut reply = response.as_slice();
        let status = self.status(&mut reply).map_err(Failure::unknown)?;
        if status != 0 {
            undelivered(self.version, r.address, status);
            return Err(
                Failure::rejected(format!("EZSP APS admission failed: {status:08x}"))
                    .because(cause(self.version, status)),
            );
        }
        // The APS sequence; later bytes are ignored, as for incoming messages.
        let Some(&aps_sequence) = reply.first() else {
            return Err(Failure::unknown("invalid EZSP APS admission response"));
        };
        header[10] = aps_sequence;
        tokio::time::timeout_at(expires,async{loop{if !*health.borrow(){return Err(Failure::unknown("EZSP link closed"));}tokio::select!{
            f=frames.recv()=>{let f=f.map_err(Failure::unknown)?;if f.id!=0x3f{continue;}
                // Another message can carry the same tag (a reply to a device reuses its
                // sequence, a broadcast its first byte); only this destination and APS frame
                // are this message's.
                let Some(status)=sent_status(self.version,&f.data,tag,r.address,&header).map_err(Failure::unknown)? else{continue;};
                if status!=0{undelivered(self.version,r.address,status);return Err(Failure::unknown(format!("EZSP APS delivery failed: {status:08x}")).because(cause(self.version,status)));}return Ok(());
            },
            _=health.changed()=>{if !*health.borrow(){return Err(Failure::unknown("EZSP link closed"));}}
        }}}).await.map_err(Failure::unknown)?
    }
}
/// Trust-center join policy (EZSP TRUST_CENTER_POLICY bitmask): while a window is open the
/// trust center sends the network key to new devices and to unsecured rejoins; closed, it
/// accepts only rejoins of devices it knows.
pub const TRUST_CENTER_OPEN: u8 = 0x03;
pub const TRUST_CENTER_CLOSED: u8 = 0x02;
/// The publicly known Zigbee 3.0 joining key, "ZigBeeAlliance09".
const JOINING_KEY: &[u8; 16] = b"ZigBeeAlliance09";
/// aesMmoHash: the NCP's AES-MMO hash, used for install-code keys.
const AES_MMO_HASH: u16 = 0x006f;
/// importTransientKey: a temporary link key for one EUI64 or, with all ones, every device.
const IMPORT_TRANSIENT_KEY: u16 = 0x0111;
impl Pairing for Session {
    /// The device's key becomes a transient link key for its EUI64, beside the wildcard
    /// joining key; closing the window clears both. A printed device link key is imported as
    /// it is; an install code with its CRC is hashed on the NCP first (aesMmoHash from an
    /// empty context, finalized), so the host keeps no AES-MMO path for install codes. Frame
    /// layouts as documented by zigbee-herdsman's Ember adapter at 4320ae9 (MIT), no code
    /// copied.
    async fn install_code(&self, code: &InstallCode, expires: Instant) -> Result<(), Failure> {
        let key = match &code.secret {
            Secret::Key(key) => Zeroizing::new(key.to_vec()),
            Secret::Code(bytes) => {
                // Context (16-byte result, 32-bit length), finalize, then the data.
                let mut request = Vec::with_capacity(22 + bytes.len());
                request.extend([0; 20]);
                request.extend([1, bytes.len() as u8]);
                request.extend_from_slice(bytes);
                let reply = self
                    .link
                    .secret_request(AES_MMO_HASH, request, expires)
                    .await
                    .map_err(Failure::unknown)?;
                let mut data = reply.as_slice();
                let status = self.link.status(&mut data).map_err(Failure::unknown)?;
                if status != 0 || data.len() < 16 {
                    return Err(Failure::rejected("Ember could not hash the install code"));
                }
                Zeroizing::new(data[..16].to_vec())
            }
        };
        let mut request = Vec::with_capacity(25);
        request.extend(code.ieee.to_le_bytes());
        request.extend_from_slice(&key);
        if self.link.version < 14 {
            request.push(0);
        }
        let status = self
            .link
            .request(IMPORT_TRANSIENT_KEY, request, expires)
            .await
            .map_err(Failure::unknown)?;
        if !matches!(status.as_slice(), [0] | [0, 0, 0, 0]) {
            return Err(Failure::rejected("Ember refused the install-code key"));
        }
        Ok(())
    }
    fn green_power(&self, seconds: u8) {
        self.link.green_power.set_commissioning(seconds);
    }
    /// permitJoining: the coordinator's own association permit.
    async fn local_window(&self, seconds: u8, expires: Instant) -> Result<(), Failure> {
        self.link
            .successful(0x22, vec![seconds], expires)
            .await
            .map_err(Failure::unknown)?;
        Ok(())
    }
    /// A trust center formed with a hashed link key sends the network key to a joining
    /// device, directly or through a router, only under an open join policy and with a
    /// transient key for it; the wildcard address covers every device. Policy values and
    /// the importTransientKey/clearTransientLinkKeys sequence as documented by
    /// zigbee-herdsman's Ember adapter at 4320ae9 (MIT), no code copied.
    async fn trust_center(&self, seconds: u8, expires: Instant) -> Result<(), Failure> {
        if seconds > 0 {
            let mut key = vec![0xff; 8];
            key.extend(JOINING_KEY);
            if self.link.version < 14 {
                key.push(0);
            }
            let status = self
                .link
                .request(0x0111, key, expires)
                .await
                .map_err(Failure::unknown)?;
            if !matches!(status.as_slice(), [0] | [0, 0, 0, 0]) {
                return Err(Failure::rejected("Ember refused the joining key"));
            }
        }
        let policy = if seconds > 0 {
            TRUST_CENTER_OPEN
        } else {
            TRUST_CENTER_CLOSED
        };
        self.link
            .successful(0x55, vec![0, policy], expires)
            .await
            .map_err(Failure::unknown)?;
        if seconds == 0 {
            self.link
                .request(0x6b, vec![], expires)
                .await
                .map_err(Failure::unknown)?;
        }
        Ok(())
    }
}
impl super::green_power::Radio for Ezsp {
    async fn green_power_broadcast(&self, zcl: Vec<u8>, expires: Instant) -> Result<(), Failure> {
        let tag = *zcl
            .get(1)
            .ok_or_else(|| Failure::rejected("invalid Green Power frame"))?;
        let aps = (
            crate::green_power::PROFILE,
            crate::green_power::CLUSTER,
            crate::green_power::ENDPOINT,
        );
        self.send_broadcast(0xfffd, aps, tag, zcl, expires).await
    }
}
impl Session {
    pub async fn execute(
        &self,
        command: &crate::radio::Command,
    ) -> Result<serde_json::Value, Failure> {
        use serde_json::json;
        if let Some(result) =
            super::green_power::execute(&self.link, &self.link.green_power, command).await
        {
            return result;
        }
        match command.request.action.as_str() {
            "network.permit_join" => super::pairing::permit_join(self, command).await,
            "diagnostics.scan" => {
                let parameters = self
                    .link
                    .successful(0x28, vec![], command.deadline)
                    .await
                    .map_err(Failure::rejected)?;
                // What the NCP did that the serial link survived, since the network started.
                let counters = self.link.counters();
                Ok(
                    json!({"source":"ezsp","channel":parameters.get(12),"known_devices":self.devices.lock().unwrap().len(),
                        "serial_link":{"not_ready":counters.not_ready(),"reserved_control":counters.reserved()}}),
                )
            }
            "network.channel.set" => {
                let result = self.change_channel(command).await;
                if let Some(channel) = result.as_ref().ok().and_then(|r| r["channel"].as_u64()) {
                    self.link.green_power.set_channel(channel as u8);
                }
                result
            }
            crate::channel_scan::ACTION => {
                let duration = crate::channel_scan::duration(&command.request.arguments)
                    .map_err(Failure::rejected)?;
                let (current, _) = self.link.network_channel(command.deadline).await?;
                // A failed scan changes nothing, so the outcome is a plain failure.
                let readings =
                    super::ezsp_scan::energy(&self.link.link, duration, command.deadline)
                        .await
                        .map_err(Failure::rejected)?;
                Ok(crate::channel_scan::report(
                    "ezsp",
                    &readings,
                    Some(current),
                    duration,
                ))
            }
            action if crate::touchlink::ACTIONS.contains(&action) => {
                // Nothing else goes on the air while the radio is off the network's channel.
                let _pause = self.pause(command.deadline).await?;
                let radio =
                    super::ezsp_touchlink::Radio::new(&self.link.link, command.deadline).await?;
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
    fn ember_statuses_name_their_delivery_failure_in_both_formats() {
        for (version, status, expected) in [
            (13, 0x66, Undelivered::NoAck),
            (13, 0x40, Undelivered::NoAck),
            (13, 0x8d, Undelivered::ChannelBusy),
            (13, 0xa9, Undelivered::NoRoute),
            (13, 0x42, Undelivered::Expired),
            (13, 0x18, Undelivered::CoordinatorBusy),
            (13, 0x72, Undelivered::CoordinatorBusy),
            (14, 0x0c02, Undelivered::NoAck),
            (19, 0x0040, Undelivered::NoAck),
            (19, 0x004c, Undelivered::ChannelBusy),
            (19, 0x0c13, Undelivered::NoRoute),
            (19, 0x0041, Undelivered::Expired),
            (19, 0x0019, Undelivered::CoordinatorBusy),
            (19, 0x0c03, Undelivered::CoordinatorBusy),
            // The same number means different things in the two formats.
            (13, 0x41, Undelivered::Other),
            (19, 0x0066, Undelivered::Other),
        ] {
            assert_eq!(cause(version, status), expected, "{version} {status:#x}");
        }
    }
    #[test]
    fn address_lookups_read_the_status_that_ezsp_14_and_later_send_first() {
        // EmberZNet 9.1.1 (EZSP 19) on an SLZB-Ultima3 answered status 0 and node 0x806c.
        assert_eq!(node_id(19, &[0, 0, 0, 0, 0x6c, 0x80]).unwrap(), 0x806c);
        assert_eq!(node_id(14, &[0, 0, 0, 0, 0x34, 0x12, 9]).unwrap(), 0x1234);
        assert_eq!(node_id(13, &[0x34, 0x12]).unwrap(), 0x1234);
        // A failure status, a reserved ID or a missing node ID means the NCP does not know it.
        assert!(node_id(19, &[1, 0, 0, 0, 0xff, 0xff]).is_err());
        assert!(node_id(19, &[0, 0, 0, 0, 0xfe, 0xff]).is_err());
        assert!(node_id(13, &[0xff, 0xff]).is_err());
        assert!(node_id(19, &[0x6c, 0x80]).is_err());
    }
    #[test]
    fn incoming_messages_ignore_bytes_after_the_stated_length() {
        // A device announcement as EmberZNet 9.1.1 (EZSP 19) delivered it on an SLZB-Ultima3
        // after an Aqara sensor joined (another IEEE address): broadcast, ZDO cluster 0x0013,
        // sender 0x69a1 with an unknown EUI64, LQI 220, RSSI -45, 12 message bytes and one
        // more byte (0x02) after them.
        let mut frame = vec![4, 0, 0, 0x13, 0, 0, 0, 0, 1, 0, 0, 6, 0xa1, 0x69];
        frame.extend([0; 8]);
        frame.extend([0xff, 0xff, 0xdc, 0xd3, 0xda, 0x05, 0xa4, 0x02, 12]);
        let mut message = vec![0xd3, 0xa1, 0x69];
        message.extend(0x00124b0000000002u64.to_le_bytes());
        message.push(0x80);
        frame.extend(&message);
        frame.push(2);
        let aps = incoming(19, &frame, |_| None).unwrap().unwrap();
        assert_eq!(aps.ieee, "0x00124b0000000002");
        assert_eq!((aps.address, aps.profile, aps.cluster), (0x69a1, 0, 0x13));
        assert_eq!((aps.source, aps.destination, aps.unicast), (0, 0, false));
        assert_eq!(aps.payload, message);
        assert_eq!(aps.link.lqi, Some(220));
        assert_eq!(aps.link.rssi, Some(-45));
        // Without the extra byte, as earlier versions send it.
        let exact = &frame[..frame.len() - 1];
        assert_eq!(
            incoming(14, exact, |_| None).unwrap().unwrap().payload,
            message
        );
        // An announcement longer than its fields still names its device; zigbee-herdsman
        // also reads the fields and ignores the rest.
        let mut longer = frame[..30].to_vec();
        longer.push(13);
        longer.extend(&message);
        longer.push(0);
        let aps = incoming(19, &longer, |_| None).unwrap().unwrap();
        assert_eq!(aps.ieee, "0x00124b0000000002");
        // A message shorter than its stated length and a reserved sender stay refused.
        let short = &frame[..frame.len() - 2];
        assert!(incoming(19, short, |_| None).is_err());
        let mut reserved = frame.clone();
        reserved[12..14].copy_from_slice(&0xfffcu16.to_le_bytes());
        assert!(incoming(19, &reserved, |_| None).is_err());
        // Other frames resolve the sender through the NCP-confirmed address table.
        let mut report = frame[..30].to_vec();
        report[1..5].copy_from_slice(&[0x04, 0x01, 0x00, 0x04]);
        report[5..7].copy_from_slice(&[1, 1]);
        report.extend([3, 0x18, 1, 0x0a, 2]);
        let known = |address| (address == 0x69a1).then(|| "0x00124b0000000002".to_owned());
        let aps = incoming(19, &report, known).unwrap().unwrap();
        assert_eq!(
            (aps.cluster, aps.payload.as_slice()),
            (0x0400, &[0x18, 1, 0x0a][..])
        );
        assert!(incoming(19, &report, |_| None).unwrap().is_none());
    }
    const A: &str = "0x00124b0000000001";
    const B: &str = "0x00124b0000000002";
    /// The NCP's statement spares the lookup for one minute; a mapping the gateway only
    /// learned, a mapping a frame contradicts and a device that left are checked again.
    #[test]
    fn confirmed_mappings_skip_the_lookup_for_a_bounded_time() {
        let now = Instant::now();
        let mut table = Addresses::new(3);
        // Learned from the inventory: held, not confirmed.
        table.remember(0x1234, A);
        assert_eq!(table.destination(0x1234, A, now), Destination::Unconfirmed);
        assert_eq!(table.destination(0x1234, B, now), Destination::Other);
        assert_eq!(table.destination(0x9999, A, now), Destination::Unconfirmed);
        // A lookup answer, a trust-center report or an announcement confirms it, for a minute.
        table.confirm(0x1234, A, now);
        assert_eq!(table.destination(0x1234, A, now), Destination::Confirmed);
        let later = now + CONFIRMED_FOR - std::time::Duration::from_millis(1);
        assert_eq!(table.destination(0x1234, A, later), Destination::Confirmed);
        assert_eq!(
            table.destination(0x1234, A, now + CONFIRMED_FOR),
            Destination::Unconfirmed
        );
        // Learning the same mapping again keeps the confirmation.
        table.remember(0x1234, A);
        assert_eq!(table.destination(0x1234, A, now), Destination::Confirmed);
        // The device's own frames (EZSP 14 sender EUI64) renew it.
        table.heard(0x1234, 0x00124b0000000001, later);
        assert_eq!(
            table.destination(0x1234, A, now + CONFIRMED_FOR),
            Destination::Confirmed
        );
        // A frame from the address naming another EUI64 clears it without changing the mapping.
        table.heard(0x1234, 0x00124b0000000002, later);
        assert_eq!(
            table.destination(0x1234, A, later),
            Destination::Unconfirmed
        );
        assert_eq!(table.ieee(0x1234).as_deref(), Some(A));
        // A frame from an address the gateway does not hold adds nothing.
        table.heard(0x4321, 0x00124b0000000002, later);
        assert_eq!(table.ieee(0x4321), None);
        // Leaving clears it.
        table.confirm(0x1234, A, later);
        table.forget(A);
        assert_eq!(
            table.destination(0x1234, A, later),
            Destination::Unconfirmed
        );
    }
    /// A rejoin at another address moves the device, and another device taking its address
    /// replaces it; neither inherits a confirmation. The table stays within its bound.
    #[test]
    fn mappings_move_with_their_device_and_stay_bounded() {
        let now = Instant::now();
        let mut table = Addresses::new(2);
        table.confirm(0x1234, A, now);
        table.remember(0x5678, A);
        assert_eq!(table.ieee(0x1234), None);
        assert_eq!(table.destination(0x5678, A, now), Destination::Unconfirmed);
        table.confirm(0x5678, A, now);
        table.remember(0x5678, B);
        assert_eq!(table.destination(0x5678, A, now), Destination::Other);
        assert_eq!(table.destination(0x5678, B, now), Destination::Unconfirmed);
        table.confirm(0x1111, A, now);
        // Full: a third address is not held, but a held address can change hands.
        table.confirm(0x2222, "0x00124b0000000003", now);
        assert_eq!(table.table.len(), 2);
        assert_eq!(table.ieee(0x2222), None);
        table.confirm(0x1111, "0x00124b0000000003", now);
        assert_eq!(table.ieee(0x1111).as_deref(), Some("0x00124b0000000003"));
        assert_eq!(table.table.len(), 2);
    }
    #[test]
    fn senders_are_read_from_ezsp_14_callbacks_only() {
        let mut frame = vec![0, 0x04, 0x01, 6, 0, 1, 1, 0, 0, 0, 0, 7, 0x34, 0x12];
        frame.extend(0x00124b0000000001u64.to_le_bytes());
        frame.extend([0xff, 0xff, 200, 216, 0, 0, 0, 0, 1, 0]);
        assert_eq!(sender(19, &frame), Some((0x1234, 0x00124b0000000001)));
        assert_eq!(sender(13, &frame), None);
        let mut unknown = frame.clone();
        unknown[14..22].copy_from_slice(&[0xff; 8]);
        assert_eq!(sender(19, &unknown), None);
        assert_eq!(sender(19, &frame[..20]), None);
    }
    #[test]
    fn address_checks_read_an_unknown_address_as_no_conflict() {
        let ieee = 0x00124b0000000001u64.to_le_bytes();
        let mut known = vec![0, 0, 0, 0];
        known.extend(ieee);
        assert_eq!(eui64(19, &known).unwrap(), Some(ieee));
        let mut legacy = vec![0];
        legacy.extend(ieee);
        assert_eq!(eui64(13, &legacy).unwrap(), Some(ieee));
        // EMBER_ERR_FATAL (EZSP 13) or a failure sl_status: the tables hold no such device.
        assert_eq!(eui64(19, &[0x2b, 0, 0, 0, 0xff, 0xff]).unwrap(), None);
        assert_eq!(eui64(13, &[1]).unwrap(), None);
        assert!(eui64(19, &[0, 0, 0, 0, 1, 2]).is_err());
    }
    #[test]
    fn delivery_reports_match_their_unicast_whatever_option_bits_the_stack_adds() {
        // Profile 0x0104, cluster 0x0020, endpoints 1 and 1, options, group 0, APS sequence 42.
        let header = [0x04, 0x01, 0x20, 0x00, 1, 1, 0x40, 0x01, 0, 0, 42];
        let report = |version: u8, kind: u8, aps: [u8; 11], tag: u16, status: u32| {
            let mut p = vec![];
            if version >= 14 {
                p.extend(status.to_le_bytes());
            }
            p.push(kind);
            p.extend(0x1234u16.to_le_bytes());
            p.extend(aps);
            if version == 13 {
                p.push(tag as u8);
                p.push(status as u8);
            } else {
                p.extend(tag.to_le_bytes());
            }
            p.push(0);
            p
        };
        for version in [13, 19] {
            let sent = |data: &[u8]| sent_status(version, data, 7, 0x1234, &header).unwrap();
            assert_eq!(sent(&report(version, 0, header, 7, 0)), Some(0));
            assert_eq!(sent(&report(version, 0, header, 7, 0x66)), Some(0x66));
            // The stack added source and destination EUI64 options.
            let mut options = header;
            options[6..8].copy_from_slice(&0x1d40u16.to_le_bytes());
            assert_eq!(sent(&report(version, 0, options, 7, 0)), Some(0));
            // Another APS sequence, cluster, tag or a broadcast with the same tag is another
            // message's report.
            let mut sequence = header;
            sequence[10] = 43;
            assert_eq!(sent(&report(version, 0, sequence, 7, 0)), None);
            let mut cluster = header;
            cluster[2] = 0x06;
            assert_eq!(sent(&report(version, 0, cluster, 7, 0)), None);
            assert_eq!(sent(&report(version, 0, header, 8, 0)), None);
            assert_eq!(sent(&report(version, 6, header, 7, 0)), None);
        }
    }
    #[test]
    fn many_to_one_route_requests_are_ignored_and_unknown_types_refused() {
        let mut frame = vec![6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x34, 0x12];
        frame.extend(0x00124b0000000001u64.to_le_bytes());
        frame.extend([0xff, 0xff, 200, 216, 0, 0, 0, 0, 0]);
        assert!(incoming(19, &frame, |_| None).unwrap().is_none());
        frame[0] = 7;
        assert!(incoming(19, &frame, |_| None).is_err());
    }
    #[test]
    fn incoming_messages_carry_last_hop_lqi_and_rssi_in_both_callback_layouts() {
        // Message type, then the APS frame: profile, cluster, endpoints, options, group and
        // sequence.
        let mut legacy = vec![0, 0x04, 0x01, 6, 0, 1, 1, 0, 0, 0, 0, 7];
        let header = legacy.clone();
        legacy.extend([200, 216, 0x34, 0x12, 0xff, 0xff, 3, 1, 2, 3]);
        let link = crate::radio::Link {
            lqi: Some(200),
            rssi: Some(-40),
        };
        assert_eq!(incoming_link(13, &legacy), link);
        let mut current = header;
        current.extend([0x34, 0x12]);
        current.extend(0x00124b0000000001u64.to_le_bytes());
        current.extend([0xff, 0xff, 200, 216, 0, 0, 0, 0, 3, 1, 2, 3]);
        assert_eq!(incoming_link(14, &current), link);
        assert_eq!(
            incoming_link(14, &current[..20]),
            crate::radio::Link::default()
        );
    }
}
