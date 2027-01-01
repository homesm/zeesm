//! zhs: the shared APS session over the ZigbeeHostStack engine task.
use super::{
    aps::{self, Aps, Transmission, Transport},
    pairing::Pairing,
    protocol::{Failure, Manager},
};
use crate::install_code::{InstallCode, Secret};
use crate::radio::Undelivered;
use std::sync::Arc;
use tokio::{
    sync::{broadcast, mpsc, oneshot, watch},
    time::Instant,
};
use zigbee_host_stack::{DataRequest, Destination, Indication, Outcome};

pub type Session = aps::Session<Zhs>;

/// Frames the engine task publishes to the session and its observers.
#[derive(Debug)]
pub enum Frame {
    Indication(Indication),
    Left {
        ieee: u64,
    },
    /// A device already in the network rejoined, secured with the network key or receiving it
    /// again from the Trust Center; `anew` when it associated again as a new device would,
    /// having lost its network state.
    Rejoined {
        ieee: u64,
        secured: bool,
        anew: bool,
    },
    /// A joined device was heard directly in a frame it secured (a router's link status
    /// among them), with the frame's LQI; the engine reports each device once a minute.
    Heard {
        ieee: u64,
        lqi: u8,
    },
    /// A device the network held without its address (moved here from a radio that did not
    /// record it) took `short`, the address it was heard from; the session tracks it from now.
    Addressed {
        ieee: u64,
        short: u16,
    },
    /// A Green Power device frame the radio heard, with its LQI and, where the radio
    /// measured it, its RSSI in dBm.
    GreenPower {
        frame: zigbee_host_stack::gp::Gpdf,
        lqi: u8,
        rssi: Option<i8>,
    },
    /// The network moved to this channel.
    Channel(u8),
    /// The network changed on its own: it moved to another PAN identifier after a conflict,
    /// or switched to a new network key.
    NetworkChanged {
        pan_id: Option<u16>,
    },
    /// A Touchlink Inter-PAN frame the radio heard while Touchlink runs: the MAC frame and
    /// its reception.
    InterPan {
        psdu: Vec<u8>,
        lqi: u8,
        rssi: Option<i8>,
    },
}
/// A GPDF from the engine as the Green Power sink takes it: heard by the coordinator itself,
/// unchecked, with its SecurityKey sub-field.
pub fn green_power_frame(
    frame: &zigbee_host_stack::gp::Gpdf,
    lqi: u8,
    rssi: Option<i8>,
) -> super::green_power::Frame {
    super::green_power::Frame {
        source: frame.source,
        level: frame.level,
        key_type: if frame.key_bit { 4 } else { 0 },
        counter: frame.counter.unwrap_or(frame.sequence.into()),
        command: frame.command,
        payload: frame.payload.clone(),
        auto_commissioning: frame.auto_commissioning,
        rx_after_tx: frame.rx_after_tx,
        origin: super::green_power::Origin::Direct {
            mic: frame.mic.unwrap_or(0),
            key_bit: Some(frame.key_bit),
        },
        link: crate::radio::Link {
            lqi: Some(lqi),
            rssi,
        },
    }
}
pub enum Control {
    Data(DataRequest, oneshot::Sender<Outcome>),
    /// The coordinator's own association permit, in seconds.
    PermitJoin(u8, oneshot::Sender<()>),
    /// The trust center's window for devices that routers report, in seconds.
    Admit(u8, oneshot::Sender<()>),
    /// The link key one device joins with while pairing is open; the reply is false when
    /// the engine already holds as many such keys as it allows.
    InstallCode {
        ieee: u64,
        key: zigbee_host_stack::security::Key,
        reply: oneshot::Sender<bool>,
    },
    Leave {
        ieee: u64,
        rejoin: bool,
        reply: oneshot::Sender<Outcome>,
    },
    /// Move the network to another channel. `started` answers once the change is recorded
    /// durably and announced; `reply` once the coordinator moved.
    ChangeChannel {
        channel: u8,
        started: oneshot::Sender<()>,
        reply: oneshot::Sender<Outcome>,
    },
    /// Replace the network key with a new random one. `started` answers with the new key's
    /// sequence number and the devices it goes to once the update is recorded durably;
    /// `reply` once the coordinator switched.
    RotateKey {
        broadcast: bool,
        started: oneshot::Sender<(u8, usize)>,
        reply: oneshot::Sender<Outcome>,
    },
    /// The channel the radio co-processor reports, and the network's NWK update ID.
    ReadChannel(oneshot::Sender<Result<(u8, u8), String>>),
    /// Measure energy on `channels`, `period` milliseconds each, holding transmissions.
    EnergyScan {
        channels: Vec<u8>,
        period: u16,
        reply: oneshot::Sender<Result<Vec<(u8, i8)>, String>>,
    },
    /// The network's durable record as the engine holds it now.
    Snapshot(oneshot::Sender<super::zhs_state::Record>),
    /// Write the state with the latest frame counters, take the radio off the air and stop.
    Close(oneshot::Sender<Result<(), String>>),
    /// Touchlink's use of the radio (zhs_touchlink).
    InterPan(InterPanControl),
}
/// Touchlink's radio controls: the network's own transmissions wait from `Begin` until `End`
/// returned the radio to the network's channel.
pub enum InterPanControl {
    /// Enter Inter-PAN mode on the network's channel; the answer names the PAN identifier and
    /// IEEE address Inter-PAN frames come from.
    Begin(oneshot::Sender<Result<(u16, u64), String>>),
    /// Move the radio to `channel` (11-26) and confirm it reports that channel.
    Tune {
        channel: u8,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// Transmit one Inter-PAN MAC frame on the current channel and listen there afterwards.
    Send {
        psdu: Vec<u8>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// Return to the network's channel and end Inter-PAN mode. A radio that does not confirm
    /// it is set up again from the start.
    End(oneshot::Sender<Result<(), String>>),
}
pub struct Zhs {
    pub control: mpsc::Sender<Control>,
    pub frames: broadcast::Sender<Arc<Frame>>,
    pub alive: watch::Receiver<bool>,
    pub green_power: Arc<super::green_power::Sink>,
    /// The proxy side of the coordinator's Green Power Combo Basic.
    pub proxy: Arc<super::green_power_proxy::Proxy>,
}
pub fn ieee(value: u64) -> String {
    format!("0x{value:016x}")
}
fn parse_ieee(text: &str) -> Result<u64, Failure> {
    u64::from_str_radix(text.trim_start_matches("0x"), 16).map_err(Failure::rejected)
}
impl Zhs {
    /// Apply one engine control that only acknowledges.
    async fn engine(
        &self,
        control: impl FnOnce(oneshot::Sender<()>) -> Control,
        expires: Instant,
    ) -> Result<(), Failure> {
        let (reply, done) = oneshot::channel();
        tokio::time::timeout_at(expires, self.control.send(control(reply)))
            .await
            .map_err(|_| Failure::rejected("host stack queue is full"))?
            .map_err(|_| Failure::rejected("host stack stopped"))?;
        tokio::time::timeout_at(expires, done)
            .await
            .map_err(|_| Failure::unknown("host stack did not apply the window"))?
            .map_err(|_| Failure::unknown("host stack stopped"))
    }
    async fn request(&self, request: DataRequest, expires: Instant) -> Result<(), Failure> {
        // A failed delivery to one device is logged; broadcasts and groups have no one device.
        let device = match request.destination {
            Destination::Device(address) => Some(address),
            Destination::Broadcast(_) | Destination::Group(_) => None,
        };
        let log = |cause| {
            if let Some(address) = device {
                super::protocol::log_undelivered(address, cause, None);
            }
        };
        let (reply, outcome) = oneshot::channel();
        tokio::time::timeout_at(expires, self.control.send(Control::Data(request, reply)))
            .await
            .map_err(|_| Failure::rejected("host stack queue is full"))?
            .map_err(|_| Failure::rejected("host stack stopped"))?;
        match tokio::time::timeout_at(expires, outcome).await {
            Ok(Ok(Outcome::Delivered)) => Ok(()),
            Ok(Ok(Outcome::Rejected(reason))) => {
                let failure = Failure::rejected(reason);
                let cause = match reason {
                    zigbee_host_stack::NO_ROUTE => Some(Undelivered::NoRoute),
                    zigbee_host_stack::CHILD_QUEUE_FULL => Some(Undelivered::CoordinatorBusy),
                    _ => None,
                };
                Err(match cause {
                    Some(cause) => {
                        log(cause);
                        failure.because(cause)
                    }
                    None => failure,
                })
            }
            // The engine reports a missing MAC or APS acknowledgement, a busy channel and an
            // expired indirect frame alike.
            Ok(Ok(Outcome::Uncertain)) => {
                log(Undelivered::NoAck);
                Err(Failure::unknown("delivery was not acknowledged").because(Undelivered::NoAck))
            }
            Ok(Err(_)) => Err(Failure::unknown("host stack stopped during delivery")),
            Err(_) => Err(Failure::unknown("delivery deadline elapsed")),
        }
    }
    /// Send one control and wait for its answer; neither changes anything at the radio
    /// before it is sent, so a full queue or a stopped engine is a plain refusal.
    pub(super) async fn ask<T>(
        &self,
        control: impl FnOnce(oneshot::Sender<T>) -> Control,
        expires: Instant,
    ) -> Result<T, Failure> {
        let (reply, answer) = oneshot::channel();
        tokio::time::timeout_at(expires, self.control.send(control(reply)))
            .await
            .map_err(|_| Failure::rejected("host stack queue is full"))?
            .map_err(|_| Failure::rejected("host stack stopped"))?;
        tokio::time::timeout_at(expires, answer)
            .await
            .map_err(|_| Failure::unknown("host stack did not answer in time"))?
            .map_err(|_| Failure::unknown("host stack stopped"))
    }
    /// Measure every Zigbee channel with the network running: the radio leaves the network's
    /// channel for the scan time and transmissions wait until it is back.
    pub async fn energy_scan(
        &self,
        duration: u8,
        expires: Instant,
    ) -> Result<Vec<(u8, crate::channel_scan::Reading)>, Failure> {
        let period = scan_period(duration);
        let readings = self
            .ask(
                |reply| Control::EnergyScan {
                    channels: (11..=26).collect(),
                    period,
                    reply,
                },
                expires,
            )
            .await?
            .map_err(Failure::rejected)?;
        Ok(readings
            .into_iter()
            .map(|(c, rssi)| (c, crate::channel_scan::Reading::Rssi(rssi)))
            .collect())
    }
}
/// Milliseconds per channel for an IEEE 802.15.4 scan-duration exponent: (2^n + 1) base
/// superframes of 15.36 ms, rounded up.
pub fn scan_period(duration: u8) -> u16 {
    (((1u64 << duration) + 1) * 15_360).div_ceil(1_000) as u16
}
impl Transport for Zhs {
    type Frame = Frame;
    fn name(&self) -> &'static str {
        "zhs"
    }
    /// The engine tracks each delivery separately, buffering at most eight frames per sleeping
    /// child.
    fn concurrency(&self) -> usize {
        8
    }
    fn subscribe(&self) -> broadcast::Receiver<Arc<Frame>> {
        self.frames.subscribe()
    }
    fn health(&self) -> watch::Receiver<bool> {
        self.alive.clone()
    }
    fn incoming(&self, frame: &Frame) -> anyhow::Result<Option<Aps>> {
        let Frame::Indication(i) = frame else {
            return Ok(None);
        };
        let Some(source) = i.source_ieee else {
            return Ok(None);
        };
        Ok(Some(Aps {
            ieee: ieee(source),
            address: i.source,
            source: i.source_endpoint,
            destination: i.destination_endpoint,
            cluster: i.cluster,
            profile: i.profile,
            unicast: !i.broadcast && i.group.is_none(),
            payload: i.payload.clone(),
            // The radio co-processor's LQI of the last hop; the engine does not pass RSSI on.
            link: crate::radio::Link {
                lqi: Some(i.lqi),
                rssi: None,
            },
            secured: Some(i.secured),
        }))
    }
    async fn transmit(&self, r: Transmission, expires: Instant) -> Result<(), Failure> {
        if r.address >= 0xfff8 {
            return Err(Failure::rejected("unicast destination required"));
        }
        let _ = parse_ieee(&r.ieee)?;
        // ZDO uses endpoint 0 at both ends; application frames come from endpoint 1.
        let source_endpoint = if r.profile == 0 { 0 } else { 1 };
        self.request(
            DataRequest {
                handle: 0,
                destination: Destination::Device(r.address),
                profile: r.profile,
                cluster: r.cluster,
                source_endpoint,
                destination_endpoint: r.endpoint,
                payload: r.payload,
                ack: true,
                secured: r.aps_security,
                alias: None,
                radius: None,
            },
            expires,
        )
        .await
    }
    async fn broadcast(
        &self,
        address: u16,
        cluster: u16,
        payload: Vec<u8>,
        expires: Instant,
    ) -> Result<(), Failure> {
        self.request(
            DataRequest {
                handle: 0,
                destination: Destination::Broadcast(address),
                profile: 0,
                cluster,
                source_endpoint: 0,
                destination_endpoint: 0,
                payload,
                ack: false,
                secured: false,
                alias: None,
                radius: None,
            },
            expires,
        )
        .await
    }
    /// The channel the radio co-processor reports and the network's NWK update ID.
    async fn network_channel(&self, expires: Instant) -> Result<(u8, Option<u8>), Failure> {
        let (channel, update_id) = self
            .ask(Control::ReadChannel, expires)
            .await?
            .map_err(Failure::rejected)?;
        Ok((channel, Some(update_id)))
    }
}
impl Zhs {
    /// Send one frame of the Green Power proxy (`green_power_proxy`), without APS
    /// acknowledgement: a Green Power cluster frame between Green Power endpoints, or a
    /// Device_annce for a GPD alias between ZDO endpoints.
    pub async fn green_power_forward(
        &self,
        transmission: super::green_power_proxy::Transmission,
        expires: Instant,
    ) -> Result<(), Failure> {
        use super::green_power_proxy::{Content, Destination as To};
        let destination = match transmission.destination {
            To::Unicast(short) => Destination::Device(short),
            To::Group(group) => Destination::Group(group),
            To::Broadcast => Destination::Broadcast(0xfffd),
        };
        let (profile, cluster, endpoint, payload) = match transmission.content {
            Content::Cluster(zcl) => (
                crate::green_power::PROFILE,
                crate::green_power::CLUSTER,
                crate::green_power::ENDPOINT,
                zcl,
            ),
            Content::DeviceAnnounce(body) => (0, 0x0013, 0, body),
        };
        self.request(
            DataRequest {
                handle: 0,
                destination,
                profile,
                cluster,
                source_endpoint: endpoint,
                destination_endpoint: endpoint,
                payload,
                ack: false,
                secured: false,
                alias: transmission
                    .alias
                    .map(|(source, sequence)| zigbee_host_stack::Alias { source, sequence }),
                radius: transmission.radius,
            },
            expires,
        )
        .await
    }
}
impl super::green_power::Radio for Zhs {
    /// An APS broadcast from the Green Power endpoint to endpoint 242 of every RxOnWhenIdle
    /// device, without acknowledgement.
    async fn green_power_broadcast(&self, zcl: Vec<u8>, expires: Instant) -> Result<(), Failure> {
        self.request(
            DataRequest {
                handle: 0,
                destination: Destination::Broadcast(0xfffd),
                profile: crate::green_power::PROFILE,
                cluster: crate::green_power::CLUSTER,
                source_endpoint: crate::green_power::ENDPOINT,
                destination_endpoint: crate::green_power::ENDPOINT,
                payload: zcl,
                ack: false,
                secured: false,
                alias: None,
                radius: None,
            },
            expires,
        )
        .await
    }
}
impl Pairing for Session {
    fn green_power(&self, seconds: u8) {
        self.link.green_power.set_commissioning(seconds);
    }
    /// The engine's own association permit on the coordinator.
    async fn local_window(&self, seconds: u8, expires: Instant) -> Result<(), Failure> {
        self.link
            .engine(|reply| Control::PermitJoin(seconds, reply), expires)
            .await
    }
    /// The engine's trust center admits devices that routers report only while open.
    async fn trust_center(&self, seconds: u8, expires: Instant) -> Result<(), Failure> {
        self.link
            .engine(|reply| Control::Admit(seconds, reply), expires)
            .await
    }
    /// The host derives the link key from the install code (AES-MMO over the code and its
    /// CRC); the engine sends that device's network key under it while pairing is open.
    async fn install_code(&self, code: &InstallCode, expires: Instant) -> Result<(), Failure> {
        let key = match &code.secret {
            Secret::Code(bytes) => zigbee_host_stack::security::install_code_key(bytes),
            Secret::Key(key) => **key,
        };
        let (reply, added) = oneshot::channel();
        let control = Control::InstallCode {
            ieee: code.ieee,
            key,
            reply,
        };
        tokio::time::timeout_at(expires, self.link.control.send(control))
            .await
            .map_err(|_| Failure::rejected("host stack queue is full"))?
            .map_err(|_| Failure::rejected("host stack stopped"))?;
        match tokio::time::timeout_at(expires, added).await {
            Ok(Ok(true)) => Ok(()),
            Ok(Ok(false)) => Err(Failure::rejected(
                "The host stack holds too many install codes for this pairing window.",
            )),
            _ => Err(Failure::unknown("host stack did not answer")),
        }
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
                Ok(json!({"source":"zhs","known_devices":self.devices.lock().unwrap().len()}))
            }
            "network.channel.set" => self.move_to_channel(command).await,
            "network.key.rotate" => self.rotate_key(command).await,
            action if crate::touchlink::ACTIONS.contains(&action) => {
                // Device exchanges wait while the radio is off the network's channel; the radio
                // task holds the engine's own transmissions.
                let _pause = self.pause(command.deadline).await?;
                let radio = super::zhs_touchlink::Radio::new(&self.link);
                super::touchlink::execute(&radio, command, self.network, &self.events).await
            }
            crate::channel_scan::ACTION => {
                let duration = crate::channel_scan::duration(&command.request.arguments)
                    .map_err(Failure::rejected)?;
                let (current, _) = self.link.network_channel(command.deadline).await?;
                // A failed scan changes nothing, so its outcome is a plain failure.
                let readings = self.link.energy_scan(duration, command.deadline).await?;
                Ok(crate::channel_scan::report(
                    "zhs",
                    &readings,
                    Some(current),
                    duration,
                ))
            }
            _ => Manager::new(self).execute(command).await,
        }
    }
    /// Move the network: the engine records the change durably, announces it with
    /// Mgmt_NWK_Update_req broadcasts and moves; the radio co-processor then reports the
    /// channel it is on.
    async fn move_to_channel(
        &self,
        command: &crate::radio::Command,
    ) -> Result<serde_json::Value, Failure> {
        use serde_json::json;
        let channel = command.request.arguments["channel"]
            .as_u64()
            .filter(|c| (11..=26).contains(c))
            .ok_or_else(|| Failure::rejected("channel must be 11..26"))?
            as u8;
        let expires = command.deadline;
        let (previous, update_id) = self.link.network_channel(expires).await?;
        if previous == channel {
            return Ok(
                json!({"previous_channel":previous,"channel":channel,"nwk_update_id":update_id,"broadcasts":0,"verified":true,"source":"zhs"}),
            );
        }
        let (started, begun) = oneshot::channel();
        let (reply, outcome) = oneshot::channel();
        tokio::time::timeout_at(
            expires,
            self.link.control.send(Control::ChangeChannel {
                channel,
                started,
                reply,
            }),
        )
        .await
        .map_err(|_| Failure::rejected("host stack queue is full"))?
        .map_err(|_| Failure::rejected("host stack stopped"))?;
        match tokio::time::timeout_at(expires, begun).await {
            Ok(Ok(())) => {
                // The recorded change completes even after a restart: not replayable.
                self.events
                    .send(crate::radio::Event::Transmitted {
                        id: command.id,
                        network: self.network,
                    })
                    .await
                    .map_err(Failure::unknown)?;
            }
            // Refused before anything was recorded: the outcome says why.
            Ok(Err(_)) => {}
            Err(_) => {
                return Err(Failure::unknown(
                    "host stack did not start the channel change",
                ));
            }
        }
        match tokio::time::timeout_at(expires, outcome).await {
            Ok(Ok(Outcome::Delivered)) => {}
            Ok(Ok(Outcome::Rejected(reason))) => return Err(Failure::rejected(reason)),
            Ok(Ok(Outcome::Uncertain)) | Ok(Err(_)) => {
                return Err(Failure::unknown(
                    "host stack stopped during the channel change; it completes when the network starts again",
                ));
            }
            Err(_) => {
                return Err(Failure::unknown(
                    "the channel change was still being announced at the deadline",
                ));
            }
        }
        let (observed, observed_id) = self
            .link
            .network_channel(expires)
            .await
            .map_err(|e| Failure::unknown(e.message))?;
        if observed != channel {
            return Err(Failure::unknown(format!(
                "the radio co-processor still reports channel {observed} after the change"
            )));
        }
        Ok(
            json!({"previous_channel":previous,"channel":observed,"nwk_update_id":observed_id,"broadcasts":zigbee_host_stack::engine::CHANNEL_BROADCASTS,"verified":true,"rejoin_impact":super::channel::impact(),"source":"zhs"}),
        )
    }
    /// Replace the network key: the engine records the update durably, sends the new key to
    /// every device, announces the switch and switches. The key itself never leaves the radio
    /// task.
    async fn rotate_key(
        &self,
        command: &crate::radio::Command,
    ) -> Result<serde_json::Value, Failure> {
        use serde_json::json;
        let broadcast = command.request.arguments["broadcast"]
            .as_bool()
            .unwrap_or(false);
        let expires = command.deadline;
        let (started, begun) = oneshot::channel();
        let (reply, outcome) = oneshot::channel();
        tokio::time::timeout_at(
            expires,
            self.link.control.send(Control::RotateKey {
                broadcast,
                started,
                reply,
            }),
        )
        .await
        .map_err(|_| Failure::rejected("host stack queue is full"))?
        .map_err(|_| Failure::rejected("host stack stopped"))?;
        let (sequence, devices) = match tokio::time::timeout_at(expires, begun).await {
            Ok(Ok(started)) => {
                // The recorded update completes even after a restart: not replayable.
                self.events
                    .send(crate::radio::Event::Transmitted {
                        id: command.id,
                        network: self.network,
                    })
                    .await
                    .map_err(Failure::unknown)?;
                started
            }
            // Refused before anything was recorded: the outcome says why.
            Ok(Err(_)) => {
                return match tokio::time::timeout_at(expires, outcome).await {
                    Ok(Ok(Outcome::Rejected(reason))) => Err(Failure::rejected(reason)),
                    _ => Err(Failure::unknown("host stack did not start the key update")),
                };
            }
            Err(_) => {
                return Err(Failure::unknown("host stack did not start the key update"));
            }
        };
        match tokio::time::timeout_at(expires, outcome).await {
            Ok(Ok(Outcome::Delivered)) => Ok(json!({
                "key_sequence": sequence,
                "previous_key_sequence": sequence.wrapping_sub(1),
                "devices": devices,
                "distribution": if broadcast { "broadcast" } else { "unicast" },
                "switch_broadcasts": zigbee_host_stack::engine::SWITCH_BROADCASTS,
                "source": "zhs",
            })),
            Ok(Ok(Outcome::Rejected(reason))) => Err(Failure::rejected(reason)),
            Ok(Ok(Outcome::Uncertain)) | Ok(Err(_)) => Err(Failure::unknown(
                "host stack stopped during the key update; it completes when the network starts again",
            )),
            Err(_) => Err(Failure::unknown(
                "the key update was still in progress at the deadline; it completes on its own",
            )),
        }
    }
    /// Ask a device to leave through the NWK Leave command.
    pub async fn leave(&self, address: u64, rejoin: bool, expires: Instant) -> Result<(), Failure> {
        let (reply, outcome) = oneshot::channel();
        self.link
            .control
            .send(Control::Leave {
                ieee: address,
                rejoin,
                reply,
            })
            .await
            .map_err(|_| Failure::rejected("host stack stopped"))?;
        match tokio::time::timeout_at(expires, outcome).await {
            Ok(Ok(Outcome::Delivered)) => Ok(()),
            Ok(Ok(Outcome::Rejected(r))) => Err(Failure::rejected(r)),
            _ => Err(Failure::unknown("leave delivery uncertain")),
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
    fn indications_carry_the_radio_co_processor_lqi_without_rssi() {
        let (control, _) = mpsc::channel(1);
        let (frames, _) = broadcast::channel(1);
        let (_alive, alive) = watch::channel(true);
        let zhs = Zhs {
            control,
            frames,
            alive,
            green_power: crate::backends::green_power::Sink::volatile(uuid::Uuid::nil(), 1, 1, 15),
            proxy: crate::backends::green_power_proxy::Proxy::volatile(),
        };
        let frame = Frame::Indication(Indication {
            source: 0x1234,
            source_ieee: Some(0x00124b0000000001),
            group: None,
            broadcast: false,
            profile: 0x0104,
            cluster: 6,
            source_endpoint: 1,
            destination_endpoint: 1,
            payload: vec![0x18, 7, 0x0a, 0, 0, 0x10, 1],
            lqi: 188,
            secured: true,
        });
        let aps = zhs.incoming(&frame).unwrap().unwrap();
        assert_eq!(aps.ieee, "0x00124b0000000001");
        assert_eq!(aps.secured, Some(true));
        assert_eq!(
            aps.link,
            crate::radio::Link {
                lqi: Some(188),
                rssi: None,
            }
        );
    }
}
