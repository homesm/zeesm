//! Framed emulator transport. Hardware codecs remain separate from this test backend.
use crate::model::OperationRequest;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

pub const MAX_FRAME: usize = 8192;
/// Wait between attempts once a network without a backup radio has passed its reconnection
/// limit: it keeps trying this rarely until the coordinator answers or the network is stopped.
pub const SLOW_RECONNECT: std::time::Duration = std::time::Duration::from_secs(300);
/// [`SLOW_RECONNECT`], which debug builds let tests shorten through
/// `ZEESM_TEST_SLOW_RECONNECT_SECONDS`.
pub fn slow_reconnect_delay() -> std::time::Duration {
    #[cfg(debug_assertions)]
    if let Some(seconds) = std::env::var("ZEESM_TEST_SLOW_RECONNECT_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return std::time::Duration::from_secs(seconds);
    }
    SLOW_RECONNECT
}
/// Wait before reconnection attempt `attempt` (1-based) after a lost or failed attachment:
/// 1, 2 and 3 seconds, then 5 seconds until about a minute has passed, so a short network
/// outage resumes within seconds of the link returning; then 10, 15, 20, 30 and 45
/// seconds, and 60 seconds per attempt after that.
pub fn reconnect_delay(attempt: u32) -> std::time::Duration {
    const WAITS: [u64; 17] = [1, 2, 3, 5, 5, 5, 5, 5, 5, 5, 5, 5, 10, 15, 20, 30, 45];
    let index = attempt.saturating_sub(1) as usize;
    std::time::Duration::from_secs(WAITS.get(index).copied().unwrap_or(60))
}
#[derive(Debug)]
pub(crate) struct FrameLimitError;
impl std::fmt::Display for FrameLimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid coordinator frame length")
    }
}
impl std::error::Error for FrameLimitError {}
#[path = "radio_events.rs"]
pub mod events;
#[path = "radio_queue.rs"]
pub(crate) mod queue;
pub async fn read_frame<T: DeserializeOwned, R: AsyncRead + Unpin>(reader: &mut R) -> Result<T> {
    Ok(serde_json::from_slice(&read_frame_bytes(reader).await?)?)
}
pub(crate) async fn read_frame_bytes<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Vec<u8>> {
    let len = reader.read_u32().await? as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(FrameLimitError.into());
    }
    let mut bytes = vec![0; len];
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}
pub async fn write_frame<T: Serialize, W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &T,
) -> Result<()> {
    let bytes = serde_json::to_vec(frame)?;
    if bytes.len() > MAX_FRAME {
        bail!("coordinator frame too large");
    }
    writer.write_u32(bytes.len() as u32).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}
