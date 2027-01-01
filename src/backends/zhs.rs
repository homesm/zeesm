//! zhs: ZigbeeHostStack on a Spinel radio co-processor. The daemon runs the Zigbee
//! network, security and Trust Center layers; the RCP provides the radio.
use super::{
    dispatch::Flight,
    protocol::Manager,
    zhs_session::{Control, Frame, InterPanControl, Session, Zhs, ieee},
    zhs_state::Record,
};
use crate::{
    config::{HostStack, NetworkConfig},
    model::{CoordinatorCapabilities, CoordinatorDiagnostic, InstallCodes, PermitJoinScope},
    radio::{AttachWork, Descriptor, Event, queue::Busy},
};
use anyhow::{Context, Result, bail};
use std::{
    collections::{BTreeMap, VecDeque},
    ops::ControlFlow,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf},
    sync::{broadcast, mpsc, oneshot, watch},
    time::Instant,
};
use zigbee_host_stack::{Engine, Input, Limits, Output, Policy, Request, SourceMatch, rcp, spinel};

/// Largest APS payload the engine accepts: an acknowledged unicast longer than one frame is
/// fragmented.
const MAX_APS_PAYLOAD: usize = zigbee_host_stack::MAX_TRANSFER;
const TRANSMIT_QUEUE: usize = 256;
const RCP_TIMEOUT: Duration = Duration::from_secs(2);
/// Readbacks of the radio channel awaiting the radio co-processor at once.
const READBACKS: usize = 4;
/// Green Power proxy frames waiting for their delay (at most Dmax, 100 ms), and how long one
/// may wait for the radio after it.
const GREEN_POWER_FORWARDS: usize = 16;
const GREEN_POWER_FORWARD_DEADLINE: Duration = Duration::from_secs(2);
/// How long after a device joined anew its announcement still counts as that join's: the
/// window in which an announcement keeps a trust-center report's kind.
const ANEW_ANNOUNCEMENT: Duration = Duration::from_secs(30);
type Forward = super::green_power_proxy::Transmission;
/// Queue proxy frames, each due `delay` after now.
fn forward(queue: &mpsc::Sender<(Instant, Forward)>, transmissions: Vec<Forward>) {
    let now = Instant::now();
    for transmission in transmissions {
        if queue
            .try_send((now + transmission.delay, transmission))
            .is_err()
        {
            tracing::debug!("Green Power proxy queue full; frame not forwarded");
        }
    }
}

/// The engine of a running host-stack network, reachable for live snapshots and an orderly
/// close while its session lasts.
#[derive(Clone, Default)]
pub struct Slot(Arc<Mutex<Option<Lease>>>);
#[derive(Clone)]
pub struct Lease {
    control: mpsc::Sender<Control>,
    session: uuid::Uuid,
}
pub struct Owner {
    slot: Slot,
    session: uuid::Uuid,
}
impl Slot {
    fn enter(&self, control: mpsc::Sender<Control>) -> Owner {
        let session = uuid::Uuid::new_v4();
        *self.0.lock().unwrap() = Some(Lease { control, session });
        Owner {
            slot: self.clone(),
            session,
        }
    }
    /// The running session's engine, while its radio task runs.
    pub fn lease(&self) -> Option<Lease> {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .filter(|l| !l.control.is_closed())
            .cloned()
    }
    /// Whether `lease` still names the running session.
    pub fn matches(&self, lease: &Lease) -> bool {
        self.lease().is_some_and(|l| l.session == lease.session)
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        let mut value = self.slot.0.lock().unwrap();
        if value.as_ref().is_some_and(|l| l.session == self.session) {
            value.take();
        }
    }
}
impl Lease {
    /// The network's durable record as the running engine holds it now.
    pub async fn snapshot(&self, deadline: Instant) -> Result<Record> {
        let (reply, answer) = oneshot::channel();
        tokio::time::timeout_at(deadline, self.control.send(Control::Snapshot(reply)))
            .await
            .context("host stack queue stayed full")?
            .map_err(|_| anyhow::anyhow!("host stack stopped"))?;
        tokio::time::timeout_at(deadline, answer)
            .await
            .context("host stack did not answer")?
            .context("host stack stopped")
    }
    /// Write the network's state with the latest frame counters, take the radio off the air
    /// and stop: nothing transmits for this network afterwards.
    pub async fn close(&self, deadline: Instant) -> Result<()> {
        let (reply, answer) = oneshot::channel();
        tokio::time::timeout_at(deadline, self.control.send(Control::Close(reply)))
            .await
            .context("host stack queue stayed full")?
            .map_err(|_| anyhow::anyhow!("host stack stopped"))?;
        tokio::time::timeout_at(deadline, answer)
            .await
            .context("host stack did not close in time")?
            .context("host stack stopped")?
            .map_err(anyhow::Error::msg)
    }
}

struct Tasks(Vec<tokio::task::JoinHandle<()>>);
impl Drop for Tasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}
fn deadline() -> Instant {
    super::aps::deadline()
}

pub fn start(
    config: NetworkConfig,
    limit: usize,
    host: HostStack,
    known: Vec<Descriptor>,
    events: crate::radio::events::Sender,
) -> crate::radio::Worker {
    let (tx, commands) = mpsc::channel(128);
    let mut commands = crate::radio::queue::Queue::new(commands);
    let slot = Slot::default();
    let owner = slot.clone();
    let kept = Kept {
        known: Arc::new(Mutex::new(known)),
        sequences: Arc::new(Mutex::new(super::aps::Sequences::default())),
    };
    let generation = events.generation();
    let task = crate::logging::spawn(async move {
        while !commands.is_closed() {
            let _ = events
                .send(Event::AttachProgress {
                    network: config.id,
                    stage: crate::model::AttachStage::Transport,
                })
                .await;
            let mut diagnostic = CoordinatorDiagnostic::ConnectionFailed;
            match run(
                &config,
                limit,
                &host,
                &kept,
                &owner,
                &mut commands,
                &events,
                &mut diagnostic,
            )
            .await
            {
                Ok(()) => break,
                Err(error) => {
                    tracing::warn!(error=%format!("{error:#}"),network=%config.id,"host stack radio unavailable")
                }
            }
            if events
                .send(Event::Offline {
                    network: config.id,
                    diagnostic,
                })
                .await
                .is_err()
            {
                break;
            }
            // The host holds no network for it: nothing starts until the network is created
            // or restored, which needs it stopped.
            if diagnostic == CoordinatorDiagnostic::BlankRadio {
                break;
            }
            events.reconnect_pause().await;
        }
    });
    crate::radio::Worker {
        #[cfg(feature = "radio-ezsp")]
        capture: None,
        #[cfg(feature = "radio-ezsp")]
        serial: None,
        host: Some(slot),
        commands: tx,
        task,
        generation,
    }
}

type Reader = ReadHalf<crate::transport::Stream>;
type Writer = WriteHalf<crate::transport::Stream>;

