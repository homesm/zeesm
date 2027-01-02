use super::{
    dispatch::Flight,
    protocol::Manager,
    xbee_link::Link,
    xbee_session::{Sequences, Session, deadline, incoming},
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
                    tracing::warn!(error=%format!("{error:#}"),network=%config.id,"XBee connection unavailable")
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
async fn value(link: &Link, command: [u8; 2], length: usize) -> Result<Vec<u8>> {
    let v = link.at(command, &[], deadline()).await?;
    if v.len() != length {
        bail!(
            "invalid XBee {} response length",
            String::from_utf8_lossy(&command)
        );
    }
    Ok(v)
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
    let mode = config
        .xbee
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing XBee API mode"))?
        .api_mode;
    let stream = crate::transport::connect(config).await?;
    *diagnostic = CoordinatorDiagnostic::CoordinatorCheckFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Coordinator,
        })
        .await?;
    let link = Link::open(stream, mode == 2);
    if value(&link, *b"AP", 1).await? != [mode]
        || value(&link, *b"CE", 1).await? != [1]
        || value(&link, *b"AI", 1).await? != [0]
        || value(&link, *b"MY", 2).await? != [0, 0]
    {
        bail!("attach requires a joined XBee coordinator in the configured API mode");
    }
    let firmware = value(&link, *b"VR", 2).await?;
    let channel = value(&link, *b"CH", 1).await?[0];
    if !(11..=26).contains(&channel) {
        bail!("invalid coordinator channel");
    }
    let mut ieee = value(&link, *b"SH", 4).await?;
    ieee.extend(value(&link, *b"SL", 4).await?);
    let ieee = u64::from_be_bytes(ieee.try_into().unwrap());
    let extended = u64::from_be_bytes(value(&link, *b"OP", 8).await?.try_into().unwrap());
    let pan = u16::from_be_bytes(value(&link, *b"OI", 2).await?.try_into().unwrap());
    if [0, u64::MAX].contains(&ieee) || [0, u64::MAX].contains(&extended) || pan == u16::MAX {
        bail!("invalid coordinator network identity");
    }
    let maximum = u16::from_be_bytes(value(&link, *b"NP", 2).await?.try_into().unwrap()) as usize;
    if !(32..=492).contains(&maximum) {
        bail!("unsupported XBee maximum payload");
    }
    let capabilities = CoordinatorCapabilities::attach(
        None,
        Some(mode),
        Some(maximum as u16),
        PermitJoinScope::Network,
    );
    let capabilities = CoordinatorCapabilities {
        channel_management: true,
        network_create: true,
        permit_join_via_router: true,
        // Register Joining Device takes a link key or a 16-byte install code with its CRC.
        install_codes: Some(InstallCodes {
            short_codes: false,
            link_keys: true,
        }),
        ..capabilities
    };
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
    let session = Arc::new(Session::new(
        super::xbee_session::XBee(link),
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
                Err(error) => tracing::warn!(%error,"XBee device frame rejected"),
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
                            tracing::warn!(%error,"XBee interview failed");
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
    // Enable explicit receive frames while retaining firmware handling of incoming ZDO requests.
    // This changes host output only and is deliberately not written to radio flash.
    session.link.at(*b"AO", &[1], deadline()).await?;
    events
        .send(Event::Online {
            network: config.id,
            capabilities,
            firmware: format!("XBee/{:02x}{:02x}", firmware[0], firmware[1]),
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
    let mut heartbeat = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(30),
        Duration::from_secs(30),
    );
    let mut busy = Busy::new(super::aps::Transport::concurrency(&session.link));
    let mut flight = Flight::default();
    let result: Result<()> = async {
        loop {
            if !*health.borrow() {
                bail!("XBee link closed");
            }
            tokio::select! {
                _=health.changed()=>{if !*health.borrow(){bail!("XBee link closed");}},
                _=heartbeat.tick()=>{if value(&session.link,*b"AI",1).await?!=[0]{bail!("XBee left its network");}},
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
