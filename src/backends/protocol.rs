//! Shared Zigbee management; radio backends own transport and transaction correlation.
use super::zcl;
use crate::radio::{Command, Descriptor, Undelivered};
use serde_json::{Value, json};
use tokio::time::Instant;
use uuid::Uuid;
/// Whether a network address can be a device's. 0x0000 is the coordinator's own: requests it
/// answers itself (its own neighbor table, which the network map reads) come back from that
/// address and its IEEE address. 0xfff8-0xffff are broadcast and reserved addresses.
pub const fn device_address(address: u16) -> bool {
    address != 0 && address < 0xfff8
}
#[derive(Debug)]
pub struct Failure {
    pub uncertain: bool,
    pub message: String,
    /// A specific error code for the operation; otherwise the generic coordinator code.
    pub code: Option<&'static str>,
    /// The status byte with which the device refused the request: a ZCL Default Response's
    /// or a ZDO response's.
    pub status: Option<u8>,
    /// Why the frame was not delivered, where the coordinator or driver says.
    pub cause: Option<Undelivered>,
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.message.fmt(f)
    }
}
impl std::error::Error for Failure {}
impl Failure {
    pub fn unknown(e: impl std::fmt::Display) -> Self {
        Self {
            uncertain: true,
            message: e.to_string(),
            code: None,
            status: None,
            cause: None,
        }
    }
    pub fn rejected(e: impl std::fmt::Display) -> Self {
        Self {
            uncertain: false,
            message: e.to_string(),
            code: None,
            status: None,
            cause: None,
        }
    }
    /// A wait for the device's answer after the coordinator confirmed delivery: an elapsed
    /// deadline means the device did not answer.
    pub fn answer(e: anyhow::Error) -> Self {
        let elapsed = e.is::<tokio::time::error::Elapsed>();
        let failure = Self::unknown(&e);
        if elapsed {
            failure.because(Undelivered::NoResponse)
        } else {
            failure
        }
    }
    pub fn because(mut self, cause: Undelivered) -> Self {
        self.cause = Some(cause);
        self
    }
    pub fn with_code(mut self, code: &'static str) -> Self {
        self.code = Some(code);
        self
    }
    pub fn with_status(mut self, status: u8) -> Self {
        self.status = Some(status);
        self
    }
}
/// A coordinator's delivery status as its firmware names it, `MAC_NO_ACK (0xe9)`, or the bare
/// value where the name is unknown ([`super::status_names`]).
pub struct CoordinatorStatus {
    pub value: u32,
    pub name: Option<&'static str>,
}
impl std::fmt::Display for CoordinatorStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(name) = self.name {
            write!(f, "{name} ")?;
        }
        if self.value > 0xff {
            write!(f, "(0x{:04x})", self.value)
        } else {
            write!(f, "(0x{:02x})", self.value)
        }
    }
}
/// Logs a frame to a device that the coordinator did not deliver: zeesm's cause and the
/// coordinator's own status where it reports one, so the log says what the firmware said. A
/// coordinator without room for the frame and a busy channel are warnings; a device that did
/// not acknowledge, could not be routed to or did not collect its frame is information. The
/// network's span names the network.
pub fn log_undelivered(address: u16, cause: Undelivered, status: Option<CoordinatorStatus>) {
    let cause_name = match cause {
        Undelivered::NoAck => "no_ack",
        Undelivered::ChannelBusy => "channel_busy",
        Undelivered::NoRoute => "no_route",
        Undelivered::NoResponse => "no_response",
        Undelivered::Expired => "expired",
        Undelivered::CoordinatorBusy => "coordinator_busy",
        Undelivered::Other => "other",
    };
    let status = status.map_or_else(|| "not reported".to_owned(), |s| s.to_string());
    let device = format_args!("0x{address:04x}");
    if matches!(
        cause,
        Undelivered::CoordinatorBusy | Undelivered::ChannelBusy
    ) {
        tracing::warn!(%device, cause = %cause_name, %status, "coordinator did not deliver a frame");
    } else {
        tracing::info!(%device, cause = %cause_name, %status, "coordinator did not deliver a frame");
    }
}
/// The cause of a failed APSDE-DATA confirmation under the Zigbee specification's status
/// values (APS 0xA0-0xB0, NWK 0xC1-0xD3, MAC 0xE0-0xF4), which deCONZ and ESP Zigbee report.
pub fn standard_cause(status: u8) -> Undelivered {
    match status {
        // APS NO_ACK, MAC NO_ACK.
        0xa7 | 0xe9 => Undelivered::NoAck,
        // MAC CHANNEL_ACCESS_FAILURE.
        0xe1 => Undelivered::ChannelBusy,
        // NWK ROUTE_DISCOVERY_FAILED, ROUTE_ERROR.
        0xd0 | 0xd1 => Undelivered::NoRoute,
        // MAC TRANSACTION_EXPIRED.
        0xf0 => Undelivered::Expired,
        // APS TABLE_FULL, NWK NEIGHBOR_TABLE_FULL, BT_TABLE_FULL, FRAME_NOT_BUFFERED,
        // MAC TRANSACTION_OVERFLOW.
        0xae | 0xc7 | 0xd2 | 0xd3 | 0xf1 => Undelivered::CoordinatorBusy,
        _ => Undelivered::Other,
    }
}

