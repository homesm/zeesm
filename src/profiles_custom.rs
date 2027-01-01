//! Tuya datapoints and manufacturer attributes a profile describes itself, and aliases to
//! known devices. Definitions are bounded profile data: reports decode through them and
//! writes encode into the same generic exchanges the table-driven `tuya.*` and `vendor.*`
//! actions use. There are no expressions; every conversion is a fixed rational scale or a
//! finite name table.
use super::{Descriptor, Profile, Report};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

pub const DATAPOINTS_CAPABILITY: &str = "zeesm.datapoints@1";
pub const ATTRIBUTES_CAPABILITY: &str = "zeesm.attributes@1";
const DATAPOINTS_ID: &str = "zeesm.datapoints";
const ATTRIBUTES_ID: &str = "zeesm.attributes";
pub const MAX_DATAPOINTS: usize = 64;
pub const MAX_ATTRIBUTES: usize = 64;
/// One `vendor.read` names at most this many endpoint/cluster/manufacturer groups.
const READ_GROUPS: usize = 8;
const MAX_VALUES: usize = 32;
const MAX_TEXT: usize = 254;

/// A known device whose table-driven interpretation a matched device shares.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Alias {
    pub manufacturer: String,
    pub model: String,
}
/// Tuya datapoint wire types (`raw` 0, `bool` 1, `value` 2, `string` 3, `enum` 4, `bitmap` 5).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DatapointType {
    Bool,
    Value,
    Enum,
    Bitmap,
    String,
    Raw,
}
impl DatapointType {
    pub fn wire(self) -> u8 {
        match self {
            Self::Raw => 0,
            Self::Bool => 1,
            Self::Value => 2,
            Self::String => 3,
            Self::Enum => 4,
            Self::Bitmap => 5,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Value => "value",
            Self::Enum => "enum",
            Self::Bitmap => "bitmap",
            Self::String => "string",
            Self::Raw => "raw",
        }
    }
    /// The type a Tuya wire type byte names, as reports carry it.
    pub fn from_wire(kind: u8) -> Option<Self> {
        Some(match kind {
            0 => Self::Raw,
            1 => Self::Bool,
            2 => Self::Value,
            3 => Self::String,
            4 => Self::Enum,
            5 => Self::Bitmap,
            _ => return None,
        })
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Read,
    ReadWrite,
    Write,
}
impl Access {
    fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::ReadWrite => "read_write",
            Self::Write => "write",
        }
    }
    fn writable(self) -> bool {
        self != Self::Read
    }
}
/// One enumeration name and its wire value.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Named {
    pub name: String,
    pub value: i64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Datapoint {
    pub component: String,
    pub endpoint: u8,
    pub dp: u8,
    pub property: String,
    #[serde(rename = "type")]
    pub kind: DatapointType,
    pub access: Access,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numerator: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denominator: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<Named>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Attribute {
    pub component: String,
    pub endpoint: u8,
    pub cluster: u16,
    pub attribute: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer_code: Option<u16>,
    pub data_type: u8,
    pub property: String,
    pub access: Access,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numerator: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denominator: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<Named>,
}

/// The JSON shape of a value on the wire.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Bool,
    /// Integers within an inclusive range of raw values.
    Integer(i64, i64),
    Float,
    Enum,
    Text,
    Hex,
}
/// A datapoint or attribute seen through what decoding and encoding need.
struct Spec<'a> {
    property: &'a str,
    kind: Kind,
    access: Access,
    scale: Option<(i64, i64)>,
    minimum: Option<i64>,
    maximum: Option<i64>,
    unit: Option<&'a str>,
    values: &'a [Named],
}
impl Datapoint {
    fn spec(&self) -> Spec<'_> {
        Spec {
            property: &self.property,
            kind: match self.kind {
                DatapointType::Bool => Kind::Bool,
                DatapointType::Value => Kind::Integer(i32::MIN.into(), i32::MAX.into()),
                DatapointType::Enum => Kind::Enum,
                DatapointType::Bitmap => Kind::Integer(0, u32::MAX.into()),
                DatapointType::String => Kind::Text,
                DatapointType::Raw => Kind::Hex,
            },
            access: self.access,
            scale: self.numerator.zip(self.denominator),
            minimum: self.minimum,
            maximum: self.maximum,
            unit: self.unit.as_deref(),
            values: &self.values,
        }
    }
}
/// The ZCL data types a profile attribute may declare and their value shape.
fn attribute_kind(data_type: u8, named: bool) -> Option<Kind> {
    Some(match data_type {
        0x10 => Kind::Bool,
        0x18..=0x1b | 0x20..=0x23 => {
            let bytes = u32::from(data_type & 0x07) + 1;
            Kind::Integer(0, ((1u64 << (bytes * 8)) - 1) as i64)
        }
        0x28..=0x2b => {
            let bits = (u32::from(data_type & 0x07) + 1) * 8;
            Kind::Integer(-(1i64 << (bits - 1)), (1i64 << (bits - 1)) - 1)
        }
        0x30 if named => Kind::Enum,
        0x31 if named => Kind::Enum,
        0x30 => Kind::Integer(0, 0xff),
        0x31 => Kind::Integer(0, 0xffff),
        0x39 => Kind::Float,
        0x42 => Kind::Text,
        _ => return None,
    })
}
impl Attribute {
    fn spec(&self) -> Spec<'_> {
        Spec {
            property: &self.property,
            // Validation admits only the listed data types.
            kind: attribute_kind(self.data_type, !self.values.is_empty()).unwrap_or(Kind::Hex),
            access: self.access,
            scale: self.numerator.zip(self.denominator),
            minimum: self.minimum,
            maximum: self.maximum,
            unit: self.unit.as_deref(),
            values: &self.values,
        }
    }
}
/// A property key: a lowercase letter, then lowercase letters, digits and underscores.
pub fn property_key(key: &str) -> bool {
    (1..=64).contains(&key.len())
        && key.as_bytes()[0].is_ascii_lowercase()
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}
impl Spec<'_> {
    fn validate(&self, what: &str) -> Result<()> {
        ensure!(
            property_key(self.property),
            "{what} property must be a lowercase key of at most 64 bytes"
        );
        ensure!(
            self.unit.is_none_or(|u| !u.is_empty() && u.len() <= 16),
            "{what} unit must be 1-16 bytes"
        );
        let numeric = matches!(self.kind, Kind::Integer(..) | Kind::Float);
        if let Some((n, d)) = self.scale {
            ensure!(numeric, "{what} scaling applies only to numbers");
            ensure!(
                n != 0 && d > 0,
                "{what} scaling needs a nonzero numerator and a positive denominator"
            );
            ensure!(
                n.unsigned_abs() <= 1_000_000 && d <= 1_000_000,
                "{what} scaling factors are at most 1000000"
            );
        }
        if self.minimum.is_some() || self.maximum.is_some() {
            ensure!(numeric, "{what} ranges apply only to numbers");
            let (low, high) = match self.kind {
                Kind::Integer(low, high) => (low, high),
                _ => (i64::from(i32::MIN), i64::from(i32::MAX)),
            };
            let minimum = self.minimum.unwrap_or(low);
            let maximum = self.maximum.unwrap_or(high);
            ensure!(
                low <= minimum && minimum <= maximum && maximum <= high,
                "{what} range must lie within its type"
            );
        }
        match self.kind {
            Kind::Enum => {
                ensure!(
                    (1..=MAX_VALUES).contains(&self.values.len()),
                    "{what} enumeration needs 1-{MAX_VALUES} values"
                );
            }
            _ => ensure!(
                self.values.is_empty(),
                "{what} values apply only to enumerations"
            ),
        }
        let mut names = BTreeSet::new();
        let mut numbers = BTreeSet::new();
        for v in self.values {
            ensure!(
                property_key(&v.name) && names.insert(v.name.as_str()) && numbers.insert(v.value),
                "{what} enumeration names must be unique keys with unique values"
            );
        }
        Ok(())
    }
    fn range(&self) -> Option<(i64, i64)> {
        let Kind::Integer(low, high) = self.kind else {
            return None;
        };
        Some((self.minimum.unwrap_or(low), self.maximum.unwrap_or(high)))
    }
    fn scaled(&self, raw: f64) -> Option<Value> {
        let value = match self.scale {
            Some((n, d)) => raw * n as f64 / d as f64,
            None => raw,
        };
        value.is_finite().then(|| json!(value))
    }
    /// The observation for a reported value, or `None` when it does not fit the type.
    fn decode(&self, raw: &Value) -> Option<Value> {
        match self.kind {
            Kind::Bool => match raw {
                Value::Bool(v) => Some(json!(v)),
                // ZCL booleans arrive as numbers.
                Value::Number(n) => match n.as_u64()? {
                    0 => Some(json!(false)),
                    1 => Some(json!(true)),
                    _ => None,
                },
                _ => None,
            },
            Kind::Integer(low, high) => {
                let v = raw.as_i64().filter(|v| (low..=high).contains(v))?;
                match self.scale {
                    Some(_) => self.scaled(v as f64),
                    None => Some(json!(v)),
                }
            }
            Kind::Float => self.scaled(raw.as_f64()?),
            Kind::Enum => {
                let v = raw.as_i64()?;
                self.values
                    .iter()
                    .find(|n| n.value == v)
                    .map(|n| json!(n.name))
            }
            Kind::Text => raw.as_str().filter(|s| s.len() <= 255).map(|s| json!(s)),
            Kind::Hex => raw
                .as_str()
                .filter(|s| s.len() <= 510 && hex::decode(s).is_ok())
                .map(|s| json!(s)),
        }
    }
    /// The JSON schema of the property in reading units.
    fn schema(&self) -> Value {
        let mut schema = match self.kind {
            Kind::Bool => json!({"type":"boolean"}),
            Kind::Integer(..) | Kind::Float => {
                let mut s = json!({"type": if self.scale.is_some() || self.kind == Kind::Float {"number"} else {"integer"}});
                if let Some((low, high)) = self.range().or_else(|| {
                    (self.minimum.is_some() || self.maximum.is_some()).then(|| {
                        (
                            self.minimum.unwrap_or(i32::MIN.into()),
                            self.maximum.unwrap_or(i32::MAX.into()),
                        )
                    })
                }) {
                    let (a, b) = match self.scale {
                        Some((n, d)) => (
                            low as f64 * n as f64 / d as f64,
                            high as f64 * n as f64 / d as f64,
                        ),
                        None => (low as f64, high as f64),
                    };
                    let (a, b) = if a <= b { (a, b) } else { (b, a) };
                    if self.scale.is_some() {
                        s["minimum"] = json!(a);
                        s["maximum"] = json!(b);
                    } else {
                        s["minimum"] = json!(a as i64);
                        s["maximum"] = json!(b as i64);
                    }
                }
                s
            }
            Kind::Enum => {
                json!({"type":"string","enum":self.values.iter().map(|v| v.name.as_str()).collect::<Vec<_>>()})
            }
            Kind::Text => json!({"type":"string","maxLength":MAX_TEXT}),
            Kind::Hex => {
                json!({"type":"string","maxLength":MAX_TEXT * 2,"pattern":"^([0-9a-f]{2})*$"})
            }
        };
        if let Some(unit) = self.unit {
            schema["unit"] = json!(unit);
        }
        schema["label"] = json!(self.property.replace('_', " "));
        schema["access"] = json!(self.access.name());
        schema
    }
    /// The raw wire value of a written reading-unit value.
    fn encode(&self, value: &Value) -> Result<Value> {
        let name = self.property;
        ensure!(self.access.writable(), "{name} is read-only");
        Ok(match self.kind {
            Kind::Bool => json!(
                value
                    .as_bool()
                    .with_context(|| format!("{name}: true or false required"))?
            ),
            Kind::Integer(..) | Kind::Float => {
                let given = value
                    .as_f64()
                    .filter(|v| v.is_finite())
                    .with_context(|| format!("{name}: number required"))?;
                let raw = match self.scale {
                    Some((n, d)) => given * d as f64 / n as f64,
                    None => given,
                };
                if self.kind == Kind::Float {
                    json!(raw)
                } else {
                    let rounded = raw.round();
                    ensure!(
                        (raw - rounded).abs() <= 1e-6 * rounded.abs().max(1.0),
                        "{name}: value is not a multiple of the device step"
                    );
                    let (low, high) = self.range().expect("integer kinds have a range");
                    ensure!(
                        (low as f64..=high as f64).contains(&rounded),
                        "{name}: value out of range"
                    );
                    json!(rounded as i64)
                }
            }
            Kind::Enum => {
                let text = value
                    .as_str()
                    .with_context(|| format!("{name}: name required"))?;
                json!(
                    self.values
                        .iter()
                        .find(|v| v.name == text)
                        .with_context(|| format!("{name}: unknown value {text}"))?
                        .value
                )
            }
            Kind::Text => {
                let text = value
                    .as_str()
                    .with_context(|| format!("{name}: text required"))?;
                ensure!(text.len() <= MAX_TEXT, "{name}: text too long");
                json!(text)
            }
            Kind::Hex => {
                let text = value
                    .as_str()
                    .with_context(|| format!("{name}: hexadecimal bytes required"))?;
                let bytes = hex::decode(text)
                    .with_context(|| format!("{name}: hexadecimal bytes required"))?;
                ensure!(bytes.len() <= MAX_TEXT, "{name}: value too long");
                json!(text.to_ascii_lowercase())
            }
        })
    }
}

