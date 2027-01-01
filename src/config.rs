use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, net::SocketAddr, path::PathBuf};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(
        default,
        skip_serializing_if = "crate::backup_export::Settings::is_default"
    )]
    pub backup: crate::backup_export::Settings,
    #[serde(
        default,
        skip_serializing_if = "crate::availability::Settings::is_default"
    )]
    pub availability: crate::availability::Settings,
    #[serde(
        default,
        skip_serializing_if = "crate::device_setup::Settings::is_default"
    )]
    pub device_setup: crate::device_setup::Settings,
    /// Firmware index sources for device update checks; omitted while default.
    #[serde(
        default,
        skip_serializing_if = "crate::ota_index::Settings::is_default"
    )]
    pub ota: crate::ota_index::Settings,
    #[serde(default = "schema")]
    pub schema_version: u32,
    /// Earlier configurations chose a resource profile (`compact` or `standard`). Limits no
    /// longer depend on one: a file or saved document that still names one loads unchanged
    /// and drops the setting when it is written again.
    #[serde(default, rename = "resource_profile", skip_serializing)]
    legacy_resource_profile: Option<String>,
    pub data_dir: PathBuf,
    #[serde(default)]
    pub development_catalog: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_repository: Option<crate::catalog_install::Repository>,
    #[serde(default)]
    pub api: Api,
    #[serde(default)]
    pub ui: Ui,
    #[serde(default)]
    pub networks: Vec<NetworkConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coordinators: Vec<CoordinatorConfig>,
    #[serde(default)]
    pub mqtt: Mqtt,
    #[serde(default)]
    pub mcp: Mcp,
    #[serde(default)]
    pub zha: Connector,
    /// ZigbeeHostStack, off by default; omitted while off.
    #[serde(default, skip_serializing_if = "HostStack::is_default")]
    pub host_stack: HostStack,
}
/// The optional ZigbeeHostStack driver. Nothing of it runs until a radio uses it, so turning it
/// on takes effect at once; radios with the `zhs` driver need it on. The other settings apply
/// to every network that runs on it, when the network starts; values at their defaults are not
/// written out, so earlier files keep their fingerprints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostStack {
    #[serde(default)]
    pub enabled: bool,
    /// New devices join only with a key derived from their install code.
    #[serde(default, skip_serializing_if = "is_false")]
    pub require_install_codes: bool,
    /// A device without its own link key may rejoin unsecured, receiving the network key under
    /// the well-known key, while pairing is closed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_unsecured_rejoins: bool,
    /// End devices each coordinator accepts as its own children; devices already connected
    /// keep their place.
    #[serde(
        default = "host_direct_children",
        skip_serializing_if = "is_host_direct_children"
    )]
    pub max_direct_children: u8,
    /// Channel-access attempts per frame (IEEE 802.15.4 CSMA backoffs).
    #[serde(
        default = "host_csma_backoffs",
        skip_serializing_if = "is_host_csma_backoffs"
    )]
    pub csma_backoffs: u8,
    /// Retries of a frame the receiver did not acknowledge.
    #[serde(
        default = "host_frame_retries",
        skip_serializing_if = "is_host_frame_retries"
    )]
    pub frame_retries: u8,
    /// Busy-channel (CCA) threshold written to the radio; its firmware default when absent or
    /// when the firmware has no such setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cca_threshold_dbm: Option<i8>,
}
/// The most direct end-device children a ZigbeeHostStack coordinator takes.
pub const HOST_DIRECT_CHILDREN: std::ops::RangeInclusive<u8> = 1..=64;
pub const HOST_CSMA_BACKOFFS: std::ops::RangeInclusive<u8> = 0..=5;
pub const HOST_FRAME_RETRIES: std::ops::RangeInclusive<u8> = 0..=7;
pub const HOST_CCA_THRESHOLD_DBM: std::ops::RangeInclusive<i8> = -110..=-30;
fn is_false(value: &bool) -> bool {
    !*value
}
fn host_direct_children() -> u8 {
    *HOST_DIRECT_CHILDREN.end()
}
fn is_host_direct_children(value: &u8) -> bool {
    *value == host_direct_children()
}
fn host_csma_backoffs() -> u8 {
    4
}
fn is_host_csma_backoffs(value: &u8) -> bool {
    *value == host_csma_backoffs()
}
fn host_frame_retries() -> u8 {
    3
}
fn is_host_frame_retries(value: &u8) -> bool {
    *value == host_frame_retries()
}
impl Default for HostStack {
    fn default() -> Self {
        Self {
            enabled: false,
            require_install_codes: false,
            allow_unsecured_rejoins: false,
            max_direct_children: host_direct_children(),
            csma_backoffs: host_csma_backoffs(),
            frame_retries: host_frame_retries(),
            cca_threshold_dbm: None,
        }
    }
}
impl HostStack {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
    /// Everything but the switch: what a running host-stack network would need to restart for.
    pub fn network_settings(&self) -> Self {
        Self {
            enabled: false,
            ..self.clone()
        }
    }
    fn validate(&self) -> Result<()> {
        if !HOST_DIRECT_CHILDREN.contains(&self.max_direct_children) {
            bail!("ZigbeeHostStack direct children must be between 1 and 64");
        }
        if !HOST_CSMA_BACKOFFS.contains(&self.csma_backoffs) {
            bail!("ZigbeeHostStack channel access attempts must be between 0 and 5");
        }
        if !HOST_FRAME_RETRIES.contains(&self.frame_retries) {
            bail!("ZigbeeHostStack frame retries must be between 0 and 7");
        }
        if self
            .cca_threshold_dbm
            .is_some_and(|t| !HOST_CCA_THRESHOLD_DBM.contains(&t))
        {
            bail!("ZigbeeHostStack busy-channel threshold must be between -110 and -30 dBm");
        }
        Ok(())
    }
}
/// Devices the gateway registers across all its networks: a selected operating limit, not
/// demonstrated RF capacity. How many networks run at once is not limited; each needs its own
/// coordinator radio, and a gateway holds at most `saved_networks::NETWORK_LIMIT` networks.
pub const DEVICE_LIMIT: usize = 1000;
/// Async worker threads and blocking threads the daemon runs.
pub const RUNTIME_THREADS: usize = 2;
fn schema() -> u32 {
    1
}
impl Config {
    /// The resource profile builds before its removal stored, `compact` when none was named.
    pub(crate) fn legacy_resource_profile(&self) -> &str {
        self.legacy_resource_profile.as_deref().unwrap_or("compact")
    }
    /// A connector's network grant after its exclusions: empty still means every network,
    /// and a grant left with no shared network names the nil network, which matches none.
    pub fn shared_networks(&self, excluded: &[Uuid], grant: &[Uuid]) -> Vec<Uuid> {
        if excluded.is_empty() {
            return grant.to_vec();
        }
        let shared: Vec<Uuid> = if grant.is_empty() {
            self.networks.iter().map(|n| n.id).collect()
        } else {
            grant.to_vec()
        }
        .into_iter()
        .filter(|id| !excluded.contains(id))
        .collect();
        if shared.is_empty() {
            vec![Uuid::nil()]
        } else {
            shared
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Api {
    pub listen: SocketAddr,
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    #[serde(default)]
    pub credentials: Vec<Credential>,
    #[serde(default)]
    pub tls: Option<Tls>,
    #[serde(default = "unix_socket")]
    pub unix_socket: PathBuf,
    #[serde(default)]
    pub administrator_uid: u32,
    #[serde(default)]
    pub unix_peers: std::collections::BTreeMap<String, String>,
    /// Serve the API and web UI without TLS on an address other than loopback, with a
    /// session cookie browsers keep over plain HTTP. Only a build with the `lan-http`
    /// feature accepts it. Off is the default and is not written out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plain_http: bool,
}
impl Default for Api {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8787".parse().unwrap(),
            token_file: None,
            credentials: vec![],
            tls: None,
            unix_socket: unix_socket(),
            administrator_uid: 0,
            unix_peers: Default::default(),
            plain_http: false,
        }
    }
}
/// Hosts without Unix sockets (Windows) have no local socket by default.
fn unix_socket() -> PathBuf {
    if cfg!(unix) {
        "/run/zeesm/api.sock".into()
    } else {
        PathBuf::new()
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    pub certificate_file: PathBuf,
    pub private_key_file: PathBuf,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    pub principal: String,
    pub token_file: PathBuf,
    pub scopes: Vec<String>,
    #[serde(default)]
    pub networks: Vec<Uuid>,
    #[serde(default)]
    pub resources: Vec<Uuid>,
    #[serde(default)]
    pub expires_at: Option<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ui {
    pub enabled: bool,
    pub assets_dir: PathBuf,
    /// HTTPS directory offering optional language packs (`index.json` plus `<locale>.json`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language_packs_url: Option<String>,
    /// Pages that may show the web UI inside a frame. `none` is the default and is not
    /// written out, so stored fingerprints stay the same.
    #[serde(skip_serializing_if = "Embedding::is_none")]
    pub embedding: Embedding,
}
impl Default for Ui {
    fn default() -> Self {
        Self {
            enabled: false,
            assets_dir: "ui/dist".into(),
            language_packs_url: None,
            embedding: Embedding::None,
        }
    }
}
/// Pages allowed to show the web UI inside a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Embedding {
    /// No page, so another site cannot draw over the UI.
    #[default]
    None,
    /// Pages served from the host name or address the browser used for the gateway, on any
    /// port: the web interface of a hub that embeds the applications it hosts.
    SameHost,
}
impl Embedding {
    fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}
#[derive(Clone, Default, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Connector {
    pub enabled: bool,
    /// Networks this connector does not share; empty shares every network.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub excluded_networks: Vec<Uuid>,
}
#[derive(Clone, Default, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mcp {
    pub enabled: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub resource: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub issuer: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub jwks_url: String,
    /// PEM certificate authorities trusted for the JWKS endpoint instead of the public roots,
    /// for an authorization server with a private certificate authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jwks_ca_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub principals: Vec<McpPrincipal>,
    /// Networks MCP users cannot see or control; empty shares every network.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub excluded_networks: Vec<Uuid>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpPrincipal {
    pub subject: String,
    pub scopes: Vec<String>,
    #[serde(default)]
    pub networks: Vec<Uuid>,
    #[serde(default)]
    pub resources: Vec<Uuid>,
}
impl Mcp {
    pub fn principal(&self, subject: &str) -> String {
        format!(
            "mcp:{}",
            Uuid::new_v5(
                &Uuid::NAMESPACE_URL,
                format!("{}\0{subject}", self.issuer).as_bytes()
            )
        )
    }
    pub fn fingerprint(&self) -> [u8; 32] {
        crate::profiles::content_fingerprint(self)
    }
    pub fn policy(&self, principal: &str) -> Option<crate::permissions::Policy> {
        self.enabled.then_some(())?;
        principal.strip_prefix("mcp:")?;
        let grant = self
            .principals
            .iter()
            .find(|p| self.principal(&p.subject) == principal)?;
        Some(crate::permissions::Policy {
            admin: false,
            scopes: grant.scopes.clone(),
            networks: grant.networks.clone(),
            resources: grant.resources.clone(),
        })
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mqtt {
    pub enabled: bool,
    pub broker: String,
    pub protocol: String,
    pub client_id: String,
    pub username: Option<String>,
    pub password_file: Option<PathBuf>,
    pub tls: Option<BrokerTls>,
    pub discovery: bool,
    pub base_topics: std::collections::BTreeMap<Uuid, String>,
    /// Allow `device/ota_update/update` to offer any staged OTA image. Default off;
    /// omitted from normalized configuration while disabled.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ota_updates: bool,
    /// Networks with no broker session or topics; empty publishes every network.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub excluded_networks: Vec<Uuid>,
    /// First topic segment of Home Assistant discovery topics and of its `status` birth topic.
    #[serde(skip_serializing_if = "is_default_discovery_prefix")]
    pub discovery_prefix: String,
    /// Publish device and group state retained, so a subscriber gets the last state at once.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub retain_state: bool,
    /// Serve destructive requests as Zigbee2MQTT does: device removal, a fresh network that
    /// replaces a network's record, and restores that accept incomplete devices, other
    /// coordinator firmware or another radio co-processor. On unless switched off; omitted while
    /// on.
    #[serde(default = "enabled_by_default", skip_serializing_if = "bool_is_true")]
    pub destructive_requests: bool,
    /// Minutes between `bridge/health` reports (memory, CPU, devices, free disk), which also
    /// give each network's bridge device its gateway and coordinator sensors in Home
    /// Assistant. 0, the default, reports nothing; omitted while 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub health_interval_minutes: u16,
}
/// Longest `[mqtt].health_interval_minutes`: one day.
pub const HEALTH_INTERVAL_LIMIT: u16 = 1440;
fn is_zero(value: &u16) -> bool {
    *value == 0
}
pub const DEFAULT_DISCOVERY_PREFIX: &str = "homeassistant";
fn is_default_discovery_prefix(prefix: &str) -> bool {
    prefix == DEFAULT_DISCOVERY_PREFIX
}
impl Default for Mqtt {
    fn default() -> Self {
        Self {
            enabled: false,
            broker: "127.0.0.1:1883".into(),
            protocol: "3.1.1".into(),
            client_id: "zeesm".into(),
            username: None,
            password_file: None,
            tls: None,
            discovery: false,
            base_topics: Default::default(),
            ota_updates: false,
            excluded_networks: vec![],
            discovery_prefix: DEFAULT_DISCOVERY_PREFIX.into(),
            retain_state: false,
            destructive_requests: true,
            health_interval_minutes: 0,
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrokerTls {
    pub ca_file: PathBuf,
    #[serde(default)]
    pub client_identity: Option<Tls>,
}
impl Mqtt {
    pub fn endpoint(&self) -> Result<(String, u16)> {
        if let Ok(address) = self.broker.parse::<SocketAddr>() {
            if address.port() == 0 {
                bail!("MQTT port must be nonzero");
            }
            return Ok((address.ip().to_string(), address.port()));
        }
        let (host, port) = self
            .broker
            .rsplit_once(':')
            .context("MQTT broker requires host:port")?;
        let port = port.parse::<u16>().context("invalid MQTT broker port")?;
        if port == 0
            || host.is_empty()
            || host.len() > 253
            || !host
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.')
        {
            bail!("invalid MQTT broker host or port");
        }
        Ok((host.to_owned(), port))
    }
}
fn enabled_by_default() -> bool {
    true
}
fn bool_is_true(value: &bool) -> bool {
    *value
}
pub const RECONNECT_LIMIT_DEFAULT: u32 = 600;
/// Shortest and longest finite reconnection limits; 0 means keep trying.
pub const RECONNECT_LIMIT_RANGE: std::ops::RangeInclusive<u32> = 10..=86_400;
fn reconnect_limit_default() -> u32 {
    RECONNECT_LIMIT_DEFAULT
}
fn reconnect_limit_is_default(value: &u32) -> bool {
    *value == RECONNECT_LIMIT_DEFAULT
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryPolicy {
    #[default]
    RestoreBlank,
    Manual,
}
impl RecoveryPolicy {
    pub fn is_default(&self) -> bool {
        *self == Self::RestoreBlank
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkConfig {
    pub id: Uuid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_id: Option<Uuid>,
    // Read older inline-radio configurations without changing saved fingerprints.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub backend: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub transport: String,
    pub mode: String,
    #[serde(default = "enabled_by_default", skip_serializing_if = "bool_is_true")]
    pub autostart: bool,
    #[serde(default, skip_serializing_if = "RecoveryPolicy::is_default")]
    pub recovery: RecoveryPolicy,
    /// Re-attach automatically after the coordinator link is lost.
    #[serde(default = "enabled_by_default", skip_serializing_if = "bool_is_true")]
    pub reconnect: bool,
    /// Seconds of failed reconnection before giving up; 0 keeps trying.
    #[serde(
        default = "reconnect_limit_default",
        skip_serializing_if = "reconnect_limit_is_default"
    )]
    pub reconnect_limit_seconds: u32,
    /// Spare radio that takes over this network when reconnection gives up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_coordinator_id: Option<Uuid>,
    /// Permanently give the backup radio this network's coordinator address when it takes
    /// over (EmberZNet allows writing it once per radio), so devices keep their links.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub backup_takes_address: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transmit_power_dbm: Option<i8>,
    /// Per-network log level; absent uses the daemon filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logging: Option<crate::logging::Settings>,
    /// Count what devices send and which frames to them fail (`crate::traffic`); off holds
    /// no memory for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub traffic_statistics: bool,
    #[serde(default)]
    pub serial: Option<Serial>,
    #[serde(default)]
    pub tls: Option<ClientTls>,
    #[serde(default)]
    pub xbee: Option<XBee>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct XBee {
    pub api_mode: u8,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Serial {
    pub baud: u32,
    pub flow_control: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClientTls {
    pub server_name: String,
    pub ca_file: PathBuf,
    #[serde(default)]
    pub client_identity: Option<Tls>,
}
/// A physical coordinator device holding one or more radios. Networks are assigned to a
/// radio by its id (`NetworkConfig::coordinator_id`). A one-radio coordinator whose radio
/// shares the coordinator id is stored in the flat form `{id, name, backend, transport, …}`,
/// so earlier configurations keep their saved text, fingerprints and assignments.
#[derive(Clone, Debug)]
pub struct CoordinatorConfig {
    pub id: Uuid,
    pub name: String,
    /// Identifier of the connection preset the coordinator was added from, when any.
    pub model: Option<String>,
    /// The MAC address a network coordinator reports on its information page, lower-case with
    /// colons: the device's identity wherever it is reached, so a search recognizes it at
    /// another address.
    pub mac: Option<String>,
    /// A USB coordinator's identity: its USB vendor and product ID and the serial number of its
    /// USB chip, `vvvv:pppp/serial`, so a search recognizes it at another port.
    pub usb: Option<String>,
    pub radios: Vec<RadioConfig>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RadioConfig {
    pub id: Uuid,
    /// Short label distinguishing radios of one coordinator, such as its chip.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub backend: String,
    pub transport: String,
    #[serde(default)]
    pub serial: Option<Serial>,
    #[serde(default)]
    pub tls: Option<ClientTls>,
    #[serde(default)]
    pub xbee: Option<XBee>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CoordinatorForm {
    id: Uuid,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mac: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    usb: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    radios: Vec<RadioConfig>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    backend: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    transport: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    serial: Option<Serial>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tls: Option<ClientTls>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    xbee: Option<XBee>,
}
impl<'de> Deserialize<'de> for CoordinatorConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let form = CoordinatorForm::deserialize(deserializer)?;
        let inline = !form.backend.is_empty()
            || !form.transport.is_empty()
            || form.serial.is_some()
            || form.tls.is_some()
            || form.xbee.is_some();
        let radios = match (inline, form.radios.is_empty()) {
            (true, true) => vec![RadioConfig {
                id: form.id,
                name: String::new(),
                backend: form.backend,
                transport: form.transport,
                serial: form.serial,
                tls: form.tls,
                xbee: form.xbee,
            }],
            (false, false) => form.radios,
            (true, false) => {
                return Err(D::Error::custom(
                    "a coordinator lists either radios or one inline radio, not both",
                ));
            }
            (false, true) => return Err(D::Error::custom("a coordinator needs a radio")),
        };
        Ok(Self {
            id: form.id,
            name: form.name,
            model: form.model,
            mac: form.mac,
            usb: form.usb,
            radios,
        })
    }
}
/// The flat form keeps the field order and the explicit `null` optional settings of
/// configurations saved before multi-radio coordinators, so their fingerprints still match.
#[derive(Serialize)]
struct FlatForm<'a> {
    id: Uuid,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mac: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usb: Option<&'a str>,
    backend: &'a str,
    transport: &'a str,
    serial: &'a Option<Serial>,
    tls: &'a Option<ClientTls>,
    xbee: &'a Option<XBee>,
}
#[derive(Serialize)]
struct RadiosForm<'a> {
    id: Uuid,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mac: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usb: Option<&'a str>,
    radios: &'a [RadioConfig],
}
impl Serialize for CoordinatorConfig {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.radios.as_slice() {
            [radio] if radio.id == self.id && radio.name.is_empty() => FlatForm {
                id: self.id,
                name: &self.name,
                model: self.model.as_deref(),
                mac: self.mac.as_deref(),
                usb: self.usb.as_deref(),
                backend: &radio.backend,
                transport: &radio.transport,
                serial: &radio.serial,
                tls: &radio.tls,
                xbee: &radio.xbee,
            }
            .serialize(serializer),
            radios => RadiosForm {
                id: self.id,
                name: &self.name,
                model: self.model.as_deref(),
                mac: self.mac.as_deref(),
                usb: self.usb.as_deref(),
                radios,
            }
            .serialize(serializer),
        }
    }
}
/// A radio together with the coordinator device that holds it.
#[derive(Clone, Copy)]
pub struct Radio<'a> {
    pub coordinator: &'a CoordinatorConfig,
    pub radio: &'a RadioConfig,
}
impl Radio<'_> {
    /// Display name: the coordinator name, qualified by the radio label on multi-radio devices.
    pub fn name(&self) -> String {
        if self.coordinator.radios.len() > 1 && !self.radio.name.is_empty() {
            format!("{} · {}", self.coordinator.name, self.radio.name)
        } else {
            self.coordinator.name.clone()
        }
    }
    pub(crate) fn resolved(&self, network: &NetworkConfig) -> NetworkConfig {
        NetworkConfig {
            backend: self.radio.backend.clone(),
            transport: self.radio.transport.clone(),
            serial: self.radio.serial.clone(),
            tls: self.radio.tls.clone(),
            xbee: self.radio.xbee.clone(),
            ..network.clone()
        }
    }
}
/// Radios per coordinator device and in the whole registry.
pub const COORDINATOR_RADIOS: usize = 4;
pub const REGISTRY_RADIOS: usize = 16;
impl Config {
    pub fn radios(&self) -> impl Iterator<Item = Radio<'_>> {
        self.coordinators.iter().flat_map(|coordinator| {
            coordinator
                .radios
                .iter()
                .map(move |radio| Radio { coordinator, radio })
        })
    }
    pub fn radio(&self, id: Uuid) -> Option<Radio<'_>> {
        self.radios().find(|r| r.radio.id == id)
    }
    pub fn resolved_network(&self, network: &NetworkConfig) -> Option<NetworkConfig> {
        match network.coordinator_id {
            Some(id) => self.radio(id).map(|r| r.resolved(network)),
            None if !network.backend.is_empty() => Some(network.clone()),
            None => None,
        }
    }
    pub fn coordinator_name(&self, network: &NetworkConfig) -> Option<String> {
        self.radio(network.coordinator_id?).map(|r| r.name())
    }
    pub fn load(path: &std::path::Path) -> Result<Self> {
        use std::io::Read;
        let file = crate::file_input::open(path, crate::configuration::SOURCE_BYTES as u64, false)
            .context("read configuration")?;
        let mut text = String::new();
        file.take(crate::configuration::SOURCE_BYTES as u64 + 1)
            .read_to_string(&mut text)
            .context("configuration must be UTF-8")?;
        crate::configuration::parse(&text).map_err(|error| anyhow::anyhow!(error.message))
    }
    pub fn validate(&self) -> Result<()> {
        self.backup.validate()?;
        if let Some(url) = &self.ui.language_packs_url {
            crate::ui_languages::source_url(url)?;
        }
        self.availability.validate()?;
        self.device_setup.validate()?;
        self.ota.validate()?;
        self.host_stack.validate()?;
        if !self.api.unix_socket.as_os_str().is_empty() && !self.api.unix_socket.is_absolute() {
            bail!("Unix socket path must be absolute or empty to disable");
        }
        if self.api.unix_peers.len() > 64 {
            bail!("Unix peer quota exceeded");
        }
        for (uid, principal) in &self.api.unix_peers {
            uid.parse::<u32>().context("invalid Unix peer UID")?;
            if principal != "admin"
                && !self
                    .api
                    .credentials
                    .iter()
                    .any(|c| &c.principal == principal)
            {
                bail!("Unix peer must map to an existing principal");
            }
        }
        let mut principals = HashSet::new();
        if self.api.credentials.len() > 64 {
            bail!("credential quota exceeded");
        }
        for credential in &self.api.credentials {
            if credential.principal.is_empty()
                || credential.principal.len() > 64
                || !credential
                    .principal
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                || ["admin", "mqtt"].contains(&credential.principal.as_str())
                || !principals.insert(&credential.principal)
            {
                bail!("invalid or duplicate principal");
            }
            crate::credentials::validate_grants(
                &credential.scopes,
                &credential.networks,
                &credential.resources,
                credential.expires_at.as_deref(),
            )?;
        }
        if self.schema_version != 1 {
            bail!("unsupported configuration schema");
        }
        if let Some(repository) = &self.catalog_repository {
            repository.validate()?;
        }
        if self
            .legacy_resource_profile
            .as_deref()
            .is_some_and(|p| !matches!(p, "compact" | "standard"))
        {
            bail!("invalid resource profile");
        }
        if self.api.plain_http {
            if !cfg!(feature = "lan-http") {
                bail!("plain HTTP on a local network is not compiled in this build");
            }
            if self.api.tls.is_some() {
                bail!("api.plain_http and api.tls exclude each other");
            }
        }
        if !self.api.listen.ip().is_loopback() && self.api.tls.is_none() && !self.api.plain_http {
            bail!("remote listeners require TLS; use loopback until TLS is configured");
        }
        if self.ui.enabled && !cfg!(feature = "ui") {
            bail!("UI is not compiled in this build");
        }
        if self.mqtt.enabled {
            if !cfg!(feature = "mqtt") {
                bail!("MQTT is not compiled in this build");
            }
            if !["3.1.1", "5"].contains(&self.mqtt.protocol.as_str()) {
                bail!("MQTT protocol must be 3.1.1 or 5");
            }
            let (host, _) = self.mqtt.endpoint()?;
            if let Some(tls) = &self.mqtt.tls {
                rustls::pki_types::ServerName::try_from(host)?;
                if !tls.ca_file.is_absolute()
                    || tls.client_identity.as_ref().is_some_and(|i| {
                        !i.certificate_file.is_absolute() || !i.private_key_file.is_absolute()
                    })
                {
                    bail!("MQTT TLS files must use absolute paths");
                }
            } else if host != "localhost"
                && !host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
            {
                bail!("remote MQTT requires authenticated TLS");
            }
            if self.mqtt.client_id.is_empty()
                || self.mqtt.client_id.len() > 128
                || self.mqtt.client_id.contains('\0')
                || self
                    .mqtt
                    .username
                    .as_ref()
                    .is_some_and(|u| u.len() > 256 || u.contains('\0'))
                || self.mqtt.password_file.is_some() && self.mqtt.username.is_none()
            {
                bail!("invalid MQTT credentials or client identity");
            }
            let mut topics = HashSet::new();
            for topic in self.mqtt.base_topics.values() {
                if topic.is_empty()
                    || topic.len() > 128
                    || topic.contains(['+', '#', '\0'])
                    || topic.ends_with('/')
                    || !topics.insert(topic)
                {
                    bail!("invalid or duplicate MQTT base topic");
                }
            }
            let prefix = &self.mqtt.discovery_prefix;
            if prefix.is_empty()
                || prefix.len() > 64
                || !prefix
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
            {
                bail!(
                    "MQTT discovery prefix must be 1 to 64 letters, digits, underscores or hyphens"
                );
            }
            if self.mqtt.health_interval_minutes > HEALTH_INTERVAL_LIMIT {
                bail!("MQTT health interval must be 0 to {HEALTH_INTERVAL_LIMIT} minutes");
            }
        }
        if self.mcp.enabled {
            #[cfg(feature = "mcp")]
            crate::mcp::http::validate(&self.mcp, &self.api)?;
            #[cfg(not(feature = "mcp"))]
            bail!("MCP connector is not compiled in this build");
        }
        if self.zha.enabled && !cfg!(feature = "zha") {
            bail!("ZHA connector is not compiled in this build");
        }
        // Unknown IDs are ignored so removing a network never needs a connector edit first.
        for excluded in [
            &self.mqtt.excluded_networks,
            &self.mcp.excluded_networks,
            &self.zha.excluded_networks,
        ] {
            if excluded.len() > 64
                || excluded.iter().collect::<HashSet<_>>().len() != excluded.len()
            {
                bail!("connector network exclusions must be unique and at most 64");
            }
        }
        if self.networks.len() > crate::saved_networks::LOADED_LIMIT {
            bail!("a gateway holds at most 16 networks");
        }
        let mut ids = HashSet::new();
        let mut transports = HashSet::new();
        let mut coordinator_ids = HashSet::new();
        let mut radio_ids = HashSet::new();
        if self.coordinators.len() > REGISTRY_RADIOS || self.radios().count() > REGISTRY_RADIOS {
            bail!("coordinator registry quota exceeded");
        }
        for c in &self.coordinators {
            if c.id.get_version_num() != 4
                || c.name.trim().is_empty()
                || c.name.len() > 512
                || !coordinator_ids.insert(c.id)
            {
                bail!("invalid or duplicate coordinator identity/transport");
            }
            if c.model.as_ref().is_some_and(|m| {
                m.is_empty()
                    || m.len() > 64
                    || !m
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            }) {
                bail!("invalid coordinator model identifier");
            }
            if c.mac.as_ref().is_some_and(|m| {
                m.len() != 17
                    || m.split(':').count() != 6
                    || !m.split(':').all(|pair| {
                        pair.len() == 2
                            && pair
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    })
            }) {
                bail!(
                    "a coordinator MAC address is six lower-case hexadecimal pairs separated by colons"
                );
            }
            if c.usb
                .as_ref()
                .is_some_and(|u| !crate::coordinator_discovery::valid_usb(u))
            {
                bail!("a coordinator USB identity is vvvv:pppp/serial");
            }
            if c.radios.is_empty() || c.radios.len() > COORDINATOR_RADIOS {
                bail!("a coordinator holds between one and four radios");
            }
            let mut labels = HashSet::new();
            for r in &c.radios {
                if r.id.get_version_num() != 4
                    || !radio_ids.insert(r.id)
                    || !transports.insert(r.transport.clone())
                {
                    bail!("invalid or duplicate coordinator identity/transport");
                }
                if r.name.len() > 128
                    || r.name.trim() != r.name
                    || c.radios.len() > 1 && (r.name.is_empty() || !labels.insert(&r.name))
                {
                    bail!("radios of one coordinator need distinct short names");
                }
            }
        }
        // A radio id may repeat only its own coordinator's id (the one-radio form).
        if self
            .radios()
            .any(|r| r.radio.id != r.coordinator.id && coordinator_ids.contains(&r.radio.id))
        {
            bail!("invalid or duplicate coordinator identity/transport");
        }
        // Networks are assigned to radios.
        let coordinator_ids = radio_ids;
        let mut assigned = HashSet::new();
        for n in &self.networks {
            if !ids.insert(n.id)
                || n.id.get_version_num() != 4
                || n.name.trim().is_empty()
                || n.name.len() > 512
            {
                bail!("invalid or duplicate network identity");
            }
            if n.reconnect_limit_seconds != 0
                && !RECONNECT_LIMIT_RANGE.contains(&n.reconnect_limit_seconds)
            {
                bail!("reconnect_limit_seconds must be 0 or between 10 and 86400");
            }
            if let Some(id) = n.coordinator_id {
                if !coordinator_ids.contains(&id) || !assigned.insert(id) {
                    bail!("unknown or already assigned coordinator");
                }
                if !n.backend.is_empty()
                    || !n.transport.is_empty()
                    || n.serial.is_some()
                    || n.tls.is_some()
                    || n.xbee.is_some()
                {
                    bail!("assigned networks cannot contain inline coordinator settings");
                }
            } else if n.backend.is_empty() {
                if n.autostart
                    || !n.transport.is_empty()
                    || n.serial.is_some()
                    || n.tls.is_some()
                    || n.xbee.is_some()
                    || n.mode != "attach"
                {
                    bail!(
                        "unassigned networks must be stopped with attach mode and no radio options"
                    );
                }
            } else if !transports.insert(n.transport.clone()) {
                bail!("duplicate coordinator transport");
            }
        }
        // A backup radio is a spare of the registry: one network's, never assigned, and the
        // same restorable family as the main radio. It is opened only to take over.
        let mut backups = HashSet::new();
        for n in &self.networks {
            let Some(backup) = n.backup_coordinator_id else {
                if n.backup_takes_address {
                    bail!("backup_takes_address requires a backup coordinator");
                }
                continue;
            };
            let main = n.coordinator_id.and_then(|id| self.radio(id));
            let spare = self.radio(backup);
            if !coordinator_ids.contains(&backup)
                || assigned.contains(&backup)
                || !backups.insert(backup)
            {
                bail!("the backup coordinator must be a spare radio no other network uses");
            }
            if !main.zip(spare).is_some_and(|(m, s)| {
                crate::backup_radio::failover_supported(&m.radio.backend)
                    && s.radio.backend == m.radio.backend
            }) {
                bail!("a backup coordinator must be an EmberZNet radio of the main radio's type");
            }
            if n.reconnect && n.reconnect_limit_seconds == 0 {
                bail!("a backup coordinator needs a reconnection time limit");
            }
        }
        // Validate spare radios without opening transports or loading TLS files.
        let radios = self
            .networks
            .iter()
            .filter_map(|n| self.resolved_network(n))
            .chain(
                self.radios()
                    .filter(|r| !assigned.contains(&r.radio.id))
                    .map(|r| {
                        r.resolved(&NetworkConfig {
                            id: r.radio.id,
                            name: r.coordinator.name.clone(),
                            coordinator_id: Some(r.radio.id),
                            backend: String::new(),
                            transport: String::new(),
                            mode: "attach".into(),
                            autostart: false,
                            recovery: RecoveryPolicy::default(),
                            reconnect: true,
                            reconnect_limit_seconds: RECONNECT_LIMIT_DEFAULT,
                            backup_coordinator_id: None,
                            backup_takes_address: false,
                            transmit_power_dbm: None,
                            logging: None,
                            traffic_statistics: false,
                            serial: None,
                            tls: None,
                            xbee: None,
                        })
                    }),
            );
        for n in radios {
            if n.transmit_power_dbm.is_some()
                && !crate::network_configuration::power_supported(&n.backend)
            {
                bail!("transmit-power management is unavailable for the selected backend");
            }
            if let Some(logging) = &n.logging {
                logging.validate()?;
            }
            if n.xbee.is_some() && n.backend != "xbee" {
                bail!("XBee options require the XBee backend");
            }
            if ["znp", "xbee", "deconz", "ezsp", "ember", "espzb", "zhs"]
                .contains(&n.backend.as_str())
            {
                if (n.backend == "znp" && !cfg!(feature = "radio-znp"))
                    || (n.backend == "xbee" && !cfg!(feature = "radio-xbee"))
                    || (n.backend == "deconz" && !cfg!(feature = "radio-deconz"))
                    || (["ezsp", "ember"].contains(&n.backend.as_str())
                        && !cfg!(feature = "radio-ezsp"))
                    || (n.backend == "espzb" && !cfg!(feature = "radio-espzb"))
                    || (n.backend == "zhs" && !cfg!(feature = "radio-zhs"))
                {
                    bail!("selected radio backend is not compiled in this binary");
                }
                if n.backend == "zhs" && !self.host_stack.enabled {
                    bail!("ZigbeeHostStack is turned off; turn it on to use this radio");
                }
                if n.mode != "attach" {
                    bail!(
                        "native network formation requires the explicit management implementation"
                    );
                }
                if n.backend == "xbee"
                    && n.xbee
                        .as_ref()
                        .is_none_or(|x| ![1, 2].contains(&x.api_mode))
                {
                    bail!("XBee requires explicit api_mode 1 or 2");
                }
                crate::transport::validate(&n)?;
                continue;
            }
            if n.backend != "emulator" {
                bail!("selected radio backend is not implemented");
            }
            if !["create", "attach"].contains(&n.mode.as_str()) {
                bail!("unsupported network mode");
            }
            let addr: SocketAddr = n
                .transport
                .strip_prefix("tcp:")
                .context("emulator requires tcp: transport")?
                .parse()?;
            if !addr.ip().is_loopback() || addr.port() == 0 {
                bail!("emulator transport must be a loopback destination with a nonzero port");
            }
            if n.serial.is_some() || n.tls.is_some() {
                bail!("emulator TCP transport does not accept serial or TLS options");
            }
        }
        if self.mqtt.enabled {
            if self.mqtt.base_topics.keys().any(|id| !ids.contains(id)) {
                bail!("MQTT base topic refers to an unconfigured network");
            }
            let bases = self
                .networks
                .iter()
                .map(|n| {
                    self.mqtt
                        .base_topics
                        .get(&n.id)
                        .cloned()
                        .unwrap_or_else(|| format!("zeesm/{}", n.id))
                })
                .collect::<Vec<_>>();
            for (index, base) in bases.iter().enumerate() {
                if bases.iter().skip(index + 1).any(|other| {
                    base == other
                        || base.starts_with(&format!("{other}/"))
                        || other.starts_with(&format!("{base}/"))
                }) {
                    bail!("MQTT network base topics must not overlap");
                }
                let prefix = &self.mqtt.discovery_prefix;
                if base == prefix || base.starts_with(&format!("{prefix}/")) {
                    bail!("an MQTT base topic must not lie under the discovery prefix");
                }
            }
        }
        Ok(())
    }
    pub fn device_limit(&self) -> usize {
        DEVICE_LIMIT
    }
}
#[cfg(test)]
mod coordinator_form_tests {
    use super::CoordinatorConfig;
    const ID: &str = "6a1f4c3e-0a4d-4f7e-9d5b-2b0c1f9a7e10";
    const OTHER: &str = "0d6c3b52-5f0e-4a8e-8f43-7c1d8e2b9a64";
    #[test]
    fn saved_one_radio_coordinators_serialize_byte_for_byte_as_before() {
        // Exactly what the single-radio CoordinatorConfig serialized; configuration
        // fingerprints of existing databases hash these bytes.
        let saved = format!(
            r#"{{"id":"{ID}","name":"Ultima3 CC (ZNP)","backend":"znp","transport":"tcp:100.64.0.68:7638","serial":null,"tls":null,"xbee":null}}"#
        );
        let c: CoordinatorConfig = serde_json::from_str(&saved).unwrap();
        assert_eq!(serde_json::to_string(&c).unwrap(), saved);
        let toml = format!(
            "id = \"{ID}\"
name = \"Ultima3 CC (ZNP)\"
backend = \"znp\"
transport = \"tcp:100.64.0.68:7638\"
"
        );
        let c: CoordinatorConfig = toml::from_str(&toml).unwrap();
        assert_eq!(serde_json::to_string(&c).unwrap(), saved);
    }
    #[test]
    fn one_radio_coordinators_keep_the_inline_form_and_devices_list_radios() {
        let inline = format!(
            r#"{{"id":"{ID}","name":"Stick","backend":"znp","transport":"serial:/dev/ttyUSB0","serial":{{"baud":115200,"flow_control":"none"}}}}"#
        );
        let c: CoordinatorConfig = serde_json::from_str(&inline).unwrap();
        assert_eq!(c.radios.len(), 1);
        assert_eq!(c.radios[0].id.to_string(), ID);
        let saved = serde_json::to_value(&c).unwrap();
        let mut expected = serde_json::from_str::<serde_json::Value>(&inline).unwrap();
        expected["tls"] = serde_json::Value::Null;
        expected["xbee"] = serde_json::Value::Null;
        assert_eq!(saved, expected);
        let device = format!(
            r#"{{"id":"{ID}","name":"Ultima","model":"smlight-slzb-ultima3","radios":[
            {{"id":"{ID}","name":"TI CC","backend":"znp","transport":"tcp:192.0.2.1:7638"}},
            {{"id":"{OTHER}","name":"EFR32","backend":"ember","transport":"tcp:192.0.2.1:6638"}}]}}"#
        );
        let c: CoordinatorConfig = serde_json::from_str(&device).unwrap();
        assert_eq!(c.radios.len(), 2);
        let saved = serde_json::to_value(&c).unwrap();
        assert_eq!(saved["radios"][1]["backend"], "ember");
        assert!(saved.get("backend").is_none());
        let mixed = format!(
            r#"{{"id":"{ID}","name":"X","backend":"znp","transport":"tcp:a:1","radios":[{{"id":"{OTHER}","backend":"znp","transport":"tcp:a:2"}}]}}"#
        );
        assert!(serde_json::from_str::<CoordinatorConfig>(&mixed).is_err());
        let empty = format!(r#"{{"id":"{ID}","name":"X"}}"#);
        assert!(serde_json::from_str::<CoordinatorConfig>(&empty).is_err());
    }
    #[test]
    fn coordinators_keep_their_mac_address_and_usb_identity() {
        let source = |identity: &str| {
            format!(
                "data_dir=\"/tmp/zeesm-identity\"\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:18080\"\n[[coordinators]]\nid=\"{ID}\"\nname=\"Ultima\"\n{identity}backend=\"znp\"\ntransport=\"tcp:192.0.2.1:7638\"\n"
            )
        };
        let parsed = crate::configuration::parse(&source(
            "mac=\"58:e6:c5:12:34:56\"\nusb=\"10c4:ea60/0123456789abcdef0123456789abcdef\"\n",
        ))
        .unwrap_or_else(|issue| panic!("{}", issue.message));
        let c = &parsed.coordinators[0];
        assert_eq!(c.mac.as_deref(), Some("58:e6:c5:12:34:56"));
        assert_eq!(
            c.usb.as_deref(),
            Some("10c4:ea60/0123456789abcdef0123456789abcdef")
        );
        let saved = serde_json::to_value(c).unwrap();
        assert_eq!(saved["mac"], "58:e6:c5:12:34:56");
        assert_eq!(saved["usb"], "10c4:ea60/0123456789abcdef0123456789abcdef");
        // Without them nothing is written, so saved configurations keep their fingerprints.
        let plain = crate::configuration::parse(&source(""))
            .unwrap_or_else(|issue| panic!("{}", issue.message));
        let saved = serde_json::to_value(&plain.coordinators[0]).unwrap();
        assert!(
            saved.get("mac").is_none() && saved.get("usb").is_none(),
            "{saved}"
        );
        for invalid in [
            "mac=\"58:E6:C5:12:34:56\"\n",
            "mac=\"58-e6-c5-12-34-56\"\n",
            "mac=\"58:e6:c5:12:34\"\n",
            "usb=\"10c4:ea60\"\n",
            "usb=\"10C4:EA60/1\"\n",
        ] {
            assert!(
                crate::configuration::parse(&source(invalid)).is_err(),
                "{invalid}"
            );
        }
    }
}
#[cfg(all(test, feature = "radio-zhs"))]
mod host_stack_tests {
    fn source(enabled: Option<bool>) -> String {
        let section = enabled.map_or(String::new(), |e| format!("[host_stack]\nenabled={e}\n"));
        format!(
            "data_dir=\"/tmp/zeesm-host-stack\"\n{section}[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:18080\"\n[[coordinators]]\nid=\"6a1f4c3e-0a4d-4f7e-9d5b-2b0c1f9a7e10\"\nname=\"RCP\"\nbackend=\"zhs\"\ntransport=\"tcp:127.0.0.1:9096\"\n"
        )
    }
    #[test]
    fn host_stack_radios_need_the_host_stack_turned_on() {
        for off in [None, Some(false)] {
            let Err(issue) = crate::configuration::parse(&source(off)) else {
                panic!("a host stack radio was accepted while the host stack is off");
            };
            assert!(
                issue.message.contains("ZigbeeHostStack is turned off"),
                "{}",
                issue.message
            );
        }
        let Ok(config) = crate::configuration::parse(&source(Some(true))) else {
            panic!("a host stack radio was refused while the host stack is on");
        };
        assert!(config.host_stack.enabled);
        // Off is the default and is not written out, so stored fingerprints stay the same.
        let plain = "data_dir=\"/tmp/zeesm-host-stack\"\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:18080\"\n";
        let Ok(plain) = crate::configuration::parse(plain) else {
            panic!("a configuration without radios was refused");
        };
        assert!(!plain.host_stack.enabled);
        assert!(!toml::to_string(&plain).unwrap().contains("host_stack"));
    }
    #[test]
    fn host_stack_settings_are_bounded_and_written_only_when_changed() {
        let with = |settings: &str| {
            source(Some(true)).replace(
                "[host_stack]\nenabled=true\n",
                &format!("[host_stack]\nenabled=true\n{settings}"),
            )
        };
        let settings = "require_install_codes=true\ncsma_backoffs=5\nframe_retries=7\n\
            max_direct_children=32\ncca_threshold_dbm=-70\n";
        let Ok(config) = crate::configuration::parse(&with(settings)) else {
            panic!("valid host stack settings were refused");
        };
        let host = &config.host_stack;
        assert!(host.require_install_codes && !host.allow_unsecured_rejoins);
        assert_eq!((host.csma_backoffs, host.frame_retries), (5, 7));
        assert_eq!(
            (host.max_direct_children, host.cca_threshold_dbm),
            (32, Some(-70))
        );
        for refused in [
            "csma_backoffs=6\n",
            "frame_retries=8\n",
            "max_direct_children=0\n",
            "max_direct_children=65\n",
            "cca_threshold_dbm=-20\n",
        ] {
            assert!(
                crate::configuration::parse(&with(refused)).is_err(),
                "{refused} was accepted"
            );
        }
        // Defaults are not written out, so files saved before these settings existed keep
        // their fingerprints.
        let Ok(plain) = crate::configuration::parse(&source(Some(true))) else {
            panic!("a host stack radio was refused while the host stack is on");
        };
        let written = toml::to_string(&plain).unwrap();
        assert!(
            written.contains("[host_stack]\nenabled = true\n"),
            "{written}"
        );
        assert!(!written.contains("csma_backoffs"), "{written}");
    }
}
#[cfg(test)]
mod ui_embedding_tests {
    use super::Embedding;
    const BASE: &str =
        "data_dir=\"/tmp/zeesm-ui-frame\"\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:18080\"\n";
    fn with(value: &str) -> String {
        format!("{BASE}[ui]\nembedding=\"{value}\"\n")
    }
    #[test]
    fn embedding_is_off_unless_named_and_written_only_when_on() {
        let Ok(plain) = crate::configuration::parse(BASE) else {
            panic!("a configuration without the setting was refused");
        };
        assert_eq!(plain.ui.embedding, Embedding::None);
        assert!(!toml::to_string(&plain).unwrap().contains("embedding"));
        let Ok(off) = crate::configuration::parse(&with("none")) else {
            panic!("embedding \"none\" was refused");
        };
        assert_eq!(off.ui.embedding, Embedding::None);
        assert!(!toml::to_string(&off).unwrap().contains("embedding"));
        let Ok(on) = crate::configuration::parse(&with("same_host")) else {
            panic!("embedding \"same_host\" was refused");
        };
        assert_eq!(on.ui.embedding, Embedding::SameHost);
        let written = toml::to_string(&on).unwrap();
        assert!(written.contains("embedding = \"same_host\""), "{written}");
    }
    #[test]
    fn an_unknown_embedding_is_refused() {
        for value in ["any", "same-host", "*", ""] {
            assert!(
                crate::configuration::parse(&with(value)).is_err(),
                "embedding {value:?} was accepted"
            );
        }
    }
}
#[cfg(test)]
mod plain_http_tests {
    fn source(listen: &str, plain_http: bool) -> String {
        let setting = if plain_http { "plain_http=true\n" } else { "" };
        format!(
            "data_dir=\"/tmp/zeesm-lan\"\n[api]\nunix_socket=\"\"\nlisten=\"{listen}\"\n{setting}"
        )
    }
    #[test]
    fn a_remote_listener_without_tls_is_refused_unless_plain_http_is_on() {
        let Err(issue) = crate::configuration::parse(&source("0.0.0.0:18080", false)) else {
            panic!("a remote plain listener was accepted");
        };
        assert!(
            issue.message.contains("remote listeners require TLS"),
            "{}",
            issue.message
        );
        let Ok(local) = crate::configuration::parse(&source("127.0.0.1:18080", false)) else {
            panic!("a loopback listener was refused");
        };
        assert!(!local.api.plain_http);
        assert!(!toml::to_string(&local).unwrap().contains("plain_http"));
    }
    #[cfg(not(feature = "lan-http"))]
    #[test]
    fn plain_http_needs_a_build_that_compiles_it() {
        for listen in ["0.0.0.0:18080", "127.0.0.1:18080"] {
            let Err(issue) = crate::configuration::parse(&source(listen, true)) else {
                panic!("plain_http was accepted by a build without it");
            };
            assert!(
                issue.message.contains("not compiled in this build"),
                "{}",
                issue.message
            );
        }
    }
    #[cfg(feature = "lan-http")]
    #[test]
    fn plain_http_allows_a_remote_listener_and_excludes_tls() {
        let Ok(config) = crate::configuration::parse(&source("0.0.0.0:18080", true)) else {
            panic!("plain_http was refused by a build that compiles it");
        };
        assert!(config.api.plain_http);
        let written = toml::to_string(&config).unwrap();
        assert!(written.contains("plain_http = true"), "{written}");
        let with_tls = format!(
            "{}[api.tls]\ncertificate_file=\"/tmp/zeesm-lan/c.pem\"\nprivate_key_file=\"/tmp/zeesm-lan/k.pem\"\n",
            source("0.0.0.0:18080", true)
        );
        let Err(issue) = crate::configuration::parse(&with_tls) else {
            panic!("plain_http was accepted together with TLS");
        };
        assert!(
            issue.message.contains("exclude each other"),
            "{}",
            issue.message
        );
    }
}