pub struct ZdoRequest {
    /// Explicit source for bounded topology reads, without manufacturing an interviewed device.
    pub ieee: Option<String>,
    pub address: u16,
    pub cluster: u16,
    pub payload: Vec<u8>,
}
/// Identify's IdentifyTime, which every Identify server holds: what a value read asks of a
/// device without any value the gateway interprets, so the read still reaches the device and
/// its reply proves it reachable (a router that only identifies itself).
const IDENTIFY: u16 = 3;
const IDENTIFY_TIME: &[u16] = &[0];
/// Level Control's level of a light that keeps it in 0xF000 (0-1000).
const TUYA_LEVEL_READ: &[u16] = &[crate::vendor::TUYA_LEVEL_ATTRIBUTE];
/// How an interviewed device's light takes its level (`crate::vendor::LIGHT_*`): as its
/// manufacturer table entry says, and On first for IKEA's KAJPLATS bulbs. A KAJPLATS E27 WS
/// globe 470lm on Z-Stack (2026-10-22) acknowledged Move to Level with On/Off from off but
/// stayed off when the level did not change, and when a colour command followed at once; with
/// On first it switched on in both cases, and On followed at once by colour worked as well.
pub fn light(descriptor: &Descriptor) -> u8 {
    if crate::vendor_ikea::kajplats(&descriptor.model) {
        return crate::vendor::LIGHT_ON_FIRST;
    }
    crate::vendor::matching(&descriptor.manufacturer, &descriptor.model)
        .map_or(crate::vendor::LIGHT_STANDARD, |v| v.light())
}
/// The attributes a value read asks of a cluster: the standard ones the gateway interprets,
/// with Level Control's 0xF000 instead of Current Level for a light that keeps its level there.
fn read_attributes(cluster: u16, light: u8) -> Option<&'static [u16]> {
    if cluster == 8 && light == crate::vendor::LIGHT_TUYA_LEVEL {
        return Some(TUYA_LEVEL_READ);
    }
    zcl::standard_attributes(cluster)
}
/// The clusters a value read asks on endpoints with these input clusters, with their
/// attributes: those with attributes the gateway interprets or, when there is none,
/// Identify's IdentifyTime where Identify is listed.
fn value_reads(input_clusters: &[u16], light: u8) -> Vec<(u16, &'static [u16])> {
    let reads: Vec<(u16, &'static [u16])> = input_clusters
        .iter()
        .filter_map(|c| read_attributes(*c, light).map(|attributes| (*c, attributes)))
        .collect();
    if reads.is_empty() && input_clusters.contains(&IDENTIFY) {
        return vec![(IDENTIFY, IDENTIFY_TIME)];
    }
    reads
}
/// The settings the interview found the device answers (`crate::zcl_semantic::SETTINGS`),
/// read with its values so their state is current.
fn setting_reads(descriptor: &Descriptor) -> Vec<(u8, u16, &'static [u16])> {
    descriptor
        .interview_attributes
        .iter()
        .filter_map(|f| {
            let s = crate::zcl_semantic::setting(f.cluster, f.attribute)?;
            let p = s.properties.iter().find(|p| p.attribute == f.attribute)?;
            Some((f.endpoint, f.cluster, std::slice::from_ref(&p.attribute)))
        })
        .collect()
}
/// ZDO payloads omit the transaction sequence; replies start with the ZDO status byte.
/// Read the standard attributes of every input cluster that has them, so the gateway's
/// values are current; the replies reach it as reports. A device with none of them has
/// Identify's IdentifyTime read on its first endpoint that lists Identify, so a router
/// without interpreted values is still checked at attach. A device that does not answer is
/// left to availability.
pub async fn read_values<S: NetworkSession>(
    session: &S,
    address: u16,
    descriptor: &Descriptor,
    deadline: fn() -> Instant,
) {
    let endpoints = descriptor.endpoints();
    let light = light(descriptor);
    let mut reads: Vec<(u8, u16, &'static [u16])> = endpoints
        .iter()
        .flat_map(|e| {
            e.input_clusters
                .iter()
                .filter_map(move |c| read_attributes(*c, light).map(|a| (e.id, *c, a)))
        })
        .collect();
    reads.extend(setting_reads(descriptor));
    if reads.is_empty()
        && let Some(endpoint) = endpoints
            .iter()
            .find(|e| e.input_clusters.contains(&IDENTIFY))
    {
        reads.push((endpoint.id, IDENTIFY, IDENTIFY_TIME));
    }
    for (endpoint, cluster, attributes) in reads {
        let _ = session
            .exchange(
                address,
                endpoint,
                cluster,
                |seq| zcl::read_request(seq, attributes),
                deadline(),
                None,
            )
            .await;
    }
}
pub trait NetworkSession: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn network_id(&self) -> Uuid;
    fn events(&self) -> &crate::radio::events::Sender;
    fn device(&self, ieee: &str) -> Result<(u16, Descriptor), Failure>;
    fn interviewed(&self, address: u16, descriptor: Descriptor) -> Result<(), Failure>;
    /// Track (or, with `present` false, forget) an undescribed device at `address` so an
    /// explicit interview can reach a device whose join interview failed.
    fn undescribed(&self, address: u16, ieee: &str, present: bool) -> Result<(), Failure>;
    fn exchange(
        &self,
        address: u16,
        endpoint: u8,
        cluster: u16,
        build: impl FnOnce(u8) -> Vec<u8> + Send,
        expires: Instant,
        operation: Option<Uuid>,
    ) -> impl std::future::Future<Output = Result<zcl::Packet, Failure>> + Send;
    fn zdo_request(
        &self,
        request: ZdoRequest,
        expires: Instant,
    ) -> impl std::future::Future<Output = Result<Vec<u8>, Failure>> + Send;
    /// Broadcast one ZDO request to `address` (0xFFFC routers, 0xFFFD receivers, 0xFFFF
    /// everyone); devices do not answer broadcast requests.
    fn zdo_broadcast(
        &self,
        address: u16,
        cluster: u16,
        payload: Vec<u8>,
        expires: Instant,
    ) -> impl std::future::Future<Output = Result<(), Failure>> + Send;
    /// Transmit one ZCL frame that expects no correlated response (Image Notify).
    fn notify(
        &self,
        address: u16,
        endpoint: u8,
        cluster: u16,
        build: impl FnOnce(u8) -> Vec<u8> + Send,
        expires: Instant,
    ) -> impl std::future::Future<Output = Result<(), Failure>> + Send;
}
pub struct Manager<'a, T: NetworkSession> {
    backend: &'a T,
}
impl<T: NetworkSession> std::ops::Deref for Manager<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.backend
    }
}
impl<'a, T: NetworkSession> Manager<'a, T> {
    pub fn new(backend: &'a T) -> Self {
        Self { backend }
    }
    pub async fn execute(&self, command: &Command) -> Result<Value, Failure> {
        let action = command.request.action.as_str();
        let arguments = &command.request.arguments;
        match action {
            "network.map.scan" => self.topology_scan(command).await,
            "device.ota.update" => {
                let ieee = command
                    .ieee
                    .as_deref()
                    .ok_or_else(|| Failure::rejected("missing device address"))?;
                let (address, descriptor) = self.device(ieee)?;
                // Image Notify, server to client, default response disabled.
                self.notify(
                    address,
                    command.endpoint.unwrap_or(descriptor.endpoint),
                    crate::ota::CLUSTER,
                    |sequence| {
                        let mut frame = vec![0x19, sequence, 0x00];
                        frame.extend(crate::ota::notify_payload());
                        frame
                    },
                    command.deadline,
                )
                .await?;
                Ok(json!({"source":self.backend_name(),"image_notify":"transmitted"}))
            }
            // Fast Poll Stop after a firmware update that asked the device to poll fast: Poll
            // Control, client to server, default response disabled, no payload.
            crate::ota::FAST_POLL_STOP => {
                let ieee = command
                    .ieee
                    .as_deref()
                    .ok_or_else(|| Failure::rejected("missing device address"))?;
                let (address, descriptor) = self.device(ieee)?;
                self.notify(
                    address,
                    command.endpoint.unwrap_or(descriptor.endpoint),
                    super::indication::POLL_CONTROL,
                    |sequence| vec![0x11, sequence, 0x01],
                    command.deadline,
                )
                .await?;
                Ok(json!({"source":self.backend_name(),"fast_poll_stop":"transmitted"}))
            }
            // The rest of an Image Page: Image Block Responses under the page request's
            // sequence number, spaced as the device asked (at least the background share).
            "device.ota.page" => {
                let ieee = command
                    .ieee
                    .as_deref()
                    .ok_or_else(|| Failure::rejected("missing device address"))?;
                let (address, descriptor) = self.device(ieee)?;
                let (sequence, spacing, blocks) = crate::ota::page_arguments(arguments)
                    .map_err(|e| Failure::rejected(format!("{e:#}")))?;
                for (i, block) in blocks.into_iter().enumerate() {
                    if i > 0 {
                        tokio::time::sleep(spacing).await;
                    }
                    self.notify(
                        address,
                        command.endpoint.unwrap_or(descriptor.endpoint),
                        crate::ota::CLUSTER,
                        |_| {
                            let mut frame = vec![0x19, sequence, 0x05];
                            frame.extend(block);
                            frame
                        },
                        command.deadline,
                    )
                    .await?;
                }
                Ok(json!({"source":self.backend_name(),"image_page":"transmitted"}))
            }
            "device.leave" => {
                let ieee = command
                    .ieee
                    .as_deref()
                    .ok_or_else(|| Failure::rejected("missing device address"))?;
                let (address, _) = self.device(ieee)?;
                let value = u64::from_str_radix(ieee.trim_start_matches("0x"), 16)
                    .map_err(Failure::rejected)?;
                let mut payload = value.to_le_bytes().to_vec();
                payload.push(
                    if arguments["remove_children"] == true {
                        0x40
                    } else {
                        0
                    } | if arguments["rejoin"] == true { 0x80 } else { 0 },
                );
                let reply = self
                    .zdo_request(
                        ZdoRequest {
                            ieee: None,
                            address,
                            cluster: 0x34,
                            payload,
                        },
                        command.deadline,
                    )
                    .await?;
                if reply != [0] {
                    return Err(Failure::unknown("invalid network-leave response"));
                }
                Ok(
                    json!({"source":self.backend_name(),"leave_requested":true,"device_response":"accepted",
                    "departure_observed":false,"local_record_retained":true,"rejoin":arguments["rejoin"]==true}),
                )
            }
            "device.interview" => {
                let ieee = command
                    .ieee
                    .as_deref()
                    .ok_or_else(|| Failure::rejected("missing device address"))?;
                // A device whose join interview failed has no described entry; the gateway
                // supplies the address it joined with.
                let (address, adopted) = match self.device(ieee) {
                    Ok((address, _)) => (address, false),
                    Err(error) => {
                        let address = command.address.ok_or(error)?;
                        self.undescribed(address, ieee, true)?;
                        (address, true)
                    }
                };
                let descriptor = match self
                    .interview_until(address, ieee.into(), command.deadline, Some(command.id))
                    .await
                {
                    Ok(descriptor) => descriptor,
                    Err(error) => {
                        if adopted {
                            self.undescribed(address, ieee, false)?;
                        }
                        return Err(Failure::rejected(error));
                    }
                };
                self.interviewed(address, descriptor.clone())?;
                Ok(
                    json!({"source":self.backend_name(),"descriptor":descriptor,"confirmation":"interview_responses"}),
                )
            }
            "reporting.configure" | "reporting.read" => self.reporting_command(command).await,
            // The OTA client attribute read of a firmware check or a version read is a generic
            // client-side read.
            "zcl.read" | "zcl.write" | "zcl.command" | "device.identify" | "device.ota.check" => {
                self.generic_command(command).await
            }
            "tuya.set"
            | "tuya.query"
            | "vendor.set"
            | "vendor.read"
            | "device.support.discover" => self.generic_command(command).await,
            action if crate::zcl_semantic::action(action).is_some() => {
                self.generic_command(command).await
            }
            "scene.store" | "scene.read" | "scene.recall" | "scene.remove" => {
                self.scene_command(command).await
            }
            "binding.set" | "binding.read" | "binding.remove" => {
                self.binding_command(command).await
            }
            crate::reconcile::ACTION => self.reconcile_command(command).await,
            "group.create"
            | "group.members.set"
            | "group.read"
            | "group.remove"
            | "group.switch.set"
            | "group.level.set"
            | "group.color.xy.set"
            | "group.color.hs.set"
            | "group.color.temperature.set" => self.group_command(command).await,
            "device.refresh" => {
                let (address, descriptor) = self.device(
                    command
                        .ieee
                        .as_deref()
                        .ok_or_else(|| Failure::rejected("missing device address"))?,
                )?;
                let light = light(&descriptor);
                let mut reads: Vec<(u8, u16, &'static [u16])> = descriptor
                    .endpoints()
                    .iter()
                    .flat_map(|e| {
                        value_reads(&e.input_clusters, light)
                            .into_iter()
                            .map(move |(cluster, attributes)| (e.id, cluster, attributes))
                    })
                    .collect();
                reads.extend(setting_reads(&descriptor));
                if reads.is_empty() {
                    return Err(Failure::rejected("the device has no readable value"));
                }
                // Every cluster is read; the outcome rests on those that answered.
                let (mut answered, mut last) = (0usize, None);
                for (endpoint, cluster, attributes) in &reads {
                    match self
                        .exchange(
                            address,
                            *endpoint,
                            *cluster,
                            |seq| zcl::read_request(seq, attributes),
                            command.deadline,
                            Some(command.id),
                        )
                        .await
                    {
                        Ok(_) => answered += 1,
                        Err(error) => last = Some(error),
                    }
                }
                match last {
                    Some(error) if answered == 0 => Err(error),
                    _ => Ok(
                        json!({"source":self.backend_name(),"reads":reads.len(),"answered":answered}),
                    ),
                }
            }
            "switch.set"
            | "switch.toggle"
            | "level.set"
            | "device.read"
            | "color.xy.set"
            | "color.hs.set"
            | "color.temperature.set" => {
                let (address, descriptor) = self.device(
                    command
                        .ieee
                        .as_deref()
                        .ok_or_else(|| Failure::rejected("missing device address"))?,
                )?;
                let endpoint = command
                    .endpoint
                    .ok_or_else(|| Failure::rejected("missing endpoint"))?;
                if action == "device.read" {
                    let ep = descriptor
                        .endpoints()
                        .into_iter()
                        .find(|e| e.id == endpoint)
                        .ok_or_else(|| Failure::rejected("endpoint missing"))?;
                    let mut reads = value_reads(&ep.input_clusters, light(&descriptor));
                    reads.extend(
                        setting_reads(&descriptor)
                            .into_iter()
                            .filter(|(e, _, _)| *e == endpoint)
                            .map(|(_, cluster, attributes)| (cluster, attributes)),
                    );
                    // A read that asks nothing would claim a device it never reached.
                    if reads.is_empty() {
                        return Err(Failure::rejected("the endpoint has no readable value"));
                    }
                    for (cluster, attributes) in reads {
                        let packet = self
                            .exchange(
                                address,
                                endpoint,
                                cluster,
                                |seq| zcl::read_request(seq, attributes),
                                command.deadline,
                                Some(command.id),
                            )
                            .await?;
                        if !zcl::attributes(&packet)
                            .map_err(Failure::unknown)?
                            .iter()
                            .any(|(id, v)| attributes.contains(id) && !v.is_null())
                        {
                            return Err(Failure::rejected("requested attribute unavailable"));
                        }
                    }
                } else if crate::color::required_capability(action).is_some()
                    || action == "level.set"
                {
                    if action == "color.temperature.set" {
                        check_temperature(&descriptor, endpoint, arguments)?;
                    }
                    let (frames, set) = if action == "level.set" {
                        (level_frames(arguments, light(&descriptor))?, 8)
                    } else {
                        (vec![light_command(action, arguments)?], 0x0300)
                    };
                    for (cluster, payload) in frames {
                        self.exchange(
                            address,
                            endpoint,
                            cluster,
                            |seq| {
                                let mut p = vec![1, seq];
                                p.extend(payload);
                                p
                            },
                            command.deadline,
                            Some(command.id),
                        )
                        .await?;
                    }
                    // KAJPLATS bulbs report On/Off after a command but not the level or colour
                    // it set (hardware, 2026-10-22), so the cluster is read back: the answer
                    // reaches the state as a report. Not after a transition, which the read
                    // would catch midway. An unanswered read leaves the command's own outcome.
                    if crate::vendor_ikea::kajplats(&descriptor.model)
                        && arguments["transition_ms"].as_u64().unwrap_or(0) == 0
                        && let Some(attributes) = zcl::standard_attributes(set)
                        && let Err(error) = self
                            .exchange(
                                address,
                                endpoint,
                                set,
                                |seq| zcl::read_request(seq, attributes),
                                command.deadline,
                                Some(command.id),
                            )
                            .await
                    {
                        tracing::debug!(cluster = set, message = %error.message, "light value not read back after its command");
                    }
                } else {
                    let id = if action == "switch.toggle" {
                        2
                    } else {
                        u8::from(arguments["on"] == true)
                    };
                    self.exchange(
                        address,
                        endpoint,
                        6,
                        |seq| vec![1, seq, id],
                        command.deadline,
                        Some(command.id),
                    )
                    .await?;
                }
                Ok(json!({"source":self.backend_name(),"confirmation":"device_protocol_response"}))
            }

            _ => Err(Failure::rejected("unsupported Zigbee management action")),
        }
    }
}
/// Refuse a color temperature outside the endpoint's verified physical range.
pub(super) fn check_temperature(
    descriptor: &Descriptor,
    endpoint: u8,
    arguments: &Value,
) -> Result<(), Failure> {
    let (low, high) = crate::color::temperature_range(descriptor, endpoint)
        .ok_or_else(|| Failure::rejected("unverified physical color temperature range"))?;
    if arguments["mired"]
        .as_u64()
        .is_none_or(|v| v < u64::from(low) || v > u64::from(high))
    {
        return Err(Failure::rejected(
            "color temperature outside physical range",
        ));
    }
    Ok(())
}
/// Cluster and ZCL command bytes, after the frame control and sequence, of a light command.
pub(super) fn light_command(action: &str, arguments: &Value) -> Result<(u16, Vec<u8>), Failure> {
    if action != "level.set" {
        let (id, payload) = crate::color::payload(action, arguments).map_err(Failure::rejected)?;
        let mut command = vec![id];
        command.extend(payload);
        return Ok((0x0300, command));
    }
    let Some(level) = arguments["level"].as_u64().filter(|v| *v <= 254) else {
        return Err(Failure::rejected("invalid level"));
    };
    let transition = arguments["transition_ms"].as_u64().unwrap_or(0);
    let with_on_off = arguments["with_on_off"] == true;
    let id = if with_on_off { 4 } else { 0 };
    let mut command = vec![id, level as u8];
    command.extend((transition.div_ceil(100) as u16).to_le_bytes());
    // Move To Level's options (ZCL 6): ExecuteIfOff in the mask and the override, so a light
    // that is off takes the level and stays off, coming on at it. A light of an older ZCL
    // reads no further than the transition time and keeps its own Options.
    if !with_on_off && arguments["execute_if_off"] == true {
        command.extend([EXECUTE_IF_OFF, EXECUTE_IF_OFF]);
    }
    Ok((8, command))
}

/// Level Control's Options bit that makes a command run while the light is off.
const EXECUTE_IF_OFF: u8 = 0x01;

/// The clusters and ZCL command bytes of a level.set, in order, for a device whose light takes
/// its level as `light` says ([`light`]): Tuya's Move To Level (Level Control 0xF0) carries the
/// level 0-1000 and the transition time 100 upstream sends, so a requested transition is
/// refused; a light taking On first gets On before a change that switches it on above the
/// lowest levels, as upstream sends it to these dimmers.
pub fn level_frames(arguments: &Value, light: u8) -> Result<Vec<(u16, Vec<u8>)>, Failure> {
    let Some(level) = arguments["level"].as_u64().filter(|v| *v <= 254) else {
        return Err(Failure::rejected("invalid level"));
    };
    match light {
        crate::vendor::LIGHT_TUYA_LEVEL => {
            if arguments["transition_ms"].as_u64().is_some_and(|t| t > 0) {
                return Err(Failure::rejected("this dimmer takes no transition"));
            }
            let mut command = vec![0xf0];
            command.extend((((level * 1000 + 127) / 254) as u16).to_le_bytes());
            command.extend(100u16.to_le_bytes());
            Ok(vec![(8, command)])
        }
        crate::vendor::LIGHT_ON_FIRST if arguments["with_on_off"] == true && level > 1 => {
            Ok(vec![(6, vec![1]), light_command("level.set", arguments)?])
        }
        _ => Ok(vec![light_command("level.set", arguments)?]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_statuses_name_their_delivery_failure() {
        for (status, expected) in [
            (0xa7, Undelivered::NoAck),
            (0xe9, Undelivered::NoAck),
            (0xe1, Undelivered::ChannelBusy),
            (0xd0, Undelivered::NoRoute),
            (0xf0, Undelivered::Expired),
            (0xd3, Undelivered::CoordinatorBusy),
            // NWK NO_KEY under the specification, unlike Z-Stack's no route.
            (0xcd, Undelivered::Other),
        ] {
            assert_eq!(standard_cause(status), expected, "0x{status:02x}");
        }
    }

    #[test]
    fn coordinator_statuses_read_as_their_firmware_names_them() {
        use super::super::status_names::{ember, sl_status, xbee, zigbee, zstack};
        let shown = |value: u32, name| CoordinatorStatus { value, name }.to_string();
        // Z-Stack's own numbering: 0xCD is its NWK_NO_ROUTE, the specification's NO_KEY.
        assert_eq!(shown(0xe9, zstack(0xe9)), "MAC_NO_ACK (0xe9)");
        assert_eq!(shown(0x10, zstack(0x10)), "MEM_ERROR (0x10)");
        assert_eq!(zstack(0xcd), Some("NWK_NO_ROUTE"));
        assert_eq!(zigbee(0xcd), Some("NWK_NO_KEY"));
        assert_eq!(zigbee(0xa7), Some("APS_NO_ACK"));
        assert_eq!(ember(0x66), Some("EMBER_DELIVERY_FAILED"));
        assert_eq!(ember(0x72), Some("EMBER_MAX_MESSAGE_LIMIT_REACHED"));
        assert_eq!(
            shown(0x0c02, sl_status(0x0c02)),
            "SL_STATUS_ZIGBEE_DELIVERY_FAILED (0x0c02)"
        );
        assert_eq!(xbee(0x21), Some("NETWORK_ACK_FAILURE"));
        // An unknown value stays a number, and success has no name.
        assert_eq!(shown(0x0d, zstack(0x0d)), "(0x0d)");
        assert_eq!(zstack(0), None);
    }

    #[tokio::test]
    async fn only_an_elapsed_answer_wait_is_a_missing_response() {
        let elapsed = tokio::time::timeout(std::time::Duration::ZERO, std::future::pending::<()>())
            .await
            .unwrap_err();
        let waited = anyhow::Error::new(elapsed).context("Zigbee response deadline elapsed");
        let failure = Failure::answer(waited);
        assert_eq!(failure.cause, Some(Undelivered::NoResponse));
        assert_eq!(failure.message, "Zigbee response deadline elapsed");
        assert!(failure.uncertain);
        let closed = Failure::answer(anyhow::anyhow!("radio link closed"));
        assert_eq!(closed.cause, None);
    }

    #[test]
    fn kajplats_bulbs_take_on_first_and_other_ikea_lights_the_standard_command() {
        use crate::vendor::{LIGHT_ON_FIRST, LIGHT_STANDARD};
        let light_of = |manufacturer: &str, model: &str| {
            light(&Descriptor::from(crate::radio::Description {
                ieee: "0x3ccfb43612345678".into(),
                manufacturer: manufacturer.into(),
                model: model.into(),
                endpoint: 1,
                clusters: vec![0, 3, 4, 5, 6, 8, 0x0300, 0x1000],
                additional_endpoints: vec![],
                node: None,
                profile_id: Some(0x0104),
                device_id: Some(0x010c),
                device_version: Some(1),
                output_clusters: vec![],
                firmware: None,
                identity_bytes: Default::default(),
                interview_attributes: vec![],
            }))
        };
        // The placeholder manufacturer name the E27 WS globe 470lm reports, and IKEA's own.
        assert_eq!(
            light_of("LED Light0x07C2", "KAJPLATS E27 WS globe 470lm"),
            LIGHT_ON_FIRST
        );
        assert_eq!(
            light_of("IKEA of Sweden", "KAJPLATS GU10 CWS 575lm\0"),
            LIGHT_ON_FIRST
        );
        assert_eq!(
            light_of("IKEA of Sweden", "TRADFRI bulb E27 WS globe 1055lm"),
            LIGHT_STANDARD
        );
    }

    #[test]
    fn dimmers_take_tuya_levels_or_on_first() {
        use crate::vendor::{LIGHT_ON_FIRST, LIGHT_STANDARD, LIGHT_TUYA_LEVEL};
        let frames =
            |arguments: Value, light| level_frames(&arguments, light).map_err(|f| f.message);
        // Standard: Move To Level With On/Off, 0.5 s.
        assert_eq!(
            frames(
                json!({"level":127,"with_on_off":true,"transition_ms":500}),
                LIGHT_STANDARD
            ),
            Ok(vec![(8, vec![4, 127, 5, 0])])
        );
        // Tuya: level 127 is 500 of 1000 (0x01F4), transition time 100.
        assert_eq!(
            frames(json!({"level":127,"with_on_off":true}), LIGHT_TUYA_LEVEL),
            Ok(vec![(8, vec![0xf0, 0xf4, 0x01, 100, 0])])
        );
        assert_eq!(
            frames(json!({"level":254}), LIGHT_TUYA_LEVEL),
            Ok(vec![(8, vec![0xf0, 0xe8, 0x03, 100, 0])])
        );
        assert_eq!(
            frames(json!({"level":1}), LIGHT_TUYA_LEVEL),
            Ok(vec![(8, vec![0xf0, 4, 0, 100, 0])])
        );
        assert!(frames(json!({"level":10,"transition_ms":100}), LIGHT_TUYA_LEVEL).is_err());
        assert!(frames(json!({"level":255}), LIGHT_TUYA_LEVEL).is_err());
        // On first, then the standard command, only when switching on above level 1.
        assert_eq!(
            frames(json!({"level":200,"with_on_off":true}), LIGHT_ON_FIRST),
            Ok(vec![(6, vec![1]), (8, vec![4, 200, 0, 0])])
        );
        assert_eq!(
            frames(json!({"level":1,"with_on_off":true}), LIGHT_ON_FIRST),
            Ok(vec![(8, vec![4, 1, 0, 0])])
        );
        assert_eq!(
            frames(json!({"level":200}), LIGHT_ON_FIRST),
            Ok(vec![(8, vec![0, 200, 0, 0])])
        );
        // A level for a light that is off: Move To Level with ExecuteIfOff in its options;
        // with On/Off it switches on anyway and takes no options.
        assert_eq!(
            frames(
                json!({"level":51,"execute_if_off":true,"transition_ms":1000}),
                LIGHT_STANDARD
            ),
            Ok(vec![(8, vec![0, 51, 10, 0, 1, 1])])
        );
        assert_eq!(
            frames(
                json!({"level":51,"execute_if_off":true,"with_on_off":true}),
                LIGHT_STANDARD
            ),
            Ok(vec![(8, vec![4, 51, 0, 0])])
        );
        // A value read asks the Tuya level instead of Current Level.
        assert_eq!(
            value_reads(&[6, 8], LIGHT_TUYA_LEVEL),
            [
                (6, zcl::standard_attributes(6).unwrap()),
                (8, TUYA_LEVEL_READ)
            ]
        );
        assert_eq!(
            value_reads(&[8], LIGHT_ON_FIRST),
            [(8, zcl::standard_attributes(8).unwrap())]
        );
    }

    #[test]
    fn a_setting_the_interview_found_is_read_with_the_values() {
        let fact = |cluster: u16, attribute: u16| crate::radio::InterviewAttribute {
            endpoint: 2,
            cluster,
            attribute,
            data_type: 0x30,
            value: 0,
        };
        let descriptor = |facts: Vec<crate::radio::InterviewAttribute>| {
            Descriptor::from(crate::radio::Description {
                additional_endpoints: vec![],
                node: None,
                ieee: "0x0000000000000001".into(),
                manufacturer: String::new(),
                model: String::new(),
                endpoint: 2,
                clusters: vec![0, 6],
                profile_id: Some(0x0104),
                device_id: None,
                device_version: None,
                output_clusters: vec![],
                firmware: None,
                identity_bytes: Default::default(),
                interview_attributes: facts,
            })
        };
        assert!(setting_reads(&descriptor(vec![])).is_empty());
        // A colour fact is no setting; StartUpOnOff is read on its own endpoint.
        assert_eq!(
            setting_reads(&descriptor(vec![
                fact(0x0300, 0x400a),
                fact(6, crate::zcl_semantic::START_UP_ON_OFF)
            ])),
            [(2, 6, &[crate::zcl_semantic::START_UP_ON_OFF][..])]
        );
    }
    #[test]
    fn value_reads_reach_a_device_even_without_interpreted_values() {
        // Interpreted values are read as before; Identify adds nothing beside them.
        assert_eq!(
            value_reads(&[0, 3, 6], crate::vendor::LIGHT_STANDARD),
            [(6, zcl::standard_attributes(6).unwrap())]
        );
        assert_eq!(
            value_reads(&[3, 0x0402, 0x0405], crate::vendor::LIGHT_STANDARD),
            [
                (0x0402, zcl::standard_attributes(0x0402).unwrap()),
                (0x0405, zcl::standard_attributes(0x0405).unwrap())
            ]
        );
        // A router that only identifies itself is asked its IdentifyTime, so the read is a
        // frame it must answer.
        assert_eq!(
            value_reads(&[0, 3], crate::vendor::LIGHT_STANDARD),
            [(3, &[0u16][..])]
        );
        // Nothing readable at all asks nothing.
        assert!(value_reads(&[0, 0x0019], crate::vendor::LIGHT_STANDARD).is_empty());
    }
}
