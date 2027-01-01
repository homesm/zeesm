//! Bounded declarative profiles compiled to indexed CBOR; no executable expressions.
use crate::radio::{Descriptor, Report};
use crate::tuya::{DatapointExt, DeviceExt};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[path = "profiles_plan.rs"]
mod shared_plan;
pub use shared_plan::Plan;
#[path = "profiles_cbor.rs"]
mod cbor;
#[path = "profiles_custom.rs"]
mod custom;
#[path = "profiles_disk.rs"]
mod disk;
#[path = "profiles_memory.rs"]
mod memory;
#[path = "profiles_source.rs"]
mod source;
#[path = "profiles_worker.rs"]
mod worker;
pub use custom::{
    ATTRIBUTES_CAPABILITY, Access, Alias, Attribute, DATAPOINTS_CAPABILITY, Datapoint,
    DatapointType, Named, property_key,
};

impl Catalog {
    pub fn fingerprint(&self) -> [u8; 32] {
        self.disk.as_ref().map_or_else(
            || content_fingerprint(&(self.schema_version, &self.profiles)),
            |disk| disk.fingerprint,
        )
    }
}
/// Hash typed, ordered input without retaining an encoded copy.
pub(crate) fn content_fingerprint(value: &impl Serialize) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    struct Hash(Sha256);
    impl std::io::Write for Hash {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut hash = Hash(Sha256::new());
    serde_json::to_writer(&mut hash, value).expect("profile inputs are JSON serializable");
    hash.0.finalize().into()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub schema_version: u32,
    pub id: String,
    pub version: String,
    pub runtime_api: u32,
    pub vendor: String,
    pub model: String,
    #[serde(default)]
    pub description: String,
    pub matches: Vec<Matcher>,
    pub components: Vec<Component>,
    pub mappings: Vec<Mapping>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migration: Vec<Migration>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<crate::device_events::Mapping>,
    /// Bounded steps applied once after interview: bind to the coordinator, configure reporting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<SetupStep>,
    /// Tuya datapoints this profile describes itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub datapoints: Vec<Datapoint>,
    /// Manufacturer-specific attributes this profile describes itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<Attribute>,
    /// A known device whose table-driven interpretation this device shares.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_as: Option<Alias>,
    /// Add this profile's parts to the device's standard composition instead of replacing it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compose: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SetupStep {
    /// Bind the component's cluster to the coordinator (inputs report, outputs send commands).
    Bind { component: String, cluster: u16 },
    /// Configure attribute reporting through the shared reporting operation.
    Report {
        component: String,
        property: String,
        minimum_interval_s: u16,
        maximum_interval_s: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        change_raw: Option<u32>,
    },
    /// Read attributes of the component's standard cluster.
    Read {
        component: String,
        attributes: Vec<String>,
    },
    /// Write one attribute of the component's standard cluster: a literal value, or the
    /// coordinator's IEEE address (IAS CIE enrollment).
    Write {
        component: String,
        attribute: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<SetupValue>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        coordinator_ieee: bool,
    },
    /// Send one command of the component's standard cluster.
    Command {
        component: String,
        command: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        arguments: BTreeMap<String, SetupValue>,
    },
    /// Pause the device's plan before the next step.
    Wait { component: String, seconds: u16 },
    /// Run one argument-free action the component offers (a Tuya datapoint query, a cover stop).
    Action { component: String, action: String },
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum SetupValue {
    Bool(bool),
    Integer(i64),
    Text(String),
}
impl SetupValue {
    pub fn json(&self) -> Value {
        match self {
            Self::Bool(v) => json!(v),
            Self::Integer(v) => json!(v),
            Self::Text(v) => json!(v),
        }
    }
}
impl SetupStep {
    pub fn component(&self) -> &str {
        match self {
            Self::Bind { component, .. }
            | Self::Report { component, .. }
            | Self::Read { component, .. }
            | Self::Write { component, .. }
            | Self::Command { component, .. }
            | Self::Wait { component, .. }
            | Self::Action { component, .. } => component,
        }
    }
    pub fn component_mut(&mut self) -> &mut String {
        match self {
            Self::Bind { component, .. }
            | Self::Report { component, .. }
            | Self::Read { component, .. }
            | Self::Write { component, .. }
            | Self::Command { component, .. }
            | Self::Wait { component, .. }
            | Self::Action { component, .. } => component,
        }
    }
    pub(crate) fn owned_bytes(&self) -> usize {
        self.component().len()
            + match self {
                Self::Report { property, .. } => property.capacity(),
                Self::Read { attributes, .. } => {
                    attributes.capacity() * std::mem::size_of::<String>()
                        + attributes.iter().map(String::capacity).sum::<usize>()
                }
                Self::Write {
                    attribute, value, ..
                } => {
                    attribute.capacity()
                        + match value {
                            Some(SetupValue::Text(v)) => v.capacity(),
                            _ => 0,
                        }
                }
                Self::Command {
                    command, arguments, ..
                } => {
                    command.capacity()
                        + arguments
                            .iter()
                            .map(|(k, v)| {
                                k.capacity()
                                    + 64
                                    + match v {
                                        SetupValue::Text(v) => v.capacity(),
                                        _ => 0,
                                    }
                            })
                            .sum::<usize>()
                }
                Self::Action { action, .. } => action.capacity(),
                _ => 0,
            }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Migration {
    pub from_profile: String,
    pub from_versions: Vec<String>,
    pub aliases: Vec<ComponentAlias>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ComponentAlias {
    pub from: String,
    pub to: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Matcher {
    #[serde(default)]
    pub manufacturer: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    pub endpoint: u8,
    pub input_clusters: Vec<u16>,
    #[serde(default)]
    pub output_clusters: Vec<u16>,
    #[serde(default)]
    pub profile_id: Option<u16>,
    #[serde(default)]
    pub device_id: Option<u16>,
    #[serde(default)]
    pub device_version: Option<u8>,
    #[serde(default)]
    pub firmware: Option<String>,
    #[serde(default)]
    pub firmware_range: Option<FirmwareRange>,
    #[serde(default)]
    pub endpoints: Vec<EndpointFingerprint>,
    #[serde(default)]
    pub attributes: Vec<AttributePredicate>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AttributePredicate {
    pub cluster: u16,
    pub attribute: u16,
    pub data_type: u8,
    pub mask: u32,
    pub equals: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EndpointFingerprint {
    pub id: u8,
    pub profile_id: u16,
    pub device_id: u16,
    #[serde(default)]
    pub device_version: Option<u8>,
    pub input_clusters: Vec<u16>,
    pub output_clusters: Vec<u16>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FirmwareRange {
    pub parser: String,
    pub minimum: Vec<u32>,
    pub maximum: Vec<u32>,
}
fn tuple(value: &[u32]) -> [u32; 4] {
    let mut result = [0; 4];
    result[..value.len().min(4)].copy_from_slice(&value[..value.len().min(4)]);
    result
}
fn clusters_valid(value: &[u16]) -> bool {
    value.len() <= 64 && value.iter().collect::<BTreeSet<_>>().len() == value.len()
}
impl Matcher {
    fn validate(&self) -> Result<()> {
        let green_power = self.endpoint == crate::green_power::ENDPOINT
            && self.profile_id == Some(crate::green_power::PROFILE);
        if !((1..=240).contains(&self.endpoint) || green_power)
            || (self.input_clusters.is_empty() && self.output_clusters.is_empty())
            || !clusters_valid(&self.input_clusters)
            || !clusters_valid(&self.output_clusters)
            || self.manufacturer.as_ref().is_some_and(|v| v.len() > 512)
            || self.model.as_ref().is_some_and(|v| v.len() > 512)
            || self.firmware.as_ref().is_some_and(|v| v.len() > 512)
            || self.device_version.is_some_and(|v| v > 15)
            || self.endpoints.len() > 32
            || self.attributes.len() > 32
            || self.attributes.iter().any(|a| {
                a.mask == 0
                    || a.equals & !a.mask != 0
                    || !self.input_clusters.contains(&a.cluster)
                    || crate::radio::unsigned_attribute_max(a.data_type)
                        .is_none_or(|max| a.mask > max)
            })
            || self
                .attributes
                .iter()
                .map(|a| (a.cluster, a.attribute))
                .collect::<BTreeSet<_>>()
                .len()
                != self.attributes.len()
            || self
                .endpoints
                .iter()
                .map(|e| e.id)
                .collect::<BTreeSet<_>>()
                .len()
                != self.endpoints.len()
        {
            bail!("invalid match predicate");
        }
        for e in &self.endpoints {
            if !(1..=240).contains(&e.id)
                || !clusters_valid(&e.input_clusters)
                || !clusters_valid(&e.output_clusters)
                || e.device_version.is_some_and(|v| v > 15)
            {
                bail!("invalid endpoint fingerprint");
            }
        }
        if let Some(f) = &self.firmware_range
            && (self.firmware.is_some()
                || f.parser != "dotted_u32"
                || !(1..=4).contains(&f.minimum.len())
                || !(1..=4).contains(&f.maximum.len())
                || tuple(&f.minimum) > tuple(&f.maximum))
        {
            bail!("invalid numeric firmware range");
        }
        Ok(())
    }
    fn applies(&self, d: &Descriptor, endpoints: &[crate::radio::Endpoint]) -> bool {
        if self.attributes.iter().any(|a| {
            !d.interview_attributes.iter().any(|v| {
                v.endpoint == self.endpoint
                    && v.cluster == a.cluster
                    && v.attribute == a.attribute
                    && v.data_type == a.data_type
                    && v.value & a.mask == a.equals
            })
        }) {
            return false;
        }
        if self
            .manufacturer
            .as_ref()
            .is_some_and(|v| v != d.manufacturer.trim_end_matches('\0'))
            || self
                .model
                .as_ref()
                .is_some_and(|v| v != d.model.trim_end_matches('\0'))
        {
            return false;
        }
        if let Some(f) = &self.firmware
            && d.firmware
                .as_ref()
                .is_none_or(|v| v.trim_end_matches('\0') != f)
        {
            return false;
        }
        if let Some(range) = &self.firmware_range {
            let Some(version) = &d.firmware else {
                return false;
            };
            let fields = version
                .trim_end_matches('\0')
                .split('.')
                .collect::<Vec<_>>();
            if !(1..=4).contains(&fields.len())
                || fields
                    .iter()
                    .any(|v| v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()))
            {
                return false;
            }
            let Ok(parts) = fields
                .iter()
                .map(|v| v.parse::<u32>())
                .collect::<Result<Vec<_>, _>>()
            else {
                return false;
            };
            let parsed = tuple(&parts);
            if parsed < tuple(&range.minimum) || parsed > tuple(&range.maximum) {
                return false;
            }
        }
        if !endpoints.iter().any(|e| {
            e.id == self.endpoint
                && self
                    .input_clusters
                    .iter()
                    .all(|c| e.input_clusters.contains(c))
                && self
                    .output_clusters
                    .iter()
                    .all(|c| e.output_clusters.contains(c))
                && self.profile_id.is_none_or(|v| e.profile_id == Some(v))
                && self.device_id.is_none_or(|v| e.device_id == Some(v))
                && self
                    .device_version
                    .is_none_or(|v| e.device_version == Some(v))
        }) {
            return false;
        }
        self.endpoints.is_empty()
            || (self.endpoints.len() == endpoints.len()
                && self.endpoints.iter().all(|f| {
                    endpoints.iter().any(|e| {
                        e.id == f.id
                            && e.profile_id == Some(f.profile_id)
                            && e.device_id == Some(f.device_id)
                            && f.device_version.is_none_or(|v| e.device_version == Some(v))
                            && e.input_clusters.len() == f.input_clusters.len()
                            && f.input_clusters
                                .iter()
                                .all(|c| e.input_clusters.contains(c))
                            && e.output_clusters.len() == f.output_clusters.len()
                            && f.output_clusters
                                .iter()
                                .all(|c| e.output_clusters.contains(c))
                    })
                }))
    }
    fn specificity(&self) -> (u8, bool, usize) {
        let tier =
            if !self.endpoints.is_empty() && self.manufacturer.is_some() && self.model.is_some() {
                4
            } else if self.manufacturer.is_some() && self.model.is_some() {
                3
            } else if self.model.is_some() {
                2
            } else {
                1
            };
        (
            tier,
            self.firmware.is_some() || self.firmware_range.is_some(),
            usize::from(self.profile_id.is_some())
                + usize::from(self.device_id.is_some())
                + usize::from(self.device_version.is_some())
                + self.input_clusters.len()
                + self.output_clusters.len()
                + self.attributes.len() * 4
                + self
                    .endpoints
                    .iter()
                    .map(|e| 4 + e.input_clusters.len() + e.output_clusters.len())
                    .sum::<usize>(),
        )
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub key: String,
    pub capabilities: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    pub component: String,
    pub capability: String,
    pub primitive: String,
    pub endpoint: u8,
    pub cluster: u16,
    pub attribute: u16,
    #[serde(default)]
    pub numerator: Option<i64>,
    #[serde(default)]
    pub denominator: Option<i64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    #[serde(skip)]
    disk: Option<std::sync::Arc<disk::Disk>>,
    pub schema_version: u32,
    pub profiles: Vec<Profile>,
    pub model_index: BTreeMap<String, Vec<usize>>,
    pub fallback: Vec<usize>,
}
impl Profile {
    pub fn parse(source: &str) -> Result<Self> {
        self::source::parse(source)
    }
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 1 || self.runtime_api != 1 {
            bail!("unsupported profile schema or primitive ABI");
        }
        if self.id.is_empty()
            || self.id.len() > 512
            || self.version.is_empty()
            || self.version.len() > 512
            || self.vendor.len() > 512
            || self.model.len() > 512
            || self.description.len() > 4096
        {
            bail!("invalid profile metadata");
        }
        if (self.components.is_empty() && self.same_as.is_none() && !self.compose)
            || self.components.len() > 32
            || self.mappings.len() > 256
            || self.matches.is_empty()
            || self.matches.len() > 64
            || self.events.len() > 64
            || self.setup.len() > 32
        {
            bail!("profile collection limits exceeded");
        }
        for step in &self.setup {
            let valid = match step {
                SetupStep::Bind { component, cluster } => {
                    self.mappings
                        .iter()
                        .any(|m| &m.component == component && m.cluster == *cluster)
                        || self.events.iter().any(|e| {
                            &e.component == component
                                && crate::device_events::family(&e.primitive)
                                    .is_some_and(|(c, _)| c == *cluster)
                        })
                        // Tuya `bindBasicOnConfigure` binds Basic on the endpoint of the
                        // datapoint component.
                        || (*cluster == crate::tuya::BASIC
                            && self.mappings.iter().any(|m| {
                                &m.component == component && m.primitive == crate::tuya::PRIMITIVE
                            }))
                }
                SetupStep::Report {
                    component,
                    property,
                    minimum_interval_s,
                    maximum_interval_s,
                    change_raw,
                } => {
                    // A maximum of 0 is change-only reporting (ZCL), from a minimum of 0 (the
                    // Sinopé switches' action reports, configured as upstream configures them).
                    self.mappings.iter().any(|m| {
                        &m.component == component
                            && crate::reporting::attribute(m, property).is_some_and(|a| {
                                change_raw.is_none_or(|c| {
                                    a.change_bytes > 0 && u64::from(c) <= a.change_max
                                })
                            })
                    }) && minimum_interval_s <= maximum_interval_s
                }
                // Generic steps address the component's standard cluster by name.
                SetupStep::Read {
                    component,
                    attributes,
                } => {
                    !attributes.is_empty()
                        && attributes.len() <= 32
                        && self.generic_cluster(component).is_some_and(|c| {
                            attributes.iter().all(|a| {
                                c.attribute_named(a)
                                    .is_some_and(|a| crate::zcl_types::json_type(a.kind).is_some())
                            })
                        })
                }
                SetupStep::Write {
                    component,
                    attribute,
                    value,
                    coordinator_ieee,
                } => self.generic_cluster(component).is_some_and(|c| {
                    c.attribute_named(attribute).is_some_and(|a| {
                        a.writable()
                            && if *coordinator_ieee {
                                value.is_none() && a.kind == 0xf0
                            } else {
                                value.as_ref().is_some_and(|v| {
                                    crate::zcl_types::encode(a.kind, &v.json()).is_ok()
                                })
                            }
                    })
                }),
                SetupStep::Command {
                    component,
                    command,
                    arguments,
                } => self.generic_cluster(component).is_some_and(|c| {
                    c.command_named(command).is_some_and(|c| {
                        crate::zcl_types::sendable(c)
                            && c.parameters.len() == arguments.len()
                            && c.parameters.iter().all(|p| {
                                arguments.get(p.name.get()).is_some_and(|v| {
                                    crate::zcl_types::encode(p.kind, &v.json()).is_ok()
                                })
                            })
                    })
                }),
                SetupStep::Action { component, action } => self.components.iter().any(|c| {
                    &c.key == component
                        && c.capabilities.iter().any(|cap| {
                            (action == "tuya.query"
                                && (crate::tuya::by_capability(cap).is_some()
                                    || cap == DATAPOINTS_CAPABILITY))
                                || (action == "vendor.read" && cap == ATTRIBUTES_CAPABILITY)
                                || (action == "vendor.read"
                                    && crate::vendor::by_capability(cap).is_some_and(|v| v.reads()))
                                || (action == "vendor.configure"
                                    && crate::vendor::by_capability(cap).is_some_and(|v| {
                                        v.has(crate::vendor_lumi_reports::EVENT_MODE)
                                    }))
                                || crate::zcl_semantic::action(action).is_some_and(|(s, a)| {
                                    matches!(a.arg, crate::zcl_semantic::Arg::None)
                                        && *cap == s.capability_id()
                                })
                        })
                }),
                SetupStep::Wait { component, seconds } => {
                    self.components.iter().any(|c| &c.key == component)
                        && (1..=600).contains(seconds)
                }
            };
            if !valid {
                bail!(
                    "setup step must reference a mapped component cluster, reportable property or valid standard attribute or command"
                );
            }
        }
        if self
            .setup
            .iter()
            .enumerate()
            .any(|(i, step)| self.setup[..i].contains(step))
        {
            bail!("duplicate setup step");
        }
        let mut keys = BTreeSet::new();
        for c in &self.components {
            if c.key.is_empty()
                || c.key.len() > 512
                || !keys.insert(&c.key)
                || c.capabilities.is_empty()
                || c.capabilities.len() > 32
                || c.capabilities
                    .iter()
                    .any(|name| name.is_empty() || name.len() > 512)
                || c.capabilities.iter().collect::<BTreeSet<_>>().len() != c.capabilities.len()
            {
                bail!("invalid or duplicate component");
            }
        }
        if self.migration.len() > 8 {
            bail!("profile migration count exceeds bound");
        }
        let mut origins = BTreeSet::new();
        for migration in &self.migration {
            if migration.from_profile.is_empty()
                || migration.from_profile.len() > 512
                || migration.from_versions.is_empty()
                || migration.from_versions.len() > 32
                || migration.aliases.is_empty()
                || migration.aliases.len() > 32
            {
                bail!("invalid profile migration bounds");
            }
            for version in &migration.from_versions {
                if version.is_empty()
                    || version.len() > 512
                    || !origins.insert((&migration.from_profile, version))
                {
                    bail!("invalid or ambiguous migration origin");
                }
            }
            let mut from = BTreeSet::new();
            let mut to = BTreeSet::new();
            for alias in &migration.aliases {
                if alias.from.is_empty()
                    || alias.from.len() > 512
                    || !from.insert(&alias.from)
                    || !to.insert(&alias.to)
                    || !keys.contains(&alias.to)
                    || keys.contains(&alias.from)
                {
                    bail!("migration aliases must be distinct one-to-one component renames");
                }
            }
        }
        let mut wire = BTreeSet::new();
        let mut event_wire = BTreeSet::new();
        if self.components.iter().any(|c| {
            c.capabilities.iter().any(|v| v == "zeesm.button@1")
                && !self.events.iter().any(|event| event.component == c.key)
        }) {
            bail!("button capability requires a declared event mapping");
        }
        for event in &self.events {
            let (cluster, actions) = crate::device_events::family(&event.primitive)
                .context("unknown event primitive")?;
            // GPD commands arrive on the Green Power endpoint, other commands on 1-240.
            let endpoint_valid = if cluster == crate::green_power::CLUSTER {
                event.endpoint == crate::green_power::ENDPOINT
            } else {
                (1..=240).contains(&event.endpoint)
            };
            if !endpoint_valid
                || event.actions.is_empty()
                || event.actions.len() > actions.len()
                || event.actions.iter().any(|a| !actions.contains(&a.as_str()))
                || event.actions.iter().collect::<BTreeSet<_>>().len() != event.actions.len()
                || !event_wire.insert((event.endpoint, cluster))
                || !self.components.iter().any(|c| {
                    c.key == event.component
                        && c.capabilities.iter().any(|cap| {
                            cap == crate::vendor_buttons::event_capability(&event.primitive)
                        })
                })
                || self
                    .mappings
                    .iter()
                    .any(|m| m.component == event.component && m.endpoint != event.endpoint)
                || self
                    .events
                    .iter()
                    .any(|m| m.component == event.component && m.endpoint != event.endpoint)
            {
                bail!("invalid, unsupported or ambiguous event mapping");
            }
        }
        for m in &self.mappings {
            let (cap, cluster, attribute) = if m.primitive == crate::zcl_types::PRIMITIVE {
                let c = crate::zcl_types::cluster(m.cluster)
                    .filter(|c| crate::zcl_types::exposed(c.id))
                    .context("unknown or unexposed standard cluster")?;
                (
                    crate::zcl_types::capability_id(c),
                    c.id,
                    crate::zcl_types::ALL_ATTRIBUTES,
                )
            } else if m.primitive == crate::vendor::PRIMITIVE {
                let vendor = crate::vendor::by_capability(&m.capability)
                    .context("unknown manufacturer capability")?;
                if !vendor
                    .wire()
                    .any(|(_, c, a)| (c, a) == (m.cluster, m.attribute))
                {
                    bail!("manufacturer mapping attribute is not part of its device");
                }
                (vendor.capability_id(), m.cluster, m.attribute)
            } else if m.primitive == crate::tuya::PRIMITIVE {
                let device = crate::tuya::by_capability(&m.capability)
                    .context("unknown Tuya device capability")?;
                if m.attribute > 255 || device.datapoint(m.attribute as u8).is_none() {
                    bail!("Tuya mapping datapoint is not part of its device");
                }
                (device.capability_id(), crate::tuya::CLUSTER, m.attribute)
            } else if let Some(s) = crate::zcl_semantic::by_primitive(&m.primitive) {
                if !s.attributes().any(|a| a == m.attribute) {
                    bail!("semantic mapping attribute is not part of its capability");
                }
                (s.capability_id(), s.cluster, m.attribute)
            } else {
                let (cap, _, cluster, attribute) =
                    primitive(&m.primitive).context("unknown primitive")?;
                (cap.to_owned(), cluster, attribute)
            };
            if m.capability != cap
                || m.cluster != cluster
                || m.attribute != attribute
                || !(1..=240).contains(&m.endpoint)
                || !self
                    .components
                    .iter()
                    .any(|c| c.key == m.component && c.capabilities.contains(&m.capability))
                || !wire.insert((m.endpoint, m.cluster, m.attribute))
            {
                bail!("invalid or ambiguous mapping");
            }
            if m.denominator == Some(0) || m.numerator.is_some() != m.denominator.is_some() {
                bail!("scaling requires numerator and nonzero denominator");
            }
            if m.primitive.starts_with("zcl.color_") && m.numerator.is_some() {
                bail!("standard color primitives use fixed canonical units");
            }
        }
        for m in &self.matches {
            m.validate()?;
        }
        self.validate_custom()
    }
    pub fn prepare(&self) -> Plan {
        Plan::new(self)
    }
    /// The standard cluster whose generic capability the component carries.
    pub fn generic_cluster(&self, component: &str) -> Option<&'static crate::zcl_types::Cluster> {
        self.components
            .iter()
            .find(|c| c.key == component)?
            .capabilities
            .iter()
            .find_map(|id| crate::zcl_types::capability_cluster(id))
    }
}
/// ID prefix reserved for profiles installed on one gateway.
pub const LOCAL_PREFIX: &str = "local.";
/// Local profiles one gateway holds.
pub const LOCAL_LIMIT: usize = 64;
/// Profile ID of every commissioned Green Power device.
pub const GREEN_POWER_PROFILE: &str = "standard.green_power";
const LEVEL_CONTROL: u16 = 0x0008;
/// An on/off plug or outlet endpoint: On/Off Output (0x0002), Mains Power Outlet (0x0009),
/// On/Off Plug-in Unit (0x0010 in ZLL, 0x010A in Zigbee 3.0) or Smart Plug (0x0051). Level
/// Control there is no dimmer (the IKEA TRETAKT plug lists it), so the endpoint stays a switch;
/// a dimmable plug declares a dimmable type instead (0x010B, 0x0110).
fn switched_only(endpoint: &crate::radio::Endpoint) -> bool {
    matches!(
        endpoint.device_id,
        Some(0x0002 | 0x0009 | 0x0010 | 0x0051 | 0x010a)
    )
}
/// A Green Power device's profile: one button component whose actions come from its
/// product's GPD command table (the generic table when no product is identified). It has
/// no setup: a GPD takes no configuration.
fn green_power_profile(d: &Descriptor) -> Result<Profile> {
    let table = crate::green_power::device_table(d);
    let key = "green_power_actions";
    let profile = Profile {
        schema_version: 1,
        id: GREEN_POWER_PROFILE.into(),
        version: "1.0.0".into(),
        runtime_api: 1,
        vendor: "Zigbee standard".into(),
        model: "Green Power device".into(),
        description:
            "Green Power device commands as distinct events; physical compatibility unverified."
                .into(),
        matches: vec![Matcher {
            endpoint: crate::green_power::ENDPOINT,
            output_clusters: vec![crate::green_power::CLUSTER],
            profile_id: Some(crate::green_power::PROFILE),
            ..Default::default()
        }],
        components: vec![Component {
            key: key.into(),
            capabilities: vec!["zeesm.button@1".into()],
        }],
        mappings: vec![],
        migration: vec![],
        datapoints: vec![],
        attributes: vec![],
        same_as: None,
        compose: false,
        events: vec![crate::device_events::Mapping {
            component: key.into(),
            primitive: table.primitive.into(),
            endpoint: crate::green_power::ENDPOINT,
            actions: table.actions.iter().map(|a| (*a).to_owned()).collect(),
        }],
        setup: vec![],
    };
    profile.validate()?;
    Ok(profile)
}
fn primitive(name: &str) -> Option<(&'static str, &'static str, u16, u16)> {
    Some(match name {
        "zcl.on_off" => ("zeesm.switch@1", "on", 6, 0),
        "zcl.temperature" => ("zeesm.temperature@1", "temperature", 1026, 0),
        "zcl.humidity" => ("zeesm.humidity@1", "humidity", 1029, 0),
        "zcl.level" => ("zeesm.level@1", "level", 8, 0),
        crate::vendor::TUYA_LEVEL_PRIMITIVE => (
            "zeesm.level@1",
            "level",
            8,
            crate::vendor::TUYA_LEVEL_ATTRIBUTE,
        ),
        "zcl.battery" => ("zeesm.battery@1", "battery", 1, 33),
        crate::measurement::VOLTAGE_PRIMITIVE => (
            "zeesm.battery@1",
            crate::measurement::VOLTAGE_PROPERTY,
            crate::measurement::POWER_CONFIGURATION,
            crate::measurement::BATTERY_VOLTAGE,
        ),
        "zcl.illuminance" => ("zeesm.illuminance@1", "illuminance", 1024, 0),
        crate::cover::POSITION_PRIMITIVE => ("zeesm.cover@1", "position", 0x000d, 0x0055),
        crate::cover::STATUS_PRIMITIVE => ("zeesm.cover@1", "motor_state", 0x0013, 0x0055),
        "zcl.occupancy" => ("zeesm.occupancy@1", "occupancy", 1030, 0),
        "zcl.color_x" => ("zeesm.color_xy@1", "color_x", 768, 3),
        "zcl.color_y" => ("zeesm.color_xy@1", "color_y", 768, 4),
        "zcl.color_hue" => ("zeesm.color_hs@1", "hue", 768, 0),
        "zcl.color_saturation" => ("zeesm.color_hs@1", "saturation", 768, 1),
        "zcl.color_temperature" => (
            "zeesm.color_temperature@1",
            "color_temperature_mired",
            768,
            7,
        ),
        "zcl.color_mode" => ("zeesm.color_mode@1", "color_mode", 768, 8),
        crate::vendor_lumi::POWER_PRIMITIVE => ("zeesm.power@1", "power", 0x000c, 0x0055),
        _ => return None,
    })
}
impl Plan {
    /// Every observation one report carries; bitmap attributes can carry several. The
    /// device's manufacturer table also reads attributes another mapping owns (its settings
    /// on a standard attribute), and a standard property it reads its own way replaces the
    /// standard decoding of that name on the component carrying the report's cluster.
    /// `observed` answers the value a component's property last read (a thermostat's power
    /// and mode datapoints read its system mode together).
    pub fn decode_all(
        &self,
        r: &Report,
        observed: &dyn Fn(&str, &str) -> Option<Value>,
    ) -> Vec<(String, String, Value)> {
        let mut decoded = self.decode_owned(r, observed);
        let Some((table, vendor)) = self.beside(r.cluster, r.attribute) else {
            return decoded;
        };
        if self
            .mapping((r.endpoint, r.cluster, r.attribute))
            .is_none_or(|m| m.component != table)
        {
            decoded.extend(
                vendor
                    .decode(r.endpoint, r.cluster, r.attribute, &r.value)
                    .into_iter()
                    .map(|(property, value)| (table.to_owned(), property.to_owned(), value)),
            );
        }
        if let Some(component) = self
            .mapping((r.endpoint, r.cluster, crate::zcl_types::ALL_ATTRIBUTES))
            .filter(|m| m.primitive == crate::zcl_types::PRIMITIVE)
            .map(|m| m.component.clone())
        {
            for (property, value) in vendor.standard_decode(r.cluster, r.attribute, &r.value) {
                decoded.retain(|(c, p, _)| !(*c == component && p == property));
                if let Some(value) = value {
                    decoded.push((component.clone(), property.to_owned(), value));
                }
            }
        }
        decoded
    }
    fn decode_owned(
        &self,
        r: &Report,
        observed: &dyn Fn(&str, &str) -> Option<Value>,
    ) -> Vec<(String, String, Value)> {
        if let Some(claimed) = self.profile.custom_decode(r) {
            return claimed;
        }
        if let Some(m) = self.mapping((r.endpoint, r.cluster, r.attribute))
            && m.primitive == crate::tuya::PRIMITIVE
            && let Some(d) = crate::tuya::by_capability(&m.capability)
                .and_then(|device| device.datapoint(r.attribute as u8))
            && (crate::tuya::DatapointExt::multi(d)
                || matches!(d.conv, crate::tuya::Conv::Power(_)))
        {
            let component = m.component.as_str();
            return crate::tuya::DatapointExt::decode_all_with(d, &r.value, &|property| {
                observed(component, property)
            })
            .into_iter()
            .map(|(property, value)| (m.component.clone(), property.to_owned(), value))
            .collect();
        }
        if let Some(m) = self.mapping((r.endpoint, r.cluster, r.attribute))
            && m.primitive == crate::vendor::PRIMITIVE
        {
            return crate::vendor::by_capability(&m.capability)
                .map(|v| v.decode(r.endpoint, r.cluster, r.attribute, &r.value))
                .unwrap_or_default()
                .into_iter()
                .map(|(property, value)| (m.component.clone(), property.to_owned(), value))
                .collect();
        }
        if let Some(m) = self.mapping((r.endpoint, r.cluster, r.attribute))
            && let Some(s) = crate::zcl_semantic::by_primitive(&m.primitive)
            && m.attribute == r.attribute
        {
            let scale = m.numerator.zip(m.denominator);
            return s
                .decode(r.attribute, &r.value, scale)
                .map(|(property, value)| (m.component.clone(), property.to_owned(), value))
                .collect();
        }
        self.decode(r).into_iter().collect()
    }
    pub fn decode(&self, r: &Report) -> Option<(String, String, Value)> {
        if let Some(claimed) = self.profile.custom_decode(r) {
            return claimed.into_iter().next();
        }
        let m = self.mapping((r.endpoint, r.cluster, r.attribute))?;
        if m.primitive == crate::vendor::PRIMITIVE {
            let (property, value) = crate::vendor::by_capability(&m.capability)?
                .decode(r.endpoint, r.cluster, r.attribute, &r.value)
                .into_iter()
                .next()?;
            return Some((m.component.clone(), property.into(), value));
        }
        if m.primitive == crate::tuya::PRIMITIVE {
            let d = crate::tuya::by_capability(&m.capability)?.datapoint(r.attribute as u8)?;
            let mut value = d.decode(&r.value)?;
            if let (Some(n), Some(den), Some(v)) = (m.numerator, m.denominator, value.as_f64()) {
                value = json!(v * n as f64 / den as f64);
            }
            return Some((m.component.clone(), d.name.into(), value));
        }
        if let Some(s) = crate::zcl_semantic::by_primitive(&m.primitive)
            && m.attribute == r.attribute
        {
            let (property, value) = s
                .decode(r.attribute, &r.value, m.numerator.zip(m.denominator))
                .next()?;
            return Some((m.component.clone(), property.into(), value));
        }
        if m.primitive == crate::zcl_types::PRIMITIVE {
            let (property, value) = crate::zcl_types::decode(r.cluster, r.attribute, &r.value)?;
            return Some((m.component.clone(), property.into(), value));
        }
        let (_, property, _, _) = primitive(&m.primitive)?;
        let sentinel = match m.primitive.as_str() {
            "zcl.temperature" => r.value.as_i64() == Some(-32768),
            "zcl.humidity" | "zcl.illuminance" => r.value.as_u64() == Some(65535),
            "zcl.level" | "zcl.battery" | crate::measurement::VOLTAGE_PRIMITIVE => {
                r.value.as_u64() == Some(255)
            }
            "zcl.color_hue" | "zcl.color_saturation" | "zcl.color_mode" => {
                r.value.as_u64() == Some(255)
            }
            "zcl.color_x" | "zcl.color_y" => r.value.as_u64() == Some(65535),
            "zcl.color_temperature" => matches!(r.value.as_u64(), Some(0 | 65535)),
            _ => false,
        };
        if sentinel || r.value.is_null() {
            return Some((m.component.clone(), property.into(), Value::Null));
        }
        let mut value = match m.primitive.as_str() {
            "zcl.on_off" => match r.value.as_bool() {
                Some(v) => json!(v),
                None => match r.value.as_u64() {
                    Some(0) => json!(false),
                    Some(1) => json!(true),
                    _ => return None,
                },
            },
            "zcl.temperature" => {
                let v = r.value.as_i64().filter(|v| (-27315..=32767).contains(v))?;
                json!(v as f64 / 100.0)
            }
            "zcl.humidity" => json!(r.value.as_u64().filter(|v| *v <= 10000)? as f64 / 100.0),
            "zcl.level" => json!(r.value.as_u64().filter(|v| *v <= 254)?),
            // 0-1000 on the 0-254 scale its Move To Level writes, rounded.
            crate::vendor::TUYA_LEVEL_PRIMITIVE => {
                json!((r.value.as_u64().filter(|v| *v <= 1000)? * 254 + 500) / 1000)
            }
            "zcl.battery" => json!(r.value.as_u64().filter(|v| *v <= 200)? as f64 / 2.0),
            // Volts; the application turns them into the model's battery percentage.
            crate::measurement::VOLTAGE_PRIMITIVE => {
                json!(r.value.as_u64().filter(|v| *v < 255)? as f64 / 10.0)
            }
            "zcl.illuminance" => {
                let v = r.value.as_u64().filter(|v| *v < 65535)?;
                json!(if v == 0 {
                    0.0
                } else {
                    10f64.powf((v as f64 - 1.0) / 10000.0)
                })
            }
            "zcl.occupancy" => json!(r.value.as_u64().filter(|v| *v <= 255)? & 1 != 0),
            crate::cover::POSITION_PRIMITIVE => crate::cover::analog_position(&r.value)?,
            crate::cover::STATUS_PRIMITIVE => crate::cover::motor_state(&r.value)?,
            crate::vendor_lumi::POWER_PRIMITIVE => {
                json!(
                    r.value
                        .as_f64()
                        .filter(|v| v.is_finite() && (0.0..=100_000.0).contains(v))?
                )
            }
            "zcl.color_x" | "zcl.color_y" => {
                json!(r.value.as_u64().filter(|v| *v <= 65279)? as f64 / 65536.0)
            }
            "zcl.color_hue" => {
                json!(r.value.as_u64().filter(|v| *v <= 254)? as f64 * 360.0 / 254.0)
            }
            "zcl.color_saturation" => {
                json!(r.value.as_u64().filter(|v| *v <= 254)? as f64 * 100.0 / 254.0)
            }
            "zcl.color_temperature" => json!(r.value.as_u64().filter(|v| (1..=65279).contains(v))?),
            "zcl.color_mode" => json!(match r.value.as_u64()? {
                0 => "hs",
                1 => "xy",
                2 => "temperature",
                _ => return None,
            }),
            _ => return None,
        };
        if let (Some(n), Some(d)) = (m.numerator, m.denominator) {
            let scaled = value.as_f64()? * n as f64 / d as f64;
            if !scaled.is_finite() {
                return None;
            }
            value = json!(scaled);
        }
        Some((m.component.clone(), property.into(), value))
    }
}
impl Catalog {
    pub fn len(&self) -> usize {
        self.disk
            .as_ref()
            .map_or(self.profiles.len(), |d| d.entries.len())
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn summaries(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.profiles
            .iter()
            .map(|p| (p.id.as_str(), p.version.as_str(), p.description.as_str()))
            .chain(self.disk.iter().flat_map(|d| {
                d.entries
                    .iter()
                    .map(|p| (p.id.as_str(), p.version.as_str(), p.description.as_str()))
            }))
    }
    fn profile(&self, index: usize) -> Result<std::borrow::Cow<'_, Profile>> {
        if let Some(disk) = &self.disk {
            Ok(std::borrow::Cow::Owned(disk.profile(index)?))
        } else {
            self.profiles
                .get(index)
                .map(std::borrow::Cow::Borrowed)
                .context("catalog profile is absent")
        }
    }
    fn compatible(profile: &Profile, d: &Descriptor, endpoints: &[crate::radio::Endpoint]) -> bool {
        profile.matches.iter().any(|m| m.applies(d, endpoints))
            && profile.custom_compatible(endpoints)
            && profile.mappings.iter().all(|m| {
                endpoints
                    .iter()
                    .any(|e| e.id == m.endpoint && e.input_clusters.contains(&m.cluster))
            })
            && profile.events.iter().all(|m| {
                endpoints.iter().any(|e| {
                    e.id == m.endpoint
                        && crate::device_events::family(&m.primitive)
                            .is_some_and(|(cluster, _)| e.output_clusters.contains(&cluster))
                })
            })
    }
    pub fn assigned(&self, d: &Descriptor, id: &str) -> Result<Plan> {
        self.assigned_with(None, d, id)
    }
    /// An explicitly assigned profile: a local profile by its `local.` ID, otherwise one of
    /// this catalog.
    pub fn assigned_with(&self, local: Option<&Catalog>, d: &Descriptor, id: &str) -> Result<Plan> {
        if !d.validate() {
            bail!("invalid device descriptor");
        }
        let layer = match local {
            Some(local) if id.starts_with(LOCAL_PREFIX) => local,
            _ => self,
        };
        let index = layer
            .summaries()
            .position(|p| p.0 == id)
            .context("assigned profile is absent from catalog")?;
        let profile = layer.profile(index)?;
        let endpoints = d.endpoints();
        if !Self::compatible(&profile, d, &endpoints) {
            bail!("assigned profile does not match the device interview");
        }
        self.plan_for(&profile, d, &endpoints)
    }
    /// Compatible candidates of this catalog, then of the local profiles; at most 64.
    pub fn candidates_with(
        &self,
        local: Option<&Catalog>,
        d: &Descriptor,
    ) -> Vec<serde_json::Value> {
        let mut candidates = self.candidates(d);
        if let Some(local) = local {
            candidates.extend(local.candidates(d));
            candidates.truncate(64);
        }
        candidates
    }
    /// Local profiles: at most 64, each with a `local.` ID and a model in every matcher.
    pub fn local(profiles: Vec<Profile>) -> Result<Self> {
        if profiles.len() > LOCAL_LIMIT {
            bail!("at most {LOCAL_LIMIT} local profiles");
        }
        for p in &profiles {
            if !p.id.starts_with(LOCAL_PREFIX) || p.id.len() == LOCAL_PREFIX.len() {
                bail!("local profile IDs start with {LOCAL_PREFIX}");
            }
            if p.matches.iter().any(|m| m.model.is_none()) {
                bail!("every matcher of a local profile names a model");
            }
        }
        Self::build(profiles, true)
    }
    pub fn candidates(&self, d: &Descriptor) -> Vec<serde_json::Value> {
        if !d.validate() {
            return vec![];
        }
        let endpoints = d.endpoints();
        let mut seen = BTreeSet::new();
        self.model_index
            .get(d.model.trim_end_matches('\0'))
            .into_iter()
            .flatten()
            .chain(self.fallback.iter())
            .filter(|&&i| seen.insert(i))
            .filter_map(|&i| self.profile(i).ok())
            .filter(|p| Self::compatible(p, d, &endpoints))
            .take(64)
            .map(|p| json!({"id":p.id,"version":p.version,"description":p.description}))
            .collect()
    }
    pub fn new(profiles: Vec<Profile>) -> Result<Self> {
        Self::build(profiles, false)
    }
    fn build(profiles: Vec<Profile>, local: bool) -> Result<Self> {
        if profiles.len() > 10000 {
            bail!("catalog profile limit exceeded");
        }
        if !local && profiles.iter().any(|p| p.id.starts_with(LOCAL_PREFIX)) {
            bail!("the {LOCAL_PREFIX} profile ID prefix is reserved for local profiles");
        }
        let mut ids = BTreeSet::new();
        let mut index: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut fallback = Vec::new();
        for (i, p) in profiles.iter().enumerate() {
            p.validate()?;
            if !ids.insert(&p.id) {
                bail!("duplicate profile ID");
            }
            for m in &p.matches {
                if let Some(model) = &m.model {
                    let entry = index.entry(model.clone()).or_default();
                    if !entry.contains(&i) {
                        entry.push(i);
                    }
                } else if !fallback.contains(&i) {
                    fallback.push(i);
                }
            }
        }
        Ok(Self {
            disk: None,
            schema_version: 1,
            profiles,
            model_index: index,
            fallback,
        })
    }
    pub fn builtin() -> Self {
        Self::new(vec![
            Profile::parse(include_str!("../profiles/standard-on-off.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-temperature.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-humidity.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-level.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-battery.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-illuminance.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-occupancy.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-color-xy.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-color-hs.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-color-temperature.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-color-mode.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-on-off-commands.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-level-commands.toml")).unwrap(),
            Profile::parse(include_str!("../profiles/standard-color-commands.toml")).unwrap(),
        ])
        .unwrap()
    }
    pub fn load(path: &Path) -> Result<Self> {
        Self::load_open(crate::file_input::open(path, 64 * 1024 * 1024, false)?)
    }
    /// Continue parsing the exact handle already checked by a retained-package
    /// reader; never reopen a pathname between integrity checks and lazy reads.
    pub(crate) fn load_open(mut file: std::fs::File) -> Result<Self> {
        use std::io::{Read, Seek, SeekFrom};
        let mut magic = [0u8; 8];
        let length = file.metadata()?.len();
        if length >= 8 {
            file.read_exact(&mut magic)?;
            file.seek(SeekFrom::Start(0))?;
        }
        if &magic == disk::MAGIC {
            return disk::load(file);
        }
        // Compatible small legacy catalogs remain readable. Larger legacy
        // artifacts must be recompiled into the indexed record format.
        if length > 1024 * 1024 {
            bail!("legacy catalog exceeds 1 MiB; recompile source profiles");
        }
        let mut bytes = vec![];
        file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 1024 * 1024 {
            bail!("legacy catalog changed beyond its budget");
        }
        cbor::inspect(&bytes, true)?;
        let catalog: Self = ciborium::from_reader(bytes.as_slice())?;
        if catalog.schema_version != 1 {
            bail!("unsupported catalog schema");
        }
        let validated = Self::new(catalog.profiles)?;
        if catalog.model_index != validated.model_index || catalog.fallback != validated.fallback {
            bail!("invalid catalog index");
        }
        if validated.owned_bytes() > 4 * 1024 * 1024 {
            bail!("legacy catalog working set exceeds budget; recompile source profiles");
        }
        Ok(validated)
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        disk::save(self, path)
    }
    pub fn resolve(&self, d: &Descriptor) -> Result<Option<Plan>> {
        self.resolve_with(None, d)
    }
    /// Resolve a device: this catalog's matching tiers, then the same tiers over the local
    /// profiles when this catalog matched nothing, then standard composition.
    pub fn resolve_with(&self, local: Option<&Catalog>, d: &Descriptor) -> Result<Option<Plan>> {
        if !d.validate() {
            bail!("invalid or oversized device descriptor");
        }
        if crate::green_power::is_descriptor(d) {
            return green_power_profile(d).map(|p| Some(p.prepare()));
        }
        let endpoints = d.endpoints();
        for layer in std::iter::once(self).chain(local) {
            if let Some(profile) = layer.tiered(d, &endpoints)? {
                return self.plan_for(&profile, d, &endpoints).map(Some);
            }
        }
        Ok(self.compose(d)?.map(|p| p.prepare()))
    }
    /// The most specific profile whose manufacturer or model matcher applies.
    fn tiered(
        &self,
        d: &Descriptor,
        endpoints: &[crate::radio::Endpoint],
    ) -> Result<Option<std::borrow::Cow<'_, Profile>>> {
        let model = d.model.trim_end_matches('\0');
        let mut best = None;
        let mut best_score = (0, false, 0);
        let mut ambiguous = false;
        for &i in self
            .model_index
            .get(model)
            .into_iter()
            .flatten()
            .chain(self.fallback.iter())
        {
            let p = self.profile(i)?;
            if p.matches
                .iter()
                .all(|m| m.model.is_none() && m.manufacturer.is_none())
            {
                continue;
            }
            let score = p
                .matches
                .iter()
                .filter(|m| m.applies(d, endpoints))
                .map(Matcher::specificity)
                .max()
                .unwrap_or((0, false, 0));
            if score > best_score {
                best_score = score;
                best = Some(i);
                ambiguous = false;
            } else if score > (0, false, 0) && score == best_score && best != Some(i) {
                ambiguous = true;
            }
        }
        if ambiguous {
            bail!("ambiguous profile match");
        }
        best.map(|i| self.profile(i)).transpose()
    }
    /// The plan of a matched or assigned profile; an alias takes the known device's
    /// composed interpretation under the alias profile's own identity.
    fn plan_for(
        &self,
        profile: &Profile,
        d: &Descriptor,
        endpoints: &[crate::radio::Endpoint],
    ) -> Result<Plan> {
        if !Self::compatible(profile, d, endpoints) {
            bail!("profile mapping is not supported by the interviewed endpoints");
        }
        if profile.compose {
            let merged = profile.merged(self.compose(d)?)?;
            return Ok(merged.prepare());
        }
        let Some(aliased) = profile.aliased(d) else {
            return Ok(profile.prepare());
        };
        let mut composed = self
            .compose(&aliased)?
            .context("the same_as device has no interpretation for these endpoints")?;
        composed.id = profile.id.clone();
        composed.version = profile.version.clone();
        composed.vendor = profile.vendor.clone();
        composed.model = profile.model.clone();
        composed.description = profile.description.clone();
        composed.migration.clear();
        composed.validate()?;
        Ok(composed.prepare())
    }
    /// Standard composition: fallback profiles, generic clusters and the table-driven
    /// handlers the device's identity selects.
    fn compose(&self, d: &Descriptor) -> Result<Option<Profile>> {
        let model = d.model.trim_end_matches('\0');
        let endpoints = d.endpoints();
        let mut selected = vec![];
        let mut selected_bytes = 0usize;
        for endpoint in &endpoints {
            if !matches!(endpoint.profile_id, Some(0x0104 | 0xc05e)) {
                continue;
            }
            for &i in &self.fallback {
                let p = self.profile(i)?;
                if p.matches
                    .iter()
                    .any(|m| m.model.is_some() || m.manufacturer.is_some())
                {
                    continue;
                }
                if switched_only(endpoint) && p.mappings.iter().any(|m| m.cluster == LEVEL_CONTROL)
                {
                    continue;
                }
                if p.matches.iter().any(|m| {
                    if m.endpoint != endpoint.id && !p.id.starts_with("standard.") {
                        return false;
                    }
                    let mut adjusted = m.clone();
                    adjusted.endpoint = endpoint.id;
                    adjusted.applies(d, &endpoints)
                }) {
                    selected_bytes = selected_bytes.saturating_add(p.owned_bytes());
                    if selected.len() >= 32 || selected_bytes > 2 * 1024 * 1024 {
                        bail!("composite profile construction exceeds budget");
                    }
                    selected.push((p, endpoint));
                }
            }
        }
        // Every other exposed standard input cluster gets its generic capability.
        let mut generic = endpoints
            .iter()
            .filter(|e| matches!(e.profile_id, Some(0x0104 | 0xc05e)))
            .flat_map(|e| e.input_clusters.iter().map(move |c| (e.id, *c)))
            .filter(|(e, c)| {
                crate::zcl_types::exposed(*c)
                    && !(*c == LEVEL_CONTROL
                        && endpoints.iter().any(|ep| ep.id == *e && switched_only(ep)))
                    && !selected
                        .iter()
                        .any(|(p, ep)| ep.id == *e && p.mappings.iter().any(|m| m.cluster == *c))
            })
            .collect::<BTreeSet<_>>();
        // A fingerprinted Tuya device gets its datapoint capability on the endpoint that
        // carries the Tuya cluster.
        // Fingerprints may also name application and hardware versions and endpoints.
        let tuya = crate::tuya::device_for(d).and_then(|device| {
            endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&crate::tuya::CLUSTER))
                .map(|e| (device, e.id))
        });
        let vendor = crate::vendor::matching(&d.manufacturer, model);
        // Lumi models whose definitions decode button actions on Multistate Input and power on
        // Analog Input: those clusters become events and a power reading instead of generic
        // attributes. Upstream takes both from any endpoint, advertised or not.
        let first_endpoint = endpoints.first().map_or(1, |e| e.id);
        let single_press = vendor.is_some_and(|v| v.has(crate::vendor_lumi_reports::SINGLE_PRESS));
        let lumi_action_model = vendor
            .is_some_and(|v| v.has(crate::vendor_lumi_reports::ACTIONS) || single_press)
            && crate::vendor_lumi::cube_primitive(&d.manufacturer, model).is_none();
        let lumi_actions = if lumi_action_model {
            crate::vendor_lumi::multistate_buttons(
                model,
                single_press,
                &endpoints
                    .iter()
                    .filter(|e| {
                        e.input_clusters
                            .contains(&crate::vendor_lumi::MULTISTATE_INPUT)
                    })
                    .map(|e| e.id)
                    .collect::<Vec<_>>(),
                first_endpoint,
            )
        } else {
            Vec::new()
        };
        // The air monitor's Analog Input is VOC, which its vendor component reads instead.
        let lumi_voc = vendor.is_some_and(|v| v.has(crate::vendor_lumi_reports::VOC));
        let lumi_power = vendor
            .filter(|v| v.has(crate::vendor_lumi_reports::POWER) && !lumi_voc)
            .map(|_| {
                endpoints
                    .iter()
                    .find(|e| e.input_clusters.contains(&crate::vendor_lumi::ANALOG_INPUT))
                    .map_or(first_endpoint, |e| e.id)
            });
        // Lumi door sensors and older remotes use On/Off for contact or presses, not as a
        // switch: no switch or On/Off command capability on those endpoints.
        let lumi_model = vendor.and_then(|v| v.model);
        // Vibration sensors report events on IAS Zone, Multistate Input and 0xFCC0 rather
        // than alarms and buttons; batteries with a voltage range report through the heartbeat.
        let vibration = vendor.is_some_and(|v| v.has(crate::vendor_lumi_reports::VIBRATION));
        let vibration_analog =
            vendor.is_some_and(|v| v.has(crate::vendor_lumi_reports::VIBRATION_ANALOG));
        let press_timing = vendor.is_some_and(|v| v.has(crate::vendor_lumi_reports::PRESS_TIMING));
        // Aqara door locks report events on Door Lock but take no standard lock commands.
        let lock_primitive = if vendor
            .is_some_and(|v| v.has(crate::vendor_lumi_reports::LOCK_REPORT))
        {
            Some(crate::vendor_lumi::LOCK_PRIMITIVE)
        } else if vendor.is_some_and(|v| v.has(crate::vendor_lumi_reports::LOCK_REPORT_NUMERIC)) {
            Some(crate::vendor_lumi::LOCK_NUMERIC_PRIMITIVE)
        } else {
            None
        };
        if vibration_analog || lock_primitive.is_some() {
            selected.retain(|(p, _)| {
                !p.mappings
                    .iter()
                    .any(|m| m.cluster == crate::vendor_lumi::DOOR_LOCK)
            });
            generic.retain(|(_, cluster)| *cluster != crate::vendor_lumi::DOOR_LOCK);
        }
        let lumi_battery =
            vendor.is_some_and(|v| v.lumi && v.model.is_some_and(|m| m.battery != (0, 0)));
        if vibration || lumi_battery {
            selected.retain(|(p, _)| {
                !p.mappings.iter().any(|m| {
                    (lumi_battery && m.cluster == 0x0001)
                        || (vibration
                            && matches!(
                                m.cluster,
                                crate::vendor_lumi::IAS_ZONE | crate::vendor_lumi::MULTISTATE_INPUT
                            ))
                })
            });
            generic.retain(|(_, cluster)| {
                !((lumi_battery && *cluster == 0x0001)
                    || (vibration
                        && matches!(
                            *cluster,
                            crate::vendor_lumi::IAS_ZONE | crate::vendor_lumi::MULTISTATE_INPUT
                        )))
            });
        }
        let lumi_actions = if vibration { Vec::new() } else { lumi_actions };
        let onoff_endpoints = || {
            endpoints.iter().filter(|e| {
                e.input_clusters.contains(&crate::vendor_lumi::ON_OFF)
                    || e.output_clusters.contains(&crate::vendor_lumi::ON_OFF)
            })
        };
        let mut lumi_onoff = lumi_model
            .filter(|m| m.contact || m.onoff_action || press_timing)
            .map(|_| onoff_endpoints().map(|e| e.id).collect::<Vec<_>>())
            .unwrap_or_default();
        // Older wall switches: endpoints 4 to 6 report rocker presses, not relay state.
        if crate::vendor_lumi::onoff_presses(&d.manufacturer, model) {
            let presses = onoff_endpoints()
                .map(|e| e.id)
                .filter(|id| (4..=6).contains(id) && !lumi_onoff.contains(id))
                .collect::<Vec<_>>();
            lumi_onoff.extend(presses);
        }
        selected.retain(|(p, e)| {
            !lumi_onoff.contains(&e.id)
                || !(p
                    .mappings
                    .iter()
                    .any(|m| m.cluster == crate::vendor_lumi::ON_OFF)
                    || p.events.iter().any(|m| {
                        crate::device_events::family(&m.primitive)
                            .is_some_and(|(c, _)| c == crate::vendor_lumi::ON_OFF)
                    }))
        });
        // Remotes and sensors whose presses or motion arrive as device-specific commands or
        // attribute values: their buttons replace the standard switch, command or generic
        // capability on those endpoints.
        let quirk = crate::vendor_buttons::layout(&d.manufacturer, model, &endpoints);
        if let Some(quirk) = &quirk {
            let replaced =
                |endpoint: u8, cluster: u16| quirk.replaced.contains(&(endpoint, cluster));
            selected.retain(|(p, e)| {
                !(p.mappings.iter().any(|m| replaced(e.id, m.cluster))
                    || p.events.iter().any(|m| {
                        crate::device_events::family(&m.primitive)
                            .is_some_and(|(c, _)| replaced(e.id, c))
                    }))
            });
            generic.retain(|(endpoint, cluster)| !replaced(*endpoint, *cluster));
        }
        // Cubes report gestures on Multistate Input and rotation on Analog Input.
        let cube = crate::vendor_lumi::cube_primitive(&d.manufacturer, model);
        // Curtain motors that move through Analog Output and report state on Multistate Output.
        let cover_kind = crate::cover::kind(&d.manufacturer, model);
        let analog_cover = cover_kind & (crate::cover::ANALOG | crate::cover::ANALOG_REPORT) != 0;
        let cube_clusters = [
            crate::vendor_lumi::MULTISTATE_INPUT,
            crate::vendor_lumi::ANALOG_INPUT,
        ];
        generic.retain(|(endpoint, cluster)| {
            if *cluster == crate::vendor_lumi::ON_OFF && lumi_onoff.contains(endpoint) {
                return false;
            }
            if cube.is_some() && cube_clusters.contains(cluster) {
                return false;
            }
            if analog_cover
                && matches!(
                    *cluster,
                    crate::cover::ANALOG_OUTPUT | crate::cover::MULTISTATE_OUTPUT
                )
            {
                return false;
            }
            // Upstream decodes these clusters as actions or power on every endpoint.
            let action =
                *cluster == crate::vendor_lumi::MULTISTATE_INPUT && !lumi_actions.is_empty();
            let power =
                *cluster == crate::vendor_lumi::ANALOG_INPUT && (lumi_power.is_some() || lumi_voc);
            !(action || power)
        });
        if selected.is_empty()
            && generic.is_empty()
            && tuya.is_none()
            && vendor.is_none()
            && quirk.is_none()
        {
            return Ok(None);
        }
        let mut profile = match selected.first() {
            Some((p, _)) => p.as_ref().clone(),
            None => Profile {
                schema_version: 1,
                id: "standard.clusters".into(),
                version: "1.0.0".into(),
                runtime_api: 1,
                vendor: "Zigbee standard".into(),
                model: "Standard cluster capabilities".into(),
                description: "Generic typed attributes and commands of standard ZCL clusters. Physical compatibility unverified.".into(),
                matches: vec![],
                components: vec![],
                mappings: vec![],
                migration: vec![],
                events: vec![],
                setup: vec![],
                datapoints: vec![],
                attributes: vec![],
                same_as: None,
                compose: false,
            },
        };
        // A synthesized combination has no declared version history. Do not
        // invent migration authority between its constituent source profiles.
        if selected.len() != 1
            || !generic.is_empty()
            || selected[0].1.id != profile.matches[0].endpoint
        {
            profile.migration.clear();
        }
        if selected.len() > 1 || (!selected.is_empty() && !generic.is_empty()) {
            profile.id = "standard.composite".into();
            profile.model = "Standard endpoint capabilities".into();
        }
        // The combination carries the newest version among its profiles, so a setup step a
        // profile gains reaches devices whose plan was applied before.
        if let Some(newest) = selected
            .iter()
            .map(|(p, _)| p.version.as_str())
            .max_by(|a, b| version_order(a, b))
        {
            profile.version = newest.to_owned();
        }
        profile.components.clear();
        profile.mappings.clear();
        profile.events.clear();
        profile.setup.clear();
        profile.matches.clear();
        let mut wire = BTreeSet::new();
        let mut keys = BTreeSet::new();
        // One coordinator binding per endpoint and cluster: the colour profiles each bind
        // Color Control, and a binding serves every component on that cluster.
        let mut bound = BTreeSet::new();
        // TS110E dimmers report their level 0-1000 in Level Control 0xF000: instead of Current
        // Level where they take Tuya's Move To Level (upstream configures no level reporting
        // for them), beside it otherwise.
        let light = vendor.map_or(crate::vendor::LIGHT_STANDARD, |v| v.light());
        for (p, e) in selected {
            for component in &p.components {
                let mut c = component.clone();
                if e.id != p.matches[0].endpoint {
                    c.key = format!("ep{}.{}", e.id, c.key);
                }
                if !keys.insert(c.key.clone()) {
                    bail!("ambiguous fallback component mapping");
                }
                profile.components.push(c);
            }
            for mapping in &p.mappings {
                let mut m = mapping.clone();
                m.endpoint = e.id;
                if e.id != p.matches[0].endpoint {
                    m.component = format!("ep{}.{}", e.id, m.component);
                }
                let mut mapped = vec![];
                if m.primitive == "zcl.level" && light != crate::vendor::LIGHT_STANDARD {
                    mapped.push(Mapping {
                        primitive: crate::vendor::TUYA_LEVEL_PRIMITIVE.into(),
                        attribute: crate::vendor::TUYA_LEVEL_ATTRIBUTE,
                        ..m.clone()
                    });
                }
                if light != crate::vendor::LIGHT_TUYA_LEVEL || mapped.is_empty() {
                    mapped.insert(0, m);
                }
                for m in mapped {
                    if !wire.insert((m.endpoint, m.cluster, m.attribute)) {
                        bail!("ambiguous standard attribute mapping");
                    }
                    profile.mappings.push(m);
                }
            }
            for mapping in &p.events {
                let mut mapping = mapping.clone();
                mapping.endpoint = e.id;
                if e.id != p.matches[0].endpoint {
                    mapping.component = format!("ep{}.{}", e.id, mapping.component);
                }
                profile.events.push(mapping);
            }
            for step in &p.setup {
                if let SetupStep::Bind { cluster, .. } = step
                    && !bound.insert((e.id, *cluster))
                {
                    continue;
                }
                if light == crate::vendor::LIGHT_TUYA_LEVEL
                    && matches!(step, SetupStep::Report { property, .. } if property == "level")
                {
                    continue;
                }
                let mut step = step.clone();
                if e.id != p.matches[0].endpoint {
                    let key = format!("ep{}.{}", e.id, step.component());
                    *step.component_mut() = key;
                }
                profile.setup.push(step);
            }
            profile.matches.push(Matcher {
                manufacturer: None,
                model: None,
                endpoint: e.id,
                input_clusters: p.matches[0].input_clusters.clone(),
                output_clusters: p.matches[0].output_clusters.clone(),
                ..Default::default()
            });
        }
        // Settings of a cluster a typed capability presents go on that capability's component
        // where the interview found the device answers them (a light's power-on behavior).
        for fact in &d.interview_attributes {
            let Some(s) = crate::zcl_semantic::setting(fact.cluster, fact.attribute) else {
                continue;
            };
            let Some(key) = profile
                .mappings
                .iter()
                .find(|m| m.endpoint == fact.endpoint && m.cluster == fact.cluster)
                .map(|m| m.component.clone())
            else {
                continue;
            };
            let capability = s.capability_id();
            let Some(component) = profile.components.iter_mut().find(|c| c.key == key) else {
                continue;
            };
            if component.capabilities.contains(&capability) || profile.mappings.len() >= 256 {
                continue;
            }
            component.capabilities.push(capability.clone());
            profile.mappings.push(Mapping {
                component: key,
                capability,
                primitive: s.primitive(),
                endpoint: fact.endpoint,
                cluster: fact.cluster,
                attribute: fact.attribute,
                numerator: None,
                denominator: None,
            });
        }
        // Profile collection limits bound generic exposure; lower endpoints and
        // clusters keep deterministic priority.
        for (endpoint, cluster) in generic {
            if profile.components.len() >= 32 || profile.mappings.len() >= 256 {
                break;
            }
            let c = crate::zcl_types::cluster(cluster).expect("exposed cluster");
            // A friendly capability covers the cluster's common state and commands; the
            // generic one on the same component keeps every other attribute reachable.
            let semantic = crate::zcl_semantic::for_cluster(cluster);
            let base = semantic.map_or(c.key.get(), |s| s.key);
            let key = if endpoint == 1 {
                base.to_owned()
            } else {
                format!("ep{endpoint}.{base}")
            };
            if !keys.insert(key.clone()) {
                continue;
            }
            let capability = crate::zcl_types::capability_id(c);
            let mut capabilities = vec![capability.clone()];
            if let Some(s) = semantic {
                if profile.mappings.len() + s.attributes().count() >= 256 {
                    break;
                }
                capabilities.insert(0, s.capability_id());
                for attribute in s.attributes() {
                    profile.mappings.push(Mapping {
                        component: key.clone(),
                        capability: s.capability_id(),
                        primitive: s.primitive(),
                        endpoint,
                        cluster,
                        attribute,
                        numerator: None,
                        denominator: None,
                    });
                }
                // The profile's 32-step bound keeps later components unconfigured
                // rather than refusing the whole device.
                let steps = crate::zcl_semantic::setup(s, &key);
                if profile.setup.len() + steps.len() <= 32 {
                    profile.setup.extend(steps);
                }
            }
            profile.components.push(Component {
                key: key.clone(),
                capabilities,
            });
            profile.mappings.push(Mapping {
                component: key,
                capability,
                primitive: crate::zcl_types::PRIMITIVE.into(),
                endpoint,
                cluster,
                attribute: crate::zcl_types::ALL_ATTRIBUTES,
                numerator: None,
                denominator: None,
            });
            profile.matches.push(Matcher {
                endpoint,
                input_clusters: vec![cluster],
                ..Default::default()
            });
        }
        // The curtain motor's position (and motor state) on the cover component, which is
        // created when the device has no Window Covering cluster.
        if analog_cover
            && let Some(e) = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&crate::cover::ANALOG_OUTPUT))
            && profile.mappings.len() + 2 <= 256
        {
            let existing = profile
                .components
                .iter()
                .find(|c| c.capabilities.iter().any(|v| v == "zeesm.cover@1"))
                .map(|c| c.key.clone());
            let key = existing.or_else(|| {
                let key = if e.id == 1 {
                    "cover".to_owned()
                } else {
                    format!("ep{}.cover", e.id)
                };
                (profile.components.len() < 32 && keys.insert(key.clone())).then(|| {
                    profile.components.push(Component {
                        key: key.clone(),
                        capabilities: vec!["zeesm.cover@1".into()],
                    });
                    profile.matches.push(Matcher {
                        endpoint: e.id,
                        input_clusters: vec![crate::cover::ANALOG_OUTPUT],
                        ..Default::default()
                    });
                    key
                })
            });
            if let Some(key) = key {
                let mut wired = vec![(
                    crate::cover::POSITION_PRIMITIVE,
                    crate::cover::ANALOG_OUTPUT,
                )];
                if cover_kind & crate::cover::STATUS != 0
                    && e.input_clusters.contains(&crate::cover::MULTISTATE_OUTPUT)
                {
                    wired.push((
                        crate::cover::STATUS_PRIMITIVE,
                        crate::cover::MULTISTATE_OUTPUT,
                    ));
                }
                for (primitive, cluster) in wired {
                    profile.mappings.push(Mapping {
                        component: key.clone(),
                        capability: "zeesm.cover@1".into(),
                        primitive: primitive.into(),
                        endpoint: e.id,
                        cluster,
                        attribute: crate::cover::PRESENT_VALUE,
                        numerator: None,
                        denominator: None,
                    });
                }
            }
        }
        // Devices whose upstream definition derives the battery percentage from the battery
        // voltage (`voltageToPercentage`) report Battery Voltage on their battery component.
        if crate::measurement::battery_curve(&d.manufacturer, model).is_some()
            && let Some(battery) = profile
                .mappings
                .iter()
                .find(|m| m.primitive == "zcl.battery")
                .cloned()
            && profile.mappings.len() < 256
            && !profile.mappings.iter().any(|m| {
                (m.endpoint, m.cluster, m.attribute)
                    == (
                        battery.endpoint,
                        battery.cluster,
                        crate::measurement::BATTERY_VOLTAGE,
                    )
            })
        {
            if profile.setup.len() < 32 {
                // zigbee-herdsman-converters `m.battery` voltage reporting: hourly at most,
                // 1 V change.
                profile.setup.push(SetupStep::Report {
                    component: battery.component.clone(),
                    property: crate::measurement::VOLTAGE_PROPERTY.into(),
                    minimum_interval_s: 3600,
                    maximum_interval_s: 62000,
                    change_raw: Some(10),
                });
            }
            profile.mappings.push(Mapping {
                primitive: crate::measurement::VOLTAGE_PRIMITIVE.into(),
                attribute: crate::measurement::BATTERY_VOLTAGE,
                numerator: None,
                denominator: None,
                ..battery
            });
        }
        // IKEA remotes: arrow buttons send manufacturer Scenes commands; the five-button
        // remote's level commands carry IKEA's button names.
        if crate::vendor_ikea::tradfri_level(&d.manufacturer, model) {
            for event in &mut profile.events {
                if event.primitive == "zcl.level_commands" {
                    event.primitive = crate::vendor_ikea::TRADFRI_LEVEL_PRIMITIVE.into();
                    event.actions = crate::vendor_ikea::TRADFRI_LEVEL_ACTIONS
                        .iter()
                        .map(|a| (*a).to_owned())
                        .collect();
                }
            }
        }
        if crate::vendor_ikea::has_arrows(&d.manufacturer, model)
            && endpoints.iter().any(|e| e.id == 1)
            && profile.components.len() < 32
            && keys.insert("arrows".into())
        {
            profile.components.push(Component {
                key: "arrows".into(),
                capabilities: vec!["zeesm.button@1".into()],
            });
            profile.events.push(crate::device_events::Mapping {
                component: "arrows".into(),
                primitive: crate::vendor_ikea::ARROWS_PRIMITIVE.into(),
                endpoint: 1,
                actions: crate::vendor_ikea::ARROW_ACTIONS
                    .iter()
                    .map(|a| (*a).to_owned())
                    .collect(),
            });
            // STYRBAR 2.4.0 and later sends arrows only to a bound Scenes destination.
            if crate::vendor_ikea::binds_arrows(model, d.firmware.as_deref())
                && profile.setup.len() < 32
            {
                profile.setup.push(SetupStep::Bind {
                    component: "arrows".into(),
                    cluster: crate::vendor_ikea::SCENES,
                });
            }
        }
        if let Some(quirk) = &quirk {
            for button in &quirk.buttons {
                let Some((cluster, _)) = crate::device_events::family(button.primitive) else {
                    continue;
                };
                // A command family already decoded on this endpoint keeps its component.
                if profile.components.len() >= 32
                    || profile.events.len() >= 64
                    || profile.events.iter().any(|e| {
                        e.endpoint == button.endpoint
                            && crate::device_events::family(&e.primitive)
                                .is_some_and(|(c, _)| c == cluster)
                    })
                    || !keys.insert(button.key.clone())
                {
                    continue;
                }
                profile.components.push(Component {
                    key: button.key.clone(),
                    capabilities: vec![
                        crate::vendor_buttons::event_capability(button.primitive).into(),
                    ],
                });
                profile.events.push(crate::device_events::Mapping {
                    component: button.key.clone(),
                    primitive: button.primitive.into(),
                    endpoint: button.endpoint,
                    actions: button.actions.iter().map(|a| (*a).to_owned()).collect(),
                });
                if button.bind && profile.setup.len() < 32 {
                    profile.setup.push(SetupStep::Bind {
                        component: button.key.clone(),
                        cluster,
                    });
                }
            }
        }
        // IKEA blinds with firmware 24 and later check in every 12 hours (172,800
        // quarter-seconds) instead of draining the battery with frequent check-ins.
        if crate::vendor_ikea::blind_poll_setup(&d.manufacturer, d.firmware.as_deref())
            && let Some(e) = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&0x0102) && e.input_clusters.contains(&0x0020))
        {
            let key = if e.id == 1 {
                "gen_poll_ctrl".to_owned()
            } else {
                format!("ep{}.gen_poll_ctrl", e.id)
            };
            if keys.contains(&key) && profile.setup.len() < 32 {
                profile.setup.push(SetupStep::Write {
                    component: key,
                    attribute: "checkin_interval".into(),
                    value: Some(SetupValue::Integer(
                        crate::vendor_ikea::BLIND_CHECKIN_INTERVAL,
                    )),
                    coordinator_ieee: false,
                });
            }
        }
        // A Zigbee 4.0 (BDB 3.1) trust center binds every Poll Control server to itself, so
        // the device checks in with the coordinator, which answers each check-in.
        for e in endpoints.iter().filter(|e| {
            e.input_clusters
                .contains(&crate::backends::indication::POLL_CONTROL)
        }) {
            let key = if e.id == 1 {
                "gen_poll_ctrl".to_owned()
            } else {
                format!("ep{}.gen_poll_ctrl", e.id)
            };
            let bound = profile.setup.iter().any(|step| {
                matches!(step, SetupStep::Bind { component, cluster }
                    if *component == key && *cluster == crate::backends::indication::POLL_CONTROL)
            });
            if keys.contains(&key) && !bound && profile.setup.len() < 32 {
                profile.setup.push(SetupStep::Bind {
                    component: key,
                    cluster: crate::backends::indication::POLL_CONTROL,
                });
            }
        }
        // Older Lumi remotes report presses as On/Off attribute changes. Remotes that also
        // report Multistate Input actions take both on their action buttons (below).
        if let Some(m) = lumi_model.filter(|m| m.onoff_action && lumi_actions.is_empty()) {
            let primitive = if m.model == "WXKG11LM" {
                crate::vendor_lumi::ONOFF_CLICKS_PRIMITIVE
            } else {
                crate::vendor_lumi::ONOFF_ACTION_PRIMITIVE
            };
            let taken = profile
                .events
                .iter()
                .map(|e| e.endpoint)
                .collect::<BTreeSet<_>>();
            for (endpoint, key) in crate::vendor_lumi::action_components(
                &d.manufacturer,
                model,
                &lumi_onoff
                    .iter()
                    .copied()
                    .filter(|e| !taken.contains(e) && !lumi_actions.iter().any(|(a, _)| a == e))
                    .collect::<Vec<_>>(),
            ) {
                if profile.components.len() >= 32 || !keys.insert(key.clone()) {
                    continue;
                }
                profile.components.push(Component {
                    key: key.clone(),
                    capabilities: vec!["zeesm.button@1".into()],
                });
                profile.events.push(crate::device_events::Mapping {
                    component: key,
                    primitive: primitive.into(),
                    endpoint,
                    actions: crate::vendor_lumi::ONOFF_ACTIONS
                        .iter()
                        .take(if m.model == "WXKG11LM" { 4 } else { 1 })
                        .map(|a| (*a).to_owned())
                        .collect(),
                });
            }
        }
        // Cube gestures and rotation; a component's events share one endpoint, so rotation
        // reported on another endpoint (MFKZQ01LM: gestures on 2, rotation on 3) gets its own.
        if let Some(gesture) = cube {
            let first = |cluster: u16| {
                endpoints
                    .iter()
                    .find(|e| e.input_clusters.contains(&cluster))
            };
            let gestures = first(crate::vendor_lumi::MULTISTATE_INPUT).map(|e| e.id);
            let rotation = first(crate::vendor_lumi::ANALOG_INPUT).map(|e| e.id);
            for (endpoint, primitive, actions) in [
                (gestures, gesture, &crate::vendor_lumi::CUBE_ACTIONS[..]),
                (
                    rotation,
                    crate::vendor_lumi::ROTATION_PRIMITIVE,
                    &crate::vendor_lumi::ROTATION_ACTIONS[..],
                ),
            ] {
                let Some(endpoint) = endpoint else {
                    continue;
                };
                let key = if gestures.is_none_or(|g| g == endpoint) {
                    "cube"
                } else {
                    "cube_rotation"
                };
                let exists = profile.components.iter().any(|c| c.key == key);
                if !exists && (profile.components.len() >= 32 || !keys.insert(key.to_owned())) {
                    continue;
                }
                if !exists {
                    profile.components.push(Component {
                        key: key.to_owned(),
                        capabilities: vec!["zeesm.button@1".into()],
                    });
                }
                if profile.events.len() < 64 {
                    profile.events.push(crate::device_events::Mapping {
                        component: key.to_owned(),
                        primitive: primitive.into(),
                        endpoint,
                        actions: actions.iter().map(|a| (*a).to_owned()).collect(),
                    });
                }
            }
        }
        if vibration {
            for e in &endpoints {
                let key = if e.id == endpoints[0].id {
                    "vibration".to_owned()
                } else {
                    format!("ep{}.vibration", e.id)
                };
                let mut wired = vec![];
                if e.input_clusters.contains(&crate::vendor_lumi::IAS_ZONE) {
                    wired.push((
                        crate::vendor_lumi::VIBRATION_ZONE_PRIMITIVE,
                        &crate::vendor_lumi::VIBRATION_ZONE_ACTIONS[..],
                    ));
                }
                if e.input_clusters
                    .contains(&crate::vendor_lumi::MULTISTATE_INPUT)
                {
                    wired.push((
                        crate::vendor_lumi::VIBRATION_INPUT_PRIMITIVE,
                        &crate::vendor_lumi::VIBRATION_INPUT_ACTIONS[..],
                    ));
                }
                // Movement arrives on the Lumi cluster, which no endpoint lists: the T1
                // (DJT12LM) reports shakes and button presses from its second endpoint
                // (zigbee2mqtt issue 21731 debug log), so every endpoint takes it.
                wired.push((
                    crate::vendor_lumi::VIBRATION_MOVEMENT_PRIMITIVE,
                    &crate::vendor_lumi::VIBRATION_MOVEMENT_ACTIONS[..],
                ));
                if wired.is_empty()
                    || profile.components.len() >= 32
                    || profile.events.len() + wired.len() > 64
                    || !keys.insert(key.clone())
                {
                    continue;
                }
                profile.components.push(Component {
                    key: key.clone(),
                    capabilities: vec!["zeesm.button@1".into()],
                });
                for (primitive, actions) in wired {
                    profile.events.push(crate::device_events::Mapping {
                        component: key.clone(),
                        primitive: primitive.into(),
                        endpoint: e.id,
                        actions: actions.iter().map(|a| (*a).to_owned()).collect(),
                    });
                }
            }
        }
        if press_timing {
            for (endpoint, key) in
                crate::vendor_lumi::action_components(&d.manufacturer, model, &lumi_onoff)
            {
                if profile.components.len() >= 32 || !keys.insert(key.clone()) {
                    continue;
                }
                profile.components.push(Component {
                    key: key.clone(),
                    capabilities: vec!["zeesm.button@1".into()],
                });
                profile.events.push(crate::device_events::Mapping {
                    component: key,
                    primitive: crate::vendor_lumi::CLICK_PRIMITIVE.into(),
                    endpoint,
                    actions: crate::vendor_lumi::CLICK_ACTIONS
                        .iter()
                        .map(|a| (*a).to_owned())
                        .collect(),
                });
            }
        }
        // P100 static state and slider gestures arrive on the Lumi cluster of the first endpoint.
        for (feature, key, primitive, actions) in [
            (
                crate::vendor_lumi_reports::STATIC_STATE,
                "static",
                crate::vendor_lumi::STATIC_PRIMITIVE,
                &crate::vendor_lumi::STATIC_ACTIONS[..],
            ),
            (
                crate::vendor_lumi_reports::SLIDER,
                "slider",
                crate::vendor_lumi::SLIDER_PRIMITIVE,
                &crate::vendor_lumi::SLIDER_ACTIONS[..],
            ),
            (
                crate::vendor_lumi_reports::REGIONS,
                "region",
                crate::vendor_lumi::REGION_PRIMITIVE,
                &crate::vendor_lumi::REGION_ACTIONS[..],
            ),
        ] {
            if vendor.is_some_and(|v| v.has(feature))
                && let Some(e) = endpoints.first()
                && profile.components.len() < 32
                && keys.insert(key.into())
            {
                profile.components.push(Component {
                    key: key.into(),
                    capabilities: vec!["zeesm.button@1".into()],
                });
                profile.events.push(crate::device_events::Mapping {
                    component: key.into(),
                    primitive: primitive.into(),
                    endpoint: e.id,
                    actions: actions.iter().map(|a| (*a).to_owned()).collect(),
                });
            }
        }
        // Actions single 0xFCC0 attributes report: the Cube T1 Pro's side up joins its cube
        // component, knobs and the ZNCLBL01LM curtain get their own.
        let attribute_actions = lumi_model.and_then(|m| match m.model {
            "CTP-R01" => Some(("cube", &crate::vendor_lumi::SIDE_UP_ACTIONS[..])),
            "ZNCLBL01LM" => Some(("manual", &crate::vendor_lumi::MANUAL_ACTIONS[..])),
            model if crate::vendor_lumi::KNOB_MODELS.contains(&model) => {
                Some(("knob", &crate::vendor_lumi::KNOB_ACTIONS[..]))
            }
            _ => None,
        });
        if let Some((key, actions)) = attribute_actions
            && profile.events.len() < 64
        {
            // A component's events share its endpoint; a new component sits on the first.
            let endpoint = profile
                .events
                .iter()
                .find(|e| e.component == key)
                .map(|e| e.endpoint)
                .or_else(|| endpoints.first().map(|e| e.id));
            let exists = profile.components.iter().any(|c| c.key == key);
            if let Some(endpoint) = endpoint
                && !profile.events.iter().any(|e| {
                    e.endpoint == endpoint
                        && crate::device_events::family(&e.primitive)
                            .is_some_and(|(c, _)| c == crate::vendor::LUMI_CLUSTER)
                })
                && (exists || (profile.components.len() < 32 && keys.insert(key.to_owned())))
            {
                if !exists {
                    profile.components.push(Component {
                        key: key.to_owned(),
                        capabilities: vec!["zeesm.button@1".into()],
                    });
                }
                profile.events.push(crate::device_events::Mapping {
                    component: key.to_owned(),
                    primitive: crate::vendor_lumi::ATTRIBUTE_ACTION_PRIMITIVE.into(),
                    endpoint,
                    actions: actions.iter().map(|a| (*a).to_owned()).collect(),
                });
            }
        }
        if vibration_analog
            && let Some(e) = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&crate::vendor_lumi::DOOR_LOCK))
            && profile.components.len() < 32
            && keys.insert("vibration".into())
        {
            profile.components.push(Component {
                key: "vibration".into(),
                capabilities: vec!["zeesm.button@1".into()],
            });
            profile.events.push(crate::device_events::Mapping {
                component: "vibration".into(),
                primitive: crate::vendor_lumi::VIBRATION_ANALOG_PRIMITIVE.into(),
                endpoint: e.id,
                actions: crate::vendor_lumi::VIBRATION_ANALOG_ACTIONS
                    .iter()
                    .map(|a| (*a).to_owned())
                    .collect(),
            });
        }
        if let Some(primitive) = lock_primitive
            && let Some(e) = endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&crate::vendor_lumi::DOOR_LOCK))
            && profile.components.len() < 32
            && keys.insert("lock_action".into())
        {
            profile.components.push(Component {
                key: "lock_action".into(),
                capabilities: vec!["zeesm.button@1".into()],
            });
            profile.events.push(crate::device_events::Mapping {
                component: "lock_action".into(),
                primitive: primitive.into(),
                endpoint: e.id,
                actions: crate::vendor_lumi::LOCK_ACTIONS
                    .iter()
                    .map(|a| (*a).to_owned())
                    .collect(),
            });
        }
        for &(endpoint, key) in crate::vendor_lumi::wall_buttons(model) {
            if !lumi_onoff.contains(&endpoint)
                || profile.components.len() >= 32
                || !keys.insert(key.to_owned())
            {
                continue;
            }
            profile.components.push(Component {
                key: key.to_owned(),
                capabilities: vec!["zeesm.button@1".into()],
            });
            profile.events.push(crate::device_events::Mapping {
                component: key.to_owned(),
                primitive: crate::vendor_lumi::WALL_PRIMITIVE.into(),
                endpoint,
                actions: crate::vendor_lumi::WALL_ACTIONS
                    .iter()
                    .map(|a| (*a).to_owned())
                    .collect(),
            });
        }
        // The H2 shutter switch's wireless buttons (endpoints 3 and 4) report only single
        // presses; its other Multistate Input values are spurious (lumi.ts
        // `lumiAqaraH2EuShutterSwitchAction`).
        // Remotes that also report presses as On/Off changes (lumi.ts `lumi_action`) take them on
        // the same buttons.
        let onoff_presses = lumi_model.filter(|m| m.onoff_action).map(|m| {
            if m.model == "WXKG11LM" {
                (crate::vendor_lumi::ONOFF_CLICKS_PRIMITIVE, 4)
            } else {
                (crate::vendor_lumi::ONOFF_ACTION_PRIMITIVE, 1)
            }
        });
        for (endpoint, key) in lumi_actions {
            if profile.components.len() >= 32
                || profile.events.len() + 2 > 64
                || !keys.insert(key.clone())
            {
                continue;
            }
            profile.components.push(Component {
                key: key.clone(),
                capabilities: vec!["zeesm.button@1".into()],
            });
            if let Some((primitive, count)) = onoff_presses
                && !profile.events.iter().any(|e| {
                    e.endpoint == endpoint
                        && crate::device_events::family(&e.primitive)
                            .is_some_and(|(c, _)| c == crate::vendor_lumi::ON_OFF)
                })
            {
                profile.events.push(crate::device_events::Mapping {
                    component: key.clone(),
                    primitive: primitive.into(),
                    endpoint,
                    actions: crate::vendor_lumi::ONOFF_ACTIONS
                        .iter()
                        .take(count)
                        .map(|a| (*a).to_owned())
                        .collect(),
                });
            }
            profile.events.push(crate::device_events::Mapping {
                component: key,
                primitive: crate::vendor_lumi::ACTION_PRIMITIVE.into(),
                endpoint,
                actions: crate::vendor_lumi::action_names(model)
                    .iter()
                    .filter(|a| !single_press || **a == "single")
                    .map(|a| (*a).to_owned())
                    .collect(),
            });
        }
        if let Some(endpoint) = lumi_power
            && profile.components.len() < 32
            && profile.mappings.len() < 256
        {
            let key = if endpoint == 1 {
                "power".to_owned()
            } else {
                format!("ep{endpoint}.power")
            };
            if keys.insert(key.clone()) {
                profile.components.push(Component {
                    key: key.clone(),
                    capabilities: vec!["zeesm.power@1".into()],
                });
                profile.mappings.push(Mapping {
                    component: key,
                    capability: "zeesm.power@1".into(),
                    primitive: crate::vendor_lumi::POWER_PRIMITIVE.into(),
                    endpoint,
                    cluster: crate::vendor_lumi::ANALOG_INPUT,
                    attribute: crate::vendor_lumi::PRESENT_VALUE,
                    numerator: None,
                    denominator: None,
                });
            }
        }
        if let Some((device, endpoint)) = tuya
            && profile.components.len() < 32
            && profile.mappings.len() + device.datapoints.len() <= 256
        {
            let key = if endpoint == 1 {
                "tuya".to_owned()
            } else {
                format!("ep{endpoint}.tuya")
            };
            if keys.insert(key.clone()) {
                profile.components.push(Component {
                    key: key.clone(),
                    capabilities: vec![device.capability_id()],
                });
                profile
                    .mappings
                    .extend(device.datapoints.iter().map(|p| Mapping {
                        component: key.clone(),
                        capability: device.capability_id(),
                        primitive: crate::tuya::PRIMITIVE.into(),
                        endpoint,
                        cluster: crate::tuya::CLUSTER,
                        attribute: p.dp.into(),
                        numerator: None,
                        denominator: None,
                    }));
                profile.matches.push(Matcher {
                    endpoint,
                    input_clusters: vec![crate::tuya::CLUSTER],
                    ..Default::default()
                });
                // `tuyaBase` `bindBasicOnConfigure`: Basic is bound to the coordinator first.
                if device.base & crate::tuya::BASE_BIND_BASIC != 0 && profile.setup.len() < 32 {
                    profile.setup.push(SetupStep::Bind {
                        component: key.clone(),
                        cluster: crate::tuya::BASIC,
                    });
                }
                if profile.setup.len() < 32 {
                    profile.setup.push(SetupStep::Action {
                        component: key,
                        action: "tuya.query".into(),
                    });
                }
                profile.id = format!("tuya.{}", device.key);
                profile.vendor = device.vendor.into();
                profile.model = device.model.into();
                profile.description = "Tuya datapoints imported from zigbee-herdsman-converters; physical compatibility unverified.".into();
            }
        }
        // Manufacturer attributes and the Lumi heartbeat share one component on the endpoint
        // that carries their clusters; wire keys another mapping already owns are left to it.
        if let Some(vendor) = vendor
            && profile.components.len() < 32
        {
            let endpoint = endpoints
                .iter()
                .find(|e| {
                    vendor
                        .wire()
                        .any(|(w, c, _)| w.is_none() && e.input_clusters.contains(&c))
                })
                .or_else(|| endpoints.first())
                .map(|e| e.id);
            let key = match endpoint {
                Some(1) => "vendor".to_owned(),
                Some(e) => format!("ep{e}.vendor"),
                None => String::new(),
            };
            if let Some(endpoint) = endpoint
                && keys.insert(key.clone())
            {
                let taken = profile
                    .mappings
                    .iter()
                    .map(|m| (m.endpoint, m.cluster, m.attribute))
                    .collect::<BTreeSet<_>>();
                // Per-endpoint settings map on their own endpoint when the device has it; the
                // others on the component's endpoint, or the first endpoint with their
                // standard cluster when it lacks it (where reads, writes and reporting go).
                // Their reports are accepted from any endpoint (`Plan::mapping`).
                let home = |cluster: u16| {
                    let listed = |e: &&crate::radio::Endpoint| e.input_clusters.contains(&cluster);
                    if endpoints.iter().any(|e| e.id == endpoint && listed(&e)) {
                        endpoint
                    } else {
                        endpoints.iter().find(listed).map_or(endpoint, |e| e.id)
                    }
                };
                let wire = vendor
                    .wire()
                    .filter(|(w, ..)| w.is_none_or(|w| endpoints.iter().any(|e| e.id == w)))
                    .map(|(w, c, a)| (w.unwrap_or_else(|| home(c)), c, a))
                    .filter(|key| !taken.contains(key))
                    .collect::<BTreeSet<_>>();
                // A device whose settings are all write-only maps no report, yet its settings
                // are offered; standard properties the table reads its own way need the table
                // even when the standard capability owns all their attributes.
                let write_only = vendor.attributes().iter().any(|a| {
                    (a.write && !crate::vendor::readable(a)) || crate::vendor::standard(a)
                });
                if (!wire.is_empty() || write_only) && profile.mappings.len() + wire.len() <= 256 {
                    profile.components.push(Component {
                        key: key.clone(),
                        capabilities: vec![vendor.capability_id()],
                    });
                    profile.mappings.extend(wire.into_iter().map(
                        |(endpoint, cluster, attribute)| Mapping {
                            component: key.clone(),
                            capability: vendor.capability_id(),
                            primitive: crate::vendor::PRIMITIVE.into(),
                            endpoint,
                            cluster,
                            attribute,
                            numerator: None,
                            denominator: None,
                        },
                    ));
                    if vendor.reads() && profile.setup.len() < 32 {
                        profile.setup.push(SetupStep::Action {
                            component: key.clone(),
                            action: "vendor.read".into(),
                        });
                    }
                    // Buttons that only report events after the event-mode write.
                    if vendor.has(crate::vendor_lumi_reports::EVENT_MODE)
                        && profile.setup.len() < 32
                    {
                        profile.setup.push(SetupStep::Action {
                            component: key.clone(),
                            action: "vendor.configure".into(),
                        });
                    }
                    // Reporting the imported definition configures, each cluster bound to the
                    // coordinator first as upstream's `setupAttributes` binds it; floating-point
                    // changes are zero by the shared reporting rule.
                    let mut bound = BTreeSet::new();
                    for a in vendor.attributes() {
                        // A binding is made from the component's endpoint, so only attributes
                        // mapped there are bound.
                        let here = profile.mappings.iter().any(|m| {
                            m.component == key
                                && (m.endpoint, m.cluster, m.attribute)
                                    == (endpoint, a.cluster, a.attribute)
                        });
                        if a.reporting.is_some()
                            && a.endpoint.is_none_or(|e| e == endpoint)
                            && here
                            && profile.setup.len() < 32
                            && bound.insert(a.cluster)
                            && !profile.setup.iter().any(|step| {
                                matches!(step, SetupStep::Bind { component, cluster }
                                    if *component == key && *cluster == a.cluster)
                            })
                        {
                            profile.setup.push(SetupStep::Bind {
                                component: key.clone(),
                                cluster: a.cluster,
                            });
                        }
                    }
                    for a in vendor.attributes() {
                        let Some((min, max, change)) = a.reporting else {
                            continue;
                        };
                        let Some((_, bytes, limit, _)) = crate::reporting::shape(a.kind.into())
                        else {
                            continue;
                        };
                        if profile.setup.len() >= 32 {
                            continue;
                        }
                        // A standard attribute the table reads its own way (a heating demand
                        // read as heating) is reported through the standard capability that
                        // owns it, with the table's intervals.
                        if !wire_owned(&profile.mappings, &key, a) {
                            if let Some((component, property)) =
                                crate::vendor::standard(a).then(|| {
                                    profile.mappings.iter().find_map(|m| {
                                        let s = crate::zcl_semantic::by_primitive(&m.primitive)?;
                                        let p = s.properties.iter().find(|p| {
                                            m.cluster == a.cluster
                                                && m.attribute == a.attribute
                                                && p.attribute == a.attribute
                                        })?;
                                        Some((m.component.clone(), p.name))
                                    })
                                })
                                .flatten()
                                && !profile.setup.iter().any(|step| {
                                    matches!(step, SetupStep::Report { component: c, property: p, .. }
                                        if *c == component && p == property)
                                })
                            {
                                profile.setup.push(SetupStep::Report {
                                    component,
                                    property: property.into(),
                                    minimum_interval_s: min,
                                    maximum_interval_s: max,
                                    change_raw: (bytes > 0).then(|| change.min(limit as u32)),
                                });
                            }
                            continue;
                        }
                        profile.setup.push(SetupStep::Report {
                            component: key.clone(),
                            property: a.name.into(),
                            minimum_interval_s: min,
                            maximum_interval_s: max,
                            change_raw: (bytes > 0).then(|| change.min(limit as u32)),
                        });
                    }
                    if let Some(device) = vendor.device
                        && tuya.is_none()
                    {
                        profile.id = format!("vendor.{}", device.key);
                        profile.vendor = device.vendor.into();
                        profile.model = device.model.into();
                        profile.description = "Manufacturer attributes imported from zigbee-herdsman-converters; physical compatibility unverified.".into();
                    }
                }
            }
        }
        // Devices served only by vendor handlers (a Lumi door sensor) still identify the
        // endpoint the synthesized profile applies to.
        if profile.matches.is_empty()
            && let Some((endpoint, cluster)) = endpoints
                .iter()
                .find_map(|e| e.input_clusters.first().map(|c| (e.id, *c)))
        {
            profile.matches.push(Matcher {
                endpoint,
                input_clusters: vec![cluster],
                ..Default::default()
            });
        }
        // Battery remotes that drop off the network when their battery reporting is configured
        // keep the battery readable without binding or reporting it.
        if quirk.as_ref().is_some_and(|q| q.quiet_battery) {
            let battery = profile
                .mappings
                .iter()
                .filter(|m| m.cluster == 0x0001)
                .map(|m| m.component.clone())
                .collect::<BTreeSet<_>>();
            profile.setup.retain(|step| match step {
                SetupStep::Bind { component, cluster } => {
                    !(*cluster == 0x0001 && battery.contains(component))
                }
                SetupStep::Report { component, .. } => !battery.contains(component),
                _ => true,
            });
        }
        profile.validate()?;
        Ok(Some(profile))
    }
}
/// Profile versions in numeric order of their dot-separated parts ("1.10.0" after "1.2.0");
/// a part that is not a number orders as text after the numbers.
fn version_order(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |v: &'_ str| {
        v.split('.')
            .map(|p| p.parse::<u64>().map_err(|_| p.to_owned()))
            .collect::<Vec<_>>()
    };
    parts(a).cmp(&parts(b))
}
/// Whether this vendor component owns the attribute's wire key in the synthesized profile.
fn wire_owned(mappings: &[Mapping], component: &str, a: &crate::vendor::Attribute) -> bool {
    mappings.iter().any(|m| {
        m.component == component
            && m.cluster == a.cluster
            && m.attribute == a.attribute
            && a.endpoint.is_none_or(|e| e == m.endpoint)
    })
}
pub fn compile_dir(source: &Path, target: &Path) -> Result<()> {
    let mut paths = std::fs::read_dir(source)?
        .take(10001)
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    if paths.len() > 10000 {
        bail!("profile source directory exceeds 10000 entries");
    }
    paths.sort();
    let mut total = 0u64;
    let mut profiles = Vec::new();
    for path in paths {
        if path.extension().is_some_and(|e| e == "toml") {
            let length = std::fs::metadata(&path)?.len();
            total = total
                .checked_add(length)
                .context("profile source size overflow")?;
            if total > 64 * 1024 * 1024 {
                bail!("profile source set exceeds 64 MiB");
            }
            if length > 65536 {
                bail!("profile too large");
            }
            use std::io::Read;
            let mut source = String::new();
            std::fs::File::open(&path)?
                .take(65537)
                .read_to_string(&mut source)?;
            profiles.push(
                Profile::parse(&source)
                    .with_context(|| format!("invalid profile source {}", path.display()))?,
            );
        }
    }
    Catalog::new(profiles)?.save(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_aqara_and_manufacturer_fingerprint_resolves_to_a_valid_profile() {
        // A broad descriptor (relays, inputs, outputs, coverings, sensors, the Lumi cluster
        // and five extra endpoints) so every device-specific branch runs and must validate.
        let catalog = Catalog::builtin();
        let endpoint = |id: u8| crate::radio::Endpoint {
            id,
            profile_id: Some(0x0104),
            device_id: Some(0x0100),
            device_version: Some(0),
            input_clusters: vec![6, 0x000c, 0x0012],
            output_clusters: vec![6],
        };
        let lumi = crate::vendor_lumi_reports::zigbee_models()
            .chain(crate::cover::zigbee_models())
            .map(|m| ("LUMI", m));
        let imported = crate::vendor::fingerprints()
            .iter()
            .map(|(m, f, _)| (if f.is_empty() { "Vendor" } else { f.get() }, m.get()));
        for (manufacturer, model) in lumi.chain(imported) {
            let d = Descriptor::from(crate::radio::Description {
                ieee: "0x54ef441000000001".into(),
                manufacturer: manufacturer.into(),
                model: model.into(),
                endpoint: 1,
                clusters: vec![
                    0, 1, 3, 6, 8, 0x000c, 0x000d, 0x0012, 0x0013, 0x0102, 0x0400, 0x0402, 0x0406,
                    0x0500, 0xfcc0,
                ],
                additional_endpoints: (2..=6).map(endpoint).collect(),
                node: None,
                profile_id: Some(0x0104),
                device_id: Some(0x0100),
                device_version: Some(0),
                output_clusters: vec![0x19],
                firmware: None,
                identity_bytes: Default::default(),
                interview_attributes: vec![],
            });
            let resolved = catalog.resolve(&d).map(|p| p.is_some());
            assert!(
                matches!(resolved, Ok(true)),
                "{manufacturer} {model}: {resolved:?}"
            );
        }
    }
    #[test]
    fn devices_listing_their_press_cluster_resolve() {
        // A device whose endpoint lists the manufacturer cluster its presses arrive on gets
        // its press component beside its settings.
        let catalog = Catalog::builtin();
        for (model, cluster) in [("SW2500ZB", 0xff01), ("SceneSwitch-EM-3.0", 0xfc80)] {
            let d = Descriptor::from(crate::radio::Description {
                ieee: "0x00124b0000000001".into(),
                manufacturer: "HEIMAN".into(),
                model: model.into(),
                endpoint: 1,
                clusters: vec![0, 4, 5, 6, cluster],
                additional_endpoints: vec![],
                node: None,
                profile_id: Some(0x0104),
                device_id: Some(0x0100),
                device_version: Some(0),
                output_clusters: vec![0x19],
                firmware: None,
                identity_bytes: Default::default(),
                interview_attributes: vec![],
            });
            let resolved = catalog.resolve(&d).map(|p| p.is_some());
            assert!(matches!(resolved, Ok(true)), "{model}: {resolved:?}");
        }
    }
    #[test]
    fn descriptor_and_firmware_predicates_reject_incompatible_devices() {
        let catalog = Catalog::builtin();
        let mut d = Descriptor::from(crate::radio::Description {
            ieee: "0x00124b0000000001".into(),
            manufacturer: "Vendor".into(),
            model: "Relay".into(),
            endpoint: 1,
            clusters: vec![6],
            additional_endpoints: vec![],
            node: None,
            profile_id: Some(0x0104),
            device_id: Some(0x0100),
            device_version: Some(0),
            output_clusters: vec![],
            firmware: Some("1.10.0".into()),
            identity_bytes: Default::default(),
            interview_attributes: vec![],
        });
        assert!(catalog.resolve(&d).unwrap().is_some());
        d.profile_id = Some(0xbeef);
        assert!(catalog.resolve(&d).unwrap().is_none());
        d.profile_id = Some(0x0104);
        let mut m = Matcher {
            manufacturer: Some("Vendor".into()),
            model: Some("Relay".into()),
            endpoint: 1,
            input_clusters: vec![6],
            firmware_range: Some(FirmwareRange {
                parser: "dotted_u32".into(),
                minimum: vec![1, 2],
                maximum: vec![1, 9, 99],
            }),
            ..Default::default()
        };
        assert!(!m.applies(&d, &d.endpoints()));
        d.firmware = Some("1.2.3".into());
        assert!(m.applies(&d, &d.endpoints()));
        d.firmware = Some("v1.2.3".into());
        assert!(!m.applies(&d, &d.endpoints()));
        m.firmware_range = None;
        m.firmware = Some("v1.2.3".into());
        assert!(m.applies(&d, &d.endpoints()));
        m.endpoints = vec![EndpointFingerprint {
            id: 1,
            profile_id: 260,
            device_id: 256,
            device_version: None,
            input_clusters: vec![6],
            output_clusters: vec![25],
        }];
        assert!(!m.applies(&d, &d.endpoints()));
        d.output_clusters.push(25);
        assert!(m.applies(&d, &d.endpoints()));
        d.clusters.push(6);
        assert!(!d.validate());
        d.clusters.pop();
        d.ieee = "0x0000000000000000".into();
        assert!(!d.validate());
        d.ieee = "0xffffffffffffffff".into();
        assert!(!d.validate());
    }
    #[test]
    fn malformed_identity_bytes_are_preserved_without_lossy_matching() {
        let packet =
            crate::backends::zcl::parse(&[0x18, 1, 1, 4, 0, 0, 0x42, 3, b'A', 0xff, 0]).unwrap();
        let raw = crate::backends::zcl::identity_bytes(&packet).unwrap();
        assert_eq!(raw[&4], [b'A', 0xff, 0]);
        let values = crate::backends::zcl::attributes(&packet).unwrap();
        assert!(values[0].1.as_str().is_none());
    }
    #[test]
    fn malformed_or_ambiguous_profiles_fail_closed() {
        let source = include_str!("../profiles/standard-on-off.toml");
        assert!(Profile::parse(&format!("unknown=1\n{source}")).is_err());
        let mut p = Profile::parse(source).unwrap();
        p.id = "other.switch".into();
        let catalog = Catalog::new(vec![Profile::parse(source).unwrap(), p]).unwrap();
        let d = Descriptor::from(crate::radio::Description {
            additional_endpoints: vec![],
            node: None,
            ieee: "0x00124b0000000001".into(),
            manufacturer: "Other".into(),
            model: "Switch".into(),
            endpoint: 1,
            clusters: vec![6],
            profile_id: Some(0x0104),
            device_id: Some(0x0100),
            device_version: Some(0),
            output_clusters: vec![],
            firmware: None,
            identity_bytes: Default::default(),
            interview_attributes: vec![],
        });
        assert!(catalog.resolve(&d).is_err());
    }
    #[test]
    fn poll_control_servers_are_bound_to_the_trust_center() {
        let catalog = Catalog::builtin();
        let mut d = Descriptor::from(crate::radio::Description {
            additional_endpoints: vec![],
            node: None,
            ieee: "0x00124b0000000001".into(),
            manufacturer: "Vendor".into(),
            model: "Sleepy sensor".into(),
            endpoint: 1,
            clusters: vec![0, 0x0020, 0x0402],
            profile_id: Some(0x0104),
            device_id: Some(0x0302),
            device_version: Some(0),
            output_clusters: vec![],
            firmware: None,
            identity_bytes: Default::default(),
            interview_attributes: vec![],
        });
        let binds = |d: &Descriptor| {
            catalog
                .resolve(d)
                .unwrap()
                .unwrap()
                .profile
                .setup
                .iter()
                .filter(|step| {
                    matches!(step, SetupStep::Bind { component, cluster: 0x0020 }
                        if component == "gen_poll_ctrl")
                })
                .count()
        };
        assert_eq!(binds(&d), 1);
        d.clusters.retain(|c| *c != 0x0020);
        assert_eq!(binds(&d), 0);
    }
    #[test]
    fn device_specific_buttons_replace_standard_capabilities() {
        let catalog = Catalog::builtin();
        let endpoint = |id: u8, input: Vec<u16>, output: Vec<u16>| crate::radio::Endpoint {
            id,
            profile_id: Some(0x0104),
            device_id: Some(0),
            device_version: Some(1),
            input_clusters: input,
            output_clusters: output,
        };
        let descriptor = |manufacturer: &str, model: &str, clusters: Vec<u16>, output: Vec<u16>| {
            Descriptor::from(crate::radio::Description {
                ieee: "0x00124b0000000001".into(),
                manufacturer: manufacturer.into(),
                model: model.into(),
                endpoint: 1,
                clusters,
                additional_endpoints: vec![],
                node: None,
                profile_id: Some(0x0104),
                device_id: Some(0),
                device_version: Some(1),
                output_clusters: output,
                firmware: None,
                identity_bytes: Default::default(),
                interview_attributes: vec![],
            })
        };
        // Tuya TS0043: three press endpoints, no switch, battery readable but not bound or
        // reported.
        let mut tuya = descriptor("_TZ3000_bi6lpsew", "TS0043", vec![0, 1, 6], vec![0x19]);
        tuya.additional_endpoints = vec![
            endpoint(2, vec![1, 6], vec![]),
            endpoint(3, vec![1, 6], vec![]),
        ];
        let plan = catalog.resolve(&tuya).unwrap().unwrap();
        let p = &plan.profile;
        let keys = p
            .components
            .iter()
            .map(|c| c.key.as_str())
            .collect::<Vec<_>>();
        for key in ["button_1", "button_2", "button_3"] {
            assert!(keys.contains(&key), "{keys:?}");
        }
        assert!(
            !p.mappings.iter().any(|m| m.cluster == 6),
            "{:?}",
            p.mappings
        );
        assert!(p.mappings.iter().any(|m| m.cluster == 1));
        assert!(
            !p.setup
                .iter()
                .any(|s| matches!(s, SetupStep::Bind { cluster: 1, .. })
                    || matches!(s, SetupStep::Report { property, .. } if property == "battery"))
        );
        let press = crate::device_events::ClusterCommand {
            ieee: tuya.ieee.clone(),
            endpoint: 2,
            cluster: 6,
            command: 0xfd,
            sequence: 1,
            server_to_client: false,
            manufacturer: None,
            payload: vec![1],
        };
        let (key, primitive, value) = plan.event(&press).unwrap();
        assert_eq!(
            (key, primitive),
            ("button_2", crate::vendor_buttons::TUYA_PRIMITIVE)
        );
        assert_eq!(value["action"], "double");
        // IKEA motion sensor: occupancy from the On/Off client, bound for setup.
        let motion = descriptor(
            "IKEA of Sweden",
            "TRADFRI motion sensor",
            vec![0, 1],
            vec![6, 0x19],
        );
        let plan = catalog.resolve(&motion).unwrap().unwrap();
        let occupancy = plan
            .profile
            .components
            .iter()
            .find(|c| c.key == "occupancy")
            .unwrap();
        assert_eq!(occupancy.capabilities, ["zeesm.occupancy@1"]);
        assert!(plan.profile.setup.contains(&SetupStep::Bind {
            component: "occupancy".into(),
            cluster: 6
        }));
        assert!(
            !plan
                .profile
                .components
                .iter()
                .any(|c| c.key == "on_off_actions")
        );
        // Hue dimmer gen 1: notifications on endpoint 2, standard commands not decoded.
        let mut dimmer = descriptor("Philips", "RWL021", vec![0], vec![3, 4, 6, 8]);
        dimmer.additional_endpoints = vec![endpoint(2, vec![1, 3, 0xfc00], vec![0x19])];
        let plan = catalog.resolve(&dimmer).unwrap().unwrap();
        let events = &plan.profile.events;
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(
            (events[0].endpoint, events[0].primitive.as_str()),
            (2, crate::vendor_buttons::PHILIPS_DIMMER_PRIMITIVE)
        );
        // SONOFF ZBM5: Toggle events beside the relays.
        let mut zbm5 = descriptor("SONOFF", "ZBM5-3C-120", vec![0, 6], vec![]);
        zbm5.additional_endpoints =
            vec![endpoint(2, vec![6], vec![]), endpoint(3, vec![6], vec![])];
        let plan = catalog.resolve(&zbm5).unwrap().unwrap();
        assert_eq!(plan.profile.events.len(), 3);
        assert!((1..=3).all(|e| {
            plan.profile
                .mappings
                .iter()
                .any(|m| (m.endpoint, m.cluster, m.attribute) == (e, 6, 0))
        }));
        // Slacky-DIY TS0044: four buttons beside each key's switch settings and On/Off, Level
        // and Color commands; each key's Multistate Input values are its presses and its
        // input cluster is bound.
        let mut pad = descriptor(
            "Slacky-DIY",
            "TS0044-z-SlD",
            vec![0, 1, 7, 0x12],
            vec![6, 8, 0x300],
        );
        pad.additional_endpoints = (2..=4)
            .map(|id| endpoint(id, vec![7, 0x12], vec![6, 8, 0x300]))
            .collect();
        let plan = catalog.resolve(&pad).unwrap().unwrap();
        let p = &plan.profile;
        for key in (1..=4).map(|n| format!("button_{n}")) {
            assert!(
                p.components.iter().any(|c| c.key == key),
                "{key}: {:?}",
                p.components
            );
            assert!(
                p.setup.contains(&SetupStep::Bind {
                    component: key.clone(),
                    cluster: 0x12
                }),
                "{key}: {:?}",
                p.setup
            );
        }
        assert!(
            !p.mappings.iter().any(|m| m.cluster == 0x12),
            "{:?}",
            p.mappings
        );
        let press = Report {
            ieee: pad.ieee.clone(),
            endpoint: 4,
            cluster: 0x12,
            attribute: 0x55,
            value: json!(2),
        };
        let (key, source, value, primitive) = plan.attribute_event(&press).unwrap();
        assert_eq!(
            (key, source, primitive),
            ("button_4", 4, crate::vendor_buttons::SLACKY_PRIMITIVE)
        );
        assert_eq!(value["action"], "double");
    }
    #[test]
    fn voltage_curve_devices_report_battery_voltage_on_their_battery_component() {
        let catalog = Catalog::builtin();
        let mut d = Descriptor::from(crate::radio::Description {
            additional_endpoints: vec![],
            node: None,
            ieee: "0x00124b0000000001".into(),
            manufacturer: "_TZ3000_test0000".into(),
            model: "TS0203".into(),
            endpoint: 1,
            clusters: vec![0, 1],
            profile_id: Some(0x0104),
            device_id: Some(0x0402),
            device_version: Some(0),
            output_clusters: vec![],
            firmware: None,
            identity_bytes: Default::default(),
            interview_attributes: vec![],
        });
        let plan = catalog.resolve(&d).unwrap().unwrap();
        let voltage = plan
            .mappings()
            .find(|m| m.primitive == crate::measurement::VOLTAGE_PRIMITIVE)
            .unwrap();
        assert_eq!(
            (voltage.component.as_str(), voltage.attribute),
            ("battery", 0x0020)
        );
        assert!(plan.profile.setup.iter().any(|step| matches!(step,
            SetupStep::Report { component, property, change_raw: Some(10), .. }
                if component == "battery" && property == "battery_voltage")));
        let mut r = Report {
            ieee: d.ieee.clone(),
            endpoint: 1,
            cluster: 1,
            attribute: 0x0020,
            value: json!(25),
        };
        let decoded = plan.decode(&r).unwrap();
        assert_eq!(
            (decoded.1.as_str(), decoded.2),
            ("battery_voltage", json!(2.5))
        );
        r.value = json!(255);
        assert_eq!(plan.decode(&r).unwrap().2, Value::Null);
        // Devices without a voltage curve keep the percentage only.
        d.manufacturer = "Vendor".into();
        d.model = "Battery sensor".into();
        let plan = catalog.resolve(&d).unwrap().unwrap();
        assert!(
            !plan
                .mappings()
                .any(|m| m.primitive == crate::measurement::VOLTAGE_PRIMITIVE)
        );
    }
    #[test]
    fn a_light_that_answers_start_up_on_off_gets_its_power_on_behavior_on_the_switch() {
        let catalog = Catalog::builtin();
        let mut description = crate::radio::Description {
            additional_endpoints: vec![],
            node: None,
            ieee: "0x3ccfb43612345678".into(),
            manufacturer: "LED Light0x07C2".into(),
            model: "KAJPLATS E27 WS globe 470lm".into(),
            endpoint: 1,
            clusters: vec![0, 3, 4, 5, 6, 8, 768, 4096],
            profile_id: Some(0x0104),
            device_id: Some(0x0102),
            device_version: Some(1),
            output_clusters: vec![],
            firmware: Some("1.1.20".into()),
            identity_bytes: Default::default(),
            interview_attributes: vec![],
        };
        let output = |description: &crate::radio::Description| {
            let plan = catalog
                .resolve(&Descriptor::from(description.clone()))
                .unwrap()
                .unwrap();
            let capabilities = plan
                .profile
                .components
                .iter()
                .find(|c| c.key == "output")
                .unwrap()
                .capabilities
                .clone();
            (plan, capabilities)
        };
        // A device that did not answer StartUpOnOff at interview gets no setting.
        assert_eq!(output(&description).1, ["zeesm.switch@1"]);
        description
            .interview_attributes
            .push(crate::radio::InterviewAttribute {
                endpoint: 1,
                cluster: 6,
                attribute: crate::zcl_semantic::START_UP_ON_OFF,
                data_type: 0x30,
                value: 1,
            });
        let (plan, capabilities) = output(&description);
        assert_eq!(capabilities, ["zeesm.switch@1", "zeesm.power_on@1"]);
        let report = Report {
            ieee: description.ieee.clone(),
            endpoint: 1,
            cluster: 6,
            attribute: crate::zcl_semantic::START_UP_ON_OFF,
            value: json!(255),
        };
        assert_eq!(
            plan.decode_all(&report, &|_, _| None),
            [(
                "output".to_owned(),
                "power_on_behavior".to_owned(),
                json!("previous")
            )]
        );
        // The switch's own state still decodes as before.
        let on = Report {
            attribute: 0,
            value: json!(true),
            ..report
        };
        assert_eq!(
            plan.decode_all(&on, &|_, _| None),
            [("output".to_owned(), "on".to_owned(), json!(true))]
        );
    }
    #[test]
    fn colour_lights_bind_color_control_once_and_report_their_colour() {
        let catalog = Catalog::builtin();
        // The IKEA KAJPLATS E27 WS globe 470lm as interviewed on hardware: colour temperature
        // only (ColorCapabilities 0x10), 153-454 mired.
        let attribute = |id: u16, data_type: u8, value: u32| crate::radio::InterviewAttribute {
            endpoint: 1,
            cluster: 768,
            attribute: id,
            data_type,
            value,
        };
        let mut d = Descriptor::from(crate::radio::Description {
            additional_endpoints: vec![],
            node: None,
            ieee: "0x3ccfb43612345678".into(),
            manufacturer: "LED Light0x07C2".into(),
            model: "KAJPLATS E27 WS globe 470lm".into(),
            endpoint: 1,
            clusters: vec![0, 3, 4, 5, 6, 8, 768, 4096],
            profile_id: Some(0x0104),
            device_id: Some(0x0102),
            device_version: Some(1),
            output_clusters: vec![],
            firmware: Some("1.1.20".into()),
            identity_bytes: Default::default(),
            interview_attributes: vec![
                attribute(0x400a, 0x19, 0x10),
                attribute(0x400b, 0x21, 153),
                attribute(0x400c, 0x21, 454),
            ],
        });
        let setup = |d: &Descriptor| {
            let plan = catalog.resolve(d).unwrap().unwrap();
            (plan.profile.version.clone(), plan.profile.setup.clone())
        };
        let (version, steps) = setup(&d);
        // The colour profile's version is the newest, so lights set up before run it again.
        assert_eq!(version, "1.2.0");
        let binds = |steps: &[SetupStep]| {
            steps
                .iter()
                .filter(|s| matches!(s, SetupStep::Bind { cluster: 768, .. }))
                .count()
        };
        let reported = |steps: &[SetupStep]| {
            steps
                .iter()
                .filter_map(|s| match s {
                    SetupStep::Report {
                        property,
                        minimum_interval_s: 10,
                        maximum_interval_s: 3600,
                        change_raw: Some(1),
                        ..
                    } => Some(property.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(binds(&steps), 1, "{steps:?}");
        assert_eq!(reported(&steps), ["color_temperature_mired"]);
        // A colour light (XY, hue/saturation and temperature) binds Color Control once and
        // reports all five values.
        d.interview_attributes[0].value = 0x19;
        let (_, steps) = setup(&d);
        assert_eq!(binds(&steps), 1, "{steps:?}");
        let mut properties = reported(&steps);
        properties.sort();
        assert_eq!(
            properties,
            [
                "color_temperature_mired",
                "color_x",
                "color_y",
                "hue",
                "saturation"
            ]
        );
        // A dimmable light without colour keeps its version and plan.
        d.clusters.retain(|c| *c != 768);
        d.interview_attributes.clear();
        let (version, steps) = setup(&d);
        assert_eq!(version, "1.1.0");
        assert_eq!(binds(&steps), 0);
        assert!(reported(&steps).is_empty());
        assert_eq!(
            version_order("1.10.0", "1.2.0"),
            std::cmp::Ordering::Greater
        );
        assert_eq!(version_order("1.2.0", "1.2.0"), std::cmp::Ordering::Equal);
        assert_eq!(version_order("1.2.0", "1.2.x"), std::cmp::Ordering::Less);
    }
    #[test]
    fn level_control_on_an_on_off_plug_is_no_dimmer() {
        // The IKEA TRETAKT plug (an On/Off Plug-in Unit) lists Level Control; a dimmable
        // plug-in unit and a dimmable light with the same clusters keep their level.
        let catalog = Catalog::builtin();
        let keys = |manufacturer: &str, model: &str, device_id: u16| {
            let d = Descriptor::from(crate::radio::Description {
                ieee: "0x94b216fffe123456".into(),
                manufacturer: manufacturer.into(),
                model: model.into(),
                endpoint: 1,
                clusters: vec![0, 3, 4, 5, 6, 8, 0x1000],
                additional_endpoints: vec![],
                node: None,
                profile_id: Some(0x0104),
                device_id: Some(device_id),
                device_version: Some(1),
                output_clusters: vec![0x19],
                firmware: None,
                identity_bytes: Default::default(),
                interview_attributes: vec![],
            });
            let plan = catalog.resolve(&d).unwrap().unwrap();
            plan.profile
                .components
                .iter()
                .map(|c| c.key.clone())
                .collect::<Vec<_>>()
        };
        let plug = keys("IKEA of Sweden", "TRETAKT Smart plug", 0x010a);
        assert!(plug.iter().any(|k| k == "output"), "{plug:?}");
        assert!(!plug.iter().any(|k| k.contains("level")), "{plug:?}");
        for device_id in [0x010b, 0x0101] {
            let dimmable = keys("Vendor", "Dimmer", device_id);
            assert!(
                dimmable.iter().any(|k| k == "level"),
                "{device_id:#06x}: {dimmable:?}"
            );
        }
    }
    #[test]
    fn standard_temperature_handles_invalid_sentinel() {
        let p = Profile::parse(include_str!("../profiles/standard-temperature.toml"))
            .unwrap()
            .prepare();
        let mut r = Report {
            ieee: "0x00124b0000000002".into(),
            endpoint: 1,
            cluster: 1026,
            attribute: 0,
            value: json!(-32768),
        };
        assert_eq!(p.decode(&r).unwrap().2, Value::Null);
        r.value = json!(2150);
        assert_eq!(p.decode(&r).unwrap().2, json!(21.5));
    }
}