/// A device's interview description. Clones share one allocation: the inventory, a radio
/// driver's known devices and its session hold the same description instead of a copy each,
/// and a holder that changes it gets its own copy first. Written as its [`Description`].
#[derive(Clone, PartialEq, Eq, crate::held_bytes::Held)]
pub struct Descriptor(std::sync::Arc<Description>);
impl From<Description> for Descriptor {
    fn from(description: Description) -> Self {
        Self(std::sync::Arc::new(description))
    }
}
impl std::ops::Deref for Descriptor {
    type Target = Description;
    fn deref(&self) -> &Description {
        &self.0
    }
}
impl std::ops::DerefMut for Descriptor {
    fn deref_mut(&mut self) -> &mut Description {
        std::sync::Arc::make_mut(&mut self.0)
    }
}
impl std::fmt::Debug for Descriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl Serialize for Descriptor {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}
impl<'de> Deserialize<'de> for Descriptor {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Description::deserialize(deserializer).map(Self::from)
    }
}
impl Descriptor {
    /// Whether both hold the same allocation.
    pub fn shares(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct Description {
    pub ieee: String,
    pub manufacturer: String,
    pub model: String,
    pub endpoint: u8,
    pub clusters: Vec<u16>,
    #[serde(default)]
    pub profile_id: Option<u16>,
    #[serde(default)]
    pub device_id: Option<u16>,
    #[serde(default)]
    pub device_version: Option<u8>,
    #[serde(default)]
    pub output_clusters: Vec<u16>,
    #[serde(default)]
    pub firmware: Option<String>,
    #[serde(default, deserialize_with = "identity_bytes")]
    pub identity_bytes: std::collections::BTreeMap<u16, Vec<u8>>,
    #[serde(default)]
    pub interview_attributes: Vec<InterviewAttribute>,
    #[serde(default)]
    pub additional_endpoints: Vec<Endpoint>,
    /// Node descriptor facts; absent when the device has not answered a node descriptor
    /// request (interviewed before it was read, or it did not answer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeDescriptor>,
}
/// Identity bytes keyed by attribute. JSON writes the keys as text; inside an internally
/// tagged frame (an emulator [`Reply`]) serde hands them over as buffered text, which a plain
/// `u16` key does not accept, so the keys are read from text or numbers here.
fn identity_bytes<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<std::collections::BTreeMap<u16, Vec<u8>>, D::Error> {
    struct Key(u16);
    impl<'de> Deserialize<'de> for Key {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct Visitor;
            impl serde::de::Visitor<'_> for Visitor {
                type Value = Key;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("an attribute identifier")
                }
                fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Key, E> {
                    v.parse::<u16>()
                        .map(Key)
                        .map_err(|_| E::custom("invalid attribute identifier"))
                }
                fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Key, E> {
                    u16::try_from(v)
                        .map(Key)
                        .map_err(|_| E::custom("invalid attribute identifier"))
                }
            }
            deserializer.deserialize_any(Visitor)
        }
    }
    struct Map;
    impl<'de> serde::de::Visitor<'de> for Map {
        type Value = std::collections::BTreeMap<u16, Vec<u8>>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("identity bytes keyed by attribute")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut out = std::collections::BTreeMap::new();
            while let Some((Key(id), bytes)) = map.next_entry::<Key, Vec<u8>>()? {
                if out.insert(id, bytes).is_some() {
                    return Err(serde::de::Error::custom("duplicate attribute identifier"));
                }
            }
            Ok(out)
        }
    }
    deserializer.deserialize_map(Map)
}
/// What a radio driver does with a known device when its network attaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachWork {
    Interview,
    ReadValues,
    Nothing,
}
/// Facts from a device's ZDO node descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct NodeDescriptor {
    /// 0 coordinator, 1 router, 2 end device.
    pub logical_type: u8,
    pub manufacturer_code: u16,
    /// The server mask's stack compliance revision: 21 and 22 for Zigbee 3.0 stacks
    /// (Zigbee PRO 2015 and 2017), 23 for Zigbee PRO 2023 (Zigbee 4.0); 0 for stacks
    /// before revision 21, which leave it out.
    pub stack_revision: u8,
}
impl NodeDescriptor {
    /// Parse the 13-byte node descriptor; trailing Zigbee 4.0 TLVs are ignored.
    pub fn parse(descriptor: &[u8]) -> Option<Self> {
        let d = descriptor.get(..13)?;
        let logical_type = d[0] & 0x07;
        if logical_type > 2 {
            return None;
        }
        Some(Self {
            logical_type,
            manufacturer_code: u16::from_le_bytes([d[3], d[4]]),
            stack_revision: (u16::from_le_bytes([d[8], d[9]]) >> 9) as u8,
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub id: u8,
    #[serde(default)]
    pub profile_id: Option<u16>,
    #[serde(default)]
    pub device_id: Option<u16>,
    #[serde(default)]
    pub device_version: Option<u8>,
    pub input_clusters: Vec<u16>,
    #[serde(default)]
    pub output_clusters: Vec<u16>,
}
/// Bounded, typed discovery facts; dynamic readings remain separate observations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct InterviewAttribute {
    pub endpoint: u8,
    pub cluster: u16,
    pub attribute: u16,
    pub data_type: u8,
    pub value: u32,
}
pub fn unsigned_attribute_max(data_type: u8) -> Option<u32> {
    let bytes = match data_type {
        0x18..=0x1b | 0x20..=0x23 => data_type as usize % 8 + 1,
        0x30 => 1,
        0x31 => 2,
        _ => return None,
    };
    Some(if bytes == 4 {
        u32::MAX
    } else {
        (1u32 << (bytes * 8)) - 1
    })
}
/// Model placeholder used when the Basic identity read does not complete.
pub const UNIDENTIFIED_MODEL: &str = "Unidentified Zigbee device";
pub const UNKNOWN_MANUFACTURER: &str = "Unknown";
/// Basic cluster attributes whose received bytes a description keeps: manufacturer name,
/// model identifier, date code and software build.
pub const IDENTITY_ATTRIBUTES: [u16; 4] = [4, 5, 6, 0x4000];
impl Description {
    /// The Basic cluster's date code (attribute 0x0006) as the device reported it, without
    /// trailing padding; absent when the device did not report one or it is not text.
    pub fn date_code(&self) -> Option<&str> {
        let bytes = self.identity_bytes.get(&6)?;
        let text = std::str::from_utf8(bytes)
            .ok()?
            .trim_end_matches(['\0', ' ']);
        (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
    }
    /// What a radio driver does with this known device when its network attaches. It keeps
    /// the stored description; only one without the node descriptor is completed by an
    /// interview. Routers answer at once, so their values are read again; end devices
    /// usually sleep and report on their own.
    pub fn attach_work(&self) -> AttachWork {
        match self.node {
            None => AttachWork::Interview,
            Some(node) if node.logical_type == 2 => AttachWork::Nothing,
            Some(_) => AttachWork::ReadValues,
        }
    }
    pub fn interview_status(&self) -> crate::model::InterviewStatus {
        if self.model == UNIDENTIFIED_MODEL
            && self.manufacturer == UNKNOWN_MANUFACTURER
            && self
                .endpoints()
                .iter()
                .any(|e| e.input_clusters.contains(&0))
        {
            crate::model::InterviewStatus::Incomplete
        } else {
            crate::model::InterviewStatus::Complete
        }
    }
    pub fn endpoints(&self) -> Vec<Endpoint> {
        std::iter::once(Endpoint {
            id: self.endpoint,
            profile_id: self.profile_id,
            device_id: self.device_id,
            device_version: self.device_version,
            input_clusters: self.clusters.clone(),
            output_clusters: self.output_clusters.clone(),
        })
        .chain(self.additional_endpoints.iter().cloned())
        .collect()
    }
    pub fn validate(&self) -> bool {
        let endpoints = self.endpoints();
        self.ieee.len() == 18
            && self.ieee.starts_with("0x")
            && self.ieee[2..].bytes().all(|b| b.is_ascii_hexdigit())
            && u64::from_str_radix(&self.ieee[2..], 16).is_ok_and(|v| v != 0 && v != u64::MAX)
            && self.manufacturer.len() <= 512
            && self.model.len() <= 512
            && self.firmware.as_ref().is_none_or(|v| v.len() <= 512)
            && self.identity_bytes.len() <= 4
            && self
                .node
                .is_none_or(|n| n.logical_type <= 2 && n.stack_revision <= 127)
            && self.interview_attributes.len() <= 128
            && self.interview_attributes.iter().all(|a| {
                unsigned_attribute_max(a.data_type).is_some_and(|max| a.value <= max)
                    && endpoints
                        .iter()
                        .any(|e| e.id == a.endpoint && e.input_clusters.contains(&a.cluster))
            })
            && self
                .interview_attributes
                .iter()
                .map(|a| (a.endpoint, a.cluster, a.attribute))
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == self.interview_attributes.len()
            && self
                .identity_bytes
                .iter()
                .all(|(id, v)| IDENTITY_ATTRIBUTES.contains(id) && v.len() <= 254)
            && endpoints.len() <= 32
            && endpoints.iter().all(|e| {
                // A Green Power device has only the Green Power endpoint.
                ((1..=240).contains(&e.id) || crate::green_power::is_descriptor(self))
                    && e.input_clusters.len() <= 64
                    && e.output_clusters.len() <= 64
                    && e.device_version.is_none_or(|v| v <= 15)
                    && e.input_clusters
                        .iter()
                        .collect::<std::collections::BTreeSet<_>>()
                        .len()
                        == e.input_clusters.len()
                    && e.output_clusters
                        .iter()
                        .collect::<std::collections::BTreeSet<_>>()
                        .len()
                        == e.output_clusters.len()
            })
            && endpoints
                .iter()
                .map(|e| e.id)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == endpoints.len()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub ieee: String,
    pub endpoint: u8,
    pub cluster: u16,
    pub attribute: u16,
    pub value: Value,
}
/// Reception of one received frame on its last hop, as the coordinator reports it: link
/// quality (0-255) and signal strength (dBm). A value is absent when the firmware does not
/// report it. Four bytes; carried with the frame's event and kept only in runtime state.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, crate::held_bytes::Held,
)]
#[serde(deny_unknown_fields)]
pub struct Link {
    #[serde(default)]
    pub lqi: Option<u8>,
    #[serde(default)]
    pub rssi: Option<i8>,
}
impl Link {
    pub fn known(&self) -> bool {
        self.lqi.is_some() || self.rssi.is_some()
    }
}
/// Why a frame to a device was not delivered, as the coordinator or radio driver reports it.
/// Traffic statistics count failures by these causes; a failure whose cause the driver does
/// not report has none and is not counted.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, crate::held_bytes::Held,
)]
#[serde(rename_all = "snake_case")]
pub enum Undelivered {
    /// The next hop or the device did not acknowledge the frame (MAC, NWK or APS).
    NoAck,
    /// Every clear channel assessment found the channel busy.
    ChannelBusy,
    /// No route to the device was found.
    NoRoute,
    /// The frame was delivered, but the device did not answer before the deadline.
    NoResponse,
    /// A sleeping device did not collect the frame held for it in time.
    Expired,
    /// The coordinator had no buffer or table space for the frame.
    CoordinatorBusy,
    /// Another delivery status the coordinator reported.
    Other,
}
#[derive(Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Inspect,
    RestoreBegin {
        network_id: Uuid,
        expected_network: Option<Uuid>,
        expected_revision: Uuid,
        coordinator_ieee: String,
        length: usize,
        sha256: String,
    },
    RestoreChunk {
        offset: usize,
        bytes: Vec<u8>,
    },
    RestoreCommit,
    Backup {
        offset: usize,
    },
    RadioPower {
        requested: Option<i8>,
    },
    Subscribe,
    Ping,
    Hello {
        network_id: Uuid,
    },
    Inventory {
        offset: usize,
        limit: usize,
    },
    Execute {
        id: Uuid,
        ieee: Option<String>,
        endpoint: Option<u8>,
        action: String,
        arguments: Value,
    },
    /// Cluster-specific answer to a device-originated request, carrying its sequence.
    ClusterResponse {
        ieee: String,
        endpoint: u8,
        cluster: u16,
        sequence: u8,
        command: u8,
        payload: Vec<u8>,
    },
}
#[derive(Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    RadioState {
        revision: Uuid,
        network_id: Option<Uuid>,
        coordinator_ieee: String,
        identity: Option<crate::model::CoordinatorIdentity>,
        firmware: String,
        security_restore: bool,
    },
    RestoreStatus {
        offset: usize,
        committed: bool,
    },
    Backup {
        offset: usize,
        total: usize,
        bytes: Vec<u8>,
    },
    TopologyPage {
        id: Uuid,
        page: crate::topology::Page,
    },
    ClusterCommand {
        command: crate::device_events::ClusterCommand,
        #[serde(default)]
        link: Option<Link>,
    },
    RadioPower {
        applied: i8,
    },
    Subscribed,
    Pong,
    Reports {
        reports: Vec<Report>,
        #[serde(default)]
        link: Option<Link>,
    },
    Hello {
        network_id: Uuid,
        firmware: String,
        device_count: usize,
        #[serde(default)]
        security_backup: bool,
        identity: crate::model::CoordinatorIdentity,
        #[serde(default)]
        channel: Option<u8>,
        /// The emulated coordinator takes install codes in `network.permit_join`.
        #[serde(default)]
        install_codes: bool,
    },
    Inventory {
        offset: usize,
        devices: Vec<Descriptor>,
        reports: Vec<Report>,
    },
    Completed {
        id: Uuid,
        reports: Vec<Report>,
        result: Value,
    },
    Failed {
        id: Uuid,
        message: String,
        /// Why the command's frame was not delivered, when it was not.
        #[serde(default)]
        cause: Option<Undelivered>,
    },
}
pub struct Command {
    pub(crate) _reservation: Option<crate::app::scheduling::Reservation>,
    pub id: Uuid,
    pub request: OperationRequest,
    pub ieee: Option<String>,
    pub endpoint: Option<u8>,
    /// Last network address of a joined device whose interview failed; the backend uses it
    /// only when it holds no described entry for `ieee`.
    pub address: Option<u16>,
    pub deadline: tokio::time::Instant,
}
/// How a known device came back on the air.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, crate::held_bytes::Held)]
#[serde(rename_all = "snake_case")]
pub enum Rejoin {
    /// It announced itself at the address it had: after a power cycle, or a rejoin that kept
    /// its address.
    Announce,
    /// It announced itself at another address.
    NewAddress,
    /// The trust center reported a rejoin secured with the network key.
    SecuredRejoin,
    /// The trust center gave it the network key again: a Trust Center (unsecured) rejoin, or
    /// a join of a device that was already known.
    TrustCenterRejoin,
}
/// What a device announcement means for a known device: `Announce` when the session already
/// tracks it at the announced address, `NewAddress` when it tracks it at another one, and
/// `None` for a device it does not track (a join).
pub fn rejoin_of<'a>(
    tracked: impl IntoIterator<Item = (&'a u16, &'a str)>,
    address: u16,
    ieee: &str,
) -> Option<Rejoin> {
    match tracked.into_iter().find(|(_, d)| *d == ieee) {
        Some((at, _)) if *at == address => Some(Rejoin::Announce),
        Some(_) => Some(Rejoin::NewAddress),
        None => None,
    }
}
pub enum Event {
    TopologyPage {
        network: Uuid,
        id: Uuid,
        page: crate::topology::Page,
    },
    AttachProgress {
        network: Uuid,
        stage: crate::model::AttachStage,
    },
    ClusterCommand {
        network: Uuid,
        command: crate::device_events::ClusterCommand,
        response: Option<tokio::sync::oneshot::Sender<crate::device_events::CommandReply>>,
        link: Link,
    },
    /// A start's read-only coordinator inspection, from its bounded per-network task.
    StartInspection {
        network: Uuid,
        id: Uuid,
        verdict: crate::coordinator_start::Verdict,
    },
    /// A stopped coordinator's capture, from its bounded per-network task.
    CheckpointCaptured {
        network: Uuid,
        id: Uuid,
        result: Result<Box<crate::recovery::Checkpoint>, crate::coordinator_checkpoint::Report>,
    },
    /// OTA job progress and outcome from its bounded per-network task.
    Ota {
        network: Uuid,
        id: Uuid,
        update: crate::ota::Update,
    },
    InventoryPage {
        network: Uuid,
        devices: Vec<Descriptor>,
        reports: Vec<Report>,
    },
    Overloaded {
        network: Uuid,
    },
    /// Input from the coordinator was lost while its link stays up (the NCP dropped frames,
    /// or the event queue refused one): a gap on the device event stream, no state change.
    InputLost {
        network: Uuid,
    },
    Progress {
        id: Uuid,
        progress: crate::model::Progress,
    },
    Identity {
        network: Uuid,
        identity: crate::model::CoordinatorIdentity,
        permit: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    Device {
        network: Uuid,
        descriptor: Descriptor,
        reports: Vec<Report>,
        /// The interview followed a device announcement (a join or rejoin), not a restart
        /// recovery; the gateway then sets the device up from scratch.
        joined: bool,
        /// When the interview began: one that began before the device left does not bring it
        /// back.
        started: chrono::DateTime<chrono::Utc>,
    },
    /// A device announced that it left the network without rejoining.
    Left {
        network: Uuid,
        ieee: String,
    },
    /// A device the radio session tracks announced itself again or rejoined; a device that
    /// announces a new address is also interviewed as a join.
    Rejoined {
        network: Uuid,
        ieee: String,
        kind: Rejoin,
    },
    /// The coordinator changed its network on its own: a PAN identifier conflict moved it to
    /// `pan_id`, or a network key update completed after a restart. The recorded identity
    /// takes the new PAN identifier and coordinator checkpoints are refreshed.
    NetworkChanged {
        network: Uuid,
        pan_id: Option<u16>,
    },
    /// A device did not answer its endpoint discovery.
    InterviewFailed {
        network: Uuid,
        ieee: String,
        address: u16,
        /// The interview followed a device announcement (a join or rejoin).
        joined: bool,
        /// When the interview began, as for [`Event::Device`].
        started: chrono::DateTime<chrono::Utc>,
    },
    /// Observations carried by one received frame; emulator batches may cover several devices.
    Reports {
        network: Uuid,
        reports: Vec<Report>,
        link: Link,
    },
    /// The coordinator heard a joined device directly in a frame that carries no
    /// observation, such as a router's link status: the device is reachable. Radio drivers
    /// that see such frames send it at most once a minute per device.
    Heard {
        network: Uuid,
        ieee: String,
        link: Link,
    },
    /// A command's frame to a device was not delivered, for the cause the driver reported.
    /// Sent without waiting: a full event queue drops it, which leaves it uncounted.
    Undelivered {
        network: Uuid,
        ieee: String,
        cause: Undelivered,
    },
    /// A device read the coordinator's Time cluster, which the radio driver answered itself.
    /// Sent without waiting, as `Undelivered` is.
    TimeRequested {
        network: Uuid,
        ieee: String,
    },
    Online {
        network: Uuid,
        firmware: String,
        capabilities: crate::model::CoordinatorCapabilities,
        channel: Option<u8>,
        devices: Vec<Descriptor>,
        reports: Vec<Report>,
    },
    Offline {
        network: Uuid,
        diagnostic: crate::model::CoordinatorDiagnostic,
    },
    Started {
        id: Uuid,
        permit: tokio::sync::oneshot::Sender<bool>,
    },
    Transmitted {
        id: Uuid,
        network: Uuid,
    },
    Expired {
        id: Uuid,
    },
    Completed {
        network: Uuid,
        id: Uuid,
        reports: Vec<Report>,
        result: Value,
    },
    Failed {
        id: Uuid,
        uncertain: bool,
        message: String,
        /// A specific error code; otherwise the generic coordinator or delivery code.
        code: Option<&'static str>,
    },
}
pub struct Worker {
    #[cfg(feature = "radio-ezsp")]
    pub capture: Option<crate::backup_snapshot::native::Slot>,
    /// An EmberZNet network's ASH link counts (nRdy, reserved control bits) across its
    /// reconnections, for the runtime summary.
    #[cfg(feature = "radio-ezsp")]
    pub serial: Option<std::sync::Arc<crate::backends::ash_link::Counters>>,
    /// A host-stack network's engine, for live snapshots and an orderly close.
    #[cfg(feature = "radio-zhs")]
    pub host: Option<crate::backends::zhs::Slot>,
    pub generation: Uuid,
    pub commands: tokio::sync::mpsc::Sender<Command>,
    pub task: tokio::task::JoinHandle<()>,
}
impl std::ops::Deref for Worker {
    type Target = tokio::sync::mpsc::Sender<Command>;
    fn deref(&self) -> &Self::Target {
        &self.commands
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.task.abort();
    }
}
/// `host` holds the ZigbeeHostStack settings, which only the `zhs` driver uses.
pub fn start(
    config: crate::config::NetworkConfig,
    limit: usize,
    host: &crate::config::HostStack,
    known: Vec<Descriptor>,
    events: events::Sender,
) -> Worker {
    // Every task the backend spawns inherits this span for per-network log levels.
    let _scope = crate::logging::span(config.id).entered();
    #[cfg(feature = "radio-ezsp")]
    if ["ezsp", "ember"].contains(&config.backend.as_str()) {
        return crate::backends::ezsp::start(config, limit, known, events);
    }
    #[cfg(feature = "radio-deconz")]
    if config.backend == "deconz" {
        return crate::backends::deconz::start(config, limit, known, events);
    }
    #[cfg(feature = "radio-xbee")]
    if config.backend == "xbee" {
        return crate::backends::xbee::start(config, limit, known, events);
    }
    #[cfg(feature = "radio-espzb")]
    if config.backend == "espzb" {
        return crate::backends::espzb::start(config, limit, known, events);
    }
    #[cfg(feature = "radio-znp")]
    if config.backend == "znp" {
        return crate::backends::znp::start(config, limit, known, events);
    }
    #[cfg(feature = "radio-zhs")]
    if config.backend == "zhs" {
        return crate::backends::zhs::start(config, limit, host.clone(), known, events);
    }
    let _ = (known, host);
    crate::radio_worker::start(config, limit, events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_announcement_is_a_rejoin_only_for_a_tracked_device() {
        let tracked = [
            (0x1234, "0x00124b0000000001"),
            (0x5678, "0x00124b0000000002"),
        ];
        let of = |address, ieee| rejoin_of(tracked.iter().map(|(a, i)| (a, *i)), address, ieee);
        assert_eq!(of(0x1234, "0x00124b0000000001"), Some(Rejoin::Announce));
        assert_eq!(of(0x4321, "0x00124b0000000001"), Some(Rejoin::NewAddress));
        // Another device at a tracked address is a join, not a rejoin of that device.
        assert_eq!(of(0x1234, "0x00124b0000000003"), None);
        assert_eq!(of(0x9999, "0x00124b0000000003"), None);
    }

    #[test]
    fn identity_bytes_arrive_in_emulator_frames() {
        // An inventory reply is an internally tagged frame; its descriptions keep their
        // identity bytes, the date code among them.
        let frame = serde_json::json!({"type":"inventory","offset":0,"reports":[],"devices":[{
            "ieee":"0x00124b0000000001","manufacturer":"m","model":"switch","endpoint":1,
            "clusters":[0,6],"identity_bytes":{"4":[109],"6":[50,48,50,54]}}]});
        let Reply::Inventory { devices, .. } = serde_json::from_value::<Reply>(frame).unwrap()
        else {
            panic!("not an inventory reply");
        };
        assert_eq!(devices[0].identity_bytes.get(&6), Some(&b"2026".to_vec()));
        assert_eq!(devices[0].date_code(), Some("2026"));
        // Keys stay attribute identifiers.
        let bad = serde_json::json!({"ieee":"0x00124b0000000001","manufacturer":"m",
            "model":"switch","endpoint":1,"clusters":[0],"identity_bytes":{"x":[1]}});
        assert!(serde_json::from_value::<Description>(bad).is_err());
    }

    #[test]
    fn descriptor_copies_share_one_description_until_one_changes() {
        let stored = serde_json::json!({"ieee":"0x00124b0000000001","manufacturer":"m",
            "model":"switch","endpoint":1,"clusters":[0,6],"identity_bytes":{"4":[109]}});
        let inventory: Descriptor = serde_json::from_value(stored.clone()).unwrap();
        // A driver's known list and its session take the same allocation.
        let known = inventory.clone();
        let session = known.clone();
        assert!(inventory.shares(&known) && known.shares(&session));
        assert_eq!(
            serde_json::to_value(&session).unwrap(),
            serde_json::to_value(serde_json::from_value::<Description>(stored).unwrap()).unwrap()
        );
        // A holder that changes its description gets its own copy; the others keep theirs.
        let mut changed = session.clone();
        changed.firmware = Some("2.0".into());
        assert!(!changed.shares(&session));
        assert!(inventory.shares(&session));
        assert_eq!(session.firmware, None);
        assert_ne!(changed, session);
        // A unique holder changes in place.
        let mut alone = Descriptor::from((*session).clone());
        let before = std::sync::Arc::as_ptr(&alone.0);
        alone.model = "renamed".into();
        assert_eq!(std::sync::Arc::as_ptr(&alone.0), before);
        // The stored form stays strict.
        assert!(
            serde_json::from_value::<Descriptor>(serde_json::json!({"ieee":"0x00124b0000000001",
                "manufacturer":"m","model":"m","endpoint":1,"clusters":[],"extra":1}))
            .is_err()
        );
    }

    #[test]
    fn node_descriptors_name_the_stack_revision_and_ignore_trailing_tlvs() {
        // Router, 2.4 GHz, mains-powered FFD, manufacturer 0x115f, buffer and transfer
        // sizes, server mask with revision 23, then a Fragmentation Parameters Global TLV
        // (tag 71, value length 5 sent as 4: node 0x1234, no fragmentation, 82 bytes).
        let mut descriptor = vec![0x01, 0x40, 0x8e, 0x5f, 0x11, 0x52, 0x52, 0x00, 0x00, 0x2e];
        descriptor.extend([0x52, 0x00, 0x00, 0x47, 0x04, 0x34, 0x12, 0x00, 0x52, 0x00]);
        let node = NodeDescriptor::parse(&descriptor).unwrap();
        assert_eq!(
            node,
            NodeDescriptor {
                logical_type: 1,
                manufacturer_code: 0x115f,
                stack_revision: 23,
            }
        );
        // Revision 22 (Zigbee 3.0) on an end device; a stack before revision 21 reports 0.
        descriptor[0] = 0x02;
        descriptor[9] = 0x2c;
        assert_eq!(
            NodeDescriptor::parse(&descriptor).unwrap().stack_revision,
            22
        );
        descriptor[9] = 0x00;
        assert_eq!(
            NodeDescriptor::parse(&descriptor).unwrap().stack_revision,
            0
        );
        // Truncated or reserved logical types are not facts.
        assert!(NodeDescriptor::parse(&descriptor[..12]).is_none());
        descriptor[0] = 0x03;
        assert!(NodeDescriptor::parse(&descriptor).is_none());
    }
}