/// Configuration exchanges before the engine starts: send one request, await its answer.
pub(super) struct Setup<'a> {
    pub(super) reader: &'a mut Reader,
    pub(super) writer: &'a mut Writer,
    pub(super) driver: &'a mut rcp::Driver,
    pub(super) buffer: [u8; 512],
    pub(super) events: Vec<rcp::Event>,
}
impl Setup<'_> {
    pub(super) async fn exchange(&mut self, tid: u8, bytes: Vec<u8>) -> Result<Vec<u8>> {
        self.writer.write_all(&bytes).await?;
        // One resend: a radio that has just reset can miss the first request.
        let mut resent = false;
        let mut until = Instant::now() + RCP_TIMEOUT;
        loop {
            // Answers to other requests and reset notices (a radio that was already resetting
            // reports twice) are stale and dropped; frames and unsolicited reports stay for
            // whoever reads them next.
            let mut answer = None;
            let mut kept = Vec::new();
            for event in self.events.drain(..) {
                match event {
                    rcp::Event::Property { tid: t, value, .. } if t == tid && answer.is_none() => {
                        answer = Some(Ok(value));
                    }
                    // Some firmware answers a write with LAST_STATUS instead of the value.
                    rcp::Event::Status { tid: t, status } if t == tid && answer.is_none() => {
                        answer = Some(if status == spinel::STATUS_OK {
                            Ok(vec![])
                        } else {
                            Err(anyhow::anyhow!(
                                "radio co-processor refused the request with status {status}"
                            ))
                        });
                    }
                    // Bounded like the incoming transport staging: 256 frames.
                    event @ (rcp::Event::Received { .. } | rcp::Event::Property { tid: 0, .. })
                        if kept.len() < TRANSMIT_QUEUE =>
                    {
                        kept.push(event)
                    }
                    _ => {}
                }
            }
            self.events = kept;
            if let Some(answer) = answer {
                return answer;
            }
            let read =
                match tokio::time::timeout_at(until, self.reader.read(&mut self.buffer)).await {
                    Ok(read) => read?,
                    Err(_) if !resent => {
                        resent = true;
                        until = Instant::now() + RCP_TIMEOUT;
                        self.writer.write_all(&bytes).await?;
                        continue;
                    }
                    Err(_) => bail!("radio co-processor did not answer"),
                };
            if read == 0 {
                bail!("radio co-processor closed the connection");
            }
            self.driver.receive(&self.buffer[..read], &mut self.events);
        }
    }
    pub(super) async fn get(&mut self, property: u32) -> Result<Vec<u8>> {
        let (tid, bytes) = self.driver.get(property);
        self.exchange(tid, bytes).await
    }
    pub(super) async fn set(&mut self, property: u32, value: &[u8]) -> Result<Vec<u8>> {
        let (tid, bytes) = self.driver.set(property, value);
        self.exchange(tid, bytes).await
    }
    /// Read more of the radio's frames into `events` until `until`; false when none came.
    pub(super) async fn receive_until(&mut self, until: Instant) -> Result<bool> {
        match tokio::time::timeout_at(until, self.reader.read(&mut self.buffer)).await {
            Ok(Ok(0)) => bail!("radio co-processor closed the connection"),
            Ok(Ok(read)) => {
                self.driver.receive(&self.buffer[..read], &mut self.events);
                Ok(true)
            }
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Ok(false),
        }
    }
    /// The radio's protocol, firmware and hardware address, read without changing anything.
    pub(super) async fn identify(&mut self) -> Result<Identity> {
        let protocol = self.get(spinel::PROP_PROTOCOL_VERSION).await?;
        let major = spinel::get_uint(&protocol)
            .map(|(v, _)| v)
            .context("invalid Spinel protocol version")?;
        if major != 4 {
            bail!("unsupported Spinel protocol version {major}");
        }
        let version = self.get(spinel::PROP_NCP_VERSION).await?;
        let version =
            String::from_utf8_lossy(version.split(|b| *b == 0).next().unwrap_or_default())
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect::<String>();
        let hardware = self.get(spinel::PROP_HWADDR).await?;
        let hardware = u64::from_be_bytes(
            hardware
                .get(..8)
                .context("invalid RCP hardware address")?
                .try_into()?,
        );
        anyhow::ensure!(
            ![0, u64::MAX].contains(&hardware),
            "invalid RCP hardware address"
        );
        Ok(Identity {
            major,
            firmware: firmware(&version),
            hardware,
        })
    }
    /// Reset and wait for the reset notification, which some firmware omits. The radio answers in
    /// order, so a question asked first separates the notices it had already sent, such as the
    /// one of its own start on a new connection, from the notice this reset brings. A radio that
    /// answers nothing is reset all the same.
    pub(super) async fn reset(&mut self) -> Result<()> {
        if let Err(e) = self.get(spinel::PROP_PROTOCOL_VERSION).await {
            tracing::debug!("the radio co-processor answered nothing before its reset: {e:#}");
        }
        let bytes = self.driver.reset();
        self.writer.write_all(&bytes).await?;
        let until = Instant::now() + RCP_TIMEOUT;
        loop {
            if self
                .events
                .drain(..)
                .any(|e| matches!(e, rcp::Event::Reset { .. }))
            {
                return Ok(());
            }
            match tokio::time::timeout_at(until, self.reader.read(&mut self.buffer)).await {
                Ok(Ok(0)) => bail!("radio co-processor closed the connection"),
                Ok(Ok(read)) => self.driver.receive(&self.buffer[..read], &mut self.events),
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => return Ok(()),
            }
        }
    }
}

/// What a radio co-processor reports about itself.
pub(super) struct Identity {
    pub(super) major: u32,
    /// `zhs/<firmware version>`, or `zhs/rcp` when the radio reported none.
    pub(super) firmware: String,
    pub(super) hardware: u64,
}
pub(super) fn firmware(version: &str) -> String {
    format!("zhs/{}", if version.is_empty() { "rcp" } else { version })
}
/// Open the radio co-processor's connection for a short exclusive exchange.
pub(super) async fn connect(config: &NetworkConfig) -> Result<(Reader, Writer)> {
    let stream = crate::transport::connect(config).await?;
    Ok(tokio::io::split(stream))
}

/// What a network's worker keeps across reconnects: stored device descriptions and APS sequences.
struct Kept {
    known: Arc<Mutex<Vec<Descriptor>>>,
    sequences: Arc<Mutex<super::aps::Sequences>>,
}

