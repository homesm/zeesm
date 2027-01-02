use super::{
    dispatch::Flight,
    interview_queue::{Queue as Interviews, Slot},
    znp_link::Link,
    znp_session::{Device, Session, deadline},
    znp_wire::{self as wire, AF, AREQ, SYS, ZDO},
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
    device_limit: usize,
    known: Vec<Descriptor>,
    events: crate::radio::events::Sender,
) -> crate::radio::Worker {
    let (tx, commands) = mpsc::channel(128);
    let mut commands = crate::radio::queue::Queue::new(commands);
    let known = Arc::new(Mutex::new(known));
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
                device_limit,
                &known,
                &mut commands,
                &events,
                &mut diagnostic,
            )
            .await
            {
                Ok(()) => break,
                Err(error) => {
                    tracing::warn!(error=%format!("{error:#}"),network=%config.id,"ZNP connection unavailable")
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
        #[cfg(feature = "radio-ezsp")]
        capture: None,
        #[cfg(feature = "radio-ezsp")]
        serial: None,
        #[cfg(feature = "radio-zhs")]
        host: None,
        commands: tx,
        task,
        generation,
    }
}
/// Whether Z-Stack's NV holds a formed network: the Z-Stack 3 configured marker and the BDB
/// on-network flag (NV items 0x0060 and 0x0055, as documented by zigpy-znp at 34098a5).
async fn saved_network(link: &Link) -> Result<bool> {
    async fn byte(link: &Link, id: u16) -> Result<Option<u8>> {
        let length = link
            .request(SYS, 0x13, id.to_le_bytes().to_vec(), deadline())
            .await?;
        if wire::u16_at(&length.payload, 0)? == 0 {
            return Ok(None);
        }
        let mut body = id.to_le_bytes().to_vec();
        body.push(0);
        let r = link.request(SYS, 0x08, body, deadline()).await?.payload;
        Ok((r.len() >= 3 && r[0] == 0).then(|| r[2]))
    }
    Ok(
        byte(link, 0x0060).await? == Some(0x55)
            && byte(link, 0x0055).await?.is_some_and(|v| v != 0),
    )
}
async fn run(
    config: &NetworkConfig,
    limit: usize,
    known: &Arc<Mutex<Vec<Descriptor>>>,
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
    let link = Link::open(stream);
    let ping = link.request(SYS, 1, vec![], deadline()).await?;
    if ping.payload.len() != 2 || wire::u16_at(&ping.payload, 0)? & 0x18 != 0x18 {
        bail!("coordinator lacks AF/ZDO capabilities");
    }
    let version = link.request(SYS, 2, vec![], deadline()).await?;
    if version.payload.len() < 5 {
        bail!("invalid coordinator firmware response");
    }
    let mut info = link.request(ZDO, 0x50, vec![], deadline()).await?;
    // After a power cycle Z-Stack keeps its network in NV but waits in the hold state until
    // the host starts it. Resume only a network Z-Stack marks as configured and joined, so
    // StartupFromApp restores it instead of forming a new one; identity is verified below.
    if info.payload.len() == 24 && info.payload[2] == 0 {
        if !saved_network(&link).await? {
            *diagnostic = CoordinatorDiagnostic::NoSavedNetwork;
            bail!("coordinator has no running or saved network");
        }
        *diagnostic = CoordinatorDiagnostic::ResumingNetwork;
        let started = link
            .request(
                ZDO,
                super::znp_link::STARTUP_FROM_APP,
                100u16.to_le_bytes().to_vec(),
                tokio::time::Instant::now() + super::znp_link::STARTUP_REPLY,
            )
            .await?;
        if started.payload.first() != Some(&0) {
            bail!("coordinator did not restore its saved network");
        }
        let until = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            info = link.request(ZDO, 0x50, vec![], deadline()).await?;
            if info.payload.get(2) == Some(&9) || tokio::time::Instant::now() >= until {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        tracing::info!(network=%config.id, "resumed the coordinator's saved network");
        *diagnostic = CoordinatorDiagnostic::CoordinatorCheckFailed;
    }
    if info.payload.len() != 24
        || wire::u16_at(&info.payload, 0)? != 0
        || info.payload[2] != 9
        || !(11..=26).contains(&info.payload[23])
    {
        bail!("attach requires an active coordinator network");
    }
    let coordinator = link.request(SYS, 4, vec![], deadline()).await?;
    let identity = crate::model::CoordinatorIdentity {
        coordinator_ieee: wire::ieee(&coordinator.payload)?,
        extended_pan_id: wire::ieee(&info.payload[7..15])?,
        pan_id: wire::u16_at(&info.payload, 3)?,
    };
    if identity.pan_id == 0xffff
        || [&identity.coordinator_ieee, &identity.extended_pan_id]
            .iter()
            .any(|v| ["0x0000000000000000", "0xffffffffffffffff"].contains(&v.as_str()))
    {
        bail!("coordinator reported invalid network identity");
    }
    let mut capabilities =
        CoordinatorCapabilities::attach(None, None, None, PermitJoinScope::Network);
    capabilities.channel_management = true;
    capabilities.network_create = true;
    // AF_INTER_PAN_CTL; firmware built without INTER_PAN refuses it at the first Touchlink
    // request, which then fails with `touchlink_unavailable`.
    capabilities.touchlink = true;
    capabilities.permit_join_via_router = router_pairing(&version.payload);
    // Z-Stack 3 (product 1 or 2) adds install codes through BDB; it hashes only 16-byte codes.
    capabilities.install_codes = (version.payload[1] != 0).then_some(InstallCodes {
        short_codes: false,
        link_keys: true,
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
            identity,
            permit,
        })
        .await?;
    gate.await?.map_err(anyhow::Error::msg)?;
    *diagnostic = CoordinatorDiagnostic::RecoveryFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Recovery,
        })
        .await?;
    let firmware = firmware_identity(&version.payload);
    let coordinator_ieee = u64::from_le_bytes(
        coordinator
            .payload
            .get(..8)
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| anyhow::anyhow!("invalid coordinator IEEE address"))?,
    );
    // Z-Stack's own proxy tunnels what the coordinator hears and delivers GP Responses.
    let green_power =
        super::green_power::Sink::open(config.id, limit, coordinator_ieee, info.payload[23], true)
            .await;
    let concurrency = concurrency(version.payload[1]);
    let session = Arc::new(Session::new(
        link,
        config.id,
        events.clone(),
        green_power,
        concurrency,
    ));
    let (interviews, pending) = Interviews::new(limit);
    let recovery_jobs = interviews.sender();
    let mut receiver = session.link.subscribe();
    let observer = session.clone();
    let remembered = known.clone();
    let mut tasks = Tasks(vec![]);
    let commissioner = session.clone();
    let windows = commissioner.green_power.commissioning_frames();
    // Green Power broadcasts leave through a bounded queue, never inside the observer.
    let (green_power_broadcasts, queued) = super::green_power::queue();
    tasks.0.push(crate::logging::spawn(async move {
        super::green_power::broadcasts(commissioner.as_ref(), windows, queued).await;
    }));
    let (replies, outgoing) = super::replies::queue();
    let replier = session.clone();
    tasks.0.push(crate::logging::spawn(async move {
        super::replies::serve(outgoing, replier.as_ref(), concurrency).await;
    }));
    tasks.0.push(crate::logging::spawn(async move {
        // Short addresses whose IEEE is not a known device; bounded, so lookups stay rare.
        // A failed lookup (firmware without the address manager commands) ends them for
        // this session, so frames are never held behind repeated failures.
        let mut strangers = std::collections::BTreeSet::<u16>::new();
        let mut lookups = true;
        // Times the observer fell behind the link, and the frames it lost.
        let (mut lags, mut lost) = (0u64, 0u64);
        loop {
            let frame = match receiver.recv().await {
                Ok(frame) => frame,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    // The oldest frames were dropped while the observer was busy: the gap is
                    // reported as lost input and the link stays up.
                    lags += 1;
                    lost += skipped;
                    if lags == 1 || lags.is_multiple_of(100) {
                        tracing::warn!(
                            skipped,
                            lags,
                            lost,
                            "Z-Stack frames dropped: the frame observer fell behind"
                        );
                    } else {
                        tracing::debug!(
                            skipped,
                            lags,
                            lost,
                            "Z-Stack frames dropped: the frame observer fell behind"
                        );
                    }
                    observer.events.mark_loss();
                    observer.events.report_loss(observer.network);
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    observer.link.close();
                    break;
                }
            };
            // Green Power frames tunneled to endpoint 242, also by the firmware's own proxy.
            if let Some((zcl, heard)) = super::znp_session::green_power_tunneled(&frame) {
                let applied = match observer.green_power.tunneled(&zcl, heard).await {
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
            // ZDO_LEAVE_IND: source address, IEEE address, request, remove children, rejoin.
            if (frame.kind, frame.subsystem, frame.command) == (AREQ, ZDO, 0xc9)
                && frame.payload.len() == 13
                && frame.payload[12] == 0
            {
                let ieee = wire::ieee(&frame.payload[2..10]).unwrap();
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
            // ZDO_TC_DEV_IND: network address, IEEE address, parent. The trust center sent the
            // network key to a device that joined or rejoined without it; Z-Stack does not say
            // which. A device the session does not track is a join, interviewed after its
            // announcement.
            if (frame.kind, frame.subsystem, frame.command) == (AREQ, ZDO, 0xca)
                && frame.payload.len() >= 12
            {
                let ieee = wire::ieee(&frame.payload[2..10]).unwrap();
                let known = observer
                    .devices
                    .lock()
                    .unwrap()
                    .values()
                    .any(|d| d.ieee == ieee);
                if known
                    && observer
                        .events
                        .send(Event::Rejoined {
                            network: observer.network,
                            ieee,
                            kind: crate::radio::Rejoin::TrustCenterRejoin,
                        })
                        .await
                        .is_err()
                {
                    observer.link.close();
                    break;
                }
                continue;
            }
            // Source, network address, IEEE address and capabilities; later bytes are ignored.
            if (frame.kind, frame.subsystem, frame.command) == (AREQ, ZDO, 0xc1)
                && frame.payload.len() >= 13
            {
                let address = wire::u16_at(&frame.payload, 2).unwrap();
                let ieee = wire::ieee(&frame.payload[4..12]).unwrap();
                if !super::protocol::device_address(address) {
                    continue;
                }
                let rejoin = crate::radio::rejoin_of(
                    observer
                        .devices
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(a, d)| (a, d.ieee.as_str())),
                    address,
                    &ieee,
                );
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
                // A device the gateway knows keeps its stored description while it is
                // interviewed again, so the commands the gateway admits once it is heard find it
                // described; the interview replaces the description when it completes.
                let stored = remembered
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|d| d.ieee == ieee)
                    .cloned();
                let permit = match interviews.slot() {
                    Slot::Free(permit) => Some(permit),
                    Slot::Full => None,
                    Slot::Closed => {
                        observer.link.close();
                        break;
                    }
                };
                let deferred = {
                    let mut devices = observer.devices.lock().unwrap();
                    if devices.get(&address).is_some_and(|d| d.ieee == ieee)
                        || (devices.len() >= limit
                            && !devices.contains_key(&address)
                            && !devices.values().any(|d| d.ieee == ieee))
                    {
                        false
                    } else if let Some(permit) = permit {
                        devices.retain(|_, d| d.ieee != ieee);
                        devices.insert(
                            address,
                            Device {
                                ieee: ieee.clone(),
                                descriptor: stored,
                            },
                        );
                        permit.send((address, ieee.clone(), true, false));
                        false
                    } else {
                        true
                    }
                };
                if deferred {
                    interviews.defer(&ieee);
                }
            }
            // A known device whose address was not recovered (a sleeping end device misses
            // the address request) is admitted from the coordinator's address manager on its
            // first frame instead of being ignored until it announces again. It keeps its stored
            // description at once, as the address recovery below gives it, so a command the
            // gateway admits once the device is heard finds it described.
            if (frame.kind, frame.subsystem, frame.command) == (AREQ, AF, 0x81)
                && let Ok(address) = wire::u16_at(&frame.payload, 4)
                && super::protocol::device_address(address)
                && lookups
                && !strangers.contains(&address)
                && !observer.devices.lock().unwrap().contains_key(&address)
            {
                let expires = tokio::time::Instant::now() + Duration::from_secs(1);
                let ieee = match observer.address_manager_ieee(address, expires).await {
                    Ok(ieee) => ieee,
                    Err(_) => {
                        lookups = false;
                        None
                    }
                };
                let admitted = ieee.and_then(|ieee| {
                    remembered
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|d| d.ieee == ieee)
                        .cloned()
                });
                match admitted {
                    Some(descriptor) => {
                        let ieee = descriptor.ieee.clone();
                        let work = descriptor.attach_work();
                        // A device with work to do is admitted only with a queue slot for it.
                        let permit = if work == AttachWork::Nothing {
                            None
                        } else {
                            match interviews.slot() {
                                Slot::Free(permit) => Some(permit),
                                Slot::Full => None,
                                Slot::Closed => {
                                    observer.link.close();
                                    break;
                                }
                            }
                        };
                        let deferred = {
                            let mut devices = observer.devices.lock().unwrap();
                            if devices.len() >= limit && !devices.values().any(|d| d.ieee == ieee) {
                                false
                            } else if work != AttachWork::Nothing && permit.is_none() {
                                true
                            } else {
                                devices.retain(|_, d| d.ieee != ieee);
                                devices.insert(
                                    address,
                                    Device {
                                        ieee: ieee.clone(),
                                        descriptor: Some(descriptor),
                                    },
                                );
                                if let Some(permit) = permit {
                                    permit.send((
                                        address,
                                        ieee.clone(),
                                        false,
                                        work == AttachWork::ReadValues,
                                    ));
                                }
                                false
                            }
                        };
                        if deferred {
                            interviews.defer(&ieee);
                        }
                    }
                    None if lookups && strangers.len() < 64 => {
                        strangers.insert(address);
                    }
                    None => {}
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
                Err(error) => tracing::warn!(%error,"ZNP device frame rejected"),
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
            concurrency,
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
                    match interviewer.interview(address, ieee.clone()).await {
                        Ok(descriptor) => {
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
                            if let Some(d) = interviewer.devices.lock().unwrap().get_mut(&address) {
                                d.descriptor = Some(descriptor.clone());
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
                            tracing::warn!(%error,"device interview failed");
                            // Forget the undescribed entry so a later announcement interviews again.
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
                                    ieee,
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
    // Configure only the host application endpoint; attach never forms or resets the network.
    // AF_REGISTER: endpoint 1, Home Automation, configuration tool, version 0, no latency;
    // server clusters Keep Alive (a Zigbee 4.0 trust center serves it), OTA Upgrade and Time,
    // which the gateway serves; client clusters On/Off, Temperature Measurement and Poll
    // Control (whose check-ins it answers). Z-Stack answers match requests from this
    // registration, and a device looks for its OTA server with one before it asks for an image.
    let endpoint = vec![
        1, 0x04, 0x01, 0x05, 0, 0, 0, 3, 0x25, 0, 0x19, 0, 0x0a, 0, 3, 6, 0, 2, 4, 0x20, 0,
    ];
    let mut registered = session
        .link
        .request(AF, 0, endpoint.clone(), deadline())
        .await?;
    // Z-Stack keeps registrations until it resets, so an earlier host session (a restarted
    // daemon, or another host) may still own endpoint 1: replace it with this descriptor.
    if registered.payload.first() == Some(&0xb8) {
        let deleted = session.link.request(AF, 4, vec![1], deadline()).await?;
        if deleted.payload.first() != Some(&0) {
            bail!("coordinator kept an earlier host endpoint registration");
        }
        registered = session.link.request(AF, 0, endpoint, deadline()).await?;
    }
    if registered.payload.first() != Some(&0) {
        bail!("coordinator rejected host endpoint registration");
    }
    // Proxies tunnel Green Power frames to endpoint 242; a registration kept from an earlier
    // host session is the same one. Firmware that refuses it still runs the network.
    let green_power = session
        .link
        .request(
            AF,
            0,
            super::znp_session::GREEN_POWER_ENDPOINT.to_vec(),
            deadline(),
        )
        .await?;
    if !matches!(green_power.payload.first(), Some(&0 | &0xb8)) {
        tracing::warn!(network=%config.id, "Z-Stack Green Power endpoint not registered");
    }
    events
        .send(Event::Online {
            network: config.id,
            capabilities,
            firmware,
            channel: Some(info.payload[23]),
            devices: vec![],
            reports: vec![],
        })
        .await?;
    *diagnostic = CoordinatorDiagnostic::ConnectionLost;
    // Re-resolve stable IEEE identities after a daemon restart; short addresses may have changed.
    let recover = session.clone();
    let known = known.lock().unwrap().clone();
    tasks.0.push(crate::logging::spawn(async move {
        if let Err(error) =
            super::green_power::describe_known(&recover.green_power, &recover.events, &known).await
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
            // The coordinator's address manager also knows sleeping children, which never
            // answer an over-the-air address request; ask it first.
            let address = match recover.address_manager_nwk(&d.ieee).await {
                Ok(Some(address)) => Some(address),
                _ => recover
                    .network_address(&d.ieee, deadline())
                    .await
                    .ok()
                    .and_then(|reply| {
                        wire::u16_at(&reply.payload, super::znp_session::NWK_ADDR_RSP_ADDRESS).ok()
                    }),
            };
            // The stored description makes the device usable at once; a router's values are
            // read again, and only a description without a node descriptor is completed by
            // an interview.
            if let Some(address) = address {
                let ieee = d.ieee.clone();
                let work = d.attach_work();
                let schedule =
                    place_recovered(&mut recover.devices.lock().unwrap(), address, d, limit)
                        && work != AttachWork::Nothing;
                if schedule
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
    let mut busy = Busy::new(concurrency);
    let mut flight = Flight::default();
    let result: Result<()> = async {
        loop {
            if !*health.borrow() {
                bail!("ZNP link closed");
            }
            tokio::select! {
                _=health.changed()=>{if !*health.borrow(){bail!("ZNP link closed");}},
                _=heartbeat.tick()=>{session.link.request(SYS,1,vec![],deadline()).await?;},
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

/// Commands for different devices that overlap, and AF data requests outstanding at once, by
/// the SYS version product: eight on Z-Stack 3.x.0 (product 1) and two on earlier products,
/// which have fewer buffers (zigbee-herdsman at 4320ae9 numbers Z-Stack 3.x.0 product 1 and
/// gives earlier products two; MIT, no code copied).
pub(crate) fn concurrency(product: u8) -> usize {
    if product == 1 { 8 } else { 2 }
}

/// Raw SYS_VERSION identity `transport.product/major.minor.maint/build`, shared by attach and
/// creation; the build revision is 0 when the firmware omits it.
pub(crate) fn firmware_identity(v: &[u8]) -> String {
    let revision = v
        .get(5..9)
        .map(|r| u32::from_le_bytes([r[0], r[1], r[2], r[3]]))
        .unwrap_or(0);
    format!(
        "ZNP/{}.{}/{}.{}.{}/{revision}",
        v[0], v[1], v[2], v[3], v[4]
    )
}

/// Z-Stack builds before 20210708 hand the network key to a device joining through a
/// router only while the coordinator itself permits joining, so those builds cannot pair
/// through one router alone (build boundary as documented by zigpy-znp at 34098a5,
/// GPL-3.0, no code copied).
fn router_pairing(version: &[u8]) -> bool {
    version
        .get(5..9)
        .is_some_and(|r| u32::from_le_bytes([r[0], r[1], r[2], r[3]]) >= 20210708)
}

/// Places a known device that address recovery found at `address` in the session's table with
/// its stored description: not twice, within the bound, and never over another device the
/// session already tracks at that address. A stale or conflicting reply must not take the
/// address of a device that announced itself or was heard there; the other device is placed
/// once it announces itself or is heard. Returns whether it was placed.
fn place_recovered(
    devices: &mut std::collections::BTreeMap<u16, Device>,
    address: u16,
    descriptor: Descriptor,
    limit: usize,
) -> bool {
    if address >= 0xfff8
        || devices.contains_key(&address)
        || devices.values().any(|v| v.ieee == descriptor.ieee)
        || devices.len() >= limit
    {
        return false;
    }
    devices.insert(
        address,
        Device {
            ieee: descriptor.ieee.clone(),
            descriptor: Some(descriptor),
        },
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn described(ieee: &str) -> Descriptor {
        serde_json::from_value(serde_json::json!({"ieee": ieee, "endpoint": 1,
            "profile_id": 260, "device_id": 256, "clusters": [0, 6], "output_clusters": [],
            "manufacturer": "zeesm protocol fixture", "model": "ZNP two-channel relay"}))
        .unwrap()
    }

    /// SYS_VERSION product 1 is Z-Stack 3.x.0 (the SLZB-Ultima3's CC2674P10 reports it), which
    /// takes eight; Z-Stack 3.0.x (2) and 1.2 (0) take two.
    #[test]
    fn z_stack_3_x_0_takes_eight_requests_and_earlier_products_two() {
        assert_eq!(concurrency(1), 8);
        assert_eq!(concurrency(2), 2);
        assert_eq!(concurrency(0), 2);
    }
    #[test]
    fn address_recovery_never_takes_the_address_of_a_tracked_device() {
        let mut devices = std::collections::BTreeMap::new();
        let relay = described("0x00124b0000000001");
        assert!(place_recovered(&mut devices, 0x1234, relay.clone(), 8));
        // An absent device's address reply naming the relay's address leaves the relay.
        assert!(!place_recovered(
            &mut devices,
            0x1234,
            described("0x00158d0001020399"),
            8
        ));
        assert_eq!(devices[&0x1234].ieee, "0x00124b0000000001");
        assert!(devices[&0x1234].descriptor.is_some());
        // Placed once, within the bound, at a device address.
        assert!(!place_recovered(&mut devices, 0x5678, relay, 8));
        assert!(!place_recovered(
            &mut devices,
            0x2345,
            described("0x00158d00010203aa"),
            1
        ));
        assert!(!place_recovered(
            &mut devices,
            0xfffd,
            described("0x00158d00010203aa"),
            8
        ));
        assert!(place_recovered(
            &mut devices,
            0x2345,
            described("0x00158d00010203aa"),
            8
        ));
    }
}
