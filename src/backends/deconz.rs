use super::{
    deconz_link::Link,
    deconz_session::{Sequences, Session, deadline, incoming},
    dispatch::Flight,
    protocol::Manager,
};
use crate::{
    config::NetworkConfig,
    model::{CoordinatorCapabilities, CoordinatorDiagnostic, PermitJoinScope},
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
    limit: usize,
    known: Vec<Descriptor>,
    events: crate::radio::events::Sender,
) -> crate::radio::Worker {
    let (tx, commands) = mpsc::channel(128);
    let mut commands = crate::radio::queue::Queue::new(commands);
    let known = Arc::new(Mutex::new(known));
    let sequences = Arc::new(Mutex::new(Sequences::default()));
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
                &known,
                sequences.clone(),
                &mut commands,
                &events,
                &mut diagnostic,
            )
            .await
            {
                Ok(()) => break,
                Err(error) => {
                    tracing::warn!(error=%format!("{error:#}"),network=%config.id,"deCONZ connection unavailable")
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
async fn value(link: &Link, id: u8, length: usize) -> Result<Vec<u8>> {
    let v = link.parameter(id, &[], deadline()).await?;
    if v.len() != length {
        bail!("invalid deCONZ parameter response length");
    }
    Ok(v)
}
/// The firmware's network state (0 offline, 1 joining, 2 connected, 3 leaving).
async fn network_state(link: &Link) -> Result<Option<u8>> {
    let state = link
        .request(
            super::deconz_wire::Frame {
                command: 7,
                sequence: 0,
                status: 0,
                payload: vec![0; 3],
            },
            deadline(),
        )
        .await?;
    Ok((state.status == 0)
        .then(|| state.payload.first().map(|v| v & 3))
        .flatten())
}
/// A coordinator whose network a stopped capture took offline, or that restarted offline, holds
/// its network's parameters: connect it again, as zigpy-deconz (7547a5e) does at startup. A
/// radio without a complete coordinator identity is left alone; attach then refuses it.
async fn resume(link: &Link) -> Result<()> {
    if network_state(link).await? != Some(0)
        || value(link, 9, 1).await? != [1]
        || value(link, 7, 2).await? != [0, 0]
        || value(link, 5, 2).await? == [0xff; 2]
    {
        return Ok(());
    }
    let response = link
        .request(
            super::deconz_wire::Frame {
                command: 0x08,
                sequence: 0,
                status: 0,
                payload: vec![2],
            },
            deadline(),
        )
        .await?;
    if response.status != 0 {
        bail!("the deCONZ coordinator refused to connect its network");
    }
    let until = deadline() + Duration::from_secs(10);
    loop {
        match network_state(link).await? {
            Some(2) => return Ok(()),
            Some(0 | 1) if tokio::time::Instant::now() < until => {
                tokio::time::sleep(Duration::from_millis(200)).await
            }
            _ => bail!("the deCONZ coordinator did not connect its network"),
        }
    }
}
async fn run(
    config: &NetworkConfig,
    limit: usize,
    known: &Arc<Mutex<Vec<Descriptor>>>,
    sequences: Arc<Mutex<Sequences>>,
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
    resume(&link).await?;
    let state = network_state(&link).await?;
    if state != Some(2) || value(&link, 9, 1).await? != [1] || value(&link, 7, 2).await? != [0, 0] {
        bail!("attach requires an active deCONZ coordinator network");
    }
    let version = u16::from_le_bytes(value(&link, 0x22, 2).await?.try_into().unwrap());
    if version < 0x010b {
        bail!("deCONZ protocol 0x010b or newer is required for paired IEEE/network addresses");
    }
    let firmware = link
        .request(
            super::deconz_wire::Frame {
                command: 0x0d,
                sequence: 0,
                status: 0,
                payload: vec![0; 4],
            },
            deadline(),
        )
        .await?;
    if firmware.status != 0 || firmware.payload.len() != 4 {
        bail!("invalid deCONZ firmware response");
    }
    let firmware = u32::from_le_bytes(firmware.payload.try_into().unwrap());
    let ieee = u64::from_le_bytes(value(&link, 1, 8).await?.try_into().unwrap());
    let extended = u64::from_le_bytes(value(&link, 8, 8).await?.try_into().unwrap());
    let pan = u16::from_le_bytes(value(&link, 5, 2).await?.try_into().unwrap());
    let channel = value(&link, 0x1c, 1).await?[0];
    if [0, u64::MAX].contains(&ieee)
        || [0, u64::MAX].contains(&extended)
        || pan == u16::MAX
        || !(11..=26).contains(&channel)
    {
        bail!("invalid deCONZ network identity");
    }
    let endpoint = link.parameter(0x13, &[0], deadline()).await?;
    if endpoint.len() < 9 || endpoint[..4] != [0, 1, 4, 1] {
        bail!("attach requires an existing Home Automation endpoint 1");
    }
    let mut capabilities =
        CoordinatorCapabilities::attach(Some(version), None, None, PermitJoinScope::Network);
    capabilities.channel_management = true;
    capabilities.network_create = true;
    capabilities.permit_join_via_router = true;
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
    *diagnostic = CoordinatorDiagnostic::RecoveryFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Recovery,
        })
        .await?;
    let maximum = 127;
    let session = Arc::new(Session::new(
        super::deconz_session::Deconz(link),
        config.id,
        events.clone(),
        maximum,
        sequences,
    ));
    let mut tasks = Tasks(vec![]);
    let (jobs, pending) = mpsc::channel::<(u16, String, bool, bool)>(limit);
    let recovery_jobs = jobs.clone();
    let observer = session.clone();
    let mut frames = session.link.subscribe();
    let (replies, outgoing) = super::replies::queue();
    let replier = session.clone();
    tasks.0.push(crate::logging::spawn(async move {
        let limit = super::aps::Transport::concurrency(&replier.link);
        super::replies::serve(outgoing, replier.as_ref(), limit).await;
    }));
    tasks.0.push(crate::logging::spawn(async move {
        loop {
            let frame = match frames.recv().await {
                Ok(f) => f,
                Err(error) => {
                    if matches!(error, tokio::sync::broadcast::error::RecvError::Lagged(_)) {
                        observer.events.mark_loss();
                    }
                    observer.link.close();
                    break;
                }
            };
            if let Ok(Some(a)) = incoming(&frame)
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
                if announced
                    && observer.track(address, &ieee, None, limit)
                    && jobs.try_send((address, ieee, true, false)).is_err()
                {
                    observer.link.close();
                    break;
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
                Err(error) => tracing::warn!(%error,"deCONZ device frame rejected"),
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
                            tracing::warn!(%error,"deCONZ interview failed");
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
    session
        .link
        .set_parameter(0x26, &600u32.to_le_bytes(), deadline())
        .await?;
    tasks.0.push(session.link.pump());
    events
        .send(Event::Online {
            network: config.id,
            capabilities,
            firmware: format!("deCONZ/{firmware:08x}"),
            channel: Some(channel),
            devices: vec![],
            reports: vec![],
        })
        .await?;
    *diagnostic = CoordinatorDiagnostic::ConnectionLost;
    let recover = session.clone();
    let known = known.lock().unwrap().clone();
    tasks.0.push(crate::logging::spawn(async move {
        for d in known {
            if recover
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
            // an interview.
            if let Ok(address) = recover.resolve(&d.ieee).await {
                let ieee = d.ieee.clone();
                let work = d.attach_work();
                if recover.track(address, &ieee, Some(d), limit)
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
    let mut coordinator_state = session.link.state();
    let mut heartbeat = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(30),
        Duration::from_secs(30),
    );
    let mut busy = Busy::new(super::aps::Transport::concurrency(&session.link));
    let mut flight = Flight::default();
    let result: Result<()> = async {
        loop {
            if !*health.borrow() {
                bail!("deCONZ link closed");
            }
            tokio::select! {
                _=health.changed()=>{if !*health.borrow(){bail!("deCONZ link closed");}},
                _=heartbeat.tick()=>{session.link.set_parameter(0x26,&600u32.to_le_bytes(),deadline()).await?;session.link.request(super::deconz_wire::Frame{command:7,sequence:0,status:0,payload:vec![0;3]},deadline()).await?;},
                _=coordinator_state.changed()=>{if coordinator_state.borrow().is_some_and(|s|s&3!=2){bail!("deCONZ left its network");}},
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