#[allow(clippy::too_many_arguments)]
async fn run(
    config: &NetworkConfig,
    limit: usize,
    host: &HostStack,
    kept: &Kept,
    slot: &Slot,
    commands: &mut crate::radio::queue::Queue,
    events: &crate::radio::events::Sender,
    diagnostic: &mut CoordinatorDiagnostic,
) -> Result<()> {
    let (known, sequences) = (&kept.known, kept.sequences.clone());
    let stream = crate::transport::connect(config).await?;
    *diagnostic = CoordinatorDiagnostic::CoordinatorCheckFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Coordinator,
        })
        .await?;
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut driver = rcp::Driver::default();
    driver.set_transmit(spinel::Transmit {
        csma_backoffs: host.csma_backoffs,
        frame_retries: host.frame_retries,
    });
    let mut setup = Setup {
        reader: &mut reader,
        writer: &mut writer,
        driver: &mut driver,
        buffer: [0; 512],
        events: vec![],
    };
    setup.reset().await?;
    let Identity {
        major,
        firmware,
        hardware,
    } = setup.identify().await?;

    *diagnostic = CoordinatorDiagnostic::IdentityCheckFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Identity,
        })
        .await?;
    let path = super::zhs_state::path(config.id)?;
    let read = path.clone();
    let record = tokio::task::spawn_blocking(move || {
        super::zhs_state::discard_incomplete(&read)?;
        super::zhs_state::read(&read, limit)
    })
    .await??;
    // The network lives on the host: without its record the radio co-processor serves none.
    let Some(record) = record else {
        *diagnostic = CoordinatorDiagnostic::BlankRadio;
        bail!(
            "the host stack holds no network for this radio; create the network or restore a backup"
        );
    };
    // The network keeps its coordinator address on any radio, but runs only on the radio it
    // took that address from or was explicitly moved to (the rule `radio_change` applies to
    // starts and recoveries): a network moved away returns to its own radio without a move.
    if record.radio() != hardware && record.state.network.ieee != hardware {
        *diagnostic = CoordinatorDiagnostic::IdentityMismatch;
        bail!(
            "the radio co-processor is not the one this network runs on; move the network to it explicitly"
        );
    }
    let Record { state, radio } = record;
    let (permit, gate) = oneshot::channel();
    events
        .send(Event::Identity {
            network: config.id,
            identity: crate::model::CoordinatorIdentity {
                coordinator_ieee: ieee(state.network.ieee),
                extended_pan_id: ieee(state.network.extended_pan_id),
                pan_id: state.network.pan_id,
            },
            permit,
        })
        .await?;
    gate.await?.map_err(anyhow::Error::msg)?;

    *diagnostic = CoordinatorDiagnostic::SettingsFailed;
    let n = &state.network;
    // OpenThread RCP firmware refuses address, PAN, channel and source-match writes while
    // its radio is disabled, so the radio is enabled first.
    for (property, value) in [
        (spinel::PROP_PHY_ENABLED, vec![1]),
        (spinel::PROP_MAC_15_4_LADDR, n.ieee.to_be_bytes().to_vec()),
        (spinel::PROP_MAC_15_4_SADDR, 0u16.to_le_bytes().to_vec()),
        (spinel::PROP_MAC_15_4_PANID, n.pan_id.to_le_bytes().to_vec()),
        (spinel::PROP_PHY_CHAN, vec![n.channel]),
        (spinel::PROP_MAC_SRC_MATCH_ENABLED, vec![1]),
        (spinel::PROP_MAC_SRC_MATCH_SHORT_ADDRESSES, vec![]),
        (spinel::PROP_MAC_SRC_MATCH_EXTENDED_ADDRESSES, vec![]),
        (spinel::PROP_MAC_RAW_STREAM_ENABLED, vec![1]),
    ] {
        setup.set(property, &value).await?;
    }
    // Keep the receiver on between transmissions, as a coordinator must. Firmware without
    // the property keeps it on already.
    let _ = setup.set(spinel::PROP_MAC_RX_ON_WHEN_IDLE_MODE, &[1]).await;
    if let Some(requested) = config.transmit_power_dbm {
        setup
            .set(spinel::PROP_PHY_TX_POWER, &[requested as u8])
            .await?;
    }
    let power = setup
        .get(spinel::PROP_PHY_TX_POWER)
        .await?
        .first()
        .map(|p| *p as i8);
    if let (Some(requested), Some(observed)) = (config.transmit_power_dbm, power)
        && requested != observed
    {
        bail!("transmit-power readback disagrees with the requested value");
    }
    // The busy-channel threshold, where the firmware has one: firmware without it (some TI
    // RCP builds) keeps its own, and the network starts all the same.
    if let Some(threshold) = host.cca_threshold_dbm
        && let Err(error) = setup
            .set(spinel::PROP_PHY_CCA_THRESHOLD, &[threshold as u8])
            .await
    {
        tracing::warn!(network=%config.id, error=%format!("{error:#}"), "radio firmware did not take the busy-channel threshold");
    }
    let cca = setup
        .get(spinel::PROP_PHY_CCA_THRESHOLD)
        .await
        .ok()
        .and_then(|value| value.first().map(|t| *t as i8));
    let leftover = std::mem::take(&mut setup.events);

    *diagnostic = CoordinatorDiagnostic::RecoveryFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Recovery,
        })
        .await?;
    let channel = state.network.channel;
    let coordinator_ieee = state.network.ieee;
    let devices = state.devices.clone();
    let (control, control_rx) = mpsc::channel(64);
    let (frames, _) = broadcast::channel(128);
    let (alive_tx, alive) = watch::channel(true);
    let mut tasks = Tasks(vec![]);
    let started = Instant::now();
    let mut engine = Engine::new(
        state,
        Limits {
            devices: limit,
            direct_children: limit.min(usize::from(host.max_direct_children)),
        },
        0,
        rand::random(),
    );
    engine.set_policy(Policy {
        install_codes_required: host.require_install_codes,
        unsecured_rejoins: host.allow_unsecured_rejoins,
        // Zigbee Direct Virtual Devices join under the same admission rules as other devices
        // and receive a Basic Authorization Key instead of the network key.
        virtual_devices: true,
        // The gateway's Green Power sink and proxy serve endpoint 242.
        green_power: true,
    });
    // Zigbee 4.0 key negotiation and authentication tokens: secret randomness from the
    // operating system's generator (rand's thread generator, seeded from it).
    engine.set_entropy(rand::random());
    if engine.restarted_abruptly() {
        tracing::warn!(
            network = %config.id,
            "the host-stack network stopped without writing its state last time; frames received up to a minute before then could be accepted once more"
        );
    }
    let publisher = frames.clone();
    tasks.0.push(crate::logging::spawn(async move {
        let mut radio = Radio {
            engine,
            driver,
            reader,
            writer,
            channel,
            path,
            radio,
            started,
            frames: publisher,
            queue: VecDeque::new(),
            in_flight: None,
            timeouts: 0,
            handles: BTreeMap::new(),
            next_handle: 0,
            mode: Mode::Network,
            readbacks: VecDeque::new(),
            rejoin_channel: false,
            closed: false,
            inter_pan_token: 0,
        };
        for event in leftover {
            radio.rcp_event(event);
        }
        if let Err(error) = radio.drive(control_rx).await {
            tracing::warn!(error=%format!("{error:#}"),"host stack radio task stopped");
        }
        // The link failed or the session ended without a close: keep the frame counters
        // heard since the last write, so a restart still rejects those frames.
        if !radio.closed
            && let Err(error) = radio.save().await
        {
            tracing::warn!(error=%format!("{error:#}"), "host stack state not written after the radio stopped");
        }
        let _ = alive_tx.send(false);
    }));
    let _owner = slot.enter(control.clone());

    // Green Power pairings name the network's coordinator address, which stays the same on
    // any radio the network moves to. The host cannot time a GPDF into a GPD's receive window
    // (no gpTxQueue), so the proxies that forward a GPD's frames answer it.
    let green_power =
        super::green_power::Sink::open(config.id, limit, coordinator_ieee, channel, false).await;
    let proxy = super::green_power_proxy::Proxy::open(config.id).await;
    let session = Arc::new(Session::new(
        Zhs {
            control,
            frames,
            alive,
            green_power,
            proxy,
        },
        config.id,
        events.clone(),
        MAX_APS_PAYLOAD,
        sequences,
    ));
    let commissioner = session.clone();
    let windows = commissioner.link.green_power.commissioning_frames();
    // Green Power broadcasts leave through a bounded queue, never inside the observer.
    let (green_power_broadcasts, queued) = super::green_power::queue();
    tasks.0.push(crate::logging::spawn(async move {
        super::green_power::broadcasts(&commissioner.link, windows, queued).await;
    }));
    let (jobs, pending) = mpsc::channel::<(u16, String, bool, bool)>(limit.max(1));
    // The Green Power proxy's frames wait here for their delay; a full queue drops frames,
    // which GPDs repeat and other proxies also forward.
    let (forwards, mut forwarding) = mpsc::channel::<(Instant, Forward)>(GREEN_POWER_FORWARDS);
    let forwarder = session.clone();
    tasks.0.push(crate::logging::spawn(async move {
        while let Some((at, transmission)) = forwarding.recv().await {
            tokio::time::sleep_until(at).await;
            if let Err(error) = forwarder
                .link
                .green_power_forward(transmission, at + GREEN_POWER_FORWARD_DEADLINE)
                .await
            {
                tracing::debug!(%error, "Green Power proxy frame not sent");
            }
        }
    }));
    let observer = session.clone();
    let mut incoming = session.link.frames.subscribe();
    let (replies, outgoing) = super::replies::queue();
    let replier = session.clone();
    tasks.0.push(crate::logging::spawn(async move {
        let limit = super::aps::Transport::concurrency(&replier.link);
        super::replies::serve(outgoing, replier.as_ref(), limit).await;
    }));
    let scheduler = jobs.clone();
    let remembered = known.clone();
    tasks.0.push(crate::logging::spawn(async move {
        // Devices that joined anew within the last 30 s, at most one entry per device.
        let mut anew: BTreeMap<u64, Instant> = BTreeMap::new();
        loop {
            let frame = match incoming.recv().await {
                Ok(f) => f,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    observer.events.mark_loss();
                    continue;
                }
                Err(_) => break,
            };
            if let Frame::Channel(channel) = frame.as_ref() {
                observer.link.green_power.set_channel(*channel);
                continue;
            }
            if let Frame::NetworkChanged { pan_id } = frame.as_ref() {
                if observer
                    .events
                    .send(Event::NetworkChanged {
                        network: observer.network,
                        pan_id: *pan_id,
                    })
                    .await
                    .is_err()
                {
                    observer.events.mark_loss();
                }
                continue;
            }
            // Sinks and commissioning tools address the proxy side of endpoint 242 (server to
            // client). Frames from the coordinator's own address are its own sink's.
            if let Frame::Indication(i) = frame.as_ref()
                && i.profile == crate::green_power::PROFILE
                && i.cluster == crate::green_power::CLUSTER
                && i.destination_endpoint == crate::green_power::ENDPOINT
                && i.payload.first().is_some_and(|control| control & 0x08 != 0)
            {
                if i.source != 0 {
                    let unicast = !i.broadcast && i.group.is_none();
                    match observer
                        .link
                        .proxy
                        .command_saved(&i.payload, i.source, unicast)
                        .await
                    {
                        Ok(transmissions) => forward(&forwards, transmissions),
                        Err(error) => tracing::error!(
                            error = %format!("{error:#}"),
                            sink = i.source,
                            "Green Power proxy table not written; the pairing change was not                              applied and the sink can pair again"
                        ),
                    }
                }
                continue;
            }
            // Green Power: frames the radio heard, or a proxy tunneled to endpoint 242.
            let green_power = match frame.as_ref() {
                Frame::GreenPower {
                    frame: gpdf,
                    lqi,
                    rssi,
                } => {
                    let heard = super::zhs_session::green_power_frame(gpdf, *lqi, *rssi);
                    // The proxy side forwards to the other sinks first: its delays count from
                    // the GPD's frame.
                    let forwarded = observer.link.proxy.heard(&heard, gpdf.sequence, *lqi, *rssi);
                    forward(&forwards, forwarded);
                    Some(observer.link.green_power.receive(heard).await)
                }
                Frame::Indication(i)
                    if i.profile == crate::green_power::PROFILE
                        && i.cluster == crate::green_power::CLUSTER
                        && i.destination_endpoint == crate::green_power::ENDPOINT =>
                {
                    let heard = crate::radio::Link {
                        lqi: Some(i.lqi),
                        rssi: None,
                    };
                    Some(observer.link.green_power.tunneled(&i.payload, heard).await)
                }
                _ => None,
            };
            if let Some(outcome) = green_power {
                let applied = match outcome {
                    Ok(outcome) => {
                        super::green_power::apply(
                            &green_power_broadcasts,
                            &observer.events,
                            outcome,
                        )
                        .await
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Green Power frame not handled");
                        Ok(())
                    }
                };
                if applied.is_err() {
                    observer.events.mark_loss();
                }
                continue;
            }
            // A device the network held without its address took the one it was heard from. It
            // is tracked as the devices of the network are at start-up: it keeps the
            // description the gateway holds and has its values read again, or is interviewed
            // when the gateway has none.
            if let Frame::Addressed {
                ieee: device,
                short,
            } = frame.as_ref()
            {
                let device = ieee(*device);
                let descriptor = described(&remembered, &device);
                let work = descriptor
                    .as_ref()
                    .map_or(AttachWork::Interview, |d| d.attach_work());
                if observer.track(*short, &device, descriptor, limit)
                    && work != AttachWork::Nothing
                    && scheduler
                        .try_send((*short, device, false, work == AttachWork::ReadValues))
                        .is_err()
                {
                    observer.events.mark_loss();
                }
                continue;
            }
            // A frame without an application payload, such as a router's link status, still
            // proves the device reachable.
            if let Frame::Heard { ieee: device, lqi } = frame.as_ref() {
                if observer
                    .events
                    .send(Event::Heard {
                        network: observer.network,
                        ieee: ieee(*device),
                        link: crate::radio::Link {
                            lqi: Some(*lqi),
                            rssi: None,
                        },
                    })
                    .await
                    .is_err()
                {
                    observer.events.mark_loss();
                }
                continue;
            }
            if let Frame::Rejoined {
                ieee: device,
                secured,
                anew: fresh,
            } = frame.as_ref()
            {
                // A device that joined anew lost its network state and may have lost its
                // bindings, groups, scenes and reporting with it: its announcement, at its old
                // address too, starts a join interview, which sets it up and reconciles it.
                if *fresh {
                    let now = Instant::now();
                    anew.retain(|_, at| now.duration_since(*at) < ANEW_ANNOUNCEMENT);
                    if anew.len() < limit || anew.contains_key(device) {
                        anew.insert(*device, now);
                    }
                }
                if observer
                    .events
                    .send(Event::Rejoined {
                        network: observer.network,
                        ieee: ieee(*device),
                        kind: if *secured {
                            crate::radio::Rejoin::SecuredRejoin
                        } else {
                            crate::radio::Rejoin::TrustCenterRejoin
                        },
                    })
                    .await
                    .is_err()
                {
                    observer.events.mark_loss();
                }
                continue;
            }
            if let Frame::Left { ieee: left } = frame.as_ref() {
                let text = ieee(*left);
                observer
                    .devices
                    .lock()
                    .unwrap()
                    .retain(|_, d| d.ieee != text);
                if observer
                    .events
                    .send(Event::Left {
                        network: observer.network,
                        ieee: text,
                    })
                    .await
                    .is_err()
                {
                    observer.events.mark_loss();
                }
                continue;
            }
            // A sink that moved, or a device that took an alias the proxy uses (A.3.5.2.3).
            if let Frame::Indication(i) = frame.as_ref()
                && i.profile == 0
                && i.cluster == 0x0013
                && i.payload.len() >= 12
            {
                let short = u16::from_le_bytes([i.payload[1], i.payload[2]]);
                let announced = u64::from_le_bytes(i.payload[3..11].try_into().unwrap());
                match observer.link.proxy.announced_saved(announced, short).await {
                    Ok(transmissions) => forward(&forwards, transmissions),
                    Err(error) => tracing::error!(
                        error = %format!("{error:#}"),
                        "Green Power proxy table not written; the sink's new address was not                          applied and nothing was sent"
                    ),
                }
            }
            if let Frame::Indication(i) = frame.as_ref()
                && i.profile == 0
                && i.cluster == 0x0013
                && i.payload.len() >= 12
                && let Some(source) = i.source_ieee
            {
                let address = u16::from_le_bytes([i.payload[1], i.payload[2]]);
                let announced = address == i.source
                    && u64::from_le_bytes(i.payload[3..11].try_into().unwrap()) == source;
                // The announcement of a device that joined anew belongs to that join, which was
                // reported already: it starts the join interview and is no rejoin of its own.
                let fresh = announced
                    && anew
                        .remove(&source)
                        .is_some_and(|at| at.elapsed() < ANEW_ANNOUNCEMENT);
                let rejoin = (announced && !fresh)
                    .then(|| {
                        crate::radio::rejoin_of(
                            observer.devices.lock().unwrap().iter().map(|(a, d)| (a, d.ieee.as_str())),
                            address,
                            &ieee(source),
                        )
                    })
                    .flatten();
                if let Some(kind) = rejoin
                    && observer
                        .events
                        .send(Event::Rejoined {
                            network: observer.network,
                            ieee: ieee(source),
                            kind,
                        })
                        .await
                        .is_err()
                {
                    observer.events.mark_loss();
                }
                if announced
                    && (observer.track(address, &ieee(source), None, limit) || fresh)
                    && scheduler
                        .try_send((address, ieee(source), true, false))
                        .is_err()
                {
                    observer.events.mark_loss();
                }
            }
            // A device the engine knows but the session lost (its interview after attach failed
            // while it slept) is tracked again on its first frame instead of being ignored. The
            // engine's answers to the coordinator's own requests (its neighbor table, read by
            // the network map) come from address 0 with the coordinator's IEEE address; the
            // coordinator is not a device.
            if let Frame::Indication(i) = frame.as_ref()
                && let Some(source) = i.source_ieee
                && super::protocol::device_address(i.source)
                && source != coordinator_ieee
                && observer
                    .devices
                    .lock()
                    .unwrap()
                    .get(&i.source)
                    .is_none_or(|d| d.ieee != ieee(source))
            {
                let device = ieee(source);
                let descriptor = described(&remembered, &device);
                let interview = descriptor.is_none();
                if observer.track(i.source, &device, descriptor, limit)
                    && interview
                    && scheduler
                        .try_send((i.source, device, false, false))
                        .is_err()
                {
                    observer.events.mark_loss();
                }
            }
            match observer.indication(&frame) {
                Ok(Some(indication)) => {
                    let next = super::replies::indication(
                        indication,
                        &observer.events,
                        observer.network,
                        &replies,
                    )
                    .await;
                    if matches!(next, super::replies::Next::Close) {
                        break;
                    }
                }
                Err(error) => tracing::warn!(%error, "host stack device frame rejected"),
                _ => {}
            }
        }
    }));
    let interviewer = session.clone();
    let learned = known.clone();
    tasks
        .0
        .push(crate::logging::spawn(super::interview_jobs::run(
            pending,
            super::aps::Transport::concurrency(&interviewer.link),
            |job| job.0,
            move |(address, device, joined, refresh)| {
                let (interviewer, learned) = (interviewer.clone(), learned.clone());
                async move {
                    // When the interview began: the gateway tells by it whether the device left
                    // before or after.
                    let started = chrono::Utc::now();
                    // A known device keeps its stored description; only its values are read again.
                    if refresh {
                        let known = interviewer
                            .devices
                            .lock()
                            .unwrap()
                            .get(&address)
                            .filter(|d| d.ieee == device)
                            .and_then(|d| d.descriptor.clone());
                        if let Some(descriptor) = known {
                            super::protocol::read_values(
                                interviewer.as_ref(),
                                address,
                                &descriptor,
                                deadline,
                            )
                            .await;
                        }
                        return ControlFlow::Continue(());
                    }
                    match Manager::new(interviewer.as_ref())
                        .interview(address, device.clone())
                        .await
                    {
                        Ok(descriptor) => {
                            let valid = {
                                let mut devices = interviewer.devices.lock().unwrap();
                                match devices.get_mut(&address).filter(|d| d.ieee == device) {
                                    Some(d) => {
                                        d.descriptor = Some(descriptor.clone());
                                        true
                                    }
                                    None => false,
                                }
                            };
                            if !valid {
                                return ControlFlow::Continue(());
                            }
                            {
                                let mut cache = learned.lock().unwrap();
                                if let Some(old) =
                                    cache.iter_mut().find(|d| d.ieee == descriptor.ieee)
                                {
                                    *old = descriptor.clone();
                                } else if cache.len() < limit {
                                    cache.push(descriptor.clone());
                                }
                            }
                            if interviewer
                                .events
                                .send(Event::Device {
                                    network: interviewer.network,
                                    descriptor: descriptor.clone(),
                                    reports: vec![],
                                    joined,
                                    started,
                                })
                                .await
                                .is_err()
                            {
                                return ControlFlow::Break(());
                            }
                            super::protocol::read_values(
                                interviewer.as_ref(),
                                address,
                                &descriptor,
                                deadline,
                            )
                            .await;
                        }
                        Err(error) => {
                            tracing::warn!(%error, "host stack interview failed");
                            {
                                let mut devices = interviewer.devices.lock().unwrap();
                                if devices
                                    .get(&address)
                                    .is_some_and(|d| d.ieee == device && d.descriptor.is_none())
                                {
                                    devices.remove(&address);
                                }
                            }
                            let _ = interviewer
                                .events
                                .send(Event::InterviewFailed {
                                    network: interviewer.network,
                                    ieee: device.clone(),
                                    address,
                                    joined,
                                    started,
                                })
                                .await;
                        }
                    }
                    ControlFlow::Continue(())
                }
            },
        )));
    // Devices already in the network keep the description the gateway holds, and routers have
    // their values read again; only devices without one, or without its node descriptor, are
    // interviewed again.
    for d in devices {
        let device = ieee(d.ieee);
        let descriptor = described(known, &device);
        let work = descriptor
            .as_ref()
            .map_or(AttachWork::Interview, |d| d.attach_work());
        if session.track(d.short, &device, descriptor, limit)
            && work != AttachWork::Nothing
            && jobs
                .send((d.short, device, false, work == AttachWork::ReadValues))
                .await
                .is_err()
        {
            break;
        }
    }
    let mut capabilities = CoordinatorCapabilities::attach(
        Some(major as u16),
        None,
        Some(MAX_APS_PAYLOAD as u16),
        PermitJoinScope::Network,
    );
    capabilities.network_create = true;
    capabilities.permit_join_via_router = true;
    // The host derives install-code keys of every size; printed link keys are used directly.
    capabilities.install_codes = Some(InstallCodes {
        short_codes: true,
        link_keys: true,
    });
    capabilities.transmit_power_management = power.is_some();
    capabilities.transmit_power_dbm = power;
    capabilities.cca_threshold_dbm = cca;
    capabilities.channel_management = true;
    capabilities.network_key_rotation = true;
    // The host builds Inter-PAN frames and moves the radio itself (zhs_touchlink).
    capabilities.touchlink = true;
    // The host holds the whole network state, so it captures and restores it itself.
    capabilities.security_backup = true;
    capabilities.security_restore = true;
    // The engine's Trust Center follows the gateway's host-stack settings.
    capabilities.trust_center = Some(crate::model::TrustCenterPolicy {
        install_codes_required: host.require_install_codes,
        trust_center_rejoins: if host.allow_unsecured_rejoins {
            crate::model::TrustCenterRejoins::Always
        } else {
            crate::model::TrustCenterRejoins::OwnLinkKeyOrPairingWindow
        },
    });
    events
        .send(Event::Online {
            network: config.id,
            capabilities,
            firmware,
            channel: Some(channel),
            devices: vec![],
            reports: vec![],
        })
        .await?;
    *diagnostic = CoordinatorDiagnostic::ConnectionLost;
    let described = known.lock().unwrap().clone();
    super::green_power::describe_known(&session.link.green_power, events, &described).await?;
    let mut health = session.link.alive.clone();
    let mut busy = Busy::new(super::aps::Transport::concurrency(&session.link));
    let mut flight = Flight::default();
    let result: Result<()> = async {
        loop {
            if !*health.borrow() {
                bail!("host stack radio task stopped");
            }
            tokio::select! {
                _=health.changed()=>{if !*health.borrow(){bail!("host stack radio task stopped");}},
                done=flight.finished(),if !flight.is_empty()=>busy.finish(done?),
                command=commands.next_ready(&busy),if busy.open()=>{
                    let Some(command)=command else{return Ok(());};
                    flight.start(&mut busy,&*session,config.id,events,command);
                }
            }
        }
    }
    .await;
    // Commands already running still report their outcomes; after a link failure they fail
    // fast.
    flight.drain().await;
    result
}

