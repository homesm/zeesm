use super::{
    dispatch::Flight,
    espzb_link::Link,
    espzb_session::{Sequences, Session, deadline},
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
                    tracing::warn!(error=%format!("{error:#}"),network=%config.id,"ESPZB connection unavailable")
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
    let link = Link::open(stream).await?;
    link.successful(0, vec![], deadline()).await?;
    let state = link.successful(2, vec![], deadline()).await?;
    if state.len() < 2 {
        bail!("invalid ESPZB network state");
    }
    if state[0] == 0x10 {
        link.successful(
            0x100,
            vec![1, 4, 1, 5, 0, 0, 0, 5, 0, 0, 4, 0, 5, 0, 6, 0, 2, 4],
            deadline(),
        )
        .await?;
    }
    link.successful(1, vec![0], deadline()).await?;
    let ready_by = deadline();
    loop {
        let state = link.successful(2, vec![], deadline()).await?;
        if state.len() < 2 {
            bail!("invalid ESPZB network state");
        }
        if state[0] == 2 && state[1] == 0 {
            break;
        }
        if state[0] == 0 || tokio::time::Instant::now() >= ready_by {
            bail!("ESPZB attach requires an existing network");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if link.successful(0x1b, vec![], deadline()).await? != [0]
        || link.successful(0x1d, vec![], deadline()).await? != [0, 0]
    {
        bail!("ESPZB attach requires coordinator role");
    }
    let ext = link.successful(0xd, vec![], deadline()).await?;
    let extended = u64::from_le_bytes(
        ext.try_into()
            .map_err(|_| anyhow::anyhow!("invalid ESPZB extended PAN"))?,
    );
    let pan = link.successful(0xb, vec![], deadline()).await?;
    let pan = u16::from_le_bytes(
        pan.try_into()
            .map_err(|_| anyhow::anyhow!("invalid ESPZB PAN"))?,
    );
    let channel = link.successful(0x13, vec![], deadline()).await?;
    let channel = *channel
        .first()
        .ok_or_else(|| anyhow::anyhow!("missing ESPZB channel"))?;
    let identity = link.successful(0x1f, vec![], deadline()).await?;
    let ieee = u64::from_le_bytes(
        identity
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid ESPZB IEEE"))?,
    );
    if [0, u64::MAX].contains(&ieee)
        || [0, u64::MAX].contains(&extended)
        || pan == u16::MAX
        || !(11..=26).contains(&channel)
    {
        bail!("invalid ESPZB network identity");
    }
    let maximum = 127usize;
    let firmware = format!(
        "espzb/{}.{}/{}.{}.{}",
        link.info.major,
        link.info.minor,
        link.info.firmware[0],
        link.info.firmware[1],
        link.info.firmware[2]
    );
    let mut capabilities = CoordinatorCapabilities::attach(
        Some(link.info.major.into()),
        None,
        Some(maximum as u16),
        PermitJoinScope::Network,
    );
    capabilities.permit_join_via_router = true;
    capabilities.network_create = link.info.capabilities & (1 << 7) != 0;
    // EXT_CHANNEL_CHANGE (0x0E30) is advertised by its capability bit.
    capabilities.channel_management = link.info.capabilities & (1 << 3) != 0;
    // EXT_INTERPAN_* (0x0E50-0x0E54) by INTER_PAN, from protocol 1.2.
    capabilities.touchlink = link.info.capabilities & super::espzb_touchlink::INTER_PAN != 0;
    // EXT_IC_ADD (0x0E10) by INSTALL_CODES; the NCP takes install codes, not link keys.
    let install_codes = link.info.capabilities & (1 << 1) != 0;
    capabilities.install_codes = install_codes.then_some(InstallCodes {
        short_codes: true,
        link_keys: false,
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
    let initial = link.successful(0x15, vec![], deadline()).await?;
    if initial.len() != 1 {
        bail!("invalid ESPZB transmit-power readback");
    }
    let mut observed = initial[0] as i8;
    if let Some(requested) = config.transmit_power_dbm
        && requested != observed
    {
        let applied = link
            .successful(0x16, vec![requested as u8], deadline())
            .await?;
        if applied.len() != 1 {
            bail!("invalid ESPZB transmit-power result");
        }
        let readback = link.successful(0x15, vec![], deadline()).await?;
        if readback != applied {
            bail!("ESPZB transmit-power readback disagrees with applied value");
        }
        observed = applied[0] as i8;
    }
    capabilities.transmit_power_management = true;
    capabilities.transmit_power_dbm = Some(observed);
    *diagnostic = CoordinatorDiagnostic::RecoveryFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Recovery,
        })
        .await?;

    let session = Arc::new(Session::new(
        super::espzb_session::Espzb::new(link, limit),
        config.id,
        events.clone(),
        maximum,
        sequences,
    ));
    session.link.remember(0, &format!("0x{ieee:016x}"));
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
            if frame.id == 3 && frame.data.first() != Some(&2) {
                observer.link.close();
                break;
            }
            // NETWORK_LEAVE notification: a device's leave indication (short address, IEEE
            // address, leave type 0 without rejoin, 1 with rejoin).
            if frame.id == 7 && frame.data.len() >= 11 {
                if frame.data[10] == 0 {
                    let ieee = format!(
                        "0x{:016x}",
                        u64::from_le_bytes(frame.data[2..10].try_into().unwrap())
                    );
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
                }
                continue;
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
                    && track(&observer, address, &ieee, None, limit)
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
                Err(error) => tracing::warn!(%error,"ESPZB device frame rejected"),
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
                            tracing::warn!(%error,"ESPZB interview failed");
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
            if let Ok(address) = recover.link.resolve(&d.ieee).await {
                let ieee = d.ieee.clone();
                let work = d.attach_work();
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
                bail!("ESPZB link closed");
            }
            tokio::select! {
                _=health.changed()=>{if !*health.borrow(){bail!("ESPZB link closed");}},
                _=heartbeat.tick()=>{if session.link.successful(2,vec![],deadline()).await?.get(..2)!=Some(&[2,0]){bail!("ESPZB left its network");}},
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