impl Profile {
    /// Validate aliases, datapoints and attributes; mappings and events are validated
    /// separately and may not use these capabilities.
    pub(super) fn validate_custom(&self) -> Result<()> {
        if let Some(alias) = &self.same_as {
            ensure!(
                !alias.manufacturer.is_empty()
                    && alias.manufacturer.len() <= 512
                    && !alias.model.is_empty()
                    && alias.model.len() <= 512,
                "same_as needs a manufacturer and model of at most 512 bytes"
            );
            ensure!(
                self.components.is_empty()
                    && self.mappings.is_empty()
                    && self.events.is_empty()
                    && self.setup.is_empty()
                    && self.datapoints.is_empty()
                    && self.attributes.is_empty()
                    && self.migration.is_empty(),
                "a profile with same_as declares no components, mappings, events, setup, datapoints, attributes or migration"
            );
            ensure!(!self.compose, "a profile with same_as does not compose");
            ensure!(
                crate::tuya::device(&alias.manufacturer, &alias.model).is_some()
                    || crate::vendor::matching(&alias.manufacturer, &alias.model)
                        .is_some_and(|v| v.has_definition()),
                "same_as names no known device"
            );
            return Ok(());
        }
        ensure!(
            self.datapoints.len() <= MAX_DATAPOINTS && self.attributes.len() <= MAX_ATTRIBUTES,
            "a profile holds at most {MAX_DATAPOINTS} datapoints and {MAX_ATTRIBUTES} attributes"
        );
        let declares = |component: &str, capability: &str| {
            self.components
                .iter()
                .any(|c| c.key == component && c.capabilities.iter().any(|v| v == capability))
        };
        let mut numbers = BTreeSet::new();
        let mut properties = BTreeSet::new();
        for d in &self.datapoints {
            let what = format!("datapoint {}", d.dp);
            ensure!(
                declares(&d.component, DATAPOINTS_CAPABILITY),
                "{what} needs a component declaring {DATAPOINTS_CAPABILITY}"
            );
            ensure!(
                (1..=240).contains(&d.endpoint),
                "{what} endpoint must be 1-240"
            );
            ensure!(
                d.dp >= 1 && numbers.insert(d.dp),
                "{what} must be 1-255 and unique"
            );
            ensure!(
                !(d.kind == DatapointType::Bitmap && d.access.writable()),
                "{what}: bitmap datapoints are read-only"
            );
            ensure!(
                d.kind == DatapointType::Value
                    || (d.numerator.is_none() && d.minimum.is_none() && d.maximum.is_none()),
                "{what}: scaling and ranges apply only to value datapoints"
            );
            ensure!(
                d.numerator.is_some() == d.denominator.is_some(),
                "{what}: scaling needs both numerator and denominator"
            );
            ensure!(
                d.values.iter().all(|v| (0..=255).contains(&v.value)),
                "{what}: enumeration values are 0-255"
            );
            d.spec().validate(&what)?;
            ensure!(
                properties.insert((d.component.as_str(), d.property.as_str())),
                "{what}: property {} is already defined in its component",
                d.property
            );
        }
        let mut wire = BTreeSet::new();
        for a in &self.attributes {
            let what = format!("attribute 0x{:04x}/0x{:04x}", a.cluster, a.attribute);
            ensure!(
                declares(&a.component, ATTRIBUTES_CAPABILITY),
                "{what} needs a component declaring {ATTRIBUTES_CAPABILITY}"
            );
            ensure!(
                (1..=240).contains(&a.endpoint),
                "{what} endpoint must be 1-240"
            );
            ensure!(
                attribute_kind(a.data_type, false).is_some(),
                "{what}: unsupported data type 0x{:02x}",
                a.data_type
            );
            ensure!(
                a.access != Access::Write,
                "{what}: attributes are read or read_write"
            );
            // Standard attributes keep one interpretation: the standard primitives.
            ensure!(
                a.manufacturer_code.is_some()
                    || a.cluster >= 0xfc00
                    || crate::zcl_types::cluster(a.cluster)
                        .and_then(|c| c.attribute(a.attribute))
                        .is_none(),
                "{what} is a standard attribute; map it with a standard primitive"
            );
            ensure!(
                a.cluster != crate::tuya::CLUSTER,
                "{what}: the Tuya cluster carries datapoints"
            );
            ensure!(
                a.numerator.is_some() == a.denominator.is_some(),
                "{what}: scaling needs both numerator and denominator"
            );
            let limit = if a.data_type == 0x31 { 0xffff } else { 0xff };
            ensure!(
                a.values.iter().all(|v| (0..=limit).contains(&v.value)),
                "{what}: enumeration values exceed the type"
            );
            ensure!(
                a.values.is_empty() || matches!(a.data_type, 0x30 | 0x31),
                "{what}: values apply only to enumeration types"
            );
            a.spec().validate(&what)?;
            ensure!(
                wire.insert((a.endpoint, a.cluster, a.attribute)),
                "{what} is defined twice on endpoint {}",
                a.endpoint
            );
            ensure!(
                properties.insert((a.component.as_str(), a.property.as_str())),
                "{what}: property {} is already defined in its component",
                a.property
            );
        }
        for c in &self.components {
            for capability in [DATAPOINTS_CAPABILITY, ATTRIBUTES_CAPABILITY] {
                if !c.capabilities.iter().any(|v| v == capability) {
                    continue;
                }
                let used = if capability == DATAPOINTS_CAPABILITY {
                    self.datapoints.iter().any(|d| d.component == c.key)
                } else {
                    self.attributes.iter().any(|a| a.component == c.key)
                };
                ensure!(
                    used,
                    "component {} declares {capability} without any entry",
                    c.key
                );
            }
            let groups = self
                .attributes
                .iter()
                .filter(|a| a.component == c.key)
                .map(|a| (a.endpoint, a.cluster, a.manufacturer_code))
                .collect::<BTreeSet<_>>();
            ensure!(
                groups.len() <= READ_GROUPS,
                "component {} spans more than {READ_GROUPS} endpoint/cluster/manufacturer groups",
                c.key
            );
        }
        Ok(())
    }
    /// Whether the interviewed endpoints carry every datapoint and attribute.
    pub(super) fn custom_compatible(&self, endpoints: &[crate::radio::Endpoint]) -> bool {
        self.datapoints.iter().all(|d| {
            endpoints
                .iter()
                .any(|e| e.id == d.endpoint && e.input_clusters.contains(&crate::tuya::CLUSTER))
        }) && self.attributes.iter().all(|a| {
            endpoints.iter().any(|e| {
                e.id == a.endpoint && (a.cluster >= 0xfc00 || e.input_clusters.contains(&a.cluster))
            })
        })
    }
    /// The endpoint of a component's first datapoint or attribute.
    pub fn custom_endpoint(&self, component: &str) -> Option<u8> {
        self.datapoints
            .iter()
            .find(|d| d.component == component)
            .map(|d| d.endpoint)
            .or_else(|| {
                self.attributes
                    .iter()
                    .find(|a| a.component == component)
                    .map(|a| a.endpoint)
            })
    }
    /// Observations of a report a datapoint or attribute of this profile claims: `None`
    /// when none claims it, an empty list when the value does not fit its definition.
    pub(super) fn custom_decode(&self, r: &Report) -> Option<Vec<(String, String, Value)>> {
        if r.cluster == crate::tuya::CLUSTER {
            let d = self
                .datapoints
                .iter()
                .find(|d| u16::from(d.dp) == r.attribute)?;
            return Some(
                d.spec()
                    .decode(&r.value)
                    .map(|v| (d.component.clone(), d.property.clone(), v))
                    .into_iter()
                    .collect(),
            );
        }
        let a = self
            .attributes
            .iter()
            .find(|a| (a.endpoint, a.cluster, a.attribute) == (r.endpoint, r.cluster, r.attribute))
            .or_else(|| {
                // Manufacturer clusters report from whichever endpoint the firmware uses.
                self.attributes.iter().find(|a| {
                    a.cluster >= 0xfc00 && (a.cluster, a.attribute) == (r.cluster, r.attribute)
                })
            })?;
        Some(
            a.spec()
                .decode(&r.value)
                .map(|v| (a.component.clone(), a.property.clone(), v))
                .into_iter()
                .collect(),
        )
    }
    /// The capability description of a component's datapoints.
    pub fn datapoints_capability(&self, component: &str) -> Value {
        let mut properties = Map::new();
        let mut settable = Map::new();
        for d in self.datapoints.iter().filter(|d| d.component == component) {
            let spec = d.spec();
            let schema = spec.schema();
            if d.access.writable() {
                let mut write = schema.clone();
                if let Some(o) = write.as_object_mut() {
                    o.remove("label");
                    o.remove("access");
                    o.remove("unit");
                }
                settable.insert(d.property.clone(), write);
            }
            properties.insert(d.property.clone(), schema);
        }
        let mut commands = Map::new();
        if !settable.is_empty() {
            commands.insert(
                "tuya.set".into(),
                json!({"summary":"Set datapoints","arguments":{"type":"object","properties":settable,"required":[],"additionalProperties":false},"permission":"control","idempotent":true}),
            );
        }
        commands.insert(
            "tuya.query".into(),
            json!({"summary":"Query all datapoints","arguments":{"type":"object","properties":{},"required":[],"additionalProperties":false},"permission":"read","idempotent":true}),
        );
        json!({"id":DATAPOINTS_ID,"schema_major":1,"label":format!("{} {}",self.vendor,self.model),
            "description":format!("Tuya datapoints described by profile {} {}; physical compatibility unverified.",self.id,self.version),
            "properties":properties,"commands":commands,"events":{}})
    }
    /// The capability description of a component's manufacturer attributes.
    pub fn attributes_capability(&self, component: &str) -> Value {
        let mut properties = Map::new();
        let mut settable = Map::new();
        for a in self.attributes.iter().filter(|a| a.component == component) {
            let schema = a.spec().schema();
            if a.access.writable() {
                let mut write = schema.clone();
                if let Some(o) = write.as_object_mut() {
                    o.remove("label");
                    o.remove("access");
                    o.remove("unit");
                }
                settable.insert(a.property.clone(), write);
            }
            properties.insert(a.property.clone(), schema);
        }
        let mut commands = Map::new();
        if !settable.is_empty() {
            commands.insert(
                "vendor.set".into(),
                json!({"summary":"Set a manufacturer setting","arguments":{"type":"object","properties":settable,"required":[],"additionalProperties":false},"permission":"control","idempotent":true}),
            );
        }
        commands.insert(
            "vendor.read".into(),
            json!({"summary":"Read manufacturer settings","arguments":{"type":"object","properties":{},"required":[],"additionalProperties":false},"permission":"read","idempotent":true}),
        );
        json!({"id":ATTRIBUTES_ID,"schema_major":1,"label":format!("{} {}",self.vendor,self.model),
            "description":format!("Manufacturer attributes described by profile {} {}; physical compatibility unverified.",self.id,self.version),
            "properties":properties,"commands":commands,"events":{}})
    }
    /// Validate a `tuya.*` action on a component holding profile datapoints and return the
    /// generic wire arguments, as `crate::tuya::prepare` does for imported devices.
    pub fn prepare_datapoints(
        &self,
        component: &str,
        action: &str,
        arguments: &Value,
        sequence: u16,
    ) -> Result<Value> {
        let object = arguments
            .as_object()
            .context("arguments must be an object")?;
        match action {
            "tuya.query" => {
                ensure!(object.is_empty(), "tuya.query takes no arguments");
                Ok(
                    json!({"op":"zcl.command","cluster":crate::tuya::CLUSTER,"command":0x03,"payload_hex":""}),
                )
            }
            "tuya.set" => {
                ensure!(
                    !object.is_empty() && object.len() <= MAX_DATAPOINTS,
                    "name 1..{MAX_DATAPOINTS} datapoints"
                );
                let mut payload = sequence.to_be_bytes().to_vec();
                for (name, value) in object {
                    let d = self
                        .datapoints
                        .iter()
                        .find(|d| d.component == component && &d.property == name)
                        .with_context(|| format!("unknown datapoint {name}"))?;
                    let raw = d.spec().encode(value)?;
                    let data = match d.kind {
                        DatapointType::Bool => vec![u8::from(raw == json!(true))],
                        DatapointType::Value => {
                            let v = raw.as_i64().context("integer")? as i32;
                            v.to_be_bytes().to_vec()
                        }
                        DatapointType::Enum => vec![raw.as_i64().context("integer")? as u8],
                        DatapointType::String => raw.as_str().context("text")?.as_bytes().to_vec(),
                        DatapointType::Raw => hex::decode(raw.as_str().context("hex")?)?,
                        DatapointType::Bitmap => bail!("{name} is read-only"),
                    };
                    payload.push(d.dp);
                    payload.push(d.kind.wire());
                    payload.extend((data.len() as u16).to_be_bytes());
                    payload.extend(data);
                }
                Ok(
                    json!({"op":"zcl.command","cluster":crate::tuya::CLUSTER,"command":0x00,"payload_hex":hex::encode(payload)}),
                )
            }
            _ => bail!("unknown Tuya action"),
        }
    }
    /// Validate a `vendor.*` action on a component holding profile attributes and return
    /// the generic wire arguments, as `crate::vendor::prepare` does for imported devices.
    pub fn prepare_attributes(
        &self,
        component: &str,
        action: &str,
        arguments: &Value,
    ) -> Result<Value> {
        let object = arguments
            .as_object()
            .context("arguments must be an object")?;
        let owned = self.attributes.iter().filter(|a| a.component == component);
        match action {
            "vendor.read" => {
                ensure!(object.is_empty(), "vendor.read takes no arguments");
                // Attribute identifiers by endpoint, cluster and manufacturer code.
                type Group = (u8, u16, Option<u16>);
                let mut groups: Vec<(Group, Vec<u16>)> = vec![];
                for a in owned {
                    let key = (a.endpoint, a.cluster, a.manufacturer_code);
                    match groups.iter_mut().find(|(k, _)| *k == key) {
                        Some((_, ids)) => ids.push(a.attribute),
                        None => groups.push((key, vec![a.attribute])),
                    }
                }
                ensure!(
                    !groups.is_empty(),
                    "component has no manufacturer attributes"
                );
                Ok(
                    json!({"op":"zcl.read","groups":groups.into_iter().map(|((endpoint, cluster, manufacturer), ids)| {
                    json!({"cluster":cluster,"attributes":ids,"manufacturer":manufacturer,"endpoint":endpoint})
                }).collect::<Vec<_>>()}),
                )
            }
            "vendor.set" => {
                ensure!(object.len() == 1, "set exactly one manufacturer setting");
                let (name, value) = object.iter().next().expect("one entry");
                let a = owned
                    .into_iter()
                    .find(|a| &a.property == name)
                    .with_context(|| format!("unknown setting {name}"))?;
                let raw = a.spec().encode(value)?;
                let bytes = crate::zcl_types::encode(a.data_type.into(), &raw)
                    .with_context(|| format!("invalid {name}"))?;
                Ok(
                    json!({"op":"zcl.write","cluster":a.cluster,"attribute":a.attribute,"type":a.data_type,
                    "manufacturer":a.manufacturer_code,"endpoint":a.endpoint,"value":raw,"value_hex":hex::encode(bytes)}),
                )
            }
            _ => bail!("unknown manufacturer action"),
        }
    }
    /// This composing profile on top of the device's standard composition. A cluster the
    /// profile maps or takes events from on an endpoint replaces the composed
    /// interpretation of that cluster there; datapoints replace composed Tuya datapoint
    /// mappings and attributes the composed mappings of their cluster and attribute.
    /// Composed components left without mappings or events are dropped with their setup.
    pub(super) fn merged(&self, base: Option<Profile>) -> Result<Profile> {
        let mut merged = self.clone();
        if let Some(base) = base {
            let event_cluster = |e: &crate::device_events::Mapping| {
                crate::device_events::family(&e.primitive).map(|(c, _)| (e.endpoint, c))
            };
            let claimed = self
                .mappings
                .iter()
                .map(|m| (m.endpoint, m.cluster))
                .chain(self.events.iter().filter_map(event_cluster))
                .collect::<BTreeSet<_>>();
            let replaced = |m: &super::Mapping| {
                claimed.contains(&(m.endpoint, m.cluster))
                    || (m.primitive == crate::tuya::PRIMITIVE && !self.datapoints.is_empty())
                    || self
                        .attributes
                        .iter()
                        .any(|a| (a.cluster, a.attribute) == (m.cluster, m.attribute))
            };
            let mappings = base
                .mappings
                .into_iter()
                .filter(|m| !replaced(m))
                .collect::<Vec<_>>();
            let events = base
                .events
                .into_iter()
                .filter(|e| event_cluster(e).is_none_or(|key| !claimed.contains(&key)))
                .collect::<Vec<_>>();
            let kept = base
                .components
                .into_iter()
                .filter(|c| {
                    mappings.iter().any(|m| m.component == c.key)
                        || events.iter().any(|e| e.component == c.key)
                })
                .collect::<Vec<_>>();
            for c in &kept {
                ensure!(
                    !self.components.iter().any(|own| own.key == c.key),
                    "component {} is also part of the standard composition; choose another key",
                    c.key
                );
            }
            let setup = base
                .setup
                .into_iter()
                .filter(|step| match step {
                    super::SetupStep::Bind { component, cluster } => {
                        mappings
                            .iter()
                            .any(|m| &m.component == component && m.cluster == *cluster)
                            || events.iter().any(|e| {
                                &e.component == component
                                    && event_cluster(e).is_some_and(|(_, c)| c == *cluster)
                            })
                    }
                    step => {
                        kept.iter().any(|c| c.key == step.component())
                            && match step {
                                super::SetupStep::Report {
                                    component,
                                    property,
                                    ..
                                } => mappings.iter().any(|m| {
                                    &m.component == component
                                        && crate::reporting::attribute(m, property).is_some()
                                }),
                                _ => true,
                            }
                    }
                })
                .collect::<Vec<_>>();
            merged.components = kept
                .into_iter()
                .chain(self.components.iter().cloned())
                .collect();
            merged.mappings = mappings
                .into_iter()
                .chain(self.mappings.iter().cloned())
                .collect();
            merged.events = events
                .into_iter()
                .chain(self.events.iter().cloned())
                .collect();
            let mut steps = setup;
            for step in &self.setup {
                if !steps.contains(step) {
                    steps.push(step.clone());
                }
            }
            merged.setup = steps;
        }
        ensure!(
            !merged.components.is_empty(),
            "the profile adds nothing to this device's standard interpretation"
        );
        merged.validate()?;
        Ok(merged)
    }
    /// The descriptor the profile's alias stands for: this device's interview with the
    /// known device's manufacturer and model.
    pub(super) fn aliased(&self, d: &Descriptor) -> Option<Descriptor> {
        let alias = self.same_as.as_ref()?;
        let mut aliased = d.clone();
        aliased.manufacturer = alias.manufacturer.clone();
        aliased.model = alias.model.clone();
        Some(aliased)
    }
    pub(super) fn custom_owned_bytes(&self) -> usize {
        let text = |v: &Option<String>| v.as_ref().map_or(0, String::capacity);
        let named = |v: &[Named]| {
            std::mem::size_of_val(v) + v.iter().map(|n| n.name.capacity()).sum::<usize>()
        };
        std::mem::size_of_val(self.datapoints.as_slice())
            + self
                .datapoints
                .iter()
                .map(|d| {
                    d.component.capacity()
                        + d.property.capacity()
                        + text(&d.unit)
                        + named(&d.values)
                })
                .sum::<usize>()
            + std::mem::size_of_val(self.attributes.as_slice())
            + self
                .attributes
                .iter()
                .map(|a| {
                    a.component.capacity()
                        + a.property.capacity()
                        + text(&a.unit)
                        + named(&a.values)
                })
                .sum::<usize>()
            + self
                .same_as
                .as_ref()
                .map_or(0, |a| a.manufacturer.capacity() + a.model.capacity())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::Profile;

    const DATAPOINTS: &str = r#"
schema_version = 1
id = "local.example.sensor"
version = "1.0.0"
runtime_api = 1
vendor = "Example"
model = "Sensor"
mappings = []

[[matches]]
manufacturer = "_TZE200_example"
model = "TS0601"
endpoint = 1
input_clusters = [0, 61184]

[[components]]
key = "device"
capabilities = ["zeesm.datapoints@1"]

[[datapoints]]
component = "device"
endpoint = 1
dp = 1
property = "temperature"
type = "value"
access = "read"
numerator = 1
denominator = 10
unit = "°C"

[[datapoints]]
component = "device"
endpoint = 1
dp = 2
property = "mode"
type = "enum"
access = "read_write"
values = [{ name = "auto", value = 0 }, { name = "manual", value = 1 }]

[[datapoints]]
component = "device"
endpoint = 1
dp = 3
property = "target"
type = "value"
access = "read_write"
numerator = 1
denominator = 2
minimum = 10
maximum = 60

[[datapoints]]
component = "device"
endpoint = 1
dp = 4
property = "child_lock"
type = "bool"
access = "read_write"
"#;

    fn profile(source: &str) -> Result<Profile> {
        Profile::parse(source)
    }
    fn report(cluster: u16, attribute: u16, value: Value) -> Report {
        Report {
            ieee: "0x00124b0000000001".into(),
            endpoint: 1,
            cluster,
            attribute,
            value,
        }
    }

    #[test]
    fn datapoints_decode_by_type_and_refuse_values_outside_it() {
        let p = profile(DATAPOINTS).unwrap();
        let decode = |dp: u16, v: Value| p.custom_decode(&report(0xef00, dp, v));
        assert_eq!(
            decode(1, json!(215)),
            Some(vec![("device".into(), "temperature".into(), json!(21.5))])
        );
        assert_eq!(
            decode(2, json!(1)),
            Some(vec![("device".into(), "mode".into(), json!("manual"))])
        );
        // An enumeration number without a name and a bool sent as text are claimed but
        // produce no observation.
        assert_eq!(decode(2, json!(7)), Some(vec![]));
        assert_eq!(decode(4, json!("on")), Some(vec![]));
        assert_eq!(
            decode(4, json!(true)),
            Some(vec![("device".into(), "child_lock".into(), json!(true))])
        );
        // A datapoint the profile does not describe is left to other interpreters.
        assert_eq!(decode(9, json!(1)), None);
    }

    #[test]
    fn datapoint_writes_encode_tuya_frames_within_range_and_steps() {
        let p = profile(DATAPOINTS).unwrap();
        let wire = p
            .prepare_datapoints(
                "device",
                "tuya.set",
                &json!({"target": 21.5, "mode": "auto"}),
                0x0102,
            )
            .unwrap();
        assert_eq!(wire["command"], 0);
        assert_eq!(wire["cluster"], 0xef00);
        // Sequence, then mode (dp 2, enum, 1 byte, 0) and target (dp 3, value, 4 bytes, 43).
        assert_eq!(wire["payload_hex"], "01020204000100030200040000002b");
        assert!(
            p.prepare_datapoints("device", "tuya.set", &json!({"target": 21.3}), 1)
                .is_err()
        );
        assert!(
            p.prepare_datapoints("device", "tuya.set", &json!({"target": 40}), 1)
                .is_err()
        );
        assert!(
            p.prepare_datapoints("device", "tuya.set", &json!({"temperature": 20}), 1)
                .is_err()
        );
        assert!(
            p.prepare_datapoints("device", "tuya.set", &json!({"mode": "eco"}), 1)
                .is_err()
        );
        let query = p
            .prepare_datapoints("device", "tuya.query", &json!({}), 1)
            .unwrap();
        assert_eq!(query["command"], 3);
    }

    #[test]
    fn datapoint_capability_describes_reading_units_and_writable_properties() {
        let p = profile(DATAPOINTS).unwrap();
        let c = p.datapoints_capability("device");
        assert_eq!(c["id"], "zeesm.datapoints");
        assert_eq!(c["properties"]["temperature"]["type"], "number");
        assert_eq!(c["properties"]["temperature"]["unit"], "°C");
        assert_eq!(c["properties"]["temperature"]["access"], "read");
        assert_eq!(c["properties"]["target"]["minimum"], 5.0);
        assert_eq!(c["properties"]["target"]["maximum"], 30.0);
        assert_eq!(c["properties"]["mode"]["enum"], json!(["auto", "manual"]));
        let set = &c["commands"]["tuya.set"]["arguments"]["properties"];
        assert!(set.get("temperature").is_none());
        assert_eq!(set["child_lock"]["type"], "boolean");
    }

    #[test]
    fn datapoint_validation_rejects_inconsistent_definitions() {
        for (from, to, message) in [
            ("dp = 2\n", "dp = 1\n", "unique"),
            (
                "type = \"enum\"\naccess = \"read_write\"\nvalues",
                "type = \"value\"\naccess = \"read_write\"\nvalues",
                "enumerations",
            ),
            // The published schema refuses a property that is not a lowercase key and a
            // denominator that is not positive.
            (
                "property = \"mode\"",
                "property = \"Mode\"",
                "/datapoints/1/property",
            ),
            (
                "denominator = 10",
                "denominator = 0",
                "/datapoints/0/denominator",
            ),
            (
                "capabilities = [\"zeesm.datapoints@1\"]",
                "capabilities = [\"zeesm.attributes@1\"]",
                "declaring",
            ),
        ] {
            let source = DATAPOINTS.replacen(from, to, 1);
            assert_ne!(source, DATAPOINTS, "{from}");
            let error = profile(&source).unwrap_err().to_string();
            assert!(error.contains(message), "{from}: {error}");
        }
        let bitmap = DATAPOINTS.replacen("type = \"bool\"", "type = \"bitmap\"", 1);
        assert!(
            profile(&bitmap)
                .unwrap_err()
                .to_string()
                .contains("read-only")
        );
        // Compiled records skip the source schema; the semantic checks refuse them too.
        let mut compiled = profile(DATAPOINTS).unwrap();
        compiled.datapoints[1].property = "Mode".into();
        assert!(
            compiled
                .validate()
                .unwrap_err()
                .to_string()
                .contains("lowercase")
        );
        let mut compiled = profile(DATAPOINTS).unwrap();
        compiled.datapoints[0].denominator = Some(0);
        assert!(
            compiled
                .validate()
                .unwrap_err()
                .to_string()
                .contains("positive denominator")
        );
    }

    const ATTRIBUTES: &str = r#"
schema_version = 1
id = "local.example.relay"
version = "1.0.0"
runtime_api = 1
vendor = "Example"
model = "Relay"
mappings = []

[[matches]]
manufacturer = "Example"
model = "Relay"
endpoint = 1
input_clusters = [0, 6]

[[components]]
key = "settings"
capabilities = ["zeesm.attributes@1"]

[[attributes]]
component = "settings"
endpoint = 1
cluster = 0xFCC0
attribute = 0x0009
manufacturer_code = 0x115F
data_type = 0x30
property = "operation_mode"
access = "read_write"
values = [{ name = "command", value = 0 }, { name = "event", value = 1 }]

[[attributes]]
component = "settings"
endpoint = 1
cluster = 0xFCC0
attribute = 0x0102
manufacturer_code = 0x115F
data_type = 0x29
property = "offset"
access = "read_write"
numerator = 1
denominator = 100
unit = "°C"

[[attributes]]
component = "settings"
endpoint = 1
cluster = 6
attribute = 0x8002
data_type = 0x10
property = "led_disabled"
access = "read"
"#;

    #[test]
    fn attributes_decode_encode_and_read_by_group() {
        let p = Profile::parse(ATTRIBUTES).unwrap();
        assert_eq!(
            p.custom_decode(&report(0xfcc0, 9, json!(1))),
            Some(vec![(
                "settings".into(),
                "operation_mode".into(),
                json!("event")
            )])
        );
        // A manufacturer cluster's report from another endpoint still reaches it.
        let mut other = report(0xfcc0, 0x0102, json!(-150));
        other.endpoint = 2;
        assert_eq!(
            p.custom_decode(&other),
            Some(vec![("settings".into(), "offset".into(), json!(-1.5))])
        );
        assert_eq!(
            p.custom_decode(&report(6, 0x8002, json!(1))),
            Some(vec![(
                "settings".into(),
                "led_disabled".into(),
                json!(true)
            )])
        );
        let write = p
            .prepare_attributes("settings", "vendor.set", &json!({"offset": -1.5}))
            .unwrap();
        assert_eq!(write["op"], "zcl.write");
        assert_eq!(write["manufacturer"], 0x115f);
        assert_eq!(write["type"], 0x29);
        assert_eq!(write["value_hex"], "6aff");
        assert!(
            p.prepare_attributes("settings", "vendor.set", &json!({"led_disabled": true}))
                .is_err()
        );
        let read = p
            .prepare_attributes("settings", "vendor.read", &json!({}))
            .unwrap();
        let groups = read["groups"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0]["attributes"], json!([9, 0x0102]));
        assert_eq!(groups[1]["manufacturer"], Value::Null);
    }