/// A raw transmit's Spinel status in words for the radio debug lines.
fn transmit_outcome(status: u32) -> &'static str {
    match status {
        spinel::STATUS_OK => "acknowledged",
        spinel::STATUS_NO_ACK => "no_acknowledgement",
        spinel::STATUS_CCA_FAILURE => "channel_busy",
        _ => "radio_error",
    }
}

/// The IEEE 802.15.4 MAC header of a frame (frame control, sequence number, PAN IDs and
/// addresses), at most nine bytes: radio debug lines show headers, never payload bytes.
fn mac_header(psdu: &[u8]) -> &[u8] {
    let Some(control) = psdu.get(..2).map(|b| u16::from_le_bytes([b[0], b[1]])) else {
        return &[];
    };
    let address = |mode: u16| match mode {
        2 => 2,
        3 => 8,
        _ => 0,
    };
    let (destination, source) = (address((control >> 10) & 3), address((control >> 14) & 3));
    // Frame versions 2 and later lay out their header differently; keep control and sequence.
    let length = if (control >> 12) & 3 >= 2 {
        3
    } else {
        let pan = |present: bool| if present { 2 } else { 0 };
        3 + if destination > 0 { 2 + destination } else { 0 }
            + if source > 0 {
                pan(control & 0x40 == 0) + source
            } else {
                0
            }
    };
    &psdu[..length.min(9).min(psdu.len())]
}
/// Whether a beacon's superframe specification lets devices associate now; `None` for any
/// other frame. Radio debug lines carry it so pairing traces show which networks permit
/// joining.
fn beacon_permit(psdu: &[u8]) -> Option<bool> {
    let frame = zigbee_host_stack::mac::Frame::decode(psdu)?;
    (frame.kind == zigbee_host_stack::mac::Kind::Beacon)
        .then(|| frame.payload.get(1).is_some_and(|b| b & 0x80 != 0))
}
/// The ZCL command of an application frame, read from its header, so a debug line names the
/// command without payload bytes; ZDO frames (profile 0) are named by their cluster alone.
fn zcl_command(profile: u16, payload: &[u8]) -> Option<u8> {
    if profile == 0 {
        return None;
    }
    let control = *payload.first()?;
    let manufacturer = if control & 0x04 != 0 { 2 } else { 0 };
    payload.get(2 + manufacturer).copied()
}
/// The description the gateway already holds for a device, if any.
fn described(known: &Mutex<Vec<Descriptor>>, device: &str) -> Option<Descriptor> {
    known
        .lock()
        .unwrap()
        .iter()
        .find(|d| d.ieee == device)
        .cloned()
}

