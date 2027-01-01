use super::{
    dispatch::Flight,
    ezsp_link::Link,
    ezsp_session::{Sequences, Session, TRUST_CENTER_CLOSED, deadline},
    interview_queue::Slot,
    protocol::Manager,
};
use crate::{
    config::NetworkConfig,
    model::{CoordinatorCapabilities, CoordinatorDiagnostic, InstallCodes, PermitJoinScope},
    radio::{AttachWork, Descriptor, Event, queue::Busy},
};
use anyhow::{Result, bail};
use std::{
    ops::ControlFlow,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;
struct Runtime {
    known: Arc<Mutex<Vec<Descriptor>>>,
    sequences: Arc<Mutex<Sequences>>,
    capture: crate::backup_snapshot::native::Slot,
    /// The ASH link's counts (nRdy, reserved control bits) across the network's links.
    serial: Arc<super::ash_link::Counters>,
}
struct Tasks(Vec<tokio::task::JoinHandle<()>>);
impl Drop for Tasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}
pub fn start(
    config: NetworkConfig,
    limit: usize,
    known: Vec<Descriptor>,
    events: crate::radio::events::Sender,
) -> crate::radio::Worker {
    let (tx, commands) = mpsc::channel(128);
    let mut commands = crate::radio::queue::Queue::new(commands);
    let runtime = Runtime {
        known: Arc::new(Mutex::new(known)),
        sequences: Arc::new(Mutex::new(Sequences::default())),
        capture: crate::backup_snapshot::native::Slot::default(),
        serial: Arc::default(),
    };
    let generation = events.generation();
    let capture = runtime.capture.clone();
    let serial = runtime.serial.clone();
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
                &runtime,
                &mut commands,
                &events,
                &mut diagnostic,
            )
            .await
            {
                Ok(()) => break,
                Err(error) => {
                    tracing::warn!(error=%format!("{error:#}"),network=%config.id,"EZSP connection unavailable")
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
            events.reconnect_pause().await;
        }
    });
    crate::radio::Worker {
        capture: Some(capture),
        serial: Some(serial),
        #[cfg(feature = "radio-zhs")]
        host: None,
        commands: tx,
        task,
        generation,
    }
}
/// EZSP TC_KEY_REQUEST_POLICY and APP_KEY_REQUEST_POLICY with the decisions
/// ALLOW_TC_KEY_REQUESTS_AND_SEND_CURRENT_KEY and DENY_APP_KEY_REQUESTS (values as
/// documented by bellows at aea9248).
const TC_KEY_REQUEST_POLICY: u8 = 0x05;
const ALLOW_TC_KEY_REQUESTS: u8 = 0x51;
const APP_KEY_REQUEST_POLICY: u8 = 0x06;
const DENY_APP_KEY_REQUESTS: u8 = 0x60;
/// setConfigurationValue identifiers and values as zigbee-herdsman's Ember adapter (4320ae9)
/// and bellows (aea9248) set them: an address table of 16 entries and a trust-center address
/// cache of 2 (bellows' defaults), 32 end-device children, a 7.68 s indirect transmission
/// timeout, 2^8 = 256 minutes before an end device that stops polling is aged out, and
/// 300 s for a joining device's transient key. The gateway addresses unicasts from its own
/// mapping, so the tables only hold what the NCP needs for its own routing and joins.
const CONFIGURATION: [(u8, u16); 6] = [
    (0x05, 16),
    (0x19, 2),
    (0x11, 32),
    (0x12, 7680),
    (0x13, 8),
    (0x36, 300),
];
async fn run(
    config: &NetworkConfig,
    limit: usize,
    runtime: &Runtime,
    commands: &mut crate::radio::queue::Queue,
    events: &crate::radio::events::Sender,
    diagnostic: &mut CoordinatorDiagnostic,
) -> Result<()> {
    let stream = crate::transport::connect(config).await?;
    *diagnostic = CoordinatorDiagnostic::CoordinatorCheckFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Coordinator,
        })
        .await?;
    let link = Link::open_counted(stream, runtime.serial.clone()).await?;
    link.successful(0xab, vec![4, 1, 0], deadline()).await?;
    link.successful(0x55, vec![4, 0x40], deadline()).await?;
    // A Zigbee 3.0 device asks the trust center for its own link key right after joining
    // and leaves when no key comes. The NCP answers only under this policy, with the key
    // derived from the hashed trust-center key; application link key requests stay
    // refused. Policies are volatile, and zigbee-herdsman's Ember adapter (4320ae9) and
    // bellows (aea9248) set the same two at every start.
    link.successful(
        0x55,
        vec![TC_KEY_REQUEST_POLICY, ALLOW_TC_KEY_REQUESTS],
        deadline(),
    )
    .await?;
    link.successful(
        0x55,
        vec![APP_KEY_REQUEST_POLICY, DENY_APP_KEY_REQUESTS],
        deadline(),
    )
    .await?;
    // Pairing stays closed until a window opens: the trust center admits only rejoins.
    link.successful(0x55, vec![0, TRUST_CENTER_CLOSED], deadline())
        .await?;
    // Zigbee PRO stack profile and standard security level are runtime configuration that
    // NCPs reset to defaults; networkInit refuses a PRO network without them.
    for body in [vec![0x0c, 2, 0], vec![0x0d, 5, 0]] {
        link.successful(0x53, body, deadline()).await?;
    }
    // Table sizes and end-device settings the NCP otherwise keeps at its build's defaults,
    // set as the reference hosts set them before endpoints and the network allocate memory.
    // A build that cannot take a value keeps its own, which is logged rather than stopping
    // attach. Many-to-one routing (setConcentrator) stays off: zigpy (fb63170) leaves source
    // routing off by default, and whether a larger mesh needs it is an open measurement.
    for (id, value) in CONFIGURATION {
        let mut body = vec![id];
        body.extend(value.to_le_bytes());
        if let Err(error) = link.successful(0x53, body, deadline()).await {
            tracing::warn!(error=%format!("{error:#}"),configuration=id,value,"EZSP kept its own setting");
        }
    }
    // Endpoint registration is volatile and must precede network initialization.
    link.successful(2, super::ezsp_session::HOST_ENDPOINT.to_vec(), deadline())
        .await?;
    // Proxies tunnel Green Power frames to endpoint 242. Firmware that keeps the endpoint
    // for itself refuses it; frames the NCP hears itself still arrive in its GP callback.
    if let Err(error) = link
        .successful(
            2,
            super::ezsp_session::GREEN_POWER_ENDPOINT.to_vec(),
            deadline(),
        )
        .await
    {
        tracing::warn!(%error, network=%config.id, "EZSP Green Power endpoint not registered");
    }
    // Callbacks are broadcast only to existing receivers. Subscribe before networkInit so a
    // device announcement sent while attachment continues (identity check, settings,
    // recovery) is delivered once the observer starts instead of being dropped.
    let mut frames = link.subscribe();
    link.successful(0x17, vec![0, 0], deadline()).await?;
    // The stack has 5 seconds from its first state answer to report the network up; an
    // answer delayed behind callbacks does not use them up.
    let mut ready_by = None;
    loop {
        if link.request(0x18, vec![], deadline()).await? == [2] {
            break;
        }
        if tokio::time::Instant::now() >= *ready_by.get_or_insert_with(super::aps::deadline) {
            bail!("EZSP retained network did not become ready");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let parameters = link.successful(0x28, vec![], deadline()).await?;
    if parameters.len() != 21
        || parameters[0] != 1
        || link.request(0x27, vec![], deadline()).await? != [0, 0]
    {
        bail!("attach requires a restored EZSP coordinator network");
    }
    let extended = u64::from_le_bytes(parameters[1..9].try_into().unwrap());
    let pan = u16::from_le_bytes(parameters[9..11].try_into().unwrap());
    let channel = parameters[12];
    let identity = link.request(0x26, vec![], deadline()).await?;
    let ieee = u64::from_le_bytes(
        identity
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid EZSP coordinator identity"))?,
    );
    if [0, u64::MAX].contains(&ieee)
        || [0, u64::MAX].contains(&extended)
        || pan == u16::MAX
        || !(11..=26).contains(&channel)
    {
        bail!("invalid EZSP network identity");
    }
    let maximum = link.request(0x33, vec![], deadline()).await?;
    if maximum.len() != 1 || !(32..=127).contains(&maximum[0]) {
        bail!("invalid EZSP maximum APS payload");
    }
    let maximum = maximum[0] as usize;
    let firmware = format!("EZSP/{}/{:04x}", link.version, link.stack_version);
    let mut capabilities = CoordinatorCapabilities::attach(
        Some(link.version.into()),
        None,
        Some(maximum as u16),
        PermitJoinScope::Network,
    );
    capabilities.permit_join_via_router = true;
    // The NCP hashes install codes of every size; printed link keys import directly.
    capabilities.install_codes = Some(InstallCodes {
        short_codes: true,
        link_keys: true,
    });
    capabilities.security_backup = true;
    capabilities.network_create = true;
    // Raw Inter-PAN frames through sendRawMessage on every supported EZSP version.
    capabilities.touchlink = true;
    // Attach set the trust-center policy: new devices only while a window is open, and the
    // network key sent again to any known device that rejoins without it (ALLOW_UNSECURED_REJOINS
    // in both TRUST_CENTER_CLOSED and TRUST_CENTER_OPEN).
    capabilities.trust_center = Some(crate::model::TrustCenterPolicy {
        install_codes_required: false,
        trust_center_rejoins: crate::model::TrustCenterRejoins::Always,
    });
    *diagnostic = CoordinatorDiagnostic::IdentityCheckFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Identity,
        })
        .await?;
    let (permit, gate) = tokio::sync::oneshot::channel();
    events
        .send(Event::Identity {
            network: config.id,
            identity: crate::model::CoordinatorIdentity {
                coordinator_ieee: format!("0x{ieee:016x}"),
                extended_pan_id: format!("0x{extended:016x}"),
                pan_id: pan,
            },
            permit,
        })
        .await?;
    gate.await?.map_err(anyhow::Error::msg)?;
    *diagnostic = CoordinatorDiagnostic::SettingsFailed;
    let mut observed = parameters[11] as i8;
    if let Some(requested) = config.transmit_power_dbm
        && requested != observed
    {
        if !link
            .successful(0x99, vec![requested as u8], deadline())
            .await?
            .is_empty()
        {
            bail!("invalid EZSP transmit-power result");
        }
        let applied = link.successful(0x28, vec![], deadline()).await?;
        if applied.len() != parameters.len()
            || applied[..11] != parameters[..11]
            || applied[12..] != parameters[12..]
        {
            bail!("EZSP network changed during transmit-power readback");
        }
        observed = applied[11] as i8;
    }
    capabilities.transmit_power_management = true;
    capabilities.channel_management = true;
    capabilities.transmit_power_dbm = Some(observed);
    *diagnostic = CoordinatorDiagnostic::RecoveryFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Recovery,
        })
        .await?;

    let green_power = super::green_power::Sink::open(config.id, limit, ieee, channel, true).await;
    let session = Arc::new(Session::new(
        super::ezsp_session::Ezsp::new(link, limit, green_power),
        config.id,
        events.clone(),
        maximum,
        runtime.sequences.clone(),
    ));
    let mut tasks = Tasks(vec![]);
    let commissioner = session.clone();
    let windows = commissioner.link.green_power.commissioning_frames();
    // Green Power broadcasts leave through a bounded queue, never inside the observer.
    let (green_power_broadcasts, queued) = super::green_power::queue();
    tasks.0.push(crate::logging::spawn(async move {
        super::green_power::broadcasts(&commissioner.link, windows, queued).await;
    }));
    let (interviews, pending) = super::interview_queue::Queue::new(limit);
    let recovery_jobs = interviews.sender();
    let observer = session.clone();
    let remembered = runtime.known.clone();
    let (replies, outgoing) = super::replies::queue();
    let replier = session.clone();
    tasks.0.push(crate::logging::spawn(async move {
        let limit = super::aps::Transport::concurrency(&replier.link);
        super::replies::serve(outgoing, replier.as_ref(), limit).await;
    }));
    let mut overflows = session.link.overflows();
    tasks.0.push(crate::logging::spawn(async move {
        // Callbacks queued during attachment can exceed the bounded receiver. Dropping the
        // oldest of them is reported as input loss without reconnecting; in steady state a
        // lagging observer closes the link as before.
        let mut attached = false;
        loop {
            let received = tokio::select! {
                changed = overflows.changed() => {
                    if changed.is_err() {
                        // The link's owner ended.
                        break;
                    }
                    // The NCP dropped input for lack of buffers; the link stays up and the
                    // gap is reported.
                    observer.events.mark_loss();
                    observer.events.report_loss(observer.network);
                    continue;
                }
                frame = frames.recv() => frame,
            };
            let frame = match received {
                Ok(f) => f,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) if !attached => {
                    tracing::warn!(
                        skipped,
                        "EZSP callbacks queued during attachment were dropped"
                    );
                    observer.events.mark_loss();
                    attached = true;
                    continue;
                }
                Err(error) => {
                    if matches!(error, tokio::sync::broadcast::error::RecvError::Lagged(_)) {
                        observer.events.mark_loss();
                    }
                    observer.link.close();
                    break;
                }
            };
            attached = true;
            // The sender EUI64 the NCP reports (EZSP 14 and later) confirms the address
            // mapping the gateway holds, or clears a confirmation it contradicts.
            observer.link.heard(&frame);
            // Green Power frames: heard by the NCP itself, or tunneled by a proxy.
            let green_power = if frame.id == super::ezsp_session::GPEP_INCOMING {
                match super::ezsp_session::green_power_frame(&frame.data) {
                    Some(gpdf) => Some(observer.link.green_power.receive(gpdf).await),
                    None => continue,
                }
            } else if frame.id == 0x45
                && let Some((zcl, heard)) =
                    super::ezsp_session::green_power_tunneled(observer.link.version, &frame.data)
            {
                Some(observer.link.green_power.tunneled(&zcl, heard).await)
            } else {
                None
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
                    observer.link.close();
                    break;
                }
                continue;
            }
            // trustCenterJoinHandler: node ID, EUI64, status (2 = device left), decision, parent.
            if frame.id == 0x24 && frame.data.len() >= 11 && frame.data[10] == 2 {
                let ieee = format!(
                    "0x{:016x}",
                    u64::from_le_bytes(frame.data[2..10].try_into().unwrap())
                );
                observer.link.forget(&ieee);
                observer
                    .devices
                    .lock()
                    .unwrap()
                    .retain(|_, d| d.ieee != ieee);
                if observer
                    .events
                    .send(Event::Left {
                        network: observer.network,
                        ieee,
                    })
                    .await
                    .is_err()
                {
                    observer.link.close();
                    break;
                }
                continue;
            }
            // The other updates of a device the session tracks, unless the trust center denied
            // it (decision 2): a secured rejoin (status 0), or an unsecured join (1) or rejoin
            // (3) that received the network key again. A device it does not track is a join,
            // interviewed after its announcement.
            if frame.id == 0x24
                && frame.data.len() >= 14
                && matches!(frame.data[10], 0 | 1 | 3)
                && frame.data[11] != 2
            {
                let node = u16::from_le_bytes([frame.data[0], frame.data[1]]);
                let ieee = format!(
                    "0x{:016x}",
                    u64::from_le_bytes(frame.data[2..10].try_into().unwrap())
                );
                // The trust center admitted the device at this address: the gateway's address
                // mapping takes it, confirmed by the NCP, also for a rejoin that is never
                // announced.
                if super::protocol::device_address(node) {
                    observer.link.confirm(node, &ieee);
                }
                let known = observer
                    .devices
                    .lock()
                    .unwrap()
                    .values()
                    .any(|d| d.ieee == ieee);
                let kind = if frame.data[10] == 0 {
                    crate::radio::Rejoin::SecuredRejoin
                } else {
                    crate::radio::Rejoin::TrustCenterRejoin
                };
                if known
                    && observer
                        .events
                        .send(Event::Rejoined {
                            network: observer.network,
                            ieee,
                            kind,
                        })
                        .await
                        .is_err()
                {
                    observer.link.close();
                    break;
                }
                continue;
            }
            if frame.id == 0x19 {
                let mut status = frame.data.as_slice();
                if observer.link.status(&mut status).is_ok_and(|s| {
                    if observer.link.version == 13 {
                        s == 0x91
                    } else {
                        s == 0x16
                    }
                }) {
                    observer.link.close();
                    break;
                }
            }
            if let Ok(Some(a)) = observer.link.decode(&frame)
                && a.profile == 0
                && a.source == 0
                && a.destination == 0
                && a.cluster == 0x13
                && a.payload.len() >= 12
            {
                let address = u16::from_le_bytes([a.payload[1], a.payload[2]]);
                let ieee = format!(
                    "0x{:016x}",
                    u64::from_le_bytes(a.payload[3..11].try_into().unwrap())
                );
                let announced = address < 0xfff8 && address == a.address && ieee == a.ieee;
                // An announcement replaces whatever the gateway confirmed for the device and
                // for its address with the announced mapping.
                if announced && super::protocol::device_address(address) {
                    observer.link.confirm(address, &ieee);
                }
                let rejoin = announced
                    .then(|| {
                        crate::radio::rejoin_of(
                            observer
                                .devices
                                .lock()
                                .unwrap()
                                .iter()
                                .map(|(a, d)| (a, d.ieee.as_str())),
                            address,
                            &ieee,
                        )
                    })
                    .flatten();
                if let Some(kind) = rejoin
                    && observer
                        .events
                        .send(Event::Rejoined {
                            network: observer.network,
                            ieee: ieee.clone(),
                            kind,
                        })
                        .await
                        .is_err()
                {
                    observer.link.close();
                    break;
                }
                if announced {
                    // The device is tracked only with a queue slot for its interview; when the
                    // queue is full it is taken up again when heard.
                    match interviews.slot() {
                        Slot::Free(permit) => {
                            if track(&observer, address, &ieee, None, limit) {
                                permit.send((address, ieee, true, false));
                            }
                        }
                        Slot::Full => {
                            if observer.trackable(address, &ieee, limit) {
                                interviews.defer(&ieee);
                            }
                        }
                        Slot::Closed => {
                            observer.link.close();
                            break;
                        }
                    }
                }
            }
            // A known device whose address was not recovered (a sleeping end device misses
            // the lookup) is admitted from the sender identity of its first frame instead of
            // being ignored until it announces again.
            if let Ok(Some(a)) = observer.link.decode(&frame)
                && a.profile == 0x0104
                && !observer.devices.lock().unwrap().contains_key(&a.address)
                && remembered.lock().unwrap().iter().any(|d| d.ieee == a.ieee)
            {
                match interviews.slot() {
                    Slot::Free(permit) => {
                        if track(&observer, a.address, &a.ieee, None, limit) {
                            permit.send((a.address, a.ieee, false, false));
                        }
                    }
                    Slot::Full => {
                        if observer.trackable(a.address, &a.ieee, limit) {
                            interviews.defer(&a.ieee);
                        }
                    }
                    Slot::Closed => {
                        observer.link.close();
                        break;
                    }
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
                        observer.link.close();
                        break;
                    }
                }
                Err(error) => tracing::warn!(%error,"EZSP device frame rejected"),
                _ => {}
            }
        }
    }));
    let interviewer = session.clone();
    let learned = runtime.known.clone();
    tasks
        .0
        .push(crate::logging::spawn(super::interview_jobs::run(
            pending,
            super::aps::Transport::concurrency(&interviewer.link),
            |job| job.0,
            move |(address, ieee, joined, refresh)| {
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
                            .filter(|d| d.ieee == ieee)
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
                        .interview(address, ieee.clone())
                        .await
                    {
                        Ok(descriptor) => {
                            let valid = {
                                let mut devices = interviewer.devices.lock().unwrap();
                                if let Some(d) =
                                    devices.get_mut(&address).filter(|d| d.ieee == ieee)
                                {
                                    d.descriptor = Some(descriptor.clone());
                                    true
                                } else {
                                    false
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
                                interviewer.link.close();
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
                            tracing::warn!(%error,"EZSP interview failed");
                            {
                                let mut devices = interviewer.devices.lock().unwrap();
                                if devices
                                    .get(&address)
                                    .is_some_and(|d| d.ieee == ieee && d.descriptor.is_none())
                                {
                                    devices.remove(&address);
                                }
                            }
                            let _ = interviewer
                                .events
                                .send(Event::InterviewFailed {
                                    network: interviewer.network,
                                    ieee: ieee.clone(),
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
    let _capture_owner = runtime.capture.enter(session.link.link.clone());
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
    let recover = session.clone();
    let known = runtime.known.lock().unwrap().clone();
    tasks.0.push(crate::logging::spawn(async move {
        if let Err(error) =
            super::green_power::describe_known(&recover.link.green_power, &recover.events, &known)
                .await
        {
            tracing::warn!(%error, "Green Power devices not described");
        }
        for d in known {
            // A Green Power device has no network address to look up.
            if crate::green_power::is_descriptor(&d)
                || recover
                    .devices
                    .lock()
                    .unwrap()
                    .values()
                    .any(|v| v.ieee == d.ieee)
            {
                continue;
            }
            // The stored description makes the device usable at once; a router's values are
            // read again, and only a description without a node descriptor is completed by
            // an interview. A router the NCP's tables do not hold (several hops away, or
            // after a move to this radio) answers a broadcast address request.
            let work = d.attach_work();
            let address = match recover.link.resolve(&d.ieee).await {
                Ok(address) => Some(address),
                Err(_) if work == AttachWork::ReadValues => recover.discover(&d.ieee).await.ok(),
                Err(_) => None,
            };
            if let Some(address) = address {
                let ieee = d.ieee.clone();
                if track(&recover, address, &ieee, Some(d), limit)
                    && work != AttachWork::Nothing
                    && recovery_jobs
                        .send((address, ieee, false, work == AttachWork::ReadValues))
                        .await
                        .is_err()
                {
                    break;
                }
            }
        }
    }));
    let mut health = session.link.health();

    let mut heartbeat = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(30),
        Duration::from_secs(30),
    );
    let mut busy = Busy::new(super::aps::Transport::concurrency(&session.link));
    let mut flight = Flight::default();
    let result: Result<()> = async {
        loop {
            if !*health.borrow() {
                bail!("EZSP link closed");
            }
            tokio::select! {
                _=health.changed()=>{if !*health.borrow(){bail!("EZSP link closed");}},
                _=heartbeat.tick()=>{if session.link.request(0x18,vec![],deadline()).await?!=[2]{bail!("EZSP left its network");}},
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
fn track(
    session: &Session,
    address: u16,
    ieee: &str,
    descriptor: Option<Descriptor>,
    limit: usize,
) -> bool {
    let tracked = session.track(address, ieee, descriptor, limit);
    if tracked {
        session.link.remember(address, ieee);
    }
    tracked
}
