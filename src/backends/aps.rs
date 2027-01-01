use super::{
    protocol::{Failure, NetworkSession, ZdoRequest, device_address},
    zcl,
};
use crate::radio::{Descriptor, Event};
use anyhow::{Context, Result, bail};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::{
    sync::broadcast,
    time::{Duration, Instant},
};
use uuid::Uuid;
pub fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}
#[derive(Clone)]
pub struct Device {
    pub ieee: String,
    pub descriptor: Option<Descriptor>,
}
pub struct Aps {
    pub ieee: String,
    pub address: u16,
    pub source: u8,
    pub destination: u8,
    pub cluster: u16,
    pub profile: u16,
    pub unicast: bool,
    pub payload: Vec<u8>,
    /// Last-hop reception where the coordinator reports it with the frame.
    pub link: crate::radio::Link,
    /// Whether the frame arrived with APS (link-key) security, where the radio reports it.
    pub secured: Option<bool>,
}
pub struct Session<L: Transport> {
    pub link: L,
    pub network: Uuid,
    pub events: crate::radio::events::Sender,
    pub devices: Mutex<BTreeMap<u16, Device>>,
    pub maximum_payload: usize,
    // Exchanges overlap across devices up to the transport's limit, one per device at a time;
    // sequence reuse is delayed across reconnects by the shared pool.
    turns: super::turns::Turns,
    pub sequences: Arc<Mutex<Sequences>>,
}
impl<L: Transport> Session<L> {
    /// Track a device at `address`. With the description the gateway already holds, the device
    /// is usable at once; without one it is tracked undescribed for the caller to interview.
    /// False when the address cannot be a device's (the coordinator's own included), when it is
    /// already tracked there and no description is given, or when the session is full.
    pub fn track(
        &self,
        address: u16,
        ieee: &str,
        descriptor: Option<Descriptor>,
        limit: usize,
    ) -> bool {
        let mut devices = self.devices.lock().unwrap();
        if !trackable(&devices, address, ieee, descriptor.is_some(), limit) {
            return false;
        }
        devices.retain(|_, d| d.ieee != ieee);
        devices.insert(
            address,
            Device {
                ieee: ieee.to_owned(),
                descriptor,
            },
        );
        true
    }
    /// Whether [`Session::track`] would place an undescribed device now.
    pub fn trackable(&self, address: u16, ieee: &str, limit: usize) -> bool {
        trackable(&self.devices.lock().unwrap(), address, ieee, false, limit)
    }
}
/// Whether [`Session::track`] would place the device: a device address, not an undescribed
/// device already tracked there, and within the bound unless it replaces an entry.
fn trackable(
    devices: &BTreeMap<u16, Device>,
    address: u16,
    ieee: &str,
    described: bool,
    limit: usize,
) -> bool {
    device_address(address)
        && (described || devices.get(&address).is_none_or(|d| d.ieee != ieee))
        && (devices.len() < limit
            || devices.contains_key(&address)
            || devices.values().any(|d| d.ieee == ieee))
}
pub struct Sequences {
    next: usize,
    reuse_after: [Instant; 256],
}
impl Default for Sequences {
    fn default() -> Self {
        Self {
            next: 0,
            reuse_after: [Instant::now(); 256],
        }
    }
}
struct Sequence {
    value: u8,
    pool: Arc<Mutex<Sequences>>,
}
impl Drop for Sequence {
    fn drop(&mut self) {
        self.pool.lock().unwrap().reuse_after[self.value as usize] =
            Instant::now() + Duration::from_secs(5);
    }
}
impl<L: Transport> Session<L> {
    pub fn new(
        link: L,
        network: Uuid,
        events: crate::radio::events::Sender,
        maximum_payload: usize,
        sequences: Arc<Mutex<Sequences>>,
    ) -> Self {
        Self {
            turns: super::turns::Turns::new(link.concurrency()),
            link,
            network,
            events,
            maximum_payload,
            sequences,
            devices: Mutex::new(BTreeMap::new()),
        }
    }
    /// Hold every exchange slot: background exchanges (interviews, reads, replies) wait, and
    /// those whose deadline passes meanwhile fail before anything is sent.
    #[cfg(any(feature = "radio-ezsp", feature = "radio-espzb", feature = "radio-zhs"))]
    pub async fn pause(
        &self,
        expires: Instant,
    ) -> Result<tokio::sync::SemaphorePermit<'_>, Failure> {
        self.turns.exclusive(expires).await
    }
    /// Broadcast one ZDO request to `address`; no correlated response is expected.
    pub async fn broadcast_zdo(
        &self,
        address: u16,
        cluster: u16,
        payload: Vec<u8>,
        expires: Instant,
    ) -> Result<(), Failure> {
        let _turn = self.turns.take(None, expires).await?;
        let seq = self
            .sequence(self.link.zdo_sequence_limit(), expires)
            .await?;
        let mut frame = vec![seq.value];
        frame.extend(payload);
        self.link.broadcast(address, cluster, frame, expires).await
    }
    /// Allocate a sequence, waiting while every identifier is still reserved by a recent
    /// exchange (back-pressure); refuse only when `expires` would pass first.
    async fn sequence(&self, limit: usize, expires: Instant) -> Result<Sequence, Failure> {
        loop {
            let wake = {
                let mut pool = self.sequences.lock().unwrap();
                let now = Instant::now();
                if let Some(id) = (0..limit)
                    .map(|i| (pool.next + i) % limit)
                    .find(|i| pool.reuse_after[*i] <= now)
                {
                    pool.next = (id + 1) % limit;
                    pool.reuse_after[id] = now + Duration::from_secs(60);
                    return Ok(Sequence {
                        value: id as u8,
                        pool: self.sequences.clone(),
                    });
                }
                // Identifiers in use for an exchange hold a far deadline until released.
                pool.reuse_after[..limit]
                    .iter()
                    .min()
                    .copied()
                    .unwrap_or(now)
                    .min(now + Duration::from_millis(50))
            };
            if wake >= expires {
                return Err(Failure::rejected(
                    "Zigbee sequence identifiers temporarily exhausted",
                ));
            }
            tokio::time::sleep_until(wake).await;
        }
    }
    async fn wait(
        &self,
        receiver: &mut broadcast::Receiver<Arc<L::Frame>>,
        expires: Instant,
        predicate: impl Fn(&Aps) -> bool,
    ) -> Result<Aps> {
        let mut health = self.link.health();
        tokio::time::timeout_at(expires,async{
            loop{if !*health.borrow(){bail!("radio link closed");}tokio::select!{
                frame=receiver.recv()=>{let frame=frame.context("radio indications unavailable")?;if let Some(aps)=self.link.incoming(&frame)?&&predicate(&aps){return Ok(aps);}},
                _=health.changed()=>{if !*health.borrow(){bail!("radio link closed");}}
            }}
        }).await.context("Zigbee response deadline elapsed")?
    }
    fn ieee(&self, address: u16) -> Result<String, Failure> {
        self.devices
            .lock()
            .unwrap()
            .get(&address)
            .map(|d| d.ieee.clone())
            .ok_or_else(|| Failure::rejected("unknown Zigbee network address"))
    }
    #[allow(clippy::too_many_arguments)]
    async fn transmit(
        &self,
        ieee: &str,
        address: u16,
        endpoint: u8,
        cluster: u16,
        profile: u16,
        payload: Vec<u8>,
        aps_security: bool,
        expires: Instant,
    ) -> Result<(), Failure> {
        if payload.len() > self.maximum_payload {
            return Err(Failure::rejected("APS payload exceeds coordinator budget"));
        }
        crate::support::global().frame(
            ieee,
            false,
            Some(profile),
            endpoint,
            cluster,
            &payload,
            crate::radio::Link::default(),
        );
        self.link
            .transmit(
                Transmission {
                    ieee: ieee.to_owned(),
                    address,
                    endpoint,
                    cluster,
                    profile,
                    payload,
                    aps_security,
                },
                expires,
            )
            .await
    }

    pub async fn resolve(&self, ieee: &str) -> Result<u16> {
        let expires = deadline();
        let _turn = self.turns.take(Some(ieee), expires).await?;
        let seq = self
            .sequence(self.link.zdo_sequence_limit(), expires)
            .await?;
        let value = u64::from_str_radix(ieee.trim_start_matches("0x"), 16)?;
        let mut payload = vec![seq.value];
        payload.extend(value.to_le_bytes());
        payload.extend([0, 0]);
        let mut receiver = self.link.subscribe();
        self.transmit(ieee, 0xfffe, 0, 0, 0, payload, false, expires)
            .await?;
        let reply = self
            .wait(&mut receiver, expires, |a| {
                a.profile == 0
                    && a.source == 0
                    && a.destination == 0
                    && a.cluster == 0x8000
                    && a.ieee == ieee
                    && a.payload.first() == Some(&seq.value)
            })
            .await?;
        if reply.payload.len() < 12
            || reply.payload[1] != 0
            || u64::from_le_bytes(reply.payload[2..10].try_into()?) != value
        {
            bail!("network address resolution failed");
        }
        let address = u16::from_le_bytes(reply.payload[10..12].try_into()?);
        if address >= 0xfff8 || address != reply.address {
            bail!("invalid resolved short address");
        }
        Ok(address)
    }
    /// Network address discovery for a radio that cannot address a device by its IEEE
    /// address alone (EmberZNet): NWK_addr_req broadcast to every device whose receiver is on.
    /// Only the device's own answer counts, so a sleeping child its parent answers for is not
    /// found this way.
    pub async fn discover(&self, ieee: &str) -> Result<u16> {
        let expires = deadline();
        let _turn = self.turns.take(Some(ieee), expires).await?;
        let seq = self
            .sequence(self.link.zdo_sequence_limit(), expires)
            .await?;
        let value = u64::from_str_radix(ieee.trim_start_matches("0x"), 16)?;
        let mut payload = vec![seq.value];
        payload.extend(value.to_le_bytes());
        payload.extend([0, 0]);
        let mut receiver = self.link.subscribe();
        self.link
            .broadcast(0xfffd, 0x0000, payload, expires)
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        let reply = self
            .wait(&mut receiver, expires, |a| {
                a.profile == 0
                    && a.cluster == 0x8000
                    && a.ieee == ieee
                    && a.payload.first() == Some(&seq.value)
            })
            .await?;
        if reply.payload.len() < 12
            || reply.payload[1] != 0
            || u64::from_le_bytes(reply.payload[2..10].try_into()?) != value
        {
            bail!("network address discovery failed");
        }
        let address = u16::from_le_bytes(reply.payload[10..12].try_into()?);
        if address >= 0xfff8 || address != reply.address {
            bail!("invalid discovered short address");
        }
        Ok(address)
    }
    pub fn indication(&self, frame: &L::Frame) -> Result<Option<super::indication::Indication>> {
        let Some(a) = self.link.incoming(frame)? else {
            return Ok(None);
        };
        crate::support::global().frame(
            &a.ieee,
            true,
            Some(a.profile),
            a.source,
            a.cluster,
            &a.payload,
            a.link,
        );
        if a.profile != 0x0104 || a.destination != 1 {
            return Ok(None);
        }
        let (local_epoch, identity) = match self.devices.lock().unwrap().get(&a.address) {
            Some(d) if d.ieee == a.ieee => (
                d.descriptor.as_ref().is_some_and(|d| {
                    crate::vendor_lumi_reports::local_epoch(&d.manufacturer, &d.model)
                }),
                d.descriptor
                    .as_ref()
                    .map(|d| (d.manufacturer.clone(), d.model.clone())),
            ),
            _ => {
                tracing::debug!(address = a.address, ieee = %a.ieee, "frame from an untracked device ignored");
                return Ok(None);
            }
        };
        let packet = zcl::parse(&a.payload)?;
        let (link, secured) = (a.link, a.secured);
        let indication = super::indication::Indication::new(
            self.network,
            a.ieee,
            a.address,
            a.source,
            a.cluster,
            packet,
            a.unicast,
        )?;
        Ok(indication.map(|indication| {
            let indication = indication
                .heard(link)
                .local_epoch(local_epoch)
                .secured(secured);
            match &identity {
                Some((manufacturer, model)) => indication.tuya_device(manufacturer, model),
                None => indication,
            }
        }))
    }
}
impl<L: Transport> super::replies::Replier for Session<L> {
    /// A reply takes its device's turn like any exchange: it waits behind the device's
    /// exchange in flight and while Touchlink holds every slot (the radio is off the network's
    /// channel). One that gets no turn before its deadline fails untransmitted.
    async fn reply(&self, r: super::indication::Response, expires: Instant) -> Result<()> {
        let _turn = self
            .turns
            .take(Some(&r.ieee), expires)
            .await
            .context("no turn for the device before the reply's deadline")?;
        self.transmit(
            &r.ieee,
            r.address,
            r.endpoint,
            r.cluster,
            0x0104,
            r.payload,
            r.aps_security,
            expires,
        )
        .await?;
        Ok(())
    }
}
impl<L: Transport> NetworkSession for Session<L> {
    async fn notify(
        &self,
        address: u16,
        endpoint: u8,
        cluster: u16,
        build: impl FnOnce(u8) -> Vec<u8> + Send,
        expires: Instant,
    ) -> Result<(), Failure> {
        let ieee = self.ieee(address)?;
        let _turn = self.turns.take(Some(&ieee), expires).await?;
        let seq = self.sequence(256, expires).await?;
        let data = build(seq.value);
        self.transmit(
            &ieee, address, endpoint, cluster, 0x0104, data, false, expires,
        )
        .await
    }
    fn interviewed(&self, address: u16, descriptor: Descriptor) -> Result<(), Failure> {
        let mut devices = self.devices.lock().unwrap();
        let device = devices
            .get_mut(&address)
            .filter(|d| d.ieee == descriptor.ieee)
            .ok_or_else(|| Failure::rejected("device address changed during interview"))?;
        device.descriptor = Some(descriptor);
        Ok(())
    }
    fn undescribed(&self, address: u16, ieee: &str, present: bool) -> Result<(), Failure> {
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
        self.link.name()
    }
    fn network_id(&self) -> Uuid {
        self.network
    }
    fn events(&self) -> &crate::radio::events::Sender {
        &self.events
    }
    fn device(&self, ieee: &str) -> Result<(u16, Descriptor), Failure> {
        self.devices
            .lock()
            .unwrap()
            .iter()
            .find_map(|(a, d)| {
                (d.ieee == ieee)
                    .then(|| d.descriptor.clone().map(|d| (*a, d)))
                    .flatten()
            })
            .ok_or_else(|| {
                Failure::rejected("device has no verified network address and descriptor yet; retry once it has been heard").with_code("device_not_ready")
            })
    }
    async fn zdo_request(&self, request: ZdoRequest, expires: Instant) -> Result<Vec<u8>, Failure> {
        let ieee = match request.ieee {
            Some(ieee) if request.cluster == 0x31 && crate::topology::ieee(&ieee) => {
                if self
                    .devices
                    .lock()
                    .unwrap()
                    .get(&request.address)
                    .is_some_and(|d| d.ieee != ieee)
                {
                    return Err(Failure::rejected(
                        "neighbor address conflicts with a known device",
                    ));
                }
                ieee
            }
            Some(_) => return Err(Failure::rejected("invalid explicit ZDO source")),
            None => self.ieee(request.address)?,
        };
        let _turn = self.turns.take(Some(&ieee), expires).await?;
        let seq = self
            .sequence(self.link.zdo_sequence_limit(), expires)
            .await?;
        let mut receiver = self.link.subscribe();
        let mut payload = vec![seq.value];
        payload.extend(request.payload);
        self.transmit(
            &ieee,
            request.address,
            0,
            request.cluster,
            0,
            payload,
            false,
            expires,
        )
        .await?;
        let aps = self
            .wait(&mut receiver, expires, |a| {
                a.ieee == ieee
                    && a.address == request.address
                    && a.source == 0
                    && a.destination == 0
                    && a.profile == 0
                    && a.cluster == request.cluster | 0x8000
                    && a.payload.first() == Some(&seq.value)
            })
            .await
            .map_err(Failure::answer)?;
        match aps.payload.get(1) {
            Some(0) => {}
            Some(status) => {
                return Err(Failure::rejected(format!(
                    "device rejected ZDO request with status 0x{status:02x}"
                ))
                .with_status(*status));
            }
            None => return Err(Failure::rejected("device rejected ZDO request")),
        }
        Ok(aps.payload[1..].to_vec())
    }
    async fn zdo_broadcast(
        &self,
        address: u16,
        cluster: u16,
        payload: Vec<u8>,
        expires: Instant,
    ) -> Result<(), Failure> {
        if address < 0xfff8 {
            return Err(Failure::rejected("broadcast address required"));
        }
        self.broadcast_zdo(address, cluster, payload, expires).await
    }
    async fn exchange(
        &self,
        address: u16,
        endpoint: u8,
        cluster: u16,
        build: impl FnOnce(u8) -> Vec<u8> + Send,
        expires: Instant,
        operation: Option<Uuid>,
    ) -> Result<zcl::Packet, Failure> {
        let ieee = self.ieee(address)?;
        let _turn = self.turns.take(Some(&ieee), expires).await?;
        let seq = self.sequence(256, expires).await?;
        let data = build(seq.value);
        let request = zcl::parse(&data).map_err(Failure::rejected)?;
        let mut receiver = self.link.subscribe();
        self.transmit(
            &ieee, address, endpoint, cluster, 0x0104, data, false, expires,
        )
        .await?;
        if let Some(id) = operation {
            self.events
                .send(Event::Transmitted {
                    id,
                    network: self.network,
                })
                .await
                .map_err(Failure::unknown)?;
        }
        let aps = self
            .wait(&mut receiver, expires, |a| {
                a.ieee == ieee
                    && a.address == address
                    && a.source == endpoint
                    && a.destination == 1
                    && a.cluster == cluster
                    && a.profile == 0x0104
                    && zcl::parse(&a.payload).is_ok_and(|p| zcl::response_matches(&request, &p))
            })
            .await
            .map_err(Failure::answer)?;
        let packet = zcl::parse(&aps.payload).map_err(Failure::unknown)?;
        if packet.frame_type == 0
            && packet.command == 0x0b
            && let Some(status) = packet.payload.get(1).filter(|s| **s != 0)
        {
            return Err(Failure::rejected("device rejected ZCL command").with_status(*status));
        }
        Ok(packet)
    }
}