/// What the radio does besides carrying the network's frames.
enum Mode {
    Network,
    /// The radio left the network's channel to measure energy; transmissions wait.
    Scan(Scan),
    /// The radio carries Touchlink's Inter-PAN frames (zhs_touchlink), on whichever channel
    /// the procedure moved it to; the network's own transmissions wait.
    InterPan(InterPan),
}
/// Touchlink's use of the radio: one channel move or one Inter-PAN transmission at a time.
struct InterPan {
    /// The channel the radio receives and transmits on now.
    tuned: u8,
    moving: Option<Move>,
    sending: Option<Sending>,
}
type Done = oneshot::Sender<Result<(), String>>;
/// A channel move: the request's transaction ID and deadline once written. `end` returns the
/// radio to the network's channel and ends Inter-PAN mode.
struct Move {
    channel: u8,
    request: Option<(u8, Instant)>,
    end: bool,
    reply: Done,
}
/// One Inter-PAN frame: its PSDU until it went to the radio, then the transmission's token.
struct Sending {
    psdu: Option<Vec<u8>>,
    token: u32,
    reply: Done,
}
/// Tokens of Inter-PAN transmissions, apart from the engine's own.
const INTER_PAN_TOKENS: u32 = 0x8000_0000;
/// An energy scan, one channel per request as OpenThread radio co-processors take it.
struct Scan {
    channels: VecDeque<u8>,
    period: u16,
    /// The channel being measured, the requests that started it and when its result is due.
    current: Option<(u8, [u8; 3], Instant)>,
    readings: Vec<(u8, i8)>,
    reply: oneshot::Sender<Result<Vec<(u8, i8)>, String>>,
}
type ChannelReply = oneshot::Sender<Result<(u8, u8), String>>;