    #[test]
    fn attribute_validation_keeps_standard_attributes_with_standard_primitives() {
        // On/Off attribute 0 is standard; without a manufacturer code it is refused.
        let standard = ATTRIBUTES.replacen("attribute = 0x8002", "attribute = 0x0000", 1);
        assert!(
            Profile::parse(&standard)
                .unwrap_err()
                .to_string()
                .contains("standard attribute")
        );
        // An array type: the published schema names the field, the semantic check the type.
        let array = ATTRIBUTES.replacen("data_type = 0x10", "data_type = 0x48", 1);
        assert!(
            Profile::parse(&array)
                .unwrap_err()
                .to_string()
                .contains("/attributes/2/data_type")
        );
        let mut compiled = Profile::parse(ATTRIBUTES).unwrap();
        compiled.attributes[2].data_type = 0x48;
        assert!(
            compiled
                .validate()
                .unwrap_err()
                .to_string()
                .contains("unsupported data type 0x48")
        );
        let values = ATTRIBUTES.replacen("data_type = 0x30\n", "data_type = 0x21\n", 1);
        assert!(
            Profile::parse(&values)
                .unwrap_err()
                .to_string()
                .contains("enumeration types")
        );
    }

    #[test]
    fn aliases_name_a_known_device_and_declare_nothing_else() {
        let known = crate::tuya::fingerprints()
            .iter()
            .find(|f| crate::tuya::device(f.manufacturer.get(), f.model.get()).is_some())
            .unwrap();
        let alias = format!(
            "schema_version = 1\nid = \"local.example.alias\"\nversion = \"1.0.0\"\nruntime_api = 1\nvendor = \"Example\"\nmodel = \"Alias\"\nsame_as = {{ manufacturer = \"{}\", model = \"{}\" }}\ncomponents = []\nmappings = []\n\n[[matches]]\nmanufacturer = \"_TZE204_alias\"\nmodel = \"TS0601\"\nendpoint = 1\ninput_clusters = [0, 61184]\n",
            known.manufacturer.get(),
            known.model.get()
        );
        let p = Profile::parse(&alias).unwrap();
        assert_eq!(p.same_as.as_ref().unwrap().model, known.model.get());
        let unknown = alias.replacen(known.manufacturer.get(), "_TZE204_nobody", 1);
        assert!(
            Profile::parse(&unknown)
                .unwrap_err()
                .to_string()
                .contains("no known device")
        );
        let extra = alias.replacen(
            "components = []",
            "components = [{ key = \"x\", capabilities = [\"zeesm.switch@1\"] }]",
            1,
        );
        assert!(
            Profile::parse(&extra)
                .unwrap_err()
                .to_string()
                .contains("declares no components")
        );
    }
}