pub struct Transmission {
    pub ieee: String,
    pub address: u16,
    pub endpoint: u8,
    pub cluster: u16,
    pub profile: u16,
    pub payload: Vec<u8>,
    /// APS (link-key) security in addition to NWK security.
    pub aps_security: bool,
}
pub trait Transport: Send + Sync {
    type Frame: Send + Sync;
    fn zdo_sequence_limit(&self) -> usize {
        256
    }
    /// Exchanges in flight at once across devices; one unless the firmware's limit is known.
    fn concurrency(&self) -> usize {
        1
    }
    fn name(&self) -> &'static str;
    fn subscribe(&self) -> broadcast::Receiver<Arc<Self::Frame>>;
    fn health(&self) -> tokio::sync::watch::Receiver<bool>;
    fn incoming(&self, frame: &Self::Frame) -> Result<Option<Aps>>;
    fn transmit(
        &self,
        request: Transmission,
        expires: Instant,
    ) -> impl std::future::Future<Output = Result<(), Failure>> + Send;
    /// ZDO broadcast to a broadcast address (0xFFFC routers, 0xFFFD receivers, 0xFFFF
    /// everyone); the payload starts with the ZDO sequence. Backends without a verified
    /// broadcast path refuse it.
    fn broadcast(
        &self,
        _address: u16,
        _cluster: u16,
        _payload: Vec<u8>,
        _expires: Instant,
    ) -> impl std::future::Future<Output = Result<(), Failure>> + Send {
        async {
            Err(Failure::rejected(
                "broadcast is not implemented for this backend",
            ))
        }
    }
    /// Coordinator channel and, where the firmware exposes it, NWK update ID readback.
    fn network_channel(
        &self,
        _expires: Instant,
    ) -> impl std::future::Future<Output = Result<(u8, Option<u8>), Failure>> + Send {
        async {
            Err(Failure::rejected(
                "channel readback is not implemented for this backend",
            ))
        }
    }
    /// Move the coordinator itself after the broadcasts; stacks that apply their own
    /// broadcast need nothing more.
    fn move_channel(
        &self,
        _channel: u8,
        _update_id: u8,
        _expires: Instant,
    ) -> impl std::future::Future<Output = Result<(), Failure>> + Send {
        async { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::super::replies;
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::sync::{mpsc, watch};

    const DEVICE: &str = "0x00124b0000000001";
    /// A frame the radio delivers from a device.
    struct Heard {
        cluster: u16,
        payload: Vec<u8>,
    }
    /// The radio boundary: every unicast it is handed goes to the test, with whether the
    /// device had answered the exchange in flight by then; frames come from the test.
    struct Air {
        sent: mpsc::UnboundedSender<(u16, Vec<u8>, bool)>,
        answered: AtomicBool,
        frames: broadcast::Sender<Arc<Heard>>,
        health: watch::Sender<bool>,
    }
    impl Transport for Air {
        type Frame = Heard;
        fn concurrency(&self) -> usize {
            4
        }
        fn name(&self) -> &'static str {
            "air"
        }
        fn subscribe(&self) -> broadcast::Receiver<Arc<Heard>> {
            self.frames.subscribe()
        }
        fn health(&self) -> watch::Receiver<bool> {
            self.health.subscribe()
        }
        fn incoming(&self, frame: &Heard) -> Result<Option<Aps>> {
            Ok(Some(Aps {
                ieee: DEVICE.into(),
                address: 0x1234,
                source: 1,
                destination: 1,
                cluster: frame.cluster,
                profile: 0x0104,
                unicast: true,
                payload: frame.payload.clone(),
                link: crate::radio::Link::default(),
                secured: None,
            }))
        }
        async fn transmit(&self, r: Transmission, _expires: Instant) -> Result<(), Failure> {
            let answered = self.answered.load(Ordering::Relaxed);
            self.sent.send((r.cluster, r.payload, answered)).unwrap();
            Ok(())
        }
    }
    type Sent = mpsc::UnboundedReceiver<(u16, Vec<u8>, bool)>;
    /// The session, what it transmits, and the gateway's end of its events (kept open).
    fn session() -> (
        Arc<Session<Air>>,
        Sent,
        mpsc::Receiver<crate::radio::events::Queued>,
    ) {
        let (sent, outgoing) = mpsc::unbounded_channel();
        let (hub, incoming) = crate::radio::events::channel();
        let air = Air {
            sent,
            answered: AtomicBool::new(false),
            frames: broadcast::channel(8).0,
            health: watch::channel(true).0,
        };
        let session = Session::new(air, Uuid::nil(), hub.network(), 82, Arc::default());
        (Arc::new(session), outgoing, incoming)
    }
    /// A Poll Control check-in from the device, whose Check-in Response is a reply.
    async fn check_in(
        session: &Session<Air>,
        sequence: u8,
        expires: Instant,
    ) -> super::super::indication::Outgoing {
        super::super::indication::Indication::new(
            Uuid::nil(),
            DEVICE.into(),
            0x1234,
            1,
            super::super::indication::POLL_CONTROL,
            zcl::parse(&[0x09, sequence, 0x00]).unwrap(),
            true,
        )
        .unwrap()
        .unwrap()
        .dispatch(&session.events, expires)
        .await
        .unwrap()
        .unwrap()
    }
    /// Touchlink holds every slot while the radio is off the network's channel: a queued
    /// reply is not transmitted, and once its deadline passes it fails untransmitted. After
    /// the pause, replies go out again.
    #[cfg(any(feature = "radio-ezsp", feature = "radio-espzb", feature = "radio-zhs"))]
    #[tokio::test]
    async fn a_reply_is_not_transmitted_while_touchlink_holds_every_slot() {
        let (session, mut outgoing, _hub) = session();
        let pause = session
            .pause(Instant::now() + Duration::from_secs(1))
            .await
            .unwrap();
        let (queue, receiver) = replies::queue();
        let expires = Instant::now() + Duration::from_millis(300);
        queue.offer(check_in(&session, 1, expires).await);
        drop(queue);
        replies::serve(receiver, session.as_ref(), 4).await;
        // The reply waited for its turn until its deadline, then failed.
        assert!(Instant::now() >= expires);
        assert!(
            outgoing.try_recv().is_err(),
            "a reply went out during the pause"
        );
        drop(pause);
        let (queue, receiver) = replies::queue();
        let expires = Instant::now() + Duration::from_secs(2);
        queue.offer(check_in(&session, 2, expires).await);
        drop(queue);
        replies::serve(receiver, session.as_ref(), 4).await;
        let (cluster, payload, _) = outgoing.try_recv().unwrap();
        assert_eq!(
            (cluster, payload[1]),
            (super::super::indication::POLL_CONTROL, 2)
        );
    }
    /// A reply to a device with an exchange in flight waits for that exchange to end, and
    /// both finish: the exchange gets its answer, then the reply goes out.
    #[tokio::test]
    async fn a_reply_waits_for_the_devices_exchange_in_flight_without_deadlock() {
        let (session, mut outgoing, _hub) = session();
        assert!(session.track(0x1234, DEVICE, None, 8));
        let expires = Instant::now() + Duration::from_secs(3);
        let exchange = {
            let session = session.clone();
            tokio::spawn(async move {
                session
                    .exchange(0x1234, 1, 6, |seq| vec![0x01, seq, 0x01], expires, None)
                    .await
            })
        };
        let (cluster, request, _) = tokio::time::timeout(Duration::from_secs(2), outgoing.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cluster, 6);
        let (queue, receiver) = replies::queue();
        queue.offer(check_in(&session, 9, expires).await);
        drop(queue);
        let serving = {
            let session = session.clone();
            tokio::spawn(async move { replies::serve(receiver, session.as_ref(), 4).await })
        };
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(
            outgoing.try_recv().is_err(),
            "the reply passed the device's exchange"
        );
        // The device answers the exchange with a Default Response.
        session.link.answered.store(true, Ordering::Relaxed);
        let answer = Heard {
            cluster: 6,
            payload: vec![0x18, request[1], 0x0b, 0x01, 0x00],
        };
        session.link.frames.send(Arc::new(answer)).ok().unwrap();
        let packet = exchange.await.unwrap().unwrap();
        assert_eq!(packet.command, 0x0b);
        tokio::time::timeout(Duration::from_secs(2), serving)
            .await
            .unwrap()
            .unwrap();
        let (cluster, payload, answered) = outgoing.try_recv().unwrap();
        assert_eq!(
            (cluster, payload[1]),
            (super::super::indication::POLL_CONTROL, 9)
        );
        assert!(answered, "the reply went out before the exchange ended");
    }
}