/// The task that owns the RCP connection and the engine for one network.
struct Radio {
    engine: Engine,
    driver: rcp::Driver,
    reader: Reader,
    writer: Writer,
    channel: u8,
    path: std::path::PathBuf,
    /// The radio co-processor the network was moved to, written with every state.
    radio: Option<u64>,
    started: Instant,
    frames: broadcast::Sender<Arc<Frame>>,
    queue: VecDeque<(u32, Vec<u8>)>,
    in_flight: Option<(u32, Instant)>,
    /// Transmissions in a row the radio did not report; the link restarts at four.
    timeouts: u8,
    handles: BTreeMap<u32, oneshot::Sender<zigbee_host_stack::Outcome>>,
    next_handle: u32,
    mode: Mode,
    /// Channel readbacks awaiting the radio: request, deadline and reply.
    readbacks: VecDeque<(u8, Instant, ChannelReply)>,
    /// An energy scan ended early: the radio still has to return to the network's channel.
    rejoin_channel: bool,
    /// The state was written and the radio taken off the air for a stop.
    closed: bool,
    /// The last Inter-PAN transmission's token, counted apart from the engine's.
    inter_pan_token: u32,
}
impl Radio {
    fn now(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
    fn record(&self) -> Record {
        Record {
            state: self.engine.state().clone(),
            radio: self.radio,
        }
    }
    /// Write the record as the engine stops (the radio link ended or the network stops); the
    /// returned future holds no borrow of the radio task.
    fn save(&mut self) -> impl std::future::Future<Output = Result<()>> + Send + 'static {
        let path = self.path.clone();
        let record = Record {
            state: self.engine.stopped().clone(),
            radio: self.radio,
        };
        async move {
            tokio::task::spawn_blocking(move || super::zhs_state::write(&path, &record)).await?
        }
    }
    fn rcp_event(&mut self, event: rcp::Event) -> Option<anyhow::Error> {
        let now = self.now();
        match event {
            rcp::Event::Received { psdu, lqi, rssi } => {
                tracing::trace!(
                    bytes = psdu.len(),
                    lqi,
                    rssi,
                    header = %hex::encode(mac_header(&psdu)),
                    association_permit = beacon_permit(&psdu),
                    "radio frame received"
                );
                // While Touchlink runs, its Inter-PAN frames go to the procedure; whatever else
                // the radio hears off the network's channel belongs to other networks.
                if let Mode::InterPan(inter_pan) = &self.mode {
                    if crate::touchlink::parse_mac(&psdu).is_some() {
                        let _ = self
                            .frames
                            .send(Arc::new(Frame::InterPan { psdu, lqi, rssi }));
                        return None;
                    }
                    if inter_pan.tuned != self.channel {
                        tracing::trace!("frame heard off the network's channel ignored");
                        return None;
                    }
                }
                self.engine.handle(
                    now,
                    Input::Received {
                        psdu: &psdu,
                        lqi,
                        rssi,
                    },
                )
            }
            rcp::Event::TransmitDone {
                token,
                acknowledged,
                status,
            } => {
                // Whether an unacknowledged frame reached the air tells a receiver that does
                // not acknowledge from a busy channel.
                tracing::debug!(
                    transmission = token,
                    acknowledged,
                    outcome = transmit_outcome(status),
                    status,
                    "radio transmission reported"
                );
                if self.in_flight.is_some_and(|(t, _)| t == token) {
                    self.in_flight = None;
                    self.timeouts = 0;
                }
                if let Mode::InterPan(inter_pan) = &mut self.mode
                    && inter_pan
                        .sending
                        .as_ref()
                        .is_some_and(|s| s.token == token && s.psdu.is_none())
                {
                    if let Some(sending) = inter_pan.sending.take() {
                        let _ = sending.reply.send(if acknowledged {
                            Ok(())
                        } else {
                            Err("the Inter-PAN frame was not acknowledged".into())
                        });
                    }
                    return None;
                }
                self.engine.handle(
                    now,
                    Input::TransmitDone {
                        token,
                        acknowledged,
                    },
                );
            }
            rcp::Event::Reset { .. } => {
                return Some(anyhow::anyhow!("radio co-processor reset unexpectedly"));
            }
            rcp::Event::Property {
                tid,
                property: spinel::PROP_PHY_CHAN,
                value,
            } if self.readbacks.iter().any(|(t, ..)| *t == tid) => {
                let index = self.readbacks.iter().position(|(t, ..)| *t == tid);
                if let Some((_, _, reply)) = index.and_then(|i| self.readbacks.remove(i)) {
                    let update_id = self.engine.state().network.update_id;
                    let _ = reply.send(match value.first() {
                        Some(channel) => Ok((*channel, update_id)),
                        None => Err("the radio co-processor reported no channel".into()),
                    });
                }
            }
            rcp::Event::Property {
                tid,
                property: spinel::PROP_PHY_CHAN,
                value,
            } if self.moving(tid) => return self.moved(Ok(value)),
            rcp::Event::Property {
                tid: 0,
                property: spinel::PROP_MAC_ENERGY_SCAN_RESULT,
                value,
            } => self.scanned(&value),
            rcp::Event::Status { tid, status }
                if status != spinel::STATUS_OK && self.moving(tid) =>
            {
                return self.moved(Err(format!("refused with status {status}")));
            }
            rcp::Event::Status { tid, status } if status != spinel::STATUS_OK => {
                tracing::debug!(tid, status, "radio co-processor refused a request");
                let index = self.readbacks.iter().position(|(t, ..)| *t == tid);
                if let Some((_, _, reply)) = index.and_then(|i| self.readbacks.remove(i)) {
                    let _ = reply.send(Err(format!(
                        "the radio co-processor refused the channel readback with status {status}"
                    )));
                }
                if let Mode::Scan(scan) = &self.mode
                    && scan
                        .current
                        .is_some_and(|(_, requests, _)| requests.contains(&tid))
                {
                    self.end_scan(Err(format!(
                        "the radio co-processor refused the energy scan with status {status}"
                    )));
                }
            }
            rcp::Event::Invalid => tracing::debug!("invalid radio co-processor frame"),
            rcp::Event::Property { .. } | rcp::Event::Status { .. } => {}
        }
        None
    }
    /// An energy scan result for the channel being measured.
    fn scanned(&mut self, value: &[u8]) {
        let Mode::Scan(scan) = &mut self.mode else {
            return;
        };
        match (spinel::energy_scan_result(value), scan.current) {
            (Some((channel, rssi)), Some((current, ..))) if channel == current => {
                scan.readings.push((channel, rssi));
                scan.current = None;
            }
            _ => tracing::debug!("energy scan result for no channel being measured"),
        }
    }
    /// The scan ends; the radio returns to the network's channel next.
    fn end_scan(&mut self, result: Result<Vec<(u8, i8)>, String>) {
        if let Mode::Scan(scan) = std::mem::replace(&mut self.mode, Mode::Network) {
            self.rejoin_channel = true;
            let _ = scan.reply.send(result);
        }
    }
    /// Start measuring the next channel or finish the scan, once no transmission is out; back
    /// on the network's channel before anything is sent again.
    async fn advance_scan(&mut self) -> Result<()> {
        if std::mem::take(&mut self.rejoin_channel) {
            let (_, bytes) = self.driver.set(spinel::PROP_PHY_CHAN, &[self.channel]);
            self.writer.write_all(&bytes).await?;
        }
        let Mode::Scan(scan) = &mut self.mode else {
            return Ok(());
        };
        if scan.current.is_some() || self.in_flight.is_some() {
            return Ok(());
        }
        let Some(channel) = scan.channels.pop_front() else {
            let readings = std::mem::take(&mut scan.readings);
            self.end_scan(Ok(readings));
            self.rejoin_channel = false;
            let (_, bytes) = self.driver.set(spinel::PROP_PHY_CHAN, &[self.channel]);
            self.writer.write_all(&bytes).await?;
            return Ok(());
        };
        let period = scan.period;
        let mut requests = [0; 3];
        for (request, (property, value)) in requests.iter_mut().zip([
            (spinel::PROP_MAC_SCAN_MASK, vec![channel]),
            (spinel::PROP_MAC_SCAN_PERIOD, period.to_le_bytes().to_vec()),
            (spinel::PROP_MAC_SCAN_STATE, vec![spinel::SCAN_STATE_ENERGY]),
        ]) {
            let (tid, bytes) = self.driver.set(property, &value);
            *request = tid;
            self.writer.write_all(&bytes).await?;
        }
        if let Mode::Scan(scan) = &mut self.mode {
            scan.current = Some((
                channel,
                requests,
                Instant::now() + Duration::from_millis(u64::from(period)) + RCP_TIMEOUT,
            ));
        }
        Ok(())
    }
    /// Whether `tid` is the request of Touchlink's channel move in progress.
    fn moving(&self, tid: u8) -> bool {
        matches!(&self.mode, Mode::InterPan(InterPan { moving: Some(Move { request: Some((t, _)), .. }), .. }) if *t == tid)
    }
    /// The radio answered Touchlink's channel move with the channel it is on now, or a
    /// refusal. A radio that does not return to the network's channel ends the session: the
    /// link is set up again from the start, as after a lost connection.
    fn moved(&mut self, outcome: Result<Vec<u8>, String>) -> Option<anyhow::Error> {
        let Mode::InterPan(inter_pan) = &mut self.mode else {
            return None;
        };
        let movement = inter_pan.moving.take()?;
        let message = match outcome {
            Ok(value) if value.first() == Some(&movement.channel) => {
                inter_pan.tuned = movement.channel;
                if movement.end {
                    self.mode = Mode::Network;
                    tracing::debug!(
                        channel = movement.channel,
                        "back on the network's channel after Touchlink"
                    );
                }
                let _ = movement.reply.send(Ok(()));
                return None;
            }
            Ok(value) => format!(
                "the radio co-processor reported channel {:?} instead of {}",
                value.first(),
                movement.channel
            ),
            Err(reason) => format!(
                "the radio co-processor {reason} when moving to channel {}",
                movement.channel
            ),
        };
        let _ = movement.reply.send(Err(message.clone()));
        movement.end.then(|| anyhow::anyhow!(message))
    }
    /// Start Touchlink's next channel move or Inter-PAN transmission once no other
    /// transmission is out.
    async fn advance_inter_pan(&mut self) -> Result<()> {
        let Mode::InterPan(inter_pan) = &mut self.mode else {
            return Ok(());
        };
        if self.in_flight.is_some() {
            return Ok(());
        }
        if let Some(movement) = &mut inter_pan.moving {
            if movement.request.is_none() {
                let (tid, bytes) = self.driver.set(spinel::PROP_PHY_CHAN, &[movement.channel]);
                self.writer.write_all(&bytes).await?;
                movement.request = Some((tid, Instant::now() + RCP_TIMEOUT));
            }
            return Ok(());
        }
        if let Some(sending) = &mut inter_pan.sending
            && let Some(psdu) = sending.psdu.take()
        {
            tracing::debug!(
                channel = inter_pan.tuned,
                bytes = psdu.len(),
                header = %hex::encode(mac_header(&psdu)),
                "Inter-PAN transmission"
            );
            let bytes = self.driver.transmit(sending.token, &psdu, inter_pan.tuned);
            self.writer.write_all(&bytes).await?;
            self.in_flight = Some((sending.token, Instant::now() + RCP_TIMEOUT));
        }
        Ok(())
    }
    /// A Touchlink control: enter Inter-PAN mode, move the radio, send a frame, or return to
    /// the network's channel.
    fn inter_pan(&mut self, control: InterPanControl) {
        match control {
            InterPanControl::Begin(reply) => {
                let state = self.engine.state();
                let refused = match &self.mode {
                    Mode::Network
                        if state.channel_change.is_none() && state.pan_change.is_none() =>
                    {
                        None
                    }
                    Mode::Network => Some("a channel or PAN identifier change is in progress"),
                    Mode::Scan(_) => Some("an energy scan is running"),
                    Mode::InterPan(_) => Some("Touchlink is already running"),
                };
                if let Some(reason) = refused {
                    let _ = reply.send(Err(reason.into()));
                    return;
                }
                let identity = (state.network.pan_id, state.network.ieee);
                self.mode = Mode::InterPan(InterPan {
                    tuned: self.channel,
                    moving: None,
                    sending: None,
                });
                let _ = reply.send(Ok(identity));
            }
            InterPanControl::Tune { channel, reply } => match &mut self.mode {
                Mode::InterPan(inter_pan)
                    if inter_pan.moving.is_none() && inter_pan.sending.is_none() =>
                {
                    inter_pan.moving = Some(Move {
                        channel,
                        request: None,
                        end: false,
                        reply,
                    });
                }
                _ => {
                    let _ = reply.send(Err("Touchlink is not ready to move the radio".into()));
                }
            },
            InterPanControl::Send { psdu, reply } => match &mut self.mode {
                Mode::InterPan(inter_pan)
                    if inter_pan.moving.is_none() && inter_pan.sending.is_none() =>
                {
                    self.inter_pan_token = self.inter_pan_token.wrapping_add(1) % INTER_PAN_TOKENS;
                    inter_pan.sending = Some(Sending {
                        psdu: Some(psdu),
                        token: INTER_PAN_TOKENS | self.inter_pan_token,
                        reply,
                    });
                }
                _ => {
                    let _ = reply.send(Err("Touchlink is not ready to transmit".into()));
                }
            },
            InterPanControl::End(reply) => match &mut self.mode {
                Mode::InterPan(inter_pan) => {
                    // A frame not yet on the air is dropped; one on the air is reported first.
                    if let Some(sending) = inter_pan.sending.take_if(|s| s.psdu.is_some()) {
                        let _ = sending.reply.send(Err("Touchlink ended".into()));
                    }
                    if let Some(movement) = inter_pan.moving.take() {
                        let _ = movement.reply.send(Err("Touchlink ended".into()));
                    }
                    inter_pan.moving = Some(Move {
                        channel: self.channel,
                        request: None,
                        end: true,
                        reply,
                    });
                }
                Mode::Network => {
                    let _ = reply.send(Ok(()));
                }
                Mode::Scan(_) => {
                    let _ = reply.send(Err("an energy scan is running".into()));
                }
            },
        }
    }
    fn handle(&mut self) -> u32 {
        loop {
            self.next_handle = self.next_handle.wrapping_add(1).max(1);
            if !self.handles.contains_key(&self.next_handle) {
                return self.next_handle;
            }
        }
    }
    async fn outputs(&mut self) -> Result<()> {
        while let Some(output) = self.engine.poll() {
            match output {
                Output::Transmit { token, psdu } => {
                    if self.queue.len() >= TRANSMIT_QUEUE {
                        let now = self.now();
                        self.engine.handle(
                            now,
                            Input::TransmitDone {
                                token,
                                acknowledged: false,
                            },
                        );
                    } else if self.engine.urgent(token) {
                        // A child that polled keeps its receiver on only briefly: the answer
                        // goes before frames already waiting.
                        self.queue.push_front((token, psdu));
                    } else {
                        self.queue.push_back((token, psdu));
                    }
                }
                Output::SourceMatch(change) => {
                    let (_, bytes) = match change {
                        SourceMatch::AddShort(s) => self
                            .driver
                            .insert(spinel::PROP_MAC_SRC_MATCH_SHORT_ADDRESSES, &s.to_le_bytes()),
                        SourceMatch::RemoveShort(s) => self
                            .driver
                            .remove(spinel::PROP_MAC_SRC_MATCH_SHORT_ADDRESSES, &s.to_le_bytes()),
                        // Spinel carries EUI-64s most significant byte first, as for LADDR.
                        SourceMatch::AddExtended(e) => self.driver.insert(
                            spinel::PROP_MAC_SRC_MATCH_EXTENDED_ADDRESSES,
                            &e.to_be_bytes(),
                        ),
                        SourceMatch::RemoveExtended(e) => self.driver.remove(
                            spinel::PROP_MAC_SRC_MATCH_EXTENDED_ADDRESSES,
                            &e.to_be_bytes(),
                        ),
                    };
                    self.writer.write_all(&bytes).await?;
                }
                Output::Persist(state) => {
                    let path = self.path.clone();
                    let record = Record {
                        state: *state,
                        radio: self.radio,
                    };
                    tokio::task::spawn_blocking(move || super::zhs_state::write(&path, &record))
                        .await??;
                    let now = self.now();
                    self.engine.handle(now, Input::Persisted);
                }
                Output::Channel(channel) => {
                    // Every later frame goes out, and the radio listens, on the new channel.
                    self.channel = channel;
                    let (_, bytes) = self.driver.set(spinel::PROP_PHY_CHAN, &[channel]);
                    self.writer.write_all(&bytes).await?;
                    tracing::info!(channel, "host-stack network moved to another channel");
                    let _ = self.frames.send(Arc::new(Frame::Channel(channel)));
                }
                Output::Indication(indication) => {
                    tracing::debug!(
                        source = indication.source,
                        profile = indication.profile,
                        cluster = indication.cluster,
                        endpoint = indication.destination_endpoint,
                        secured = indication.secured,
                        bytes = indication.payload.len(),
                        command = ?zcl_command(indication.profile, &indication.payload),
                        "device frame"
                    );
                    let _ = self.frames.send(Arc::new(Frame::Indication(indication)));
                }
                Output::Joined(device) => {
                    tracing::info!(device=%ieee(device.ieee),short=device.short,"device joined the host-stack network");
                }
                Output::GreenPower { frame, lqi, rssi } => {
                    let _ = self
                        .frames
                        .send(Arc::new(Frame::GreenPower { frame, lqi, rssi }));
                }
                Output::Left { ieee: left, .. } => {
                    let _ = self.frames.send(Arc::new(Frame::Left { ieee: left }));
                }
                Output::Rejoined {
                    ieee: device,
                    short,
                    secured,
                    anew,
                } => {
                    tracing::info!(device = %ieee(device), short, secured, anew, "device rejoined the host-stack network");
                    let _ = self.frames.send(Arc::new(Frame::Rejoined {
                        ieee: device,
                        secured,
                        anew,
                    }));
                }
                Output::Addressed {
                    ieee: device,
                    short,
                } => {
                    tracing::info!(device = %ieee(device), short, "device held without its address was heard and took it");
                    let _ = self.frames.send(Arc::new(Frame::Addressed {
                        ieee: device,
                        short,
                    }));
                }
                Output::Heard { ieee: device, lqi } => {
                    tracing::trace!(device = %ieee(device), lqi, "device heard directly");
                    let _ = self
                        .frames
                        .send(Arc::new(Frame::Heard { ieee: device, lqi }));
                }
                Output::PanId(pan_id) => {
                    // Every later frame goes out, and the radio filters, with the new PAN ID.
                    let (_, bytes) = self
                        .driver
                        .set(spinel::PROP_MAC_15_4_PANID, &pan_id.to_le_bytes());
                    self.writer.write_all(&bytes).await?;
                    tracing::warn!(
                        pan_id = format!("0x{pan_id:04x}"),
                        "host-stack network moved to another PAN identifier after a conflict"
                    );
                    let _ = self.frames.send(Arc::new(Frame::NetworkChanged {
                        pan_id: Some(pan_id),
                    }));
                }
                Output::NetworkKey { sequence } => {
                    tracing::info!(
                        sequence,
                        "host-stack network switched to its new network key"
                    );
                    let _ = self
                        .frames
                        .send(Arc::new(Frame::NetworkChanged { pan_id: None }));
                }
                Output::ChildAged { ieee: aged, short } => {
                    tracing::info!(
                        device = %ieee(aged),
                        short,
                        "end device stopped polling within its timeout; it is no longer the coordinator's child"
                    );
                }
                Output::AddressConflict { short } => {
                    tracing::warn!(
                        short = format!("0x{short:04x}"),
                        "two devices used one network address; the conflict was announced"
                    );
                }
                Output::PanConflict { pan_id, changing } => {
                    tracing::warn!(
                        pan_id = format!("0x{pan_id:04x}"),
                        changing,
                        "another network uses this network's PAN identifier"
                    );
                }
                Output::Confirm { handle, outcome } => {
                    if let Some(reply) = self.handles.remove(&handle) {
                        let _ = reply.send(outcome);
                    }
                }
                Output::PermitJoin { .. } => {}
                Output::CounterExhausted => {
                    tracing::error!(
                        "the network's outgoing security frame counter is used up: no further frame can be secured, so the network has to be formed again"
                    );
                }
            }
        }
        if self.in_flight.is_none()
            && matches!(self.mode, Mode::Network)
            && let Some((token, psdu)) = self.queue.pop_front()
        {
            tracing::debug!(
                transmission = token,
                bytes = psdu.len(),
                header = %hex::encode(mac_header(&psdu)),
                association_permit = beacon_permit(&psdu),
                "radio transmission"
            );
            let bytes = self.driver.transmit(token, &psdu, self.channel);
            self.writer.write_all(&bytes).await?;
            self.in_flight = Some((token, Instant::now() + RCP_TIMEOUT));
        }
        Ok(())
    }
    async fn drive(&mut self, mut control: mpsc::Receiver<Control>) -> Result<()> {
        let mut buffer = [0u8; 1024];
        let mut events = vec![];
        loop {
            self.outputs().await?;
            self.advance_scan().await?;
            self.advance_inter_pan().await?;
            let wake = self.started + Duration::from_millis(self.engine.next_deadline());
            let wake = self.in_flight.map_or(wake, |(_, until)| wake.min(until));
            let wake = match &self.mode {
                Mode::Scan(Scan {
                    current: Some((.., until)),
                    ..
                })
                | Mode::InterPan(InterPan {
                    moving:
                        Some(Move {
                            request: Some((_, until)),
                            ..
                        }),
                    ..
                }) => wake.min(*until),
                _ => wake,
            };
            let wake = self
                .readbacks
                .iter()
                .map(|(_, until, _)| *until)
                .fold(wake, Instant::min);
            tokio::select! {
                read = self.reader.read(&mut buffer) => {
                    let read = read?;
                    if read == 0 {
                        bail!("radio co-processor closed the connection");
                    }
                    self.driver.receive(&buffer[..read], &mut events);
                    for event in std::mem::take(&mut events) {
                        if let Some(error) = self.rcp_event(event) {
                            return Err(error);
                        }
                        self.outputs().await?;
                    }
                }
                request = control.recv() => {
                    let Some(request) = request else { return Ok(()); };
                    let now = self.now();
                    match request {
                        Control::Data(mut data, reply) => {
                            data.handle = self.handle();
                            self.handles.insert(data.handle, reply);
                            self.engine.handle(now, Input::Request(Request::Data(data)));
                        }
                        Control::PermitJoin(seconds, reply) => {
                            self.engine.handle(now, Input::Request(Request::PermitJoin { seconds }));
                            let _ = reply.send(());
                        }
                        Control::Admit(seconds, reply) => {
                            self.engine.handle(now, Input::Request(Request::Admit { seconds }));
                            let _ = reply.send(());
                        }
                        Control::InstallCode { ieee, key, reply } => {
                            let _ = reply.send(self.engine.install_code(ieee, key));
                        }
                        Control::Leave { ieee, rejoin, reply } => {
                            let handle = self.handle();
                            self.handles.insert(handle, reply);
                            self.engine.handle(now, Input::Request(Request::Leave { ieee, rejoin, handle }));
                        }
                        Control::ChangeChannel { channel, started, reply } => {
                            let handle = self.handle();
                            self.handles.insert(handle, reply);
                            self.engine.handle(now, Input::Request(Request::ChangeChannel { channel, handle }));
                            // The intent is written before the first announcement leaves; from
                            // here the change completes even if this request's answer is lost.
                            self.outputs().await?;
                            if self.engine.state().channel_change.is_some_and(|c| c.channel == channel) {
                                let _ = started.send(());
                            }
                        }
                        Control::RotateKey { broadcast, started, reply } => {
                            let handle = self.handle();
                            self.handles.insert(handle, reply);
                            // A new key from the operating system's generator, never shown.
                            let key: zigbee_host_stack::security::Key = rand::random();
                            self.engine.handle(now, Input::Request(Request::RotateKey { key, broadcast, handle }));
                            // The update is written before the key leaves; from here it completes
                            // even if this request's answer is lost.
                            self.outputs().await?;
                            if let Some(update) = self.engine.state().key_update.as_ref().filter(|u| u.key == key) {
                                let _ = started.send((update.sequence, self.engine.state().devices.len()));
                            }
                        }
                        Control::ReadChannel(reply) => {
                            if self.readbacks.len() >= READBACKS {
                                let _ = reply.send(Err("too many channel readbacks".into()));
                            } else {
                                let (tid, bytes) = self.driver.get(spinel::PROP_PHY_CHAN);
                                self.writer.write_all(&bytes).await?;
                                self.readbacks.push_back((tid, Instant::now() + RCP_TIMEOUT, reply));
                            }
                        }
                        Control::EnergyScan { channels, period, reply } => {
                            match self.mode {
                                Mode::Network => {
                                    self.mode = Mode::Scan(Scan {
                                        channels: channels.into(),
                                        period,
                                        current: None,
                                        readings: vec![],
                                        reply,
                                    });
                                }
                                Mode::Scan(_) => {
                                    let _ = reply.send(Err("an energy scan is already running".into()));
                                }
                                Mode::InterPan(_) => {
                                    let _ = reply.send(Err("Touchlink is running".into()));
                                }
                            }
                        }
                        Control::InterPan(control) => self.inter_pan(control),
                        Control::Snapshot(reply) => {
                            let _ = reply.send(self.record());
                        }
                        Control::Close(reply) => {
                            self.closed = true;
                            let saved = self.save().await;
                            // A reset turns the receiver and its acknowledgements off, so
                            // devices no longer see a coordinator that answers nothing.
                            let reset = self.driver.reset();
                            if let Err(error) = self.writer.write_all(&reset).await {
                                tracing::warn!(%error, "radio co-processor not reset at stop");
                            }
                            let _ = reply.send(saved.map_err(|e| format!("{e:#}")));
                            return Ok(());
                        }
                    }
                }
                _ = tokio::time::sleep_until(wake) => {
                    let instant = Instant::now();
                    while self.readbacks.front().is_some_and(|(_, until, _)| instant >= *until) {
                        if let Some((_, _, reply)) = self.readbacks.pop_front() {
                            let _ = reply.send(Err("the radio co-processor did not report its channel".into()));
                        }
                    }
                    if let Mode::Scan(Scan { current: Some((.., until)), .. }) = &self.mode
                        && instant >= *until
                    {
                        self.end_scan(Err("the radio co-processor did not report an energy scan result".into()));
                    }
                    if let Mode::InterPan(InterPan { moving: Some(Move { request: Some((_, until)), .. }), .. }) = &self.mode
                        && instant >= *until
                        && let Some(error) = self.moved(Err("did not confirm the move".into()))
                    {
                        return Err(error);
                    }
                    if let Some((token, until)) = self.in_flight
                        && Instant::now() >= until
                    {
                        // A missing report counts as an unacknowledged transmission; only a
                        // radio that keeps missing them restarts the link.
                        self.in_flight = None;
                        self.timeouts += 1;
                        tracing::warn!(transmission = token, consecutive = self.timeouts, "radio co-processor did not report a transmission");
                        if self.timeouts >= 4 {
                            bail!("radio co-processor did not complete four transmissions in a row");
                        }
                        let inter_pan = match &mut self.mode {
                            Mode::InterPan(inter_pan) => inter_pan.sending.take_if(|s| s.token == token),
                            _ => None,
                        };
                        match inter_pan {
                            Some(sending) => {
                                let _ = sending.reply.send(Err("the radio co-processor did not report the Inter-PAN transmission".into()));
                            }
                            None => {
                                let now = self.now();
                                self.engine.handle(now, Input::TransmitDone { token, acknowledged: false });
                            }
                        }
                    }
                    let now = self.now();
                    self.engine.handle(now, Input::Tick);
                }
            }
        }
    }
}

