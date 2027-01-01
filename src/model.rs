use crate::section::{Section, Stamped};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;
#[path = "model_capability.rs"]
mod shared_capability;
pub use shared_capability::Capability;

pub fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}
pub fn capability(id: &str) -> Value {
    if let Some(cluster) = crate::zcl_types::capability_cluster(id) {
        return crate::zcl_types::capability(cluster);
    }
    if let Some(semantic) = crate::zcl_semantic::by_capability(id) {
        return semantic.capability();
    }
    if let Some(device) = crate::tuya::by_capability(id) {
        use crate::tuya::DeviceExt;
        return device.capability();
    }
    if let Some(vendor) = crate::vendor::by_capability(id) {
        return vendor.capability();
    }
    match id {
        "zeesm.switch@1" => {
            json!({"id":"zeesm.switch","schema_major":1,"properties":{"on":{"type":"boolean","access":"read"}},"commands":{"switch.set":{"arguments":{"on":{"type":"boolean"}},"permission":"control","idempotent":true},"switch.toggle":{"arguments":{},"permission":"control","idempotent":false}},"events":{}})
        }
        "zeesm.temperature@1" => {
            json!({"id":"zeesm.temperature","schema_major":1,"properties":{"temperature":{"type":"number","unit":"°C","access":"read"}},"commands":{},"events":{}})
        }
        "zeesm.humidity@1" => {
            json!({"id":"zeesm.humidity","schema_major":1,"properties":{"humidity":{"type":"number","unit":"%","minimum":0,"maximum":100,"access":"read"}},"commands":{},"events":{}})
        }
        "zeesm.level@1" => {
            json!({"id":"zeesm.level","schema_major":1,"properties":{"level":{"type":"integer","minimum":0,"maximum":254,"access":"read"}},"commands":{"level.set":{"arguments":{"level":{"type":"integer","minimum":0,"maximum":254},"transition_ms":{"type":"integer","minimum":0,"maximum":6553400},"with_on_off":{"type":"boolean"}},"permission":"control","idempotent":true}},"events":{}})
        }
        "zeesm.power@1" => {
            json!({"id":"zeesm.power","schema_major":1,"properties":{"power":{"type":"number","unit":"W","minimum":0,"access":"read"}},"commands":{},"events":{}})
        }
        "zeesm.battery@1" => {
            json!({"id":"zeesm.battery","schema_major":1,"properties":{"battery":{"type":"number","unit":"%","minimum":0,"maximum":100,"access":"read"}},"commands":{},"events":{}})
        }
        "zeesm.illuminance@1" => {
            json!({"id":"zeesm.illuminance","schema_major":1,"properties":{"illuminance":{"type":"number","unit":"lx","minimum":0,"access":"read"}},"commands":{},"events":{}})
        }
        "zeesm.occupancy@1" => {
            json!({"id":"zeesm.occupancy","schema_major":1,"properties":{"occupancy":{"type":"boolean","access":"read"}},"commands":{},"events":{}})
        }
        _ => crate::color::capability(id).unwrap_or_else(
            || json!({"id":id,"schema_major":1,"properties":{},"commands":{},"events":{}}),
        ),
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct Network {
    #[serde(default)]
    pub coordinator_id: Option<Uuid>,
    #[serde(default)]
    pub coordinator_name: Option<String>,
    #[serde(default)]
    pub identity_coordinator_id: Option<Uuid>,
    pub id: Uuid,
    pub name: String,
    pub backend: String,
    pub state: String,
    pub revision: String,
    pub channel: u8,
    #[serde(default)]
    pub transmit_power_dbm: Option<i8>,
    pub permit_join_until: Option<String>,
    /// Where the pairing window that ends at `permit_join_until` applies.
    #[serde(default)]
    pub permit_join_scope: Option<PairingScope>,
    /// The router resource a `router`-scoped window is open through.
    #[serde(default)]
    pub permit_join_via: Option<Uuid>,
    pub firmware: Option<String>,
    /// Readable name derived from `firmware`; recomputed on load, never trusted from storage.
    #[serde(default, skip_deserializing)]
    pub firmware_version: Option<String>,
    /// Zigbee generation the network runs as, derived from `firmware` like its readable name.
    #[serde(default, skip_deserializing)]
    pub zigbee_version: Option<&'static str>,
    /// Who runs the Zigbee 4.0 key exchange (`radio_firmware`, `host_stack`), derived from
    /// `firmware`; absent when only the Zigbee 3.0 key exchange is available.
    #[serde(default, skip_deserializing)]
    pub zigbee4_keys: Option<&'static str>,
    #[serde(default)]
    pub coordinator_identity: Option<CoordinatorIdentity>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub capabilities: Option<CoordinatorCapabilities>,
    #[serde(default)]
    pub diagnostic: Option<CoordinatorDiagnostic>,
    #[serde(default = "network_autostart")]
    pub autostart: bool,
    #[serde(default = "network_autostart")]
    pub reconnect: bool,
    #[serde(default = "network_reconnect_limit")]
    pub reconnect_limit_seconds: u32,
    /// Present while the supervisor retries a lost link, and after it gave up.
    #[serde(default)]
    pub reconnect_status: Option<ReconnectStatus>,
    /// Present while the network runs on its backup radio instead of its main radio.
    #[serde(default)]
    pub on_backup: Option<BackupRun>,
    /// The coordinator's link-key table use as of its latest saved checkpoint (Ember).
    #[serde(default)]
    pub key_table: Option<KeyTable>,
    /// Network security counters as of the latest saved checkpoint or snapshot; never keys.
    #[serde(default)]
    pub security: Option<SecurityState>,
    #[serde(default = "network_desired_state")]
    pub desired_state: String,
    #[serde(default)]
    pub lifecycle_operation: Option<Uuid>,
    #[serde(default)]
    pub progress: Option<Progress>,
    /// Set only on a saved network as lists show it: its settings and devices stay on disk
    /// until it starts. Never stored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub saved: bool,
    /// Devices a saved network holds; present only with `saved`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_count: Option<usize>,
    /// Present while the last Start found the coordinator radio blank, holding an older copy of
    /// the network or holding another Zigbee network: the ways to bring the network back. A
    /// later start, restore or fresh network clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blank_radio: Option<BlankRadio>,
}
/// What a stopped network can do after Start found its coordinator radio blank, holding a copy
/// of the network older than its latest checkpoint, or holding another Zigbee network.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct BlankRadio {
    /// Restore the latest recovery checkpoint onto the radio.
    pub checkpoint: BlankChoice,
    /// Restore an uploaded encrypted backup of this network into this record.
    pub archive: BlankChoice,
    /// Form a fresh network on this record; its devices must pair again.
    pub create_new: BlankChoice,
    /// Devices of the network, which a fresh network marks as left.
    pub devices: usize,
    /// The radio holds a copy of this network from before it moved to another radio, which
    /// never starts; the checkpoint choice replaces it. Absent for a blank radio.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outdated_copy: bool,
    /// The radio holds another Zigbee network, which this record never owned: its coordinator
    /// address, PAN ID and extended PAN ID. The checkpoint choice erases it first once the
    /// recovery request names it (`erase_other_network`); a fresh network needs a radio without
    /// one. Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_network: Option<CoordinatorIdentity>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct BlankChoice {
    pub available: bool,
    /// Why the choice is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// What an available choice still needs the user to accept, named by the refusal the
    /// argument that accepts it answers: `firmware_changed` and `radio_type_changed`
    /// (`accept_firmware_change`), `checkpoint_incomplete` (`accept_incomplete_devices`),
    /// `radio_changed` (`adopt_radio`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<String>,
}
impl BlankChoice {
    pub fn available() -> Self {
        Self {
            available: true,
            ..Self::default()
        }
    }
    pub fn unavailable(reason: &str) -> Self {
        Self {
            available: false,
            reason: Some(reason.into()),
            confirmation: None,
        }
    }
}

impl Network {
    /// Record the raw coordinator firmware identity and its readable name.
    pub fn set_firmware(&mut self, raw: Option<String>) {
        self.firmware_version = raw.as_deref().and_then(crate::firmware_label::label);
        self.zigbee_version = raw
            .as_deref()
            .and_then(crate::firmware_label::zigbee_version);
        self.zigbee4_keys = raw.as_deref().and_then(crate::firmware_label::zigbee4_keys);
        self.firmware = raw;
    }
    /// Forget the pairing window: its expiry, scope and router.
    pub fn close_pairing(&mut self) {
        self.permit_join_until = None;
        self.permit_join_scope = None;
        self.permit_join_via = None;
    }
    /// Record a pairing result: its expiry, scope and, for a router window, the router.
    pub fn record_pairing(&mut self, result: &Value) {
        self.permit_join_until = result["permit_join_until"].as_str().map(String::from);
        if self.permit_join_until.is_none() {
            self.close_pairing();
            return;
        }
        self.permit_join_scope = serde_json::from_value(result["scope"].clone()).ok();
        self.permit_join_via = (self.permit_join_scope == Some(PairingScope::Router))
            .then(|| result["via"].as_str().and_then(|v| v.parse().ok()))
            .flatten();
    }
    pub(crate) fn configured(config: &crate::config::NetworkConfig) -> Self {
        Self {
            coordinator_id: config
                .coordinator_id
                .or_else(|| (!config.backend.is_empty()).then_some(config.id)),
            coordinator_name: None,
            identity_coordinator_id: None,
            id: config.id,
            name: config.name.clone(),
            backend: config.backend.clone(),
            state: if config.autostart {
                "startup"
            } else {
                "stopped"
            }
            .into(),
            revision: "1".into(),
            channel: 15,
            transmit_power_dbm: config.transmit_power_dbm,
            permit_join_until: None,
            permit_join_scope: None,
            permit_join_via: None,
            firmware: None,
            firmware_version: None,
            zigbee_version: None,
            zigbee4_keys: None,
            coordinator_identity: None,
            error: None,
            capabilities: None,
            diagnostic: None,
            autostart: config.autostart,
            reconnect: config.reconnect,
            reconnect_limit_seconds: config.reconnect_limit_seconds,
            reconnect_status: None,
            on_backup: None,
            key_table: None,
            security: None,
            desired_state: if config.autostart {
                "running"
            } else {
                "stopped"
            }
            .into(),
            lifecycle_operation: None,
            progress: None,
            saved: false,
            device_count: None,
            blank_radio: None,
        }
    }
}

fn network_autostart() -> bool {
    true
}
fn network_desired_state() -> String {
    "running".into()
}
fn network_reconnect_limit() -> u32 {
    crate::config::RECONNECT_LIMIT_DEFAULT
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
#[serde(rename_all = "snake_case")]
pub enum ReconnectState {
    Reconnecting,
    /// Past the limit without a backup radio: trying again every few minutes.
    RetryingSlowly,
    GaveUp,
}
/// Supervisor view of a lost coordinator link. `attempt` counts reconnection attempts
/// since the loss, including the one in progress or scheduled next.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
pub struct ReconnectStatus {
    pub status: ReconnectState,
    pub attempt: u32,
    pub since: String,
    pub next_attempt_at: Option<String>,
    pub give_up_at: Option<String>,
}
/// How the backup radio answers for the coordinator after taking over.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
#[serde(rename_all = "snake_case")]
pub enum BackupAddress {
    /// The backup radio already had the coordinator's address.
    Same,
    /// The backup radio was permanently given the coordinator's address.
    TakenOver,
    /// The backup radio uses its own address; some devices may need pairing again.
    Changed,
}
/// What zeesm last established about the main radio while the network runs on its backup.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
#[serde(rename_all = "snake_case")]
pub enum MainRadio {
    /// Not reachable since the switch; it may still run the network on air.
    Unreachable,
    /// Reachable again and holding no network.
    Released,
    /// Reachable again and reset, so it no longer runs the network; it still holds an older
    /// copy of it, which only moving back replaces.
    Stopped,
    /// Reachable and holding a different network, which zeesm leaves alone.
    OtherNetwork,
}
/// Occupied entries of the coordinator's link-key table, counted in a saved checkpoint. Every
/// device with a link key of its own, such as a Zigbee 4.0 device after key negotiation, and
/// every authentication token takes an entry; the radio reports the table's size.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
pub struct KeyTable {
    pub used: u16,
    pub size: u16,
    pub captured_at: String,
}
/// A network's security state as its latest saved checkpoint or snapshot recorded it: the
/// active network key's sequence number, the outgoing frame counters and how many devices hold
/// a link key of their own. Never key material; runtime information that changes no revision.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
pub struct SecurityState {
    pub captured_at: String,
    pub network_key_sequence: u8,
    /// The coordinator's outgoing NWK frame counter; for the host stack the durable bound
    /// every frame stays below.
    pub nwk_frame_counter: u32,
    /// The outgoing APS frame counter where the radio reports it (EmberZNet).
    pub aps_frame_counter: Option<u32>,
    /// The trust center derives each device's link key from a hashed key (EmberZNet).
    pub hashed_trust_center_link_key: Option<bool>,
    /// Devices whose own link key the checkpoint holds.
    pub device_link_keys: u16,
}
/// How the trust center admits devices, where the gateway sets it: new devices only while a
/// pairing window is open (and, when required, only with an install code), and when it sends
/// the network key again to a known device that rejoins without it.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
pub struct TrustCenterPolicy {
    pub install_codes_required: bool,
    pub trust_center_rejoins: TrustCenterRejoins,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
#[serde(rename_all = "snake_case")]
pub enum TrustCenterRejoins {
    /// Every known device.
    Always,
    /// A device with a link key of its own, or any device while a pairing window is open.
    OwnLinkKeyOrPairingWindow,
}
/// A network running on its backup radio after the main radio stopped responding.
/// Moving back is a user decision; the saved settings keep naming the main radio.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
pub struct BackupRun {
    pub main_coordinator_id: Uuid,
    pub backup_coordinator_id: Uuid,
    pub since: String,
    pub address: BackupAddress,
    pub main_radio: MainRadio,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, crate::held_bytes::Held)]
pub enum AttachStage {
    Transport,
    Coordinator,
    Identity,
    Recovery,
}
impl AttachStage {
    pub fn progress(self) -> Progress {
        let (stage, completed) = match self {
            Self::Transport => ("opening_transport", 0),
            Self::Coordinator => ("checking_coordinator", 1),
            Self::Identity => ("verifying_identity", 2),
            Self::Recovery => ("recovering_devices", 3),
        };
        Progress {
            stage: stage.into(),
            completed,
            total: 4,
        }
    }
}
/// Current attach evidence, cleared on disconnect and never restored as live evidence.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
pub struct CoordinatorCapabilities {
    pub protocol_version: Option<u16>,
    pub api_framing: Option<u8>,
    /// Queried from firmware; null when the backend has no such query.
    pub max_aps_payload: Option<u16>,
    pub permit_join_scope: PermitJoinScope,
    pub network_create: bool,
    pub security_backup: bool,
    pub security_restore: bool,
    #[serde(default)]
    pub transmit_power_management: bool,
    /// Firmware readback for this attached session; not the requested configuration.
    #[serde(default)]
    pub transmit_power_dbm: Option<i8>,
    /// Busy-channel (CCA) threshold the radio reports for this session; null when the backend
    /// does not read it or the firmware has none.
    #[serde(default)]
    pub cca_threshold_dbm: Option<i8>,
    /// `network.channel.set` is implemented for this backend and session.
    #[serde(default)]
    pub channel_management: bool,
    /// `network.key.rotate` is implemented for this backend and session.
    #[serde(default)]
    pub network_key_rotation: bool,
    /// `network.permit_join` can open pairing through one router (`via`).
    #[serde(default)]
    pub permit_join_via_router: bool,
    /// What `network.permit_join` accepts in `install_code`; null when the backend cannot
    /// give the trust center a device's install-code key.
    #[serde(default)]
    pub install_codes: Option<InstallCodes>,
    /// Touchlink scan, identify and reset (`network.touchlink.*`) are implemented for this
    /// backend and session: the driver carries Inter-PAN frames and, where the firmware
    /// declares it, the firmware supports them.
    #[serde(default)]
    pub touchlink: bool,
    /// The trust-center policy this session set; null where the radio firmware decides.
    #[serde(default)]
    pub trust_center: Option<TrustCenterPolicy>,
}
/// Install codes a backend accepts: 16-byte codes always, shorter ones and printed device
/// link keys where the firmware takes them.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
pub struct InstallCodes {
    /// 6-, 8- and 12-byte codes as well as 16-byte ones.
    pub short_codes: bool,
    /// Device link keys printed instead of an install code.
    pub link_keys: bool,
}
/// The widest pairing window a backend opens: the coordinator and every router
/// (`network`), only the coordinator, or the application-level emulator's network.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
#[serde(rename_all = "snake_case")]
pub enum PermitJoinScope {
    Network,
    Coordinator,
    EmulatedNetwork,
}
/// The longest pairing window `network.permit_join` opens, in seconds: Mgmt_Permit_Joining_req
/// carries the duration in one byte, and 255 would mean "until told otherwise", which Zigbee 3.0
/// no longer allows. A longer window is a fresh window opened when this one ends.
pub const MAX_PAIRING_SECONDS: u64 = 254;
/// Where an open pairing window applies: the whole network, one router, or only the
/// coordinator.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
#[serde(rename_all = "snake_case")]
pub enum PairingScope {
    Network,
    Router,
    Coordinator,
}
impl CoordinatorCapabilities {
    pub fn attach(
        protocol_version: Option<u16>,
        api_framing: Option<u8>,
        max_aps_payload: Option<u16>,
        permit_join_scope: PermitJoinScope,
    ) -> Self {
        Self {
            protocol_version,
            api_framing,
            max_aps_payload,
            permit_join_scope,
            network_create: false,
            security_backup: false,
            security_restore: false,
            transmit_power_management: false,
            transmit_power_dbm: None,
            cca_threshold_dbm: None,
            channel_management: false,
            network_key_rotation: false,
            permit_join_via_router: false,
            install_codes: None,
            touchlink: false,
            trust_center: None,
        }
    }
}
/// Fixed public codes/messages: transport errors and untrusted replies are never API text.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
#[serde(rename_all = "snake_case")]
pub enum CoordinatorDiagnostic {
    ConnectionFailed,
    CoordinatorCheckFailed,
    /// The coordinator restarted and is resuming the network saved in its memory.
    ResumingNetwork,
    /// The coordinator runs no network and has none saved.
    NoSavedNetwork,
    IdentityCheckFailed,
    /// Start found the coordinator radio blank; the network record keeps its choices.
    BlankRadio,
    RecoveryFailed,
    SettingsFailed,
    ConnectionLost,
    IdentityMismatch,
    InputLost,
    ReconnectStopped,
    BackupSwitchFailed,
    /// The configuration gives the established network a radio its coordinator state cannot
    /// move to; it stays stopped until its settings change.
    MigrationRequired,
}
impl CoordinatorDiagnostic {
    pub fn message(self) -> &'static str {
        match self {
            Self::ConnectionFailed => {
                "coordinator connection failed; check transport, ownership and TLS settings; retrying"
            }
            Self::CoordinatorCheckFailed => {
                "coordinator inspection failed; check firmware, protocol and existing network state; retrying without forming a network"
            }
            Self::ResumingNetwork => {
                "the coordinator restarted and is resuming its saved network; retrying"
            }
            Self::NoSavedNetwork => {
                "the coordinator is not running a network and has none saved; create the network again or restore a backup"
            }
            Self::BlankRadio => {
                "the coordinator radio has no network; restore the last backup or start a fresh network on it"
            }
            Self::IdentityCheckFailed => {
                "coordinator identity could not be verified against durable state; check storage and network diagnostics; retrying"
            }
            Self::SettingsFailed => {
                "coordinator transmit-power setting or readback failed; verify the requested value and firmware support, then start the network again"
            }
            Self::RecoveryFailed => {
                "coordinator attachment or inventory recovery failed after identity verification; retrying"
            }
            Self::ConnectionLost => {
                "coordinator connection lost; reconnecting and verifying identity"
            }
            Self::IdentityMismatch => {
                "coordinator/network identity mismatch; explicit migration or recovery required"
            }
            Self::InputLost => {
                "coordinator input failed validation or exceeded a processing budget; reports may be lost; reconnecting"
            }
            Self::ReconnectStopped => {
                "coordinator connection lost; automatic reconnection stopped; start the network to try again"
            }
            Self::BackupSwitchFailed => {
                "coordinator connection lost and switching to the backup radio failed; start the network to try the main radio again"
            }
            Self::MigrationRequired => {
                "the configuration assigns a radio that cannot take this network's coordinator state; assign its previous radio again, or a Z-Stack, EmberZNet, ZigbeeHostStack, deCONZ or ESPZB radio to move it there with network.recover"
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
pub struct CoordinatorIdentity {
    pub coordinator_ieee: String,
    pub extended_pan_id: String,
    pub pan_id: u16,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, crate::held_bytes::Held)]
pub struct Component {
    pub id: Uuid,
    pub key: String,
    pub endpoint: u8,
    pub capabilities: Vec<Capability>,
}
#[derive(
    Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held,
)]
#[serde(rename_all = "snake_case")]
pub enum HaExposure {
    None,
    #[default]
    Mqtt,
    Zha,
}
/// How far the device interview got. Derived from the stored descriptor: `incomplete`
/// lacks the Basic identity, `failed` means no endpoint description was read.
#[derive(
    Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held,
)]
#[serde(rename_all = "snake_case")]
pub enum InterviewStatus {
    #[default]
    Complete,
    Incomplete,
    Failed,
}
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct Resource {
    #[serde(default)]
    pub ha_exposure: HaExposure,
    #[serde(default)]
    pub interview: InterviewStatus,
    /// Set once someone renames the device; an automatic name follows the identified model.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub custom_name: bool,
    /// When the device announced that it left the network; it stays unavailable and keeps
    /// its records until it joins again, when it is back with its previous name, groups and
    /// settings, or someone removes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_at: Option<String>,
    /// The device's own availability settings (`device.availability.set`); absent when it
    /// follows the gateway's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability_settings: Option<crate::availability::Override>,
    /// When the device last joined its network: the join interview that made its record, or
    /// its return after it had left. Absent for a device the gateway only learned of (from a
    /// radio, a backup, an import) and for records kept from before the gateway recorded joins.
    /// An announcement, rejoin or join interview of a device that stayed on its network
    /// changes nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_at: Option<String>,
    pub id: Uuid,
    pub network_id: Uuid,
    pub revision: String,
    pub name: String,
    pub external_ids: ExternalIds,
    pub components: Vec<Component>,
    pub availability: String,
    pub manufacturer: String,
    pub model: String,
    pub profile_id: String,
}
/// A device's identifiers outside zeesm: for a Zigbee device its IEEE address, the protocol and
/// the network that scopes the address; a record made in tests may carry the address alone.
/// Kept inline in the record rather than as a JSON object, and written as that object was,
/// with its members in the same order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct ExternalIds {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ieee: Option<Box<str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    protocol: Option<Protocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<Uuid>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(rename_all = "lowercase")]
enum Protocol {
    Zigbee,
}
impl ExternalIds {
    /// A Zigbee device's identifiers on `network`.
    pub fn zigbee(network: Uuid, ieee: &str) -> Self {
        Self {
            ieee: Some(ieee.into()),
            protocol: Some(Protocol::Zigbee),
            scope: Some(network),
        }
    }
    /// The IEEE address alone.
    pub fn ieee_only(ieee: &str) -> Self {
        Self {
            ieee: Some(ieee.into()),
            ..Self::default()
        }
    }
    /// The IEEE address as the device record holds it.
    pub fn ieee(&self) -> Option<&str> {
        self.ieee.as_deref()
    }
    /// Whether the record holds exactly this IEEE address text.
    pub fn ieee_is(&self, ieee: &str) -> bool {
        self.ieee() == Some(ieee)
    }
}
/// A current reading. Every device keeps one per property, so its texts are compact: the
/// quality and source share a constant when they are one of the usual values, the revision is
/// a number (0 for none) and the time is milliseconds. API, inventory rows and the overlay see
/// the same strings as before.
#[derive(Clone, Debug, crate::held_bytes::Held)]
pub struct Observation {
    pub value: Value,
    pub quality: Text,
    pub observed_at: Option<Stamp>,
    pub source: Text,
    pub revision: u64,
    pub stale: bool,
}
/// A text that is usually one of a few constants.
pub type Text = std::borrow::Cow<'static, str>;
/// The usual reading qualities and sources: equal texts from storage share these.
const SHARED_TEXTS: [&str; 10] = [
    "known",
    "unknown",
    "unavailable",
    "reported",
    "zigbee.report",
    "zigbee.command_response",
    "profile_assignment",
    "device_interview",
    "catalog_activation",
    "radio",
];
/// `text` as a shared constant when it is a usual one, otherwise owned.
pub fn shared(text: String) -> Text {
    match SHARED_TEXTS.iter().find(|t| **t == text) {
        Some(t) => Text::Borrowed(t),
        None => Text::Owned(text),
    }
}
/// A reading's time in milliseconds since the Unix epoch, written as [`now`] writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, crate::held_bytes::Held)]
pub struct Stamp(i64);
impl Stamp {
    pub fn now() -> Self {
        Self(Utc::now().timestamp_millis())
    }
    /// An RFC 3339 time; it keeps milliseconds.
    pub fn parse(text: &str) -> Option<Self> {
        chrono::DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|t| Self(t.timestamp_millis()))
    }
    /// Days since the Unix epoch, in UTC.
    pub fn day(self) -> Option<i32> {
        i32::try_from(self.0.div_euclid(86_400_000)).ok()
    }
}
impl std::fmt::Display for Stamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let time = chrono::DateTime::<Utc>::from_timestamp_millis(self.0).ok_or(std::fmt::Error)?;
        f.write_str(&time.to_rfc3339_opts(SecondsFormat::Millis, true))
    }
}
impl Serialize for Stamp {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}
/// The revision as stored and served: a decimal string, empty for none (0).
pub fn revision_text(revision: u64) -> String {
    if revision == 0 {
        String::new()
    } else {
        revision.to_string()
    }
}
/// Reads [`revision_text`].
pub fn parse_revision(text: &str) -> Option<u64> {
    if text.is_empty() {
        Some(0)
    } else {
        text.parse().ok()
    }
}
impl Serialize for Observation {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("Observation", 6)?;
        s.serialize_field("value", &self.value)?;
        s.serialize_field("quality", &*self.quality)?;
        s.serialize_field("observed_at", &self.observed_at)?;
        s.serialize_field("source", &*self.source)?;
        s.serialize_field("revision", &revision_text(self.revision))?;
        s.serialize_field("stale", &self.stale)?;
        s.end()
    }
}
impl<'de> Deserialize<'de> for Observation {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        #[derive(Deserialize)]
        struct Stored {
            value: Value,
            quality: String,
            observed_at: Option<String>,
            source: String,
            revision: String,
            stale: bool,
        }
        let s = Stored::deserialize(deserializer)?;
        Observation::from_stored(
            s.value,
            s.quality,
            s.observed_at,
            s.source,
            s.revision,
            s.stale,
        )
        .ok_or_else(|| D::Error::custom("invalid observation time or revision"))
    }
}
impl Observation {
    /// A reading from its stored texts; `None` when the time or revision does not parse.
    pub fn from_stored(
        value: Value,
        quality: String,
        observed_at: Option<String>,
        source: String,
        revision: String,
        stale: bool,
    ) -> Option<Self> {
        Some(Self {
            value,
            quality: shared(quality),
            observed_at: match observed_at {
                Some(t) => Some(Stamp::parse(&t)?),
                None => None,
            },
            source: shared(source),
            revision: parse_revision(&revision)?,
            stale,
        })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Cursor {
    pub epoch: Uuid,
    pub seq: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    // An internal lookup hint, never a grant or part of the wire contract.
    #[serde(skip)]
    pub(crate) owner_resource: Option<Uuid>,
    pub cursor: Cursor,
    pub kind: String,
    pub target: Target,
    pub data: Value,
    pub observed_at: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub kind: String,
    pub id: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct OperationRequest {
    pub request_id: Uuid,
    pub admit_before: String,
    pub target: Target,
    pub action: String,
    #[serde(default = "object")]
    pub arguments: Value,
    #[serde(
        default = "timeout",
        deserialize_with = "crate::json_numbers::deserialize_unsigned"
    )]
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<String>,
    /// Keep the operation open after the device acknowledged a command for up to this many
    /// milliseconds, until the device reports the state it was asked for
    /// ([`crate::evidence::expectations`]). Without it the outcome follows the acknowledgement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_within_ms: Option<u64>,
}
fn object() -> Value {
    json!({})
}
fn timeout() -> u64 {
    30_000
}
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct StateExpectation {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_value: Option<Value>,
}
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct Operation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<Progress>,
    pub operation_id: Uuid,
    pub request_id: Uuid,
    pub target: Target,
    pub action: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub deadline: String,
    pub evidence: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state_expectations: Vec<StateExpectation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outcomes: Vec<Value>,
    pub result: Option<Value>,
    pub error: Option<Value>,
    #[serde(skip)]
    pub principal_id: String,
    #[serde(skip)]
    pub request_hash: String,
}
impl Operation {
    pub fn active(&self) -> bool {
        ["queued", "running"].contains(&self.status.as_str())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
pub struct Progress {
    pub stage: String,
    pub completed: u16,
    pub total: u16,
}
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct Group {
    pub id: Uuid,
    pub network_id: Uuid,
    pub name: String,
    pub revision: String,
    pub zigbee_group_id: u16,
    pub members: Vec<Uuid>,
    #[serde(default)]
    pub pending_removals: Vec<Uuid>,
    pub confirmed_members: Vec<Uuid>,
    pub observed_revision: Option<String>,
    pub status: String,
    pub outcomes: Vec<Value>,
    /// Components of removed devices whose membership could not be erased on the device: it
    /// was unreachable or did not confirm. They block nothing and are never sent again; they
    /// keep the removed record's place for a replacement or a restore. At most
    /// [`crate::groups::LEFT_LIMIT`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_on_devices: Vec<Uuid>,
    /// The controller endpoint component that direct-control setup created this group for.
    /// Stopping that direct control removes the group only when this is set and nothing else
    /// uses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller: Option<Uuid>,
}
#[derive(Clone, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct RemovedGroup {
    pub group: Group,
    pub removed_at: String,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Inventory {
    #[serde(default)]
    pub catalog_revision: String,
    // Empty maps are stored as no rows, so every map defaults when absent.
    #[serde(default)]
    pub networks: Section<BTreeMap<Uuid, Network>>,
    #[serde(default)]
    pub topology: Section<Stamped<Uuid, crate::topology::Snapshot>>,
    #[serde(default)]
    pub resources: Section<Stamped<Uuid, Resource>>,
    #[serde(default)]
    pub removed_resources: Section<Stamped<Uuid, RemovedResource>>,
    #[serde(default)]
    pub descriptors: Section<Stamped<Uuid, crate::radio::Descriptor>>,
    #[serde(default)]
    pub profile_assignments: Section<BTreeMap<Uuid, String>>,
    #[serde(default, skip_serializing_if = "crate::section::empty_stamped")]
    pub device_setup: Section<Stamped<Uuid, crate::device_setup::Record>>,
    /// The reporting each device is known to be configured with, keyed by the device.
    #[serde(default, skip_serializing_if = "crate::section::empty_stamped")]
    pub reportings: Section<Stamped<Uuid, Vec<crate::reporting::Configured>>>,
    /// Changes with every report; entries carry change stamps so commits encode only them.
    #[serde(default)]
    pub state: Section<crate::section::Stamped<String, Observation>>,
    #[serde(default)]
    pub groups: Section<Stamped<Uuid, Group>>,
    #[serde(default)]
    pub removed_groups: Section<BTreeMap<Uuid, RemovedGroup>>,
    #[serde(default)]
    pub group_intents: Section<BTreeMap<Uuid, crate::groups::Intent>>,
    #[serde(default)]
    /// Stamped like observations: binding outcomes change entries one at a time.
    pub bindings: Section<crate::section::Stamped<Uuid, crate::bindings::Binding>>,
    #[serde(default)]
    pub binding_intents: Section<BTreeMap<Uuid, crate::bindings::Intent>>,
    #[serde(default)]
    pub scenes: Section<Stamped<Uuid, crate::scenes::Scene>>,
    #[serde(default)]
    pub scene_intents: Section<BTreeMap<Uuid, crate::scenes::Intent>>,
    /// Unfinished device replacements, keyed by the replaced device.
    #[serde(default, skip_serializing_if = "crate::section::empty")]
    pub replacements: Section<BTreeMap<Uuid, crate::replacement::Journal>>,
    #[serde(default)]
    pub revoked_principals: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub managed_credentials: Section<BTreeMap<String, crate::credentials::Record>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_password: Option<crate::browser_password::Record>,
    #[serde(default)]
    pub bridge_requests: Section<BTreeMap<String, BridgeRequest>>,
    /// Scheduled firmware updates, at most one per device.
    #[serde(default, skip_serializing_if = "crate::section::empty")]
    pub ota_schedules: Section<BTreeMap<Uuid, crate::ota_schedule::Schedule>>,
}
#[derive(Clone, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct RemovedResource {
    pub id: Uuid,
    pub resource: Resource,
    pub descriptor: Option<crate::radio::Descriptor>,
    pub assignment: Option<String>,
    pub removed_at: String,
}
impl Inventory {
    pub fn catalog_revision(&self) -> &str {
        if self.catalog_revision.is_empty() {
            "0"
        } else {
            &self.catalog_revision
        }
    }
    pub fn resource_metadata(&self, id: Uuid) -> Option<&Resource> {
        self.resources
            .get(&id)
            .or_else(|| self.removed_resources.get(&id).map(|v| &v.resource))
    }
    pub fn resources_with_removed(&self) -> impl Iterator<Item = &Resource> {
        self.resources
            .values()
            .chain(self.removed_resources.values().map(|v| &v.resource))
    }
    /// The component belongs to a removed device record, not to a current device.
    pub fn removed_component(&self, id: Uuid) -> bool {
        self.removed_resources
            .values()
            .any(|r| r.resource.components.iter().any(|c| c.id == id))
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct BridgeRequest {
    pub payload_hash: String,
    pub request: OperationRequest,
    pub expires_at: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct ApiError {
    pub code: String,
    pub message: String,
    pub request_id: Option<String>,
    /// Transient refusals end with the work that causes them; clients retry after this delay.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u32>,
    #[serde(skip)]
    pub status: u16,
    /// Structured facts an operation error carries beside its message; not part of HTTP
    /// error bodies.
    #[serde(skip)]
    pub details: Option<Value>,
}
impl ApiError {
    pub fn new(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
            request_id: None,
            retry_after_ms: Self::transient(code).then_some(1000),
            details: None,
        }
    }
    /// Refusals that end with the network start or stop, the settings change or the network's
    /// backup or channel scan that causes them.
    fn transient(code: &str) -> bool {
        matches!(
            code,
            "network_transition_conflict" | "configuration_in_progress" | "network_maintenance"
        )
    }
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
    /// The error as an operation records it.
    pub fn operation_error(&self) -> Value {
        let mut error = serde_json::json!({"code":self.code,"message":self.message});
        if let Some(Value::Object(details)) = &self.details {
            for (key, value) in details {
                error[key] = value.clone();
            }
        }
        error
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(422, "invalid_arguments", message)
    }
    pub fn unavailable() -> Self {
        Self::new(503, "unavailable", "service is unavailable")
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // Tell HTTP clients when to retry a transient refusal.
        let transient = self.retry_after_ms.is_some();
        let mut response = (
            StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Json(self),
        )
            .into_response();
        if transient {
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("1"),
            );
        }
        response
    }
}
#[cfg(test)]
mod observation_tests {
    use super::*;
    use std::borrow::Cow;
    #[test]
    fn readings_serialize_exactly_as_their_stored_text() {
        let stored = json!({"value":21.5,"quality":"known","observed_at":"2026-10-11T20:12:48.945Z","source":"zigbee.report","revision":"7","stale":false});
        let reading: Observation = serde_json::from_value(stored.clone()).unwrap();
        assert_eq!(reading.revision, 7);
        assert_eq!(
            reading.observed_at,
            Stamp::parse("2026-10-11T20:12:48.945Z")
        );
        assert!(matches!(reading.quality, Cow::Borrowed("known")));
        assert!(matches!(reading.source, Cow::Borrowed("zigbee.report")));
        assert_eq!(serde_json::to_value(&reading).unwrap(), stored);
        // Field order is part of the stored rows' text.
        assert_eq!(
            serde_json::to_string(&reading).unwrap(),
            r#"{"value":21.5,"quality":"known","observed_at":"2026-10-11T20:12:48.945Z","source":"zigbee.report","revision":"7","stale":false}"#
        );
    }
    #[test]
    fn unusual_texts_and_missing_revisions_keep_their_meaning() {
        let stored = json!({"value":null,"quality":"unknown","observed_at":null,"source":"some.adapter","revision":"","stale":true});
        let reading: Observation = serde_json::from_value(stored.clone()).unwrap();
        assert_eq!(reading.revision, 0);
        assert_eq!(reading.observed_at, None);
        assert!(matches!(&reading.source, Cow::Owned(s) if s == "some.adapter"));
        assert_eq!(serde_json::to_value(&reading).unwrap(), stored);
        // A time with an offset reads as the same instant, written in UTC.
        let offset = json!({"value":1,"quality":"known","observed_at":"2026-10-11T22:12:48+02:00","source":"radio","revision":"2","stale":false});
        let reading: Observation = serde_json::from_value(offset).unwrap();
        assert_eq!(
            reading.observed_at.unwrap().to_string(),
            "2026-10-11T20:12:48.000Z"
        );
        assert_eq!(
            Stamp::parse("2026-10-11T00:00:00Z").and_then(Stamp::day),
            Some(20_737)
        );
    }
    #[test]
    fn readings_with_an_invalid_time_or_revision_are_refused() {
        for (time, revision) in [("yesterday", "1"), ("2026-10-11T20:12:48Z", "x")] {
            let stored = json!({"value":1,"quality":"known","observed_at":time,"source":"radio","revision":revision,"stale":false});
            assert!(
                serde_json::from_value::<Observation>(stored).is_err(),
                "{time} {revision}"
            );
        }
    }
}
#[cfg(test)]
mod external_id_tests {
    use super::*;
    #[test]
    fn typed_identifiers_are_written_as_the_json_object_was() {
        let network = Uuid::new_v4();
        let ieee = "0x00124b0000000001";
        // The object form sorted its members; the typed record writes the same text.
        let object = json!({"protocol":"zigbee","scope":network,"ieee":ieee});
        let typed = ExternalIds::zigbee(network, ieee);
        assert_eq!(
            serde_json::to_string(&typed).unwrap(),
            serde_json::to_string(&object).unwrap()
        );
        assert_eq!(
            serde_json::from_value::<ExternalIds>(object).unwrap(),
            typed
        );
        assert_eq!(typed.ieee(), Some(ieee));
        assert!(typed.ieee_is(ieee));
        assert!(!typed.ieee_is("0x00124B0000000001"));
        // Records without some or all members keep them absent.
        assert_eq!(
            serde_json::to_string(&ExternalIds::ieee_only(ieee)).unwrap(),
            format!(r#"{{"ieee":"{ieee}"}}"#)
        );
        let empty = serde_json::from_str::<ExternalIds>("{}").unwrap();
        assert_eq!(serde_json::to_string(&empty).unwrap(), "{}");
        assert_eq!(empty.ieee(), None);
        // Anything else is a damaged record, not silently dropped.
        for stored in [
            json!({"ieee":ieee,"nwk":"0x1234"}),
            json!({"protocol":"thread"}),
            json!({"scope":"network"}),
            json!({"ieee":7}),
        ] {
            assert!(
                serde_json::from_value::<ExternalIds>(stored.clone()).is_err(),
                "{stored}"
            );
        }
    }
}
#[cfg(test)]
mod api_error_tests {
    use super::*;
    #[test]
    fn transient_refusals_tell_clients_when_to_retry() {
        let retry = |code: &str| {
            ApiError::new(409, code, "x")
                .into_response()
                .headers()
                .get(axum::http::header::RETRY_AFTER)
                .map(|v| v.to_str().unwrap().to_owned())
        };
        assert_eq!(retry("network_transition_conflict").as_deref(), Some("1"));
        assert_eq!(retry("configuration_in_progress").as_deref(), Some("1"));
        assert_eq!(retry("network_maintenance").as_deref(), Some("1"));
        assert_eq!(retry("revision_conflict"), None);
    }
}
pub type ApiResult<T> = Result<T, ApiError>;
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct CancellationRequest {
    pub request_id: Uuid,
    pub admit_before: String,
}
