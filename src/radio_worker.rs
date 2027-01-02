use crate::model::{CoordinatorCapabilities, CoordinatorDiagnostic, InstallCodes, PermitJoinScope};
use crate::{config::NetworkConfig, radio::*};
use anyhow::{Context, Result, bail};
use std::time::Duration;
use tokio::{net::TcpStream, sync::mpsc};
use uuid::Uuid;

pub fn start(
    config: NetworkConfig,
    device_limit: usize,
    events: crate::radio::events::Sender,
) -> Worker {
    let (tx, commands) = mpsc::channel(128);
    let mut commands = crate::radio::queue::Queue::new(commands);
    let generation = events.generation();
    let task = crate::logging::spawn(async move {
        loop {
            if commands.is_closed() {
                break;
            }
            let _ = events
                .send(Event::AttachProgress {
                    network: config.id,
                    stage: crate::model::AttachStage::Transport,
                })
                .await;
            let mut diagnostic = CoordinatorDiagnostic::ConnectionFailed;
            let connected = tokio::time::timeout(
                Duration::from_secs(5),
                connect(&config, device_limit, &events, &mut diagnostic),
            )
            .await;
            if let Ok(Ok(stream)) = connected
                && run(config.id, stream, &mut commands, &events).await.is_ok()
            {
                break;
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
    Worker {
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
async fn connect(
    config: &NetworkConfig,
    device_limit: usize,
    events: &crate::radio::events::Sender,
    diagnostic: &mut CoordinatorDiagnostic,
) -> Result<TcpStream> {
    let mut stream =
        TcpStream::connect(config.transport.strip_prefix("tcp:").context("transport")?).await?;
    *diagnostic = CoordinatorDiagnostic::CoordinatorCheckFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Coordinator,
        })
        .await?;
    stream.set_nodelay(true)?;
    write_frame(
        &mut stream,
        &Request::Hello {
            network_id: config.id,
        },
    )
    .await?;
    let Reply::Hello {
        network_id,
        firmware,
        device_count,
        security_backup,
        identity,
        channel,
        install_codes,
    } = read_reply(&mut stream, events).await?
    else {
        bail!("missing coordinator hello");
    };
    if channel.is_some_and(|c| !(11..=26).contains(&c)) {
        bail!("invalid emulator channel");
    }
    if network_id != config.id
        || device_count > device_limit
        || firmware.len() > 128
        || firmware.chars().any(char::is_control)
    {
        bail!("coordinator identity or device limit mismatch");
    }
    if identity.pan_id == 65535
        || [&identity.coordinator_ieee, &identity.extended_pan_id]
            .iter()
            .any(|s| {
                s.len() != 18
                    || !s.starts_with("0x")
                    || u64::from_str_radix(&s[2..], 16).map_or(true, |n| n == 0 || n == u64::MAX)
            })
    {
        bail!("invalid emulator coordinator identity");
    }
    *diagnostic = CoordinatorDiagnostic::IdentityCheckFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Identity,
        })
        .await?;
    let (permit, confirmed) = tokio::sync::oneshot::channel();
    events
        .send(Event::Identity {
            network: config.id,
            identity,
            permit,
        })
        .await?;
    confirmed.await?.map_err(anyhow::Error::msg)?;
    *diagnostic = CoordinatorDiagnostic::SettingsFailed;
    write_frame(
        &mut stream,
        &Request::RadioPower {
            requested: config.transmit_power_dbm,
        },
    )
    .await?;
    let Reply::RadioPower {
        applied: transmit_power_dbm,
    } = read_reply(&mut stream, events).await?
    else {
        bail!("missing emulator transmit-power readback");
    };
    *diagnostic = CoordinatorDiagnostic::RecoveryFailed;
    events
        .send(Event::AttachProgress {
            network: config.id,
            stage: crate::model::AttachStage::Recovery,
        })
        .await?;
    let mut offset = 0;
    while offset < device_count {
        let limit = (device_count - offset).min(16);
        write_frame(&mut stream, &Request::Inventory { offset, limit }).await?;
        match read_reply(&mut stream, events).await? {
            Reply::Inventory {
                offset: page_offset,
                devices: page,
                reports: values,
            } if page_offset == offset
                && !page.is_empty()
                && page.len() <= limit
                && values.len() <= page.len() * 32 =>
            {
                offset += page.len();
                events
                    .send(Event::InventoryPage {
                        network: config.id,
                        devices: page,
                        reports: values,
                    })
                    .await?;
            }
            _ => bail!("invalid inventory page"),
        }
    }
    write_frame(&mut stream, &Request::Subscribe).await?;
    if !matches!(read_reply(&mut stream, events).await?, Reply::Subscribed) {
        bail!("report subscription failed");
    }
    events
        .send(Event::Online {
            network: config.id,
            firmware,
            channel: channel.or(Some(15)),
            capabilities: {
                let mut capabilities = CoordinatorCapabilities::attach(
                    None,
                    None,
                    None,
                    PermitJoinScope::EmulatedNetwork,
                );
                capabilities.security_backup = security_backup;
                capabilities.transmit_power_management = true;
                capabilities.transmit_power_dbm = Some(transmit_power_dbm);
                capabilities.channel_management = true;
                capabilities.permit_join_via_router = true;
                capabilities.install_codes = install_codes.then_some(InstallCodes {
                    short_codes: true,
                    link_keys: true,
                });
                capabilities
            },
            devices: vec![],
            reports: vec![],
        })
        .await?;
    *diagnostic = CoordinatorDiagnostic::ConnectionLost;
    Ok(stream)
}
struct Reader(tokio::task::JoinHandle<()>);
impl Drop for Reader {
    fn drop(&mut self) {
        self.0.abort();
    }
}
async fn run(
    network: Uuid,
    stream: TcpStream,
    commands: &mut crate::radio::queue::Queue,
    events: &crate::radio::events::Sender,
) -> Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    // Queue encoded bytes; JSON allocation amplification cannot multiply every slot.
    // Twelve 8-KiB payloads leave room for framing and processing outside this queue.
    let (frames, mut incoming) = mpsc::channel(12);
    let reader_events = events.clone();
    let _reader = Reader(crate::logging::spawn(async move {
        loop {
            let frame = match read_frame_bytes(&mut reader).await {
                Ok(frame) => frame,
                Err(error) => {
                    if error.is::<FrameLimitError>() {
                        reader_events.mark_loss();
                    }
                    break;
                }
            };
            if frames.send(frame).await.is_err() {
                break;
            }
        }
    }));
    let mut heartbeat = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(30),
        Duration::from_secs(30),
    );
    loop {
        tokio::select! {
            frame=incoming.recv()=>match frame.map(|bytes|decode_reply(&bytes,events)).transpose()? {
                Some(Reply::Reports{reports,link})=>events.send(Event::Reports{network,reports,link:link.unwrap_or_default()}).await?,
                Some(Reply::ClusterCommand{command,link}) if ota_request(&command)=>answer_ota(network,command,link,&mut writer,events).await?,
                Some(Reply::ClusterCommand{command,link})=>events.send(Event::ClusterCommand{network,command,response:None,link:link.unwrap_or_default()}).await?,
                _=>bail!("coordinator disconnected or sent an unexpected frame"),
            },
            _=heartbeat.tick()=>{
                tokio::time::timeout(Duration::from_secs(5),async{
                    write_frame(&mut writer,&Request::Ping).await?;
                    if !matches!(response(network,&mut incoming,&mut writer,events).await?,Reply::Pong){bail!("invalid heartbeat reply");}
                    Ok::<_,anyhow::Error>(())
                }).await??;
            },
            command=commands.recv()=>{
                let Some(cmd)=command else{return Ok(());};
                if tokio::time::Instant::now()>=cmd.deadline {events.send(Event::Expired{id:cmd.id}).await?;continue;}
                let (permit,gate)=tokio::sync::oneshot::channel();
                events.send(Event::Started{id:cmd.id,permit}).await?;
                if !gate.await.unwrap_or(false){continue;}
                if tokio::time::Instant::now()>=cmd.deadline {events.send(Event::Expired{id:cmd.id}).await?;continue;}
                if cmd.request.action=="scene.recall"&&cmd.request.arguments["execution"]=="host" {
                    let (reports,result)=host_scene(network,&cmd,&mut writer,&mut incoming,events).await?;
                    let lost=result["transport_lost"]==true;
                    events.send(Event::Completed{network,id:cmd.id,reports,result}).await?;
                    if lost{bail!("host scene transport outcome uncertain");}continue;
                }
                let device=cmd.ieee.clone();
                let request=Request::Execute{id:cmd.id,ieee:cmd.ieee,endpoint:cmd.endpoint,action:cmd.request.action,arguments:cmd.request.arguments};
                let result=tokio::time::timeout_at(cmd.deadline,async{
                    write_frame(&mut writer,&request).await?;
                    events.send(Event::Transmitted{id:cmd.id,network}).await?;
                    response(network,&mut incoming,&mut writer,events).await
                }).await;
                match result {
                    Ok(Ok(Reply::Completed{id,reports,result})) if id==cmd.id=>events.send(Event::Completed{network,id,reports,result}).await?,
                    Ok(Ok(Reply::Failed{id,message,cause})) if id==cmd.id=>{
                        // Counted evidence only, as the native drivers send it.
                        if let (Some(cause),Some(ieee))=(cause,device)&&let Err(error)=events.try_send(Event::Undelivered{network,ieee,cause}){tracing::debug!(%error,"delivery failure left uncounted");}
                        events.send(Event::Failed{id,uncertain:false,message,code:None}).await?
                    }
                    _=>{events.send(Event::Failed{id:cmd.id,uncertain:true,message:"coordinator disconnected or timed out; transmitted operation is not replayed".into(),code:None}).await?;bail!("operation outcome uncertain");}
                }
            }
        }
    }
}
async fn host_scene(
    network: Uuid,
    cmd: &Command,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    incoming: &mut mpsc::Receiver<Vec<u8>>,
    events: &crate::radio::events::Sender,
) -> Result<(Vec<Report>, serde_json::Value)> {
    use serde_json::json;
    let members = cmd.request.arguments["members"]
        .as_array()
        .context("host scene members")?;
    let mut outcomes = vec![];
    let mut reports = vec![];
    let mut lost = false;
    let mut transmitted = false;
    for member in members {
        if lost || tokio::time::Instant::now() >= cmd.deadline {
            outcomes
                .push(json!({"component_id":member["component_id"],"status":"not_transmitted"}));
            continue;
        }
        let child = Uuid::new_v5(
            &cmd.id,
            member["component_id"]
                .as_str()
                .context("component ID")?
                .as_bytes(),
        );
        let (action, arguments, _) = crate::scene_values::command(&member["values"])
            .map_err(|e| anyhow::anyhow!(e.message))?;
        let request = Request::Execute {
            id: child,
            ieee: member["ieee"].as_str().map(String::from),
            endpoint: member["endpoint"].as_u64().map(|v| v as u8),
            action: action.into(),
            arguments,
        };
        let result = tokio::time::timeout_at(cmd.deadline, async {
            write_frame(writer, &request).await?;
            if !transmitted {
                events
                    .send(Event::Transmitted {
                        id: cmd.id,
                        network,
                    })
                    .await?;
                transmitted = true;
            }
            response(network, incoming, writer, events).await
        })
        .await;
        match result {
            Ok(Ok(Reply::Completed {
                id,
                reports: values,
                ..
            })) if id == child => {
                reports.extend(values);
                outcomes.push(json!({"component_id":member["component_id"],"status":"confirmed","evidence":"protocol response"}));
            }
            Ok(Ok(Reply::Failed { id, message, .. })) if id == child => outcomes.push(
                json!({"component_id":member["component_id"],"status":"failed","message":message}),
            ),
            _ => {
                lost = true;
                outcomes.push(json!({"component_id":member["component_id"],"status":"unknown","message":"delivery uncertain; no replay"}));
            }
        }
    }
    Ok((
        reports,
        json!({"members":outcomes,"execution":"host","transport_lost":lost}),
    ))
}
/// An OTA Upgrade request from a device (client to server).
fn ota_request(command: &crate::device_events::ClusterCommand) -> bool {
    command.cluster == crate::ota::CLUSTER && !command.server_to_client
}
/// OTA Upgrade requests need a cluster-specific answer with the device's sequence, also while
/// a command waits for its outcome (such as the rest of an Image Page being sent): left
/// unanswered, the device would only time out and ask again.
async fn answer_ota(
    network: Uuid,
    command: crate::device_events::ClusterCommand,
    link: Option<Link>,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    events: &crate::radio::events::Sender,
) -> Result<()> {
    let (ieee, endpoint, cluster, sequence) = (
        command.ieee.clone(),
        command.endpoint,
        command.cluster,
        command.sequence,
    );
    let (tx, rx) = tokio::sync::oneshot::channel();
    events
        .send(Event::ClusterCommand {
            network,
            command,
            response: Some(tx),
            link: link.unwrap_or_default(),
        })
        .await?;
    if let Ok(Ok(crate::device_events::CommandReply::Frame { command, payload })) =
        tokio::time::timeout(Duration::from_secs(5), rx).await
    {
        write_frame(
            writer,
            &Request::ClusterResponse {
                ieee,
                endpoint,
                cluster,
                sequence,
                command,
                payload,
            },
        )
        .await?;
    }
    Ok(())
}
async fn response(
    network: Uuid,
    incoming: &mut mpsc::Receiver<Vec<u8>>,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    events: &crate::radio::events::Sender,
) -> Result<Reply> {
    loop {
        match incoming
            .recv()
            .await
            .map(|bytes| decode_reply(&bytes, events))
            .transpose()?
        {
            Some(Reply::TopologyPage { id, page }) => {
                events
                    .send(Event::TopologyPage { network, id, page })
                    .await?
            }
            Some(Reply::Reports { reports, link }) => {
                events
                    .send(Event::Reports {
                        network,
                        reports,
                        link: link.unwrap_or_default(),
                    })
                    .await?
            }
            Some(Reply::ClusterCommand { command, link }) if ota_request(&command) => {
                answer_ota(network, command, link, writer, events).await?
            }
            Some(Reply::ClusterCommand { command, link }) => {
                events
                    .send(Event::ClusterCommand {
                        network,
                        command,
                        response: None,
                        link: link.unwrap_or_default(),
                    })
                    .await?
            }
            Some(reply) => return Ok(reply),
            None => bail!("coordinator disconnected"),
        }
    }
}
async fn read_reply<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    events: &crate::radio::events::Sender,
) -> Result<Reply> {
    let bytes = read_frame_bytes(reader).await.inspect_err(|error| {
        if error.is::<FrameLimitError>() {
            events.mark_loss();
        }
    })?;
    decode_reply(&bytes, events)
}
fn decode_reply(bytes: &[u8], events: &crate::radio::events::Sender) -> Result<Reply> {
    let reply: Reply = serde_json::from_slice(bytes).inspect_err(|_| {
        events.mark_loss();
    })?;
    if matches!(&reply, Reply::TopologyPage { page, .. } if !page.valid()) {
        events.mark_loss();
        bail!("invalid topology page");
    }
    if matches!(&reply, Reply::ClusterCommand { command, .. } if !command.valid()) {
        events.mark_loss();
        bail!("invalid device command indication");
    }
    if crate::radio::events::reply_cost(&reply) > 64 * 1024 {
        events.mark_loss();
        bail!("decoded coordinator reply exceeds 64 KiB processing budget");
    }
    Ok(reply)
}