#[cfg(test)]
mod log_field_tests {
    use super::*;
    #[test]
    fn radio_debug_fields_carry_headers_and_command_numbers_but_no_payload_bytes() {
        // Data frame inside one PAN with short addresses: nine header bytes, then payload.
        let data = [
            0x41, 0x88, 7, 0x62, 0x1a, 0, 0, 0x34, 0x12, 0xaa, 0xbb, 0xcc,
        ];
        assert_eq!(mac_header(&data), &data[..9]);
        // Beacon request: the header ends before its command byte.
        let beacon = [0x03, 0x08, 9, 0xff, 0xff, 0xff, 0xff, 0x07, 0x12, 0x34];
        assert_eq!(mac_header(&beacon), &beacon[..7]);
        // Acknowledgement: frame control and sequence only.
        let ack = [0x02, 0x00, 9, 0x12, 0x34];
        assert_eq!(mac_header(&ack), &ack[..3]);
        // A later frame version keeps control and sequence; a truncated frame shows nothing.
        let newer = [0x41, 0xa8, 7, 0x62, 0x1a, 0, 0, 0x34, 0x12, 0xaa];
        assert_eq!(mac_header(&newer), &newer[..3]);
        assert!(mac_header(&[0x41]).is_empty());
        // ZCL command numbers come from the header, with or without a manufacturer code.
        assert_eq!(
            zcl_command(0x0104, &[0x18, 0x05, 0x0a, 0x00, 0x00]),
            Some(0x0a)
        );
        assert_eq!(
            zcl_command(0x0104, &[0x1c, 0x5f, 0x11, 0x07, 0x0b, 0x01]),
            Some(0x0b)
        );
        assert_eq!(zcl_command(0x0104, &[0x18, 0x05]), None);
        assert_eq!(zcl_command(0x0000, &[0x01, 0x00, 0x00]), None);
        // Beacons name their association permit; other frames carry no such field.
        let beacon = |permit: bool| {
            zigbee_host_stack::mac::Frame {
                kind: zigbee_host_stack::mac::Kind::Beacon,
                pending: false,
                ack_request: false,
                sequence: 1,
                destination_pan: None,
                destination: zigbee_host_stack::mac::Address::None,
                source_pan: Some(0x1a62),
                source: zigbee_host_stack::mac::Address::Short(0),
                payload: zigbee_host_stack::mac::Beacon {
                    association_permit: permit,
                    extended_pan_id: 1,
                    update_id: 0,
                    router_capacity: true,
                    end_device_capacity: true,
                }
                .payload(),
            }
            .encode()
        };
        assert_eq!(beacon_permit(&beacon(true)), Some(true));
        assert_eq!(beacon_permit(&beacon(false)), Some(false));
        assert_eq!(beacon_permit(&data), None);
        assert_eq!(
            beacon_permit(&[0x03, 0x08, 9, 0xff, 0xff, 0xff, 0xff, 0x07]),
            None
        );
    }
}

#[cfg(test)]
mod reset_tests {
    use super::*;
    use tokio::io::{DuplexStream, duplex, split};
    use zigbee_host_stack::hdlc;

    /// A radio at the other end of the line. It says at once that it has started, as after its
    /// power came on, answers questions when `answers`, and takes `RESTART` for a reset.
    async fn radio(mut line: DuplexStream, answers: bool) {
        let notice = || {
            let mut status = vec![];
            spinel::put_uint(&mut status, spinel::STATUS_RESET_BEGIN);
            let property = Some(spinel::PROP_LAST_STATUS);
            hdlc::encode(&spinel::command(
                0,
                spinel::CMD_PROP_VALUE_IS,
                property,
                &status,
            ))
        };
        line.write_all(&notice()).await.unwrap();
        let mut decoder = hdlc::Decoder::default();
        while let Ok(byte) = line.read_u8().await {
            let Some(hdlc::Decoded::Frame(frame)) = decoder.push(byte) else {
                continue;
            };
            let bytes = match spinel::parse(&frame) {
                Some(asked) if answers => hdlc::encode(&spinel::command(
                    asked.tid,
                    spinel::CMD_PROP_VALUE_IS,
                    Some(asked.property),
                    &[4, 3],
                )),
                Some(_) => continue,
                // The reset, the one request that names no property.
                None => {
                    tokio::time::sleep(RESTART).await;
                    notice()
                }
            };
            line.write_all(&bytes).await.unwrap();
        }
    }
    const RESTART: Duration = Duration::from_millis(700);

    /// How long a reset takes on such a radio.
    async fn reset(answers: bool) -> Duration {
        let (host, line) = duplex(1024);
        let radio = tokio::spawn(radio(line, answers));
        let (mut reader, mut writer) = split(crate::transport::Stream::of(host));
        let mut driver = rcp::Driver::default();
        let started = Instant::now();
        Setup {
            reader: &mut reader,
            writer: &mut writer,
            driver: &mut driver,
            buffer: [0; 512],
            events: vec![],
        }
        .reset()
        .await
        .expect("the radio is reset");
        radio.abort();
        started.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn the_notice_of_the_radios_own_start_does_not_end_a_reset() {
        assert_eq!(reset(true).await, RESTART);
    }

    #[tokio::test(start_paused = true)]
    async fn a_radio_that_answers_nothing_is_reset_all_the_same() {
        // The question and its one repetition first.
        assert_eq!(reset(false).await, 2 * RCP_TIMEOUT + RESTART);
    }
}
