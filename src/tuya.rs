//! Shared Tuya datapoint handler (cluster 0xEF00). Devices exchange typed datapoints in
//! cluster-specific frames: reports (0x01, 0x02, 0x05, 0x06), writes (0x00), queries
//! (0x03), time synchronization (0x24) and gateway status requests (0x25). Datapoint
//! meanings come from the generated device table (`tuya_spec.rs`); a matched device gets one
//! `zeesm.tuya.<device>` capability whose properties are its mapped datapoints.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

use zeesm_tables::tuya as spec;
pub use zeesm_tables::tuya::{
    BASE_BIND_BASIC, BASE_FORCE_TIME, BASE_QUERY_ON_ANNOUNCE, CHARS_HEX, CHARS_LATIN1,
    CHARS_PREFIXED, CHARS_UTF8, Conv, Datapoint, Device, Fingerprint, FingerprintEndpoint,
    NUMBER_ANY, NUMBER_CLAMP, NUMBER_CLAMP_BOTH, NUMBER_REFUSE, Number, OTHER_DEFINITION, STEP_ANY,
    STEP_ROUND, STEP_WHOLE, Str, THRESHOLD_BAUD, THRESHOLD_FORMAT, THRESHOLD_HALVES,
    THRESHOLD_TENTHS, THRESHOLDS_ALL, THRESHOLDS_ONE, TimeStart, Wire,
};

pub const CLUSTER: u16 = 0xef00;
/// The Basic cluster, which setup binds where a definition asks (`bindBasicOnConfigure`).
pub const BASIC: u16 = 0x0000;
pub const PRIMITIVE: &str = "tuya.datapoint";
pub const ACTIONS: [&str; 2] = ["tuya.set", "tuya.query"];
/// Datapoints per frame; bounds observations and write batches.
const MAX_DATAPOINTS: usize = 32;
/// Bytes of one text datapoint write; keeps a frame within one unfragmented APS payload.
const MAX_TEXT: usize = 64;
/// Seconds between the Unix epoch and 2000-01-01 00:00:00 UTC.
const EPOCH_2000: i64 = 946_684_800;
/// Circuit breaker faults by bit (zigbee-herdsman-converters `circuitBreakerFaultList`).
const FAULTS: [&str; 17] = [
    "short_circuit",
    "surge",
    "overload",
    "leakage_current",
    "temperature",
    "fire",
    "high_power",
    "self_test",
    "over_current",
    "unbalance",
    "over_voltage",
    "under_voltage",
    "miss_phase",
    "outage",
    "magnetism",
    "credit",
    "no_balance",
];
/// Bit 14 of the second fault bitmap form.
const NEGATIVE_POWER: &str = "negative_power";
/// RS-485 data formats of the threshold transform [`THRESHOLD_FORMAT`].
const DATA_FORMATS: [(u16, &str); 4] = [(81, "N81"), (82, "E81"), (83, "O81"), (84, "N82")];
/// Transitions of the TRV603-WZ's day schedule ("8 pair schedule").
const MAX_PAIRS: usize = 8;
/// The property a thermostat's power and mode datapoints read together ([`Conv::Power`],
/// [`Conv::Mode`]), and the mode its mode datapoint last reported, which the power datapoint
/// reads back when the device is switched on.
pub const SYSTEM_MODE: &str = "system_mode";
pub const DEVICE_MODE: &str = "system_mode_device";

pub fn devices() -> &'static [Device] {
    &spec::DEVICES
}
/// Upstream fingerprints sorted by (manufacturer name, model ID), each name pair in match
/// precedence; `device` indexes `devices()` or is `OTHER_DEFINITION`.
pub fn fingerprints() -> &'static [Fingerprint] {
    &spec::FINGERPRINTS
}
/// Basic attributes and endpoints an upstream fingerprint can require besides the names.
#[derive(Default)]
pub struct Identity<'a> {
    /// Basic application version (attribute 0x0001).
    pub application_version: Option<u8>,
    /// Basic hardware version (attribute 0x0003).
    pub hardware_version: Option<u8>,
    /// Application endpoints in ascending order.
    pub endpoints: &'a [crate::radio::Endpoint],
}
/// The imported definition for a (manufacturer name, model ID) when nothing else about the
/// device is known: fingerprints that also require Basic versions or endpoints do not match.
pub fn device(manufacturer: &str, model: &str) -> Option<&'static Device> {
    matching(manufacturer, model, &Identity::default())
}
/// The imported definition for an interviewed device, matching upstream fingerprints on the
/// Basic application and hardware versions the interview read and on its endpoints.
pub fn device_for(descriptor: &crate::radio::Descriptor) -> Option<&'static Device> {
    let basic = |attribute| {
        descriptor
            .interview_attributes
            .iter()
            .find(|a| a.cluster == 0 && a.attribute == attribute && a.data_type == 0x20)
            .and_then(|a| u8::try_from(a.value).ok())
    };
    let endpoints = descriptor.endpoints();
    matching(
        &descriptor.manufacturer,
        &descriptor.model,
        &Identity {
            application_version: basic(1),
            hardware_version: basic(3),
            endpoints: &endpoints,
        },
    )
}
/// Upstream definition selection: the highest priority matching fingerprint (ties in
/// upstream candidate order), else the definition listing the model ID in zigbeeModel. A
/// match that belongs to a definition without imported datapoints yields `None`.
pub fn matching(manufacturer: &str, model: &str, identity: &Identity) -> Option<&'static Device> {
    let manufacturer = manufacturer.trim_end_matches('\0');
    let model = model.trim_end_matches('\0');
    let prints = &spec::FINGERPRINTS;
    let start =
        prints.partition_point(|f| (f.manufacturer.get(), f.model.get()) < (manufacturer, model));
    let index = match prints[start..]
        .iter()
        .take_while(|f| (f.manufacturer.get(), f.model.get()) == (manufacturer, model))
        .find(|f| fingerprint_matches(f, identity))
    {
        Some(f) => f.device,
        None => {
            let i = spec::ZIGBEE_MODELS
                .binary_search_by(|(id, _)| id.get().cmp(model))
                .ok()?;
            spec::ZIGBEE_MODELS[i].1
        }
    };
    spec::DEVICES.get(usize::from(index))
}
/// Upstream `isFingerprintMatch` for the fields zeesm imports. A descriptor keeps
/// application endpoints (1-240) only, so a fingerprint's Green Power or other reserved
/// endpoints are not compared.
fn fingerprint_matches(f: &Fingerprint, identity: &Identity) -> bool {
    f.application_version
        .is_none_or(|v| identity.application_version == Some(v))
        && f.hardware_version
            .is_none_or(|v| identity.hardware_version == Some(v))
        && f.endpoints.is_none_or(|endpoints| {
            let listed = || endpoints.iter().filter(|e| (1..=240).contains(&e.id));
            listed()
                .map(|e| e.id)
                .eq(identity.endpoints.iter().map(|e| e.id))
                && listed().zip(identity.endpoints).all(|(e, d)| {
                    e.profile_id.is_none_or(|p| d.profile_id == Some(p))
                        && e.device_id.is_none_or(|p| d.device_id == Some(p))
                        && e.input_clusters
                            .is_none_or(|c| c == d.input_clusters.as_slice())
                        && e.output_clusters
                            .is_none_or(|c| c == d.output_clusters.as_slice())
                })
        })
}
/// Whether a fingerprint for this (manufacturer name, model ID) requires the Basic hardware
/// version, which the interview then reads.
pub fn needs_hardware_version(manufacturer: &str, model: &str) -> bool {
    let manufacturer = manufacturer.trim_end_matches('\0');
    let model = model.trim_end_matches('\0');
    spec::FINGERPRINTS
        .iter()
        .any(|f| f.manufacturer == manufacturer && f.model == model && f.hardware_version.is_some())
}
/// Basic attributes Tuya firmware expects in one Read Attributes request before it reports
/// (zigbee-herdsman-converters `configureMagicPacket`, ZHA `spell_attribute_reads`):
/// manufacturer name, ZCL version, application version, model identifier, power source and
/// attribute reporting status.
pub const MAGIC_ATTRIBUTES: [u16; 6] = [4, 0, 1, 5, 7, 0xfffe];
/// Tuya devices: manufacturer names starting `_TZ` or `_TY`, or Tuya model IDs (`TS` and
/// four characters starting with a digit, such as TS0601 or TS011F).
pub fn is_tuya(manufacturer: &str, model: &str) -> bool {
    let model = model.trim_end_matches('\0').as_bytes();
    manufacturer.starts_with("_TZ")
        || manufacturer.starts_with("_TY")
        || (model.len() == 6
            && model.starts_with(b"TS")
            && model[2].is_ascii_digit()
            && model[3..].iter().all(u8::is_ascii_alphanumeric))
}
/// Gateway status answer (command 0x25): payload size 1 (u16, as upstream encodes it), then
/// status 1, connected.
pub fn gateway_status_response() -> Vec<u8> {
    vec![1, 0, 1]
}
/// The imported definition of a synthesized profile `tuya.<device>`.
pub fn by_profile(profile_id: &str) -> Option<&'static Device> {
    let key = profile_id.strip_prefix("tuya.")?;
    spec::DEVICES
        .binary_search_by(|d| d.key.get().cmp(key))
        .ok()
        .map(|i| &spec::DEVICES[i])
}
pub fn by_capability(id: &str) -> Option<&'static Device> {
    let key = id.strip_prefix("zeesm.tuya.")?;
    let key = key.strip_suffix("@1").unwrap_or(key);
    spec::DEVICES
        .binary_search_by(|d| d.key.get().cmp(key))
        .ok()
        .map(|i| &spec::DEVICES[i])
}

/// Capability description of an imported Tuya device.
pub trait DeviceExt {
    fn capability_id(&self) -> String;
    fn capability(&self) -> Value;
    fn values(&self, name: &str) -> Vec<&'static str>;
}
impl DeviceExt for Device {
    fn capability_id(&self) -> String {
        format!("zeesm.tuya.{}@1", self.key)
    }
    fn capability(&self) -> Value {
        let mut properties = Map::new();
        let mut settable = Map::new();
        // A datapoint read as several properties describes each of them.
        for d in self.readers() {
            if let Conv::Phase { names, .. } = d.conv {
                for (name, unit) in names.iter().zip(["V", "A", "W"]) {
                    properties.insert(
                        (*name).into(),
                        json!({"type":"number","unit":unit,"label":name.replace('_', " "),"access":"read"}),
                    );
                }
                continue;
            }
            if let Conv::Thresholds { layout, records } = d.conv {
                for (index, (_, state, value, transform)) in records.iter().enumerate() {
                    let mut schema = json!({"type":"string","enum":["ON","OFF"]});
                    settable.insert((*state).into(), schema.clone());
                    schema["label"] = json!(state.replace('_', " "));
                    schema["access"] = json!("read_write");
                    properties.insert((*state).into(), schema);
                    if value.is_empty() {
                        continue;
                    }
                    // The first record of a one-record write carries its value in one byte.
                    let first = layout == THRESHOLDS_ONE && index == 0;
                    let mut schema = threshold_schema(*transform, first);
                    settable.insert((*value).into(), schema.clone());
                    schema["label"] = json!(value.replace('_', " "));
                    schema["access"] = json!("read_write");
                    properties.insert((*value).into(), schema);
                }
                continue;
            }
            // A property reported by several datapoints is described once, by its decoding
            // writer or else its first source; a write alias only adds the write.
            if properties.contains_key(d.name.get()) {
                continue;
            }
            let d = self
                .datapoints
                .iter()
                .find(|x| x.name == d.name && x.write.is_some())
                .unwrap_or(d);
            let writer = self.named(d.name.get()).filter(|w| w.write.is_some());
            let mut schema = d.schema();
            if schema.get("enum").is_some() {
                schema["enum"] = json!(self.values(d.name.get()));
            }
            if !d.unit.is_empty() {
                schema["unit"] = json!(d.unit);
            }
            schema["label"] = json!(d.name.replace('_', " "));
            schema["access"] = json!(if writer.is_some() {
                "read_write"
            } else {
                "read"
            });
            if let Some(w) = writer {
                settable.insert(d.name.into(), w.write_schema());
            }
            properties.insert(d.name.into(), schema);
        }
        // Write-only properties: no datapoint reports them.
        for d in self.write_aliases {
            if properties.contains_key(d.name.get()) || d.write.is_none() {
                continue;
            }
            let mut schema = d.write_schema();
            schema["label"] = json!(d.name.replace('_', " "));
            schema["access"] = json!("write");
            settable.insert(d.name.into(), d.write_schema());
            properties.insert(d.name.into(), schema);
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
        json!({"id":format!("zeesm.tuya.{}",self.key),"schema_major":1,"label":format!("{} {}",self.vendor,self.model),
            "description":"Tuya datapoints imported from zigbee-herdsman-converters; physical compatibility unverified.",
            "properties":properties,"commands":commands,"events":{}})
    }
    /// Every name a lookup property can read, over all datapoints that report it.
    fn values(&self, name: &str) -> Vec<&'static str> {
        let mut out = vec![];
        for d in self.sources(name) {
            for n in d.names() {
                if !out.contains(&n) {
                    out.push(n);
                }
            }
        }
        out
    }
}
/// Typed reading and writing of one imported Tuya datapoint.
pub trait DatapointExt {
    fn schema(&self) -> Value;
    fn write_schema(&self) -> Value;
    fn names(&self) -> Vec<&'static str>;
    fn properties(&self) -> Vec<&'static str>;
    fn multi(&self) -> bool;
    fn decode_all(&self, raw: &Value) -> Vec<(&'static str, Value)>;
    fn decode(&self, raw: &Value) -> Option<Value>;
    fn decode_with(&self, raw: &Value, observed: &dyn Fn(&str) -> Option<Value>) -> Option<Value>;
    fn decode_all_with(
        &self,
        raw: &Value,
        observed: &dyn Fn(&str) -> Option<Value>,
    ) -> Vec<(&'static str, Value)>;
    fn wire(&self, value: &Value) -> Result<(u8, Vec<u8>)>;
    fn encode(&self, value: &Value) -> Result<i64>;
}
impl DatapointExt for Datapoint {
    /// Schema of the values this datapoint reads.
    fn schema(&self) -> Value {
        match self.conv {
            Conv::Lookup(_)
            | Conv::LookupOr(..)
            | Conv::Static(_)
            | Conv::Power(_)
            | Conv::Mode { .. } => {
                json!({"type":"string","enum":self.names()})
            }
            Conv::Invert | Conv::Equals(_) | Conv::NonZero => json!({"type":"boolean"}),
            Conv::Schedule { transitions, .. } => {
                json!({"type":"string","maxLength":transitions as u64 * 11,"description":"HH:MM/temperature per transition, separated by spaces"})
            }
            Conv::SchedulePairs => {
                json!({"type":"string","maxLength":MAX_PAIRS * 11,"description":"HH:MM/temperature per transition, separated by spaces"})
            }
            Conv::Triples(count) => {
                json!({"type":"string","maxLength":count as u64 * 11,"description":"HH:MM/temperature per transition, separated by spaces"})
            }
            Conv::ScheduleSegments => json!({"type":"string","maxLength":110}),
            Conv::Faults(negative_power) => {
                json!({"type":"array","maxItems":FAULTS.len(),"items":{"type":"string","enum":fault_names(negative_power)}})
            }
            Conv::Utf16 => json!({"type":"string"}),
            Conv::Raw if matches!(self.write, Some(Wire::Bool)) => json!({"type":"boolean"}),
            Conv::Raw if matches!(self.write, Some(Wire::String)) => json!({"type":"string"}),
            Conv::Inverted => json!({"type":"integer","minimum":0,"maximum":100}),
            Conv::Range([a, b, ..]) => json!({"type":"number","minimum":a,"maximum":b}),
            Conv::Raw if self.write.is_none() => json!({}),
            Conv::Thresholds { .. } | Conv::Many(_) => json!({}),
            Conv::Among { .. } => json!({"type":"boolean"}),
            Conv::Bits { .. } | Conv::Text | Conv::Chars { .. } => json!({"type":"string"}),
            Conv::Field { names, .. } if !names.is_empty() => {
                json!({"type":"string","enum":self.names()})
            }
            Conv::Action(..) | Conv::Texts(_) => json!({"type":"string","enum":self.names()}),
            Conv::Number(n) if n[0].limit == NUMBER_CLAMP_BOTH => {
                json!({"type":"number","minimum":n[0].min,"maximum":n[0].max})
            }
            Conv::Template { min, max, .. } => {
                json!({"type":"integer","minimum":min,"maximum":max})
            }
            _ => json!({"type":"number"}),
        }
    }
    /// Schema of the values a write accepts: a lookup's fallback and an action's reported
    /// text are read-only.
    fn write_schema(&self) -> Value {
        match self.conv {
            Conv::Lookup(values) | Conv::LookupOr(values, ..) | Conv::Action(values, _) => {
                json!({"type":"string","enum":values.iter().map(|(n, _)| *n).collect::<Vec<_>>()})
            }
            Conv::Number(n) => {
                let n = &n[0];
                let mut schema = json!({"type":"number"});
                if n.limit != NUMBER_ANY {
                    if n.min.is_finite() {
                        schema["minimum"] = json!(n.min);
                    }
                    if n.max.is_finite() {
                        schema["maximum"] = json!(n.max);
                    }
                }
                if n.step == STEP_WHOLE {
                    schema["multipleOf"] = json!(1);
                }
                schema
            }
            Conv::Chars { max, .. } if max > 0 => json!({"type":"string","maxLength":max}),
            // "off" switches the power off; the fallback is read-only.
            Conv::Mode { modes, .. } => {
                json!({"type":"string","enum":std::iter::once("off").chain(modes.iter().map(|(n, _)| n.get())).collect::<Vec<_>>()})
            }
            _ => self.schema(),
        }
    }
    /// Names a lookup reads, then its fallback and text names, or a static datapoint's
    /// value; empty for other conversions.
    fn names(&self) -> Vec<&'static str> {
        let (values, fallback, text): (_, _, &[(spec::Str, spec::Str)]) = match self.conv {
            Conv::Lookup(values) | Conv::Field { names: values, .. } => (values, None, &[]),
            Conv::LookupOr(values, fallback, text) => (values, fallback, text.get()),
            Conv::Action(values, read) => (values, Some(read), &[]),
            Conv::Static(value) => return vec![value.get()],
            Conv::Texts(entries) => return entries.iter().map(|(n, _)| n.get()).collect(),
            Conv::Power(default) => return vec!["off", default.get()],
            Conv::Mode {
                modes, fallback, ..
            } => (modes, fallback, &[]),
            _ => return vec![],
        };
        let mut out = values.iter().map(|(n, _)| n.get()).collect::<Vec<_>>();
        // A system mode also reads "off".
        if matches!(self.conv, Conv::Mode { .. }) {
            out.insert(0, "off");
        }
        for name in fallback
            .map(spec::Str::get)
            .into_iter()
            .chain(text.iter().map(|(_, n)| n.get()))
        {
            if !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }
    /// Property names this datapoint carries.
    fn properties(&self) -> Vec<&'static str> {
        match self.conv {
            Conv::Phase { names, .. } => names.iter().map(|n| n.get()).collect(),
            Conv::Thresholds { records, .. } => records
                .iter()
                .flat_map(|(_, state, value, _)| [state.get(), value.get()])
                .filter(|name| !name.is_empty())
                .collect(),
            Conv::Many(entries) => entries.iter().map(|e| e.name.get()).collect(),
            _ => vec![self.name.get()],
        }
    }
    /// Whether one report carries several properties (`decode_all`), not one (`decode`).
    fn multi(&self) -> bool {
        matches!(
            self.conv,
            Conv::Phase { .. } | Conv::Thresholds { .. } | Conv::Many(_)
        )
    }
    /// Every property one datapoint report carries.
    fn decode_all(&self, raw: &Value) -> Vec<(&'static str, Value)> {
        match self.conv {
            Conv::Phase { layout, names } => raw
                .as_str()
                .and_then(|h| hex::decode(h).ok())
                .and_then(|b| phase(layout, &b))
                .map(|values| {
                    names
                        .into_iter()
                        .map(spec::Str::get)
                        .zip(values.map(|v| json!(v)))
                        .collect()
                })
                .unwrap_or_default(),
            Conv::Thresholds { records, .. } => raw
                .as_str()
                .and_then(|h| hex::decode(h).ok())
                .map(|b| thresholds(records.get(), &b))
                .unwrap_or_default(),
            Conv::Many(entries) => entries
                .iter()
                .filter_map(|e| e.decode(raw).map(|v| (e.name.get(), v)))
                .collect(),
            _ => self
                .decode(raw)
                .map(|v| vec![(self.name.get(), v)])
                .unwrap_or_default(),
        }
    }
    /// The property value of a device datapoint value.
    fn decode(&self, raw: &Value) -> Option<Value> {
        let bytes = || raw.as_str().and_then(|h| hex::decode(h).ok());
        match self.conv {
            Conv::Schedule {
                transitions,
                checked,
                ..
            } => return schedule_text(&bytes()?, transitions, checked),
            Conv::SchedulePairs => return pairs_text(&bytes()?),
            Conv::ScheduleSegments => return segments_text(&bytes()?),
            Conv::Triples(count) => return triples_text(&bytes()?, count),
            // Without the mode the device last reported, a power on reads the default.
            Conv::Power(default) => {
                return Some(json!(if raw.as_bool()? { default.get() } else { "off" }));
            }
            Conv::Faults(negative_power) => {
                let bits = raw.as_u64()?;
                return Some(json!(
                    fault_names(negative_power)
                        .into_iter()
                        .enumerate()
                        .filter(|(bit, _)| bits & (1 << bit) != 0)
                        .map(|(_, name)| name)
                        .collect::<Vec<_>>()
                ));
            }
            Conv::Utf16 => {
                let b = bytes()?;
                let units = b
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes([c[0], c[1]]));
                return Some(json!(
                    char::decode_utf16(units)
                        .collect::<Result<String, _>>()
                        .ok()?
                ));
            }
            Conv::Phase { .. } | Conv::Thresholds { .. } | Conv::Many(_) => return None,
            // Write-only: no report decodes.
            Conv::Template { .. } => return None,
            Conv::Action(_, read) => return Some(json!(read)),
            Conv::Text => {
                return Some(json!(raw.as_str()?.replace('\0', "").trim()));
            }
            Conv::Texts(entries) => {
                let s = raw.as_str()?;
                return entries.iter().find(|(_, t)| *t == s).map(|(n, _)| json!(n));
            }
            Conv::Chars { encoding, .. } => {
                return chars_text(encoding, raw.as_str()?).map(Value::from);
            }
            Conv::Bits {
                flags,
                none,
                separator,
            } => {
                let bits = raw.as_u64()?;
                let set = flags
                    .iter()
                    .filter(|(_, bit)| u64::try_from(*bit).is_ok_and(|b| bits & b != 0))
                    .map(|(name, _)| name.get())
                    .collect::<Vec<_>>();
                return Some(json!(if set.is_empty() {
                    none.get().to_owned()
                } else {
                    set.join(separator.get())
                }));
            }
            Conv::Field {
                offset,
                width,
                min_len,
                divisor,
                names,
            } => {
                let n = match raw {
                    Value::String(h) => {
                        let b = hex::decode(h).ok()?;
                        field_number(&b, offset, width, min_len)?
                    }
                    v => v.as_u64()?,
                };
                if !names.is_empty() {
                    let n = i64::try_from(n).ok()?;
                    return names
                        .iter()
                        .find(|(_, v)| *v == n)
                        .map(|(name, _)| json!(name));
                }
                return Some(if divisor == 1.0 {
                    json!(n)
                } else {
                    json!(n as f64 / divisor)
                });
            }
            // Upstream reads a text report of an enum lookup through its text table.
            Conv::LookupOr(_, _, text) if raw.is_string() && !text.is_empty() => {
                let s = raw.as_str()?;
                return text
                    .iter()
                    .find(|(t, _)| *t == s)
                    .or_else(|| text.iter().find(|(t, _)| *t == "*"))
                    .map(|(_, n)| json!(n));
            }
            // Upstream ignores the reported value.
            Conv::Static(value) => return Some(json!(value)),
            _ => {}
        }
        let number = || match raw {
            Value::Bool(b) => Some(f64::from(u8::from(*b))),
            v => v.as_f64(),
        };
        Some(match self.conv {
            Conv::Raw => raw.clone(),
            Conv::Scale(f) | Conv::ScaleFrom(f) => json!(number()? / f),
            Conv::Wrap { above, modulus } => {
                let v = raw.as_i64()?;
                json!(if v > above { v - modulus } else { v })
            }
            // Rounded to an integer, as upstream's mapNumberRange.
            Conv::Range([a, b, c, d]) => {
                ensure_range(c, d)?;
                let v = a as f64 + (number()? - c as f64) * (b - a) as f64 / (d - c) as f64;
                json!(v.round() as i64)
            }
            Conv::Inverted => json!(100.0 - number()?),
            Conv::Invert => json!(number()? == 0.0),
            Conv::Equals(n) => json!(number()? == n as f64),
            Conv::Lookup(values) => {
                let v = number()?;
                json!(values.iter().find(|(_, x)| *x as f64 == v)?.0)
            }
            Conv::LookupOr(values, fallback, _) => {
                let v = number()?;
                json!(
                    values
                        .iter()
                        .find(|(_, x)| *x as f64 == v)
                        .map(|(n, _)| *n)
                        .or(fallback)?
                )
            }
            Conv::NonZero => json!(number()? != 0.0),
            Conv::Mode {
                modes, fallback, ..
            } => {
                let v = number()?;
                json!(
                    modes
                        .iter()
                        .find(|(_, x)| *x as f64 == v)
                        .map(|(n, _)| *n)
                        .or(fallback)?
                )
            }
            Conv::Number(n) => {
                let n = &n[0];
                let v = number_read(n, number()?)?;
                if n.decimals == 0 {
                    json!(v as i64)
                } else {
                    json!(v)
                }
            }
            Conv::Among { yes, known } => {
                let v = number()?;
                let listed = |list: &[i64]| list.iter().any(|x| *x as f64 == v);
                if !known.is_empty() && !listed(known.get()) {
                    return None;
                }
                json!(listed(yes.get()))
            }
            Conv::Limit => {
                number()?;
                raw.clone()
            }
            Conv::Schedule { .. }
            | Conv::SchedulePairs
            | Conv::ScheduleSegments
            | Conv::Faults(_)
            | Conv::Utf16
            | Conv::Phase { .. }
            | Conv::Static(_)
            | Conv::Thresholds { .. }
            | Conv::Many(_)
            | Conv::Bits { .. }
            | Conv::Field { .. }
            | Conv::Text
            | Conv::Chars { .. }
            | Conv::Action(..)
            | Conv::Template { .. }
            | Conv::Texts(_)
            | Conv::Triples(_)
            | Conv::Power(_) => {
                return None;
            }
        })
    }
    /// [`decode`](DatapointExt::decode) with the values the device last reported for its
    /// other properties (`observed`): a thermostat's power and mode datapoints read its
    /// system mode together. The power on reads the mode the device last reported, and a mode
    /// reads "off" while the device last reported its power off.
    fn decode_with(&self, raw: &Value, observed: &dyn Fn(&str) -> Option<Value>) -> Option<Value> {
        match self.conv {
            Conv::Power(default) => {
                if !raw.as_bool()? {
                    return Some(json!("off"));
                }
                Some(
                    observed(DEVICE_MODE)
                        .filter(Value::is_string)
                        .unwrap_or_else(|| json!(default.get())),
                )
            }
            Conv::Mode { .. } => {
                let mode = self.decode(raw)?;
                let off = observed(SYSTEM_MODE).is_some_and(|v| v == "off");
                Some(if off { json!("off") } else { mode })
            }
            _ => self.decode(raw),
        }
    }
    /// [`decode_all`](DatapointExt::decode_all) with the device's observed values
    /// ([`decode_with`](DatapointExt::decode_with)).
    fn decode_all_with(
        &self,
        raw: &Value,
        observed: &dyn Fn(&str) -> Option<Value>,
    ) -> Vec<(&'static str, Value)> {
        match self.conv {
            Conv::Many(entries) => entries
                .iter()
                .filter_map(|e| e.decode_with(raw, observed).map(|v| (e.name.get(), v)))
                .collect(),
            Conv::Phase { .. } | Conv::Thresholds { .. } => self.decode_all(raw),
            _ => self
                .decode_with(raw, observed)
                .map(|v| vec![(self.name.get(), v)])
                .unwrap_or_default(),
        }
    }
    /// Datapoint type and data for a property value.
    fn wire(&self, value: &Value) -> Result<(u8, Vec<u8>)> {
        let wire = self.write.context("read-only datapoint")?;
        if let Conv::Schedule {
            day, transitions, ..
        } = self.conv
        {
            return Ok((
                0,
                schedule_bytes(
                    value.as_str().context("schedule text required")?,
                    day,
                    transitions,
                )?,
            ));
        }
        if let Conv::SchedulePairs = self.conv {
            return Ok((
                0,
                pairs_bytes(value.as_str().context("schedule text required")?)?,
            ));
        }
        if let Conv::Triples(count) = self.conv {
            return Ok((
                0,
                triples_bytes(value.as_str().context("schedule text required")?, count)?,
            ));
        }
        if let Conv::Mode { .. } = self.conv {
            bail!("a system mode is written with its power datapoint ([`prepare_with`])");
        }
        // A named byte (one-byte raw value).
        if let (
            Conv::Field {
                offset: 0,
                width: 1,
                names,
                ..
            },
            Wire::Raw,
        ) = (&self.conv, wire)
            && !names.is_empty()
        {
            let n = self.encode(value)?;
            return Ok((0, vec![u8::try_from(n).ok().context("invalid value")?]));
        }
        if let Conv::Template {
            prefix,
            suffix,
            min,
            max,
            factor,
        } = self.conv
        {
            let v = value
                .as_f64()
                .filter(|v| v.is_finite())
                .context("number required")?;
            // Upstream clamps the rounded value to [min, max] before the factor.
            let v = js_round(v).clamp(f64::from(min), f64::from(max)) as u32 * u32::from(factor);
            let v = u16::try_from(v).ok().context("value beyond 16 bits")?;
            let mut data = hex::decode(prefix.get())?;
            data.extend(v.to_be_bytes());
            data.extend(hex::decode(suffix.get())?);
            return Ok((0, data));
        }
        if let Conv::Chars { encoding, max } = self.conv {
            let text = value.as_str().context("text required")?;
            let (kind, data) = chars_bytes(encoding, max, text)?;
            ensure!(data.len() <= MAX_TEXT, "text longer than {MAX_TEXT} bytes");
            return Ok((kind, data));
        }
        if let Conv::Texts(entries) = self.conv {
            let name = value.as_str().context("name required")?;
            let (_, text) = entries
                .iter()
                .find(|(n, _)| *n == name)
                .with_context(|| format!("unknown value {name}"))?;
            return Ok((3, text.as_bytes().to_vec()));
        }
        if let Wire::String = wire {
            let text = value.as_str().context("text required")?;
            ensure!(text.len() <= MAX_TEXT, "text longer than {MAX_TEXT} bytes");
            return Ok((3, text.as_bytes().to_vec()));
        }
        let raw = self.encode(value)?;
        Ok(match wire {
            Wire::Bool => {
                ensure!(matches!(raw, 0 | 1), "invalid value");
                (1, vec![raw as u8])
            }
            Wire::Enum => {
                ensure!((0..=255).contains(&raw), "invalid value");
                (4, vec![raw as u8])
            }
            Wire::Value => (
                2,
                i32::try_from(raw)
                    .ok()
                    .context("invalid value")?
                    .to_be_bytes()
                    .to_vec(),
            ),
            Wire::String => unreachable!("text is written above"),
            Wire::Raw => bail!("raw writes need a structured converter"),
        })
    }
    /// The raw device value of a property value.
    fn encode(&self, value: &Value) -> Result<i64> {
        let number = || {
            value
                .as_f64()
                .filter(|v| v.is_finite())
                .context("number required")
        };
        Ok(match self.conv {
            Conv::Raw => match value {
                Value::Bool(b) => i64::from(*b),
                _ => number()?.round() as i64,
            },
            Conv::Scale(f) => (number()? * f).round() as i64,
            // Upstream divideByFromOnly writes the value unscaled.
            Conv::ScaleFrom(_) => number()?.round() as i64,
            Conv::Wrap { modulus, .. } => {
                let v = number()?.round() as i64;
                if v < 0 { modulus + v } else { v }
            }
            Conv::Range([a, b, c, d]) => {
                let v = number()?;
                ensure!(
                    (a.min(b) as f64..=a.max(b) as f64).contains(&v),
                    "out of range"
                );
                (c as f64 + (v - a as f64) * (d - c) as f64 / (b - a) as f64).round() as i64
            }
            Conv::Inverted => {
                let v = number()?;
                ensure!((0.0..=100.0).contains(&v), "out of range");
                100 - v.round() as i64
            }
            Conv::Invert => i64::from(!value.as_bool().context("boolean required")?),
            Conv::Number(n) => number_write(&n[0], number()?)?,
            Conv::Limit => {
                let v = number()?.round() as i64;
                ensure!(v != 0, "a limit cannot be unset; reset the device instead");
                v
            }
            Conv::Action(values, _) => {
                let name = value.as_str().context("name required")?;
                values
                    .iter()
                    .find(|(n, _)| *n == name)
                    .with_context(|| format!("unknown value {name}"))?
                    .1
            }
            Conv::Field { names, .. } if !names.is_empty() => {
                let name = value.as_str().context("name required")?;
                names
                    .iter()
                    .find(|(n, _)| *n == name)
                    .with_context(|| format!("unknown value {name}"))?
                    .1
            }
            Conv::Power(_) => bail!("read-only datapoint"),
            Conv::Mode { .. } => bail!("a system mode is written with its power datapoint"),
            Conv::Equals(_)
            | Conv::NonZero
            | Conv::Phase { .. }
            | Conv::Utf16
            | Conv::Static(_)
            | Conv::ScheduleSegments
            | Conv::Faults(_)
            | Conv::Many(_)
            | Conv::Among { .. }
            | Conv::Bits { .. }
            | Conv::Field { .. }
            | Conv::Text => bail!("read-only datapoint"),
            Conv::Template { .. } | Conv::Chars { .. } | Conv::Texts(_) => {
                bail!("written as bytes or text")
            }
            Conv::Thresholds { .. } => bail!("threshold records are written by their properties"),
            Conv::Schedule { .. } | Conv::SchedulePairs | Conv::Triples(_) => {
                bail!("schedule datapoints take text")
            }
            Conv::Lookup(values) | Conv::LookupOr(values, ..) => {
                let name = value.as_str().context("name required")?;
                values
                    .iter()
                    .find(|(n, _)| *n == name)
                    .with_context(|| format!("unknown value {name}"))?
                    .1
            }
        })
    }
}
fn ensure_range(c: i64, d: i64) -> Option<()> {
    (c != d).then_some(())
}

/// JavaScript's `Math.round`: halves round up, also below zero.
fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}
/// The property a [`Number`] datapoint reads from a device value, or `None` for a value that
/// is no reading.
fn number_read(n: &Number, raw: f64) -> Option<f64> {
    let v = if n.signed16 && raw > 32767.0 {
        raw - 65536.0
    } else {
        raw
    };
    if n.skip.is_some_and(|s| v == s as f64)
        || n.valid
            .is_some_and(|(low, high)| v < low as f64 || v > high as f64)
    {
        return None;
    }
    let divisor = match n.above {
        Some((threshold, divisor)) if v > threshold as f64 => divisor,
        _ => n.divisor,
    };
    let mut p = v / divisor + n.offset;
    if n.limit == NUMBER_CLAMP_BOTH {
        p = p.clamp(n.min, n.max);
    }
    if n.decimals >= 0 {
        let f = 10f64.powi(n.decimals.into());
        p = js_round(p * f) / f;
    }
    Some(p)
}
/// The device value a [`Number`] datapoint writes for a property value.
fn number_write(n: &Number, value: f64) -> Result<i64> {
    ensure!(n.above.is_none(), "read-only datapoint");
    let mut p = value;
    match n.step {
        STEP_ROUND => p = js_round(p),
        STEP_WHOLE => ensure!(p.fract() == 0.0, "a whole number is required"),
        _ => {}
    }
    match n.limit {
        NUMBER_REFUSE => ensure!(
            (n.min..=n.max).contains(&p),
            "out of range {}..{}",
            n.min,
            n.max
        ),
        NUMBER_CLAMP | NUMBER_CLAMP_BOTH => p = p.clamp(n.min, n.max),
        _ => {}
    }
    let device = js_round((p - n.offset) * n.divisor);
    ensure!(
        (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&device),
        "out of range"
    );
    Ok(device as i64)
}
/// An unsigned big-endian number of `width` bytes at `offset` (from the end when negative)
/// of a frame at least `min_len` bytes long.
fn field_number(b: &[u8], offset: i8, width: u8, min_len: u8) -> Option<u64> {
    if b.len() < usize::from(min_len) || width > 8 {
        return None;
    }
    let start = if offset < 0 {
        b.len().checked_sub(usize::from(offset.unsigned_abs()))?
    } else {
        usize::from(offset.unsigned_abs())
    };
    let bytes = b.get(start..start + usize::from(width))?;
    Some(bytes.iter().fold(0u64, |a, x| a << 8 | u64::from(*x)))
}
/// The text a [`Conv::Chars`] datapoint reports: a string of four-hexadecimal-digit groups,
/// or the hex of a raw datapoint's bytes. Invalid UTF-8 reads with replacement characters, as
/// upstream's `TextDecoder` does; a group that is no hexadecimal number is no reading.
fn chars_text(encoding: u8, raw: &str) -> Option<String> {
    let bytes = match encoding {
        CHARS_HEX => raw
            .as_bytes()
            .chunks(4)
            .map(|c| {
                std::str::from_utf8(c)
                    .ok()
                    .and_then(|c| u16::from_str_radix(c, 16).ok())
                    // A group above 0xFF keeps its low byte, as a Uint8Array stores it.
                    .map(|v| v.to_be_bytes()[1])
            })
            .collect::<Option<Vec<u8>>>()?,
        _ => hex::decode(raw).ok()?,
    };
    Some(match encoding {
        CHARS_LATIN1 => bytes.iter().map(|b| char::from(*b)).collect(),
        CHARS_PREFIXED if bytes.len() >= 3 && bytes[0] == 0 => {
            let len = usize::from(u16::from_be_bytes([bytes[1], bytes[2]]));
            let end = bytes.len().min(3 + len);
            String::from_utf8_lossy(&bytes[3..end])
                .trim_end_matches('\0')
                .to_owned()
        }
        CHARS_PREFIXED => String::from_utf8_lossy(&bytes)
            .trim_end_matches('\0')
            .to_owned(),
        _ => String::from_utf8_lossy(&bytes).into_owned(),
    })
}
/// The datapoint type and data a [`Conv::Chars`] write sends: the first `max` UTF-16 code units
/// of the text (all when 0), as upstream slices it, in the datapoint's encoding.
fn chars_bytes(encoding: u8, max: u8, text: &str) -> Result<(u8, Vec<u8>)> {
    let text = if max > 0 {
        String::from_utf16_lossy(
            &text
                .encode_utf16()
                .take(usize::from(max))
                .collect::<Vec<_>>(),
        )
    } else {
        text.to_owned()
    };
    Ok(match encoding {
        CHARS_HEX => (
            3,
            text.bytes()
                .map(|b| format!("{b:04x}"))
                .collect::<String>()
                .into_bytes(),
        ),
        CHARS_UTF8 => (0, text.into_bytes()),
        CHARS_LATIN1 => (
            0,
            text.encode_utf16()
                .map(|u| u8::try_from(u).ok().context("only Latin-1 characters fit"))
                .collect::<Result<Vec<_>>>()?,
        ),
        CHARS_PREFIXED => {
            let bytes = text.into_bytes();
            let mut data = vec![0];
            data.extend(u16::try_from(bytes.len())?.to_be_bytes());
            data.extend(bytes);
            (0, data)
        }
        _ => bail!("unknown text encoding {encoding}"),
    })
}

/// Validate a Tuya action and return the generic wire arguments.
pub fn prepare(device: &Device, action: &str, arguments: &Value, sequence: u16) -> Result<Value> {
    prepare_with(device, action, arguments, sequence, &|_| None)
}
/// [`prepare`] with the device's observed values, which a threshold record write keeps for
/// the record properties it does not set.
pub fn prepare_with(
    device: &Device,
    action: &str,
    arguments: &Value,
    sequence: u16,
    observed: &dyn Fn(&str) -> Option<Value>,
) -> Result<Value> {
    let object = arguments
        .as_object()
        .context("arguments must be an object")?;
    match action {
        "tuya.query" => {
            ensure!(object.is_empty(), "tuya.query takes no arguments");
            Ok(json!({"op":"zcl.command","cluster":CLUSTER,"command":0x03,"payload_hex":""}))
        }
        "tuya.set" => {
            ensure!(
                !object.is_empty() && object.len() <= MAX_DATAPOINTS,
                "name 1..{MAX_DATAPOINTS} datapoints"
            );
            let mut payload = sequence.to_be_bytes().to_vec();
            // Threshold record properties, gathered per datapoint.
            let mut records: Vec<(&Datapoint, Map<String, Value>)> = vec![];
            for (name, value) in object {
                if let Some(d) = threshold_datapoint(device, name) {
                    match records.iter_mut().find(|(r, _)| r.dp == d.dp) {
                        Some((_, given)) => {
                            given.insert(name.clone(), value.clone());
                        }
                        None => records.push((d, Map::from_iter([(name.clone(), value.clone())]))),
                    }
                    continue;
                }
                let d = device
                    .named(name)
                    .with_context(|| format!("unknown datapoint {name}"))?;
                ensure!(d.write.is_some(), "{name} is read-only");
                // A thermostat's system mode switches its power datapoint as well: off, or on
                // followed by the mode (an enum).
                if let Conv::Mode { power, modes, .. } = d.conv {
                    let mode = value
                        .as_str()
                        .with_context(|| format!("invalid {name}: a mode name required"))?;
                    let sent = if mode == "off" {
                        None
                    } else {
                        let (_, v) = modes
                            .iter()
                            .find(|(n, _)| *n == mode)
                            .with_context(|| format!("invalid {name}: unknown mode {mode}"))?;
                        Some(u8::try_from(*v).ok().context("invalid mode")?)
                    };
                    payload.extend([power, 1, 0, 1, u8::from(sent.is_some())]);
                    if let Some(v) = sent {
                        payload.extend([d.dp, 4, 0, 1, v]);
                    }
                    continue;
                }
                let (kind, data) = d.wire(value).with_context(|| format!("invalid {name}"))?;
                payload.push(d.dp);
                payload.push(kind);
                payload.extend((data.len() as u16).to_be_bytes());
                payload.extend(data);
            }
            for (d, given) in records {
                let Conv::Thresholds { layout, records } = d.conv else {
                    unreachable!("threshold datapoints only");
                };
                let data = threshold_bytes(layout, records.get(), &given, observed)?;
                payload.push(d.dp);
                payload.push(0);
                payload.extend((data.len() as u16).to_be_bytes());
                payload.extend(data);
            }
            // dataRequest (0x00), or sendData (0x04) where the definition names it.
            Ok(
                json!({"op":"zcl.command","cluster":CLUSTER,"command":device.write_command,"payload_hex":hex::encode(payload)}),
            )
        }
        _ => bail!("unknown Tuya action"),
    }
}

/// Datapoints of a report, response or write payload: `(dp, typed value)`. Each datapoint
/// decodes on its own, as upstream: one with an unknown type or length is skipped, and a
/// truncated tail or one beyond `MAX_DATAPOINTS` ends the frame. A frame without any valid
/// datapoint is an error.
pub fn parse(payload: &[u8]) -> Result<Vec<(u8, Value)>> {
    ensure!(payload.len() >= 2, "short Tuya payload");
    let mut bytes = &payload[2..];
    let (mut out, mut examined, mut invalid) = (vec![], 0, false);
    while !bytes.is_empty() {
        if bytes.len() < 4 || examined == MAX_DATAPOINTS {
            invalid = true;
            break;
        }
        examined += 1;
        let (dp, kind, len) = (
            bytes[0],
            bytes[1],
            u16::from_be_bytes([bytes[2], bytes[3]]) as usize,
        );
        let Some(data) = bytes.get(4..4 + len) else {
            invalid = true;
            break;
        };
        bytes = &bytes[4 + len..];
        let value = match (kind, len) {
            (0, _) => json!(hex::encode(data)),
            (1, 1) => json!(data[0] != 0),
            (2, 4) => json!(i32::from_be_bytes(data.try_into()?)),
            (3, _) => json!(String::from_utf8_lossy(data)),
            (4, 1) => json!(data[0]),
            (5, 1 | 2 | 4) => {
                let mut raw = [0u8; 4];
                raw[4 - len..].copy_from_slice(data);
                json!(u32::from_be_bytes(raw))
            }
            _ => {
                invalid = true;
                continue;
            }
        };
        out.push((dp, value));
    }
    ensure!(!invalid || !out.is_empty(), "invalid Tuya datapoint");
    Ok(out)
}
/// Seconds since 1970 that a device's time synchronization answer counts from: 2000 where
/// its definition sets timeStart "2000". Upstream leaves the request unanswered without a
/// timeStart; zeesm keeps answering those devices, and unknown ones, from 1970 as before so
/// firmware that relies on the answer keeps its clock.
pub fn time_epoch(device: Option<&Device>) -> i64 {
    match device.map(|d| d.time_start) {
        Some(TimeStart::Y2000) => EPOCH_2000,
        _ => 0,
    }
}
/// Time synchronization response payload: length 8, then UTC and local seconds since `epoch`
/// (in seconds since 1970, see `time_epoch`), big endian.
pub fn time_response(utc: i64, offset_seconds: i64, epoch: i64) -> Vec<u8> {
    let utc = utc - epoch;
    let mut payload = vec![8, 0];
    payload.extend((utc as u32).to_be_bytes());
    payload.extend(((utc + offset_seconds) as u32).to_be_bytes());
    payload
}

/// Records of a threshold datapoint: per 4 bytes an id, its state (0 OFF, 1 ON) and its value
/// (u16, big endian) through its transform. Unknown ids, other state values and a truncated
/// record are left out; a repeated record reads its last copy.
fn thresholds(
    records: &'static [(u8, spec::Str, spec::Str, u8)],
    b: &[u8],
) -> Vec<(&'static str, Value)> {
    let mut out: Vec<(&'static str, Value)> = vec![];
    for record in b.as_chunks::<4>().0 {
        let Some(&(_, state, name, transform)) = records.iter().find(|r| r.0 == record[0]) else {
            continue;
        };
        let on = match record[1] {
            0 => Some("OFF"),
            1 => Some("ON"),
            _ => None,
        };
        let value = (!name.is_empty())
            .then(|| threshold_read(transform, u16::from_be_bytes([record[2], record[3]])))
            .flatten();
        let readings = on
            .map(|s| (state.get(), json!(s)))
            .into_iter()
            .chain(value.map(|v| (name.get(), v)));
        for (name, value) in readings {
            out.retain(|(n, _)| *n != name);
            out.push((name, value));
        }
    }
    out
}
/// A threshold record's value through its transform. Upstream converts only values other
/// than zero, so a zero baud rate or data format reads as reported (a format of 0 has no
/// name and is left out).
fn threshold_read(transform: u8, raw: u16) -> Option<Value> {
    Some(match transform {
        THRESHOLD_TENTHS => json!(f64::from(raw) / 10.0),
        THRESHOLD_HALVES => json!(f64::from(raw) / 2.0),
        THRESHOLD_BAUD if raw == 0 => json!(0),
        THRESHOLD_BAUD => json!(
            1200u64
                .checked_shl(u32::from(raw))
                .filter(|v| *v <= u32::MAX.into())?
        ),
        THRESHOLD_FORMAT => json!(DATA_FORMATS.iter().find(|(v, _)| *v == raw)?.1),
        _ => json!(raw),
    })
}
/// The raw value a threshold record property takes, through its transform.
fn threshold_write(transform: u8, value: &Value) -> Result<u16> {
    let raw = match transform {
        THRESHOLD_FORMAT => {
            let name = value.as_str().context("data format name required")?;
            return DATA_FORMATS
                .iter()
                .find(|(_, n)| *n == name)
                .map(|(v, _)| *v)
                .with_context(|| format!("unknown data format {name}"));
        }
        THRESHOLD_BAUD => {
            let baud = value.as_u64().context("baud rate required")?;
            let power = (0..16u32)
                .find(|p| 1200u64 << p == baud)
                .with_context(|| format!("{baud} is not 1200 times a power of two"))?;
            return Ok(power as u16);
        }
        THRESHOLD_TENTHS => value.as_f64().map(|v| v * 10.0),
        THRESHOLD_HALVES => value.as_f64().map(|v| v * 2.0),
        _ => value.as_f64(),
    }
    .filter(|v| v.is_finite())
    .context("number required")?
    .round();
    ensure!((0.0..=65535.0).contains(&raw), "value out of range");
    Ok(raw as u16)
}
/// Schema of a threshold record's value; `first` is the one-byte first record of a
/// one-record write.
fn threshold_schema(transform: u8, first: bool) -> Value {
    match transform {
        THRESHOLD_FORMAT => {
            json!({"type":"string","enum":DATA_FORMATS.iter().map(|(_, n)| *n).collect::<Vec<_>>()})
        }
        THRESHOLD_BAUD => {
            json!({"type":"integer","enum":(0..16u32).map(|p| 1200u64 << p).collect::<Vec<_>>()})
        }
        THRESHOLD_TENTHS => json!({"type":"number","minimum":0,"maximum":6553.5}),
        THRESHOLD_HALVES => json!({"type":"number","minimum":0,"maximum":32767.5}),
        _ if first => json!({"type":"integer","minimum":0,"maximum":255}),
        _ => json!({"type":"integer","minimum":0,"maximum":65535}),
    }
}
/// The schema a write of one property of a datapoint takes: a threshold record's state or
/// value, otherwise the datapoint's own.
pub fn property_write_schema(d: &Datapoint, property: &str) -> Value {
    if let Conv::Thresholds { layout, records } = d.conv {
        for (index, (_, state, value, transform)) in records.iter().enumerate() {
            if *state == property {
                return json!({"type":"string","enum":["ON","OFF"]});
            }
            if !value.is_empty() && *value == property {
                return threshold_schema(*transform, layout == THRESHOLDS_ONE && index == 0);
            }
        }
    }
    d.write_schema()
}
/// The threshold datapoint whose records carry this property.
fn threshold_datapoint(device: &Device, name: &str) -> Option<&'static Datapoint> {
    device.datapoints.get().iter().find(|d| {
        matches!(d.conv, Conv::Thresholds { records, .. }
            if records.iter().any(|(_, state, value, _)| *state == name || (!value.is_empty() && *value == name)))
    })
}
/// Raw data of a threshold datapoint write from the properties set and the observed ones.
/// One-record datapoints (`threshold_2`, `threshold_3`) send the one record set, at its
/// position after zero records and with the first record's value in one byte; the others
/// (`encodeThresholds`) send every record whose state and value are known.
fn threshold_bytes(
    layout: u8,
    records: &'static [(u8, spec::Str, spec::Str, u8)],
    given: &Map<String, Value>,
    observed: &dyn Fn(&str) -> Option<Value>,
) -> Result<Vec<u8>> {
    let value_of = |name: &str| given.get(name).cloned().or_else(|| observed(name));
    let state_of = |name: &str| -> Result<Option<u8>> {
        match value_of(name) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => match v.as_str() {
                Some("ON") => Ok(Some(1)),
                Some("OFF") => Ok(Some(0)),
                _ => bail!("invalid {name}: ON or OFF required"),
            },
        }
    };
    let raw_of = |name: &str, transform: u8| -> Result<Option<u16>> {
        match value_of(name) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => threshold_write(transform, &v)
                .map(Some)
                .with_context(|| format!("invalid {name}")),
        }
    };
    let mut out = vec![];
    if layout == THRESHOLDS_ONE {
        let set = records
            .iter()
            .enumerate()
            .filter(|(_, (_, state, value, _))| {
                given.contains_key(state.get()) || given.contains_key(value.get())
            })
            .collect::<Vec<_>>();
        ensure!(
            set.len() == 1,
            "set the state and value of one alarm at a time"
        );
        let (position, &(id, state, value, transform)) = set[0];
        let on = state_of(&state)?
            .with_context(|| format!("{state} is not known yet; set it together"))?;
        let raw = raw_of(&value, transform)?
            .with_context(|| format!("{value} is not known yet; set it together"))?;
        out.resize(4 * position, 0);
        if position == 0 {
            // Upstream writes the first record's value as one byte.
            let raw = u8::try_from(raw).with_context(|| format!("invalid {value}: 0 to 255"))?;
            out.extend([id, on, 0, raw]);
        } else {
            out.extend([id, on]);
            out.extend(raw.to_be_bytes());
        }
        return Ok(out);
    }
    for &(id, state, value, transform) in records {
        // A record the request sets must be complete; others are sent when known, as upstream
        // sends every record its state holds.
        let set = given.contains_key(state.get()) || given.contains_key(value.get());
        let on = state_of(&state)?;
        let raw = if value.is_empty() {
            Some(0)
        } else {
            raw_of(&value, transform)?
        };
        let (Some(on), Some(raw)) = (on, raw) else {
            ensure!(
                !set,
                "{state} and {} are not both known yet; set them together",
                if value.is_empty() {
                    "its value"
                } else {
                    value.get()
                }
            );
            continue;
        };
        out.extend([id, on]);
        out.extend(raw.to_be_bytes());
    }
    ensure!(!out.is_empty(), "no record has a known state and value");
    Ok(out)
}
fn fault_names(negative_power: bool) -> Vec<&'static str> {
    FAULTS
        .iter()
        .map(|f| {
            if negative_power && *f == "magnetism" {
                NEGATIVE_POWER
            } else {
                *f
            }
        })
        .collect()
}
/// Packed voltage (V), current (A) and power (W) by layout.
fn phase(layout: u8, b: &[u8]) -> Option<[f64; 3]> {
    let be = |range: std::ops::Range<usize>| -> Option<u32> {
        Some(
            b.get(range)?
                .iter()
                .fold(0u32, |n, x| n << 8 | u32::from(*x)),
        )
    };
    Some(match layout {
        // Voltage u16, current and power u16 (low bytes of 3-byte fields).
        2 => [
            f64::from(be(0..2)?) / 10.0,
            f64::from(be(3..5)?) / 1000.0,
            f64::from(be(6..8)?),
        ],
        // Voltage u16, current u24, power u24 with an offset encoding negative power.
        6 => {
            let mut power = i64::from(be(5..8)?);
            if power >= 0x80_0000 {
                power -= 0x99_999a;
            }
            [
                f64::from(be(0..2)?) / 10.0,
                f64::from(be(2..5)?) / 1000.0,
                power as f64,
            ]
        }
        3 | 4 => [
            f64::from(be(0..2)?) / 10.0,
            f64::from(be(2..5)?) / 1000.0,
            f64::from(be(5..8)?),
        ],
        5 => [
            f64::from(be(2..4)?) / 10.0,
            f64::from(be(5..7)?) / 1000.0,
            f64::from(be(8..10)?),
        ],
        _ => return None,
    })
}
fn schedule_text(b: &[u8], transitions: u8, checked: bool) -> Option<Value> {
    let text = (0..transitions as usize)
        .map(|i| {
            let t = b.get(1 + 4 * i..5 + 4 * i)?;
            if checked && (t[0] > 23 || t[1] > 59) {
                return None;
            }
            let tenths = u16::from_be_bytes([t[2], t[3]]);
            Some(format!(
                "{:02}:{:02}/{}.{}",
                t[0],
                t[1],
                tenths / 10,
                tenths % 10
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(json!(text.join(" ")))
}
/// The TRV603-WZ day schedule: "HH:MM/T.T" per (time, temperature) byte pair after the
/// metadata byte and the byte count.
fn pairs_text(b: &[u8]) -> Option<Value> {
    let count = usize::from(*b.get(1)?);
    let pairs = b.get(2..2 + count)?;
    if count % 2 != 0 {
        return None;
    }
    let text = pairs
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| {
            let (hour, minutes) = (p[0] / 10, (p[0] % 10) * 10);
            format!(
                "{hour:02}:{minutes:02}/{}.{}",
                p[1] / 2,
                if p[1] % 2 == 1 { 5 } else { 0 }
            )
        })
        .collect::<Vec<_>>();
    Some(json!(text.join(" ")))
}
fn pairs_bytes(text: &str) -> Result<Vec<u8>> {
    let parts = text.split_whitespace().collect::<Vec<_>>();
    ensure!(
        (1..=MAX_PAIRS).contains(&parts.len()),
        "1 to {MAX_PAIRS} transitions required"
    );
    // The metadata byte upstream keeps as the device reports it.
    let mut out = vec![7, (parts.len() * 2) as u8];
    for part in parts {
        let (time, temperature) = part.split_once('/').context("expected HH:MM/temperature")?;
        let (hour, minute) = time.split_once(':').context("expected HH:MM")?;
        let (hour, minute): (u8, u8) = (hour.parse()?, minute.parse()?);
        let halves = (temperature.parse::<f64>()? * 2.0).round();
        ensure!(
            hour < 24 && minute < 60 && minute % 10 == 0 && (0.0..=255.0).contains(&halves),
            "invalid transition {part}: whole 10 minutes and half degrees required"
        );
        out.extend([hour * 10 + minute / 10, halves as u8]);
    }
    Ok(out)
}
/// A day of up to ten periods: "HH:MM/T" per period end and temperature, ending with the
/// period that ends at 24:00.
/// Schedule triples (hour, minute, half degrees) as "HH:MM/T …", from the first `count`
/// triples; a partial triple is no reading.
fn triples_text(b: &[u8], count: u8) -> Option<Value> {
    let b = &b[..b.len().min(usize::from(count) * 3)];
    if !b.len().is_multiple_of(3) {
        return None;
    }
    Some(json!(
        b.as_chunks::<3>()
            .0
            .iter()
            .map(|t| format!("{:02}:{:02}/{}", t[0], t[1], halves(t[2])))
            .collect::<Vec<_>>()
            .join(" ")
    ))
}
/// Half degrees as upstream prints `value / 2`: whole numbers without a fraction.
fn halves(v: u8) -> String {
    if v.is_multiple_of(2) {
        (v / 2).to_string()
    } else {
        format!("{}.5", v / 2)
    }
}
/// Exactly `count` "HH:MM/T" transitions (hours 00-23, minutes 00-59, temperatures 0-39.5 in
/// half degrees) as schedule triples.
fn triples_bytes(text: &str, count: u8) -> Result<Vec<u8>> {
    let transitions = text.split_whitespace().collect::<Vec<_>>();
    ensure!(
        transitions.len() == usize::from(count),
        "{count} transitions HH:MM/temperature required"
    );
    let mut out = Vec::with_capacity(transitions.len() * 3);
    for t in transitions {
        let invalid = || format!("invalid transition {t}: HH:MM/temperature required");
        let (time, temperature) = t.split_once('/').with_context(invalid)?;
        let (hour, minute) = time.split_once(':').with_context(invalid)?;
        let two = |s: &str, max: u8| {
            (s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()))
                .then(|| s.parse::<u8>().ok())
                .flatten()
                .filter(|v| *v <= max)
        };
        let (whole, half) = match temperature.split_once('.') {
            Some((whole, "5")) => (whole, 1),
            Some((whole, "0")) | Some((whole, "")) => (whole, 0),
            Some(_) => bail!(invalid()),
            None => (temperature, 0),
        };
        let degrees = (matches!(whole.len(), 1 | 2) && whole.bytes().all(|b| b.is_ascii_digit()))
            .then(|| whole.parse::<u8>().ok())
            .flatten()
            .filter(|v| *v <= 39)
            .with_context(invalid)?;
        out.extend([
            two(hour, 23).with_context(invalid)?,
            two(minute, 59).with_context(invalid)?,
            degrees * 2 + half,
        ]);
    }
    Ok(out)
}
fn segments_text(b: &[u8]) -> Option<Value> {
    let mut text = vec![];
    for period in b.as_chunks::<3>().0.iter().take(10) {
        let minutes = u32::from(period[0]) * 10;
        let tenths = u16::from_be_bytes([period[1], period[2]]);
        let (hours, minutes) = (minutes / 60, minutes % 60);
        if hours > 24 {
            return None;
        }
        // Upstream prints the temperature as a number: 20, 21.5.
        text.push(format!(
            "{hours:02}:{minutes:02}/{}",
            f64::from(tenths) / 10.0
        ));
        if hours == 24 {
            break;
        }
    }
    (!text.is_empty()).then(|| json!(text.join(" ")))
}
fn schedule_bytes(text: &str, day: u8, transitions: u8) -> Result<Vec<u8>> {
    let parts = text.split_whitespace().collect::<Vec<_>>();
    ensure!(
        parts.len() == transitions as usize,
        "expected {transitions} transitions"
    );
    let mut out = vec![day];
    for part in parts {
        let (time, temperature) = part.split_once('/').context("expected HH:MM/temperature")?;
        let (hour, minute) = time.split_once(':').context("expected HH:MM")?;
        let (hour, minute): (u8, u8) = (hour.parse()?, minute.parse()?);
        let tenths = (temperature.parse::<f64>()? * 10.0).floor();
        ensure!(
            hour <= 24 && minute <= 60 && (50.0..=350.0).contains(&tenths),
            "invalid transition {part}"
        );
        out.extend([hour, minute]);
        out.extend((tenths as u16).to_be_bytes());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_table_is_sorted_and_internally_consistent() {
        assert!(spec::DEVICES.windows(2).all(|w| w[0].key < w[1].key));
        // Sorted by names; a name pair lists its fingerprints highest priority first.
        assert!(spec::FINGERPRINTS.windows(2).all(|w| {
            let (a, b) = (&w[0], &w[1]);
            (a.manufacturer, a.model) < (b.manufacturer, b.model)
                || ((a.manufacturer, a.model) == (b.manufacturer, b.model)
                    && a.priority >= b.priority)
        }));
        assert!(spec::FINGERPRINTS.iter().all(|f| {
            usize::from(f.device) < spec::DEVICES.len() || f.device == OTHER_DEFINITION
        }));
        assert!(spec::ZIGBEE_MODELS.windows(2).all(|w| w[0].0 < w[1].0));
        for d in &spec::DEVICES {
            assert!(by_capability(&d.capability_id()).is_some_and(|x| x.key == d.key));
            assert!(
                d.datapoints.windows(2).all(|w| w[0].dp < w[1].dp),
                "{}",
                d.key
            );
            for a in d.write_aliases {
                assert!(a.write.is_some(), "{} {}", d.key, a.name);
            }
            for p in d.datapoints.iter().chain(d.write_aliases) {
                assert!(!matches!(p.conv, Conv::Equals(_) | Conv::Static(_)) || p.write.is_none());
                // A shared property has one writer and reads one kind of value.
                let sources = d.sources(p.name.get()).collect::<Vec<_>>();
                let writers = sources.iter().filter(|s| s.write.is_some()).count()
                    + d.write_aliases
                        .iter()
                        .filter(|a| a.name == p.name && a.write.is_some())
                        .count();
                assert!(writers <= 1, "{} {}", d.key, p.name);
            }
            for p in d.readers() {
                assert!(
                    d.sources(p.name.get())
                        .all(|s| s.names().is_empty() == p.names().is_empty()),
                    "{} {}",
                    d.key,
                    p.name
                );
            }
            for p in d.datapoints {
                // Properties read from one datapoint carry it and are written elsewhere.
                if let Conv::Many(entries) = p.conv {
                    assert!(!entries.is_empty(), "{} {}", d.key, p.name);
                    for e in entries {
                        assert!(e.dp == p.dp && e.write.is_none(), "{} {}", d.key, e.name);
                        assert!(!matches!(e.conv, Conv::Many(_)), "{} {}", d.key, e.name);
                    }
                }
            }
            for p in d.datapoints.iter().chain(d.write_aliases) {
                match p.conv {
                    Conv::Number(n) => {
                        let n = &n[0];
                        assert!(n.min <= n.max && n.divisor != 0.0, "{} {}", d.key, p.name);
                        assert!(
                            n.above.is_none() || p.write.is_none(),
                            "{} {}",
                            d.key,
                            p.name
                        );
                    }
                    // Write-only datapoints decode nothing and are written as bytes.
                    Conv::Template { min, max, .. } => {
                        assert!(
                            min <= max && matches!(p.write, Some(Wire::Raw)),
                            "{}",
                            d.key
                        );
                    }
                    Conv::Chars { encoding, .. } => assert!(
                        match p.write {
                            None => true,
                            Some(Wire::String) => encoding == CHARS_HEX,
                            Some(Wire::Raw) => encoding != CHARS_HEX,
                            Some(_) => false,
                        },
                        "{} {}",
                        d.key,
                        p.name
                    ),
                    // A system mode is written with its power datapoint, which reads it too.
                    Conv::Mode { power, .. } => assert!(
                        d.datapoints
                            .iter()
                            .any(|x| x.dp == power && matches!(x.conv, Conv::Power(_)))
                            && matches!(p.write, None | Some(Wire::Enum)),
                        "{} {}",
                        d.key,
                        p.name
                    ),
                    Conv::Field {
                        offset,
                        width,
                        names,
                        ..
                    } if p.write.is_some() => assert!(
                        offset == 0
                            && width == 1
                            && !names.is_empty()
                            && matches!(p.write, Some(Wire::Raw)),
                        "{} {}",
                        d.key,
                        p.name
                    ),
                    Conv::Triples(count) => assert!(
                        count > 0 && matches!(p.write, None | Some(Wire::Raw)),
                        "{} {}",
                        d.key,
                        p.name
                    ),
                    Conv::Texts(_) => assert!(
                        matches!(p.write, None | Some(Wire::String)),
                        "{} {}",
                        d.key,
                        p.name
                    ),
                    _ => {}
                }
            }
        }
        // A name pair with one unconditional fingerprint selects its definition.
        let f = spec::FINGERPRINTS
            .iter()
            .find(|f| {
                f.device != OTHER_DEFINITION
                    && spec::FINGERPRINTS
                        .iter()
                        .filter(|g| (g.manufacturer, g.model) == (f.manufacturer, f.model))
                        .count()
                        == 1
            })
            .unwrap();
        assert!(std::ptr::eq(
            device(f.manufacturer.get(), f.model.get()).unwrap(),
            &spec::DEVICES[usize::from(f.device)]
        ));
    }

    #[test]
    fn frames_parse_and_writes_encode_typed_datapoints() {
        // seq 0x0102; dp 1 bool true; dp 2 value -25; dp 3 enum 2; dp 4 bitmap16 0x0101.
        let frame = [
            1, 2, 1, 1, 0, 1, 1, 2, 2, 0, 4, 0xff, 0xff, 0xff, 0xe7, 3, 4, 0, 1, 2, 4, 5, 0, 2, 1,
            1,
        ];
        let parsed = parse(&frame).unwrap();
        assert_eq!(
            parsed,
            [
                (1, json!(true)),
                (2, json!(-25)),
                (3, json!(2)),
                (4, json!(257))
            ]
        );
        assert!(parse(&[0, 1, 1, 1, 0, 2, 1]).is_err());
        let device = spec::DEVICES
            .iter()
            .find(|d| {
                d.datapoints
                    .iter()
                    .any(|p| matches!(p.conv, Conv::Scale(f) if f == 10.0) && p.write.is_some())
                    && d.datapoints.iter().any(|p| {
                        matches!(p.conv, Conv::Lookup(_)) && matches!(p.write, Some(Wire::Enum))
                    })
            })
            .unwrap();
        let scaled = device
            .datapoints
            .iter()
            .find(|p| matches!(p.conv, Conv::Scale(f) if f == 10.0) && p.write.is_some())
            .unwrap();
        let wire = prepare(device, "tuya.set", &json!({scaled.name: 21.5}), 7).unwrap();
        let bytes = hex::decode(wire["payload_hex"].as_str().unwrap()).unwrap();
        assert_eq!(bytes[..3], [0, 7, scaled.dp]);
        assert_eq!(bytes[3..], [2, 0, 4, 0, 0, 0, 215]);
        assert_eq!(scaled.decode(&json!(215)), Some(json!(21.5)));
        let lookup = device
            .datapoints
            .iter()
            .find(|p| matches!(p.conv, Conv::Lookup(_)) && matches!(p.write, Some(Wire::Enum)))
            .unwrap();
        let Conv::Lookup(values) = lookup.conv else {
            unreachable!()
        };
        let wire = prepare(device, "tuya.set", &json!({lookup.name: values[0].0}), 8).unwrap();
        let bytes = hex::decode(wire["payload_hex"].as_str().unwrap()).unwrap();
        assert_eq!(bytes[3..], [4, 0, 1, values[0].1 as u8]);
        assert!(prepare(device, "tuya.set", &json!({lookup.name: "nope"}), 9).is_err());
        assert!(prepare(device, "tuya.set", &json!({"missing": 1}), 9).is_err());
        assert_eq!(time_response(0x0102_0304, 3600, 0)[..6], [8, 0, 1, 2, 3, 4]);
        // Captured negative power sample: [9,38,0,0,146,153,153,134] is 234.2 V, 0.146 A, -20 W.
        assert_eq!(
            phase(6, &[9, 38, 0, 0, 146, 153, 153, 134]),
            Some([234.2, 0.146, -20.0])
        );
        let schedule = schedule_bytes("06:00/21.5 08:00/17.0 18:00/21.0 22:30/16.5", 3, 4).unwrap();
        assert_eq!(schedule[..5], [3, 6, 0, 0, 215]);
        assert_eq!(
            schedule_text(&schedule, 4, false),
            Some(json!("06:00/21.5 08:00/17.0 18:00/21.0 22:30/16.5"))
        );
        assert!(schedule_bytes("06:00/21.5", 0, 4).is_err());
        assert!(schedule_bytes("06:00/99 08:00/17 18:00/21 22:30/16.5", 0, 4).is_err());
    }

    #[test]
    fn shared_properties_and_lookup_fallbacks_follow_the_imported_definitions() {
        let model = |m: &str| spec::DEVICES.iter().find(|d| d.model == m).unwrap();
        // Six buttons report one action, each on its own datapoint.
        let switch = model("TO-6 W/B");
        assert_eq!(switch.sources("action").count(), 6);
        assert_eq!(
            switch.datapoint(4).unwrap().decode(&json!(0)),
            Some(json!("scene_4"))
        );
        let capability = switch.capability();
        let action = &capability["properties"]["action"];
        assert_eq!(
            action["enum"],
            json!([
                "scene_1", "scene_2", "scene_3", "scene_4", "scene_5", "scene_6"
            ])
        );
        assert_eq!(action["access"], "read");
        // A curtain reports position on two datapoints; writes use the first upstream entry
        // (dp 9) although dp 8 sorts first.
        let curtain = model("GM25TEQ-TYZ-2/25");
        assert_eq!(
            curtain
                .sources("position")
                .map(|d| d.dp)
                .collect::<Vec<_>>(),
            [8, 9]
        );
        assert_eq!(curtain.named("position").unwrap().dp, 9);
        assert_eq!(
            curtain.datapoint(8).unwrap().decode(&json!(25)),
            Some(json!(75.0))
        );
        let wire = prepare(curtain, "tuya.set", &json!({"position": 30}), 1).unwrap();
        let bytes = hex::decode(wire["payload_hex"].as_str().unwrap()).unwrap();
        assert_eq!(bytes, [0, 1, 9, 2, 0, 4, 0, 0, 0, 70]);
        assert_eq!(
            curtain.capability()["properties"]["position"]["access"],
            "read_write"
        );
        // Unlisted values read as the lookup's fallback, which is not writable unless listed.
        let thermostat = model("EONE");
        let running = thermostat.named("running_state").unwrap();
        for (raw, name) in [(1, "heat"), (3, "cool"), (0, "idle"), (2, "idle")] {
            assert_eq!(running.decode(&json!(raw)), Some(json!(name)));
        }
        let capability = thermostat.capability();
        let properties = &capability["properties"];
        assert_eq!(
            properties["running_state"]["enum"],
            json!(["heat", "cool", "idle"])
        );
        let preset = thermostat.named("preset").unwrap();
        assert_eq!(preset.decode(&json!(9)), Some(json!("manual")));
        assert_eq!(preset.encode(&json!("frost")).unwrap(), 5);
        let set = &capability["commands"]["tuya.set"]["arguments"]["properties"];
        assert!(set.get("running_state").is_none());
        assert_eq!(set["preset"]["enum"], properties["preset"]["enum"]);
        let fan = model("TS0601_fan_5_levels_and_light_switch");
        assert_eq!(
            fan.named("speed").unwrap().decode(&json!(7)),
            Some(json!("5"))
        );
    }

    #[test]
    fn writes_use_the_definition_send_command() {
        let model = |m: &str| spec::DEVICES.iter().find(|d| d.model == m).unwrap();
        // meta.tuyaSendCommand "sendData" writes with command 0x04.
        let presence = model("TS0225_EKAZA");
        assert_eq!(presence.write_command, 0x04);
        let wire = prepare(presence, "tuya.set", &json!({"presence_delay": 5}), 3).unwrap();
        assert_eq!(wire["command"], 0x04);
        let bytes = hex::decode(wire["payload_hex"].as_str().unwrap()).unwrap();
        assert_eq!(bytes, [0, 3, 101, 2, 0, 4, 0, 0, 0, 5]);
        // Other definitions use dataRequest (0x00).
        let curtain = model("GM25TEQ-TYZ-2/25");
        let wire = prepare(curtain, "tuya.set", &json!({"position": 30}), 1).unwrap();
        assert_eq!(wire["command"], 0x00);
        let send_data = spec::DEVICES
            .iter()
            .filter(|d| d.write_command == 0x04)
            .count();
        // Ten definitions write with sendData, the Fantem ZB006-X and Mumubiz TYZGTH1CH-D1RF
        // among them.
        assert_eq!(send_data, 10);
        assert!(
            spec::DEVICES
                .iter()
                .all(|d| matches!(d.write_command, 0x00 | 0x04))
        );
    }

    #[test]
    fn static_datapoints_read_their_fixed_value() {
        let keypad = spec::DEVICES.iter().find(|d| d.model == "07505L").unwrap();
        let arm_away = keypad.datapoint(27).unwrap();
        assert!(matches!(arm_away.conv, Conv::Static(s) if s == "arm_away"));
        // Any reported value reads as the fixed value.
        for raw in [json!(0), json!(1), json!(true), json!("00")] {
            assert_eq!(arm_away.decode(&raw), Some(json!("arm_away")));
        }
        let capability = keypad.capability();
        let action = &capability["properties"]["action"];
        assert_eq!(
            action["enum"],
            json!(["disarm", "arm_away", "arm_home", "sos"])
        );
        assert_eq!(action["access"], "read");
        assert!(arm_away.encode(&json!("arm_away")).is_err());
        assert!(prepare(keypad, "tuya.set", &json!({"action": "sos"}), 1).is_err());
    }

    #[test]
    fn time_answers_count_from_the_definition_epoch() {
        let start = |s: TimeStart| spec::DEVICES.iter().find(|d| d.time_start == s).unwrap();
        assert_eq!(time_epoch(Some(start(TimeStart::Y2000))), EPOCH_2000);
        // timeStart "1970", no timeStart (upstream: no answer) and unknown devices keep the
        // 1970 answer.
        assert_eq!(time_epoch(Some(start(TimeStart::Y1970))), 0);
        assert_eq!(time_epoch(Some(start(TimeStart::Unset))), 0);
        assert_eq!(time_epoch(None), 0);
        let utc = EPOCH_2000 + 0x0102_0304;
        assert_eq!(
            time_response(utc, 3600, EPOCH_2000),
            [8, 0, 1, 2, 3, 4, 1, 2, 0x11, 0x14]
        );
        assert_eq!(time_response(utc, 0, 0)[2..6], (utc as u32).to_be_bytes());
    }

    #[test]
    fn range_reads_round_to_an_integer() {
        // Table strings are ranges in the table's text: reuse its "brightness".
        let brightness = spec::DEVICES
            .iter()
            .flat_map(|d| d.datapoints)
            .find(|p| p.name == "brightness")
            .unwrap()
            .name;
        let d = Datapoint {
            dp: 1,
            name: brightness,
            conv: Conv::Range([0, 254, 0, 1000]),
            write: Some(Wire::Value),
            unit: Str::new(0, 0),
        };
        // Device values 500, 215, 2 and 1 map to 127.0, 54.61, 0.508 and 0.254.
        assert_eq!(d.decode(&json!(500)), Some(json!(127)));
        assert_eq!(d.decode(&json!(215)), Some(json!(55)));
        assert_eq!(d.decode(&json!(2)), Some(json!(1)));
        assert_eq!(d.decode(&json!(1)), Some(json!(0)));
        assert_eq!(d.encode(&json!(127)).unwrap(), 500);
    }

    #[test]
    fn malformed_datapoints_are_skipped_and_the_rest_decoded() {
        // seq; dp 1 bool true; dp 2 value of 2 bytes (invalid length); dp 3 of unknown type 9;
        // dp 4 enum 2.
        let frame = [
            0, 1, 1, 1, 0, 1, 1, 2, 2, 0, 2, 0, 5, 3, 9, 0, 1, 7, 4, 4, 0, 1, 2,
        ];
        assert_eq!(parse(&frame).unwrap(), [(1, json!(true)), (4, json!(2))]);
        // A truncated tail ends the frame; earlier datapoints are kept.
        let truncated = [0, 1, 1, 1, 0, 1, 1, 2, 2, 0, 4, 0, 0];
        assert_eq!(parse(&truncated).unwrap(), [(1, json!(true))]);
        let short_header = [0, 1, 1, 1, 0, 1, 1, 2, 2];
        assert_eq!(parse(&short_header).unwrap(), [(1, json!(true))]);
        // Without any valid datapoint the frame is an error.
        assert!(parse(&[0, 1, 3, 9, 0, 1, 7]).is_err());
        assert!(parse(&[0]).is_err());
        assert!(parse(&[0, 1]).unwrap().is_empty());
        // At most MAX_DATAPOINTS datapoints are read from one frame.
        let mut long = vec![0u8, 1];
        for dp in 0..40 {
            long.extend([dp, 4, 0, 1, dp]);
        }
        let parsed = parse(&long).unwrap();
        assert_eq!(parsed.len(), MAX_DATAPOINTS);
        assert_eq!(parsed[31], (31, json!(31)));
    }

    #[test]
    fn raw_writes_take_the_type_of_the_exposed_value() {
        // A text expose writes a string datapoint.
        let switch = spec::DEVICES
            .iter()
            .find(|d| d.model == "MH03-1Z-OLED")
            .unwrap();
        let name = switch.named("sw1_name").unwrap();
        assert!(matches!(name.conv, Conv::Raw));
        assert!(matches!(name.write, Some(Wire::String)));
        assert_eq!(name.schema(), json!({"type":"string"}));
        let wire = prepare(switch, "tuya.set", &json!({"sw1_name": "Hall"}), 2).unwrap();
        let bytes = hex::decode(wire["payload_hex"].as_str().unwrap()).unwrap();
        assert_eq!(bytes, [0, 2, 106, 3, 0, 4, b'H', b'a', b'l', b'l']);
        assert!(prepare(switch, "tuya.set", &json!({"sw1_name": 5}), 2).is_err());
        let long = "x".repeat(MAX_TEXT + 1);
        assert!(prepare(switch, "tuya.set", &json!({"sw1_name": long}), 2).is_err());
        assert_eq!(parse(&bytes).unwrap(), [(106, json!("Hall"))]);
        assert_eq!(name.decode(&json!("Hall")), Some(json!("Hall")));
        // A true/false binary expose writes a bool datapoint.
        let flag = spec::DEVICES
            .iter()
            .flat_map(|d| d.datapoints)
            .find(|d| matches!(d.conv, Conv::Raw) && matches!(d.write, Some(Wire::Bool)))
            .unwrap();
        assert_eq!(flag.wire(&json!(true)).unwrap(), (1, vec![1]));
        assert_eq!(flag.schema(), json!({"type":"boolean"}));
    }

    fn model(m: &str) -> &'static Device {
        spec::DEVICES.iter().find(|d| d.model == m).unwrap()
    }

    #[test]
    fn thermostat_system_mode_reads_power_and_mode_together() {
        let thermostat = model("E40");
        let power = thermostat.datapoint(1).unwrap();
        let mode = thermostat.datapoint(2).unwrap();
        // The device's last readings, as the gateway keeps them.
        let mut kept: std::collections::BTreeMap<&str, Value> = Default::default();
        let read =
            |d: &Datapoint, raw: Value, kept: &mut std::collections::BTreeMap<&str, Value>| {
                let decoded = d.decode_all_with(&raw, &|p| kept.get(p).cloned());
                for (property, value) in &decoded {
                    kept.insert(property, value.clone());
                }
                decoded
            };
        // Before any mode report a power on reads the default.
        assert_eq!(
            read(power, json!(true), &mut kept),
            [("system_mode", json!("heat"))]
        );
        assert_eq!(
            read(mode, json!(1), &mut kept),
            [
                ("system_mode_device", json!("cool")),
                ("system_mode", json!("cool"))
            ]
        );
        assert_eq!(
            read(power, json!(false), &mut kept),
            [("system_mode", json!("off"))]
        );
        // A mode reported while off is kept for the next power on; the mode stays off.
        assert_eq!(
            read(mode, json!(0), &mut kept),
            [
                ("system_mode_device", json!("heat")),
                ("system_mode", json!("off"))
            ]
        );
        assert_eq!(
            read(power, json!(true), &mut kept),
            [("system_mode", json!("heat"))]
        );
        // An unlisted mode reads as the fallback and leaves the kept mode as it was.
        assert_eq!(
            read(mode, json!(7), &mut kept),
            [("system_mode", json!("heat"))]
        );
        assert_eq!(kept["system_mode_device"], json!("heat"));
        // A mode switches the power on before the mode; "off" switches it off alone.
        let sent = |value: &str| {
            let wire = prepare(thermostat, "tuya.set", &json!({"system_mode": value}), 1).unwrap();
            hex::decode(wire["payload_hex"].as_str().unwrap()).unwrap()
        };
        assert_eq!(sent("cool"), [0, 1, 1, 1, 0, 1, 1, 2, 4, 0, 1, 1]);
        assert_eq!(sent("off"), [0, 1, 1, 1, 0, 1, 0]);
        assert!(prepare(thermostat, "tuya.set", &json!({"system_mode": "dry"}), 1).is_err());
        assert!(
            prepare(
                thermostat,
                "tuya.set",
                &json!({"system_mode_device": "heat"}),
                1
            )
            .is_err()
        );
        let capability = thermostat.capability();
        let properties = &capability["properties"];
        assert_eq!(
            properties["system_mode"]["enum"],
            json!(["off", "heat", "cool"])
        );
        assert_eq!(properties["system_mode"]["access"], "read_write");
        assert_eq!(properties["system_mode_device"]["access"], "read");
        assert_eq!(
            capability["commands"]["tuya.set"]["arguments"]["properties"]["system_mode"]["enum"],
            json!(["off", "heat", "cool"])
        );
        // Without a fallback an unlisted mode is no reading (TYBAC-006 cools by default).
        let cooler = model("TYBAC-006");
        assert_eq!(
            cooler.datapoint(1).unwrap().decode(&json!(true)),
            Some(json!("cool"))
        );
        assert!(
            cooler
                .datapoint(2)
                .unwrap()
                .decode_all_with(&json!(9), &|_| None)
                .is_empty()
        );
    }

    #[test]
    fn schedule_triples_read_and_write_twelve_transitions() {
        let thermostat = model("ST001");
        let schedule = thermostat.datapoint(101).unwrap();
        let mut bytes = vec![];
        for i in 0..12u8 {
            bytes.extend([6 + i, 30, 41 + i]);
        }
        let text = "06:30/20.5 07:30/21 08:30/21.5 09:30/22 10:30/22.5 11:30/23 12:30/23.5 13:30/24 \
                    14:30/24.5 15:30/25 16:30/25.5 17:30/26";
        assert_eq!(
            schedule.decode_all(&json!(hex::encode(&bytes))),
            [("schedule", json!(text)), ("schedule_text", json!(text))]
        );
        // Bytes beyond twelve transitions are not read; a partial transition is no reading.
        let mut longer = bytes.clone();
        longer.extend([1, 2, 3]);
        assert_eq!(
            schedule.decode_all(&json!(hex::encode(&longer)))[0].1,
            json!(text)
        );
        assert!(schedule.decode_all(&json!("0102")).is_empty());
        let wire = prepare(thermostat, "tuya.set", &json!({"schedule_text": text}), 1).unwrap();
        let sent = hex::decode(wire["payload_hex"].as_str().unwrap()).unwrap();
        assert_eq!(sent[..6], [0, 1, 101, 0, 0, 36]);
        assert_eq!(sent[6..], bytes[..]);
        for wrong in [
            "06:30/20.5".to_owned(),
            text.replace("06:30", "24:00"),
            text.replace("20.5", "20.7"),
            text.replace("20.5", "40"),
            text.replace("06:30", "6:30"),
        ] {
            assert!(
                prepare(thermostat, "tuya.set", &json!({"schedule_text": wrong}), 1).is_err(),
                "{wrong}"
            );
        }
        // The preset is a Boolean: manual on, auto off.
        let wire = prepare(thermostat, "tuya.set", &json!({"preset": "auto"}), 1).unwrap();
        assert_eq!(wire["payload_hex"], "00016701000100");
    }

    #[test]
    fn named_bytes_read_and_write_one_raw_byte() {
        let thermostat = model("HY607W-3A");
        let mode = thermostat.named("mode_state").unwrap();
        assert_eq!(mode.decode(&json!("03")), Some(json!("temp_override")));
        assert_eq!(mode.decode(&json!("0100")), Some(json!("auto")));
        assert_eq!(mode.decode(&json!(0)), Some(json!("manual")));
        assert_eq!(mode.decode(&json!("02")), None);
        assert_eq!(mode.wire(&json!("auto")).unwrap(), (0, vec![1]));
        assert!(mode.wire(&json!("boost")).is_err());
    }

    #[test]
    fn fingerprint_priority_and_identity_select_the_definition() {
        let breaker = |identity: &Identity| {
            matching("_TZE204_wbhaespm", "TS0601", identity)
                .unwrap()
                .model
        };
        // Names alone match the plain fingerprint.
        assert_eq!(
            device("_TZE204_wbhaespm", "TS0601").unwrap().model,
            "STB3L-125-ZJ"
        );
        // The priority 1 fingerprint also needs application version 74, hardware version 1
        // and the endpoint layout; the Green Power endpoint 242 it lists is not compared.
        let endpoint = crate::radio::Endpoint {
            id: 1,
            profile_id: Some(0x0104),
            device_id: Some(0x0051),
            device_version: Some(1),
            input_clusters: vec![0x0000, 0x0004, 0x0005, 0xef00],
            output_clusters: vec![0x000a, 0x0019],
        };
        let endpoints = [endpoint.clone()];
        let full = Identity {
            application_version: Some(74),
            hardware_version: Some(1),
            endpoints: &endpoints,
        };
        assert_eq!(breaker(&full), "ZXB3-125");
        for identity in [
            Identity {
                application_version: Some(73),
                ..full
            },
            Identity {
                hardware_version: None,
                ..full
            },
            Identity {
                endpoints: &[],
                ..full
            },
        ] {
            assert_eq!(breaker(&identity), "STB3L-125-ZJ");
        }
        let other_clusters = [crate::radio::Endpoint {
            input_clusters: vec![0x0000, 0xef00],
            ..endpoint.clone()
        }];
        assert_eq!(
            breaker(&Identity {
                endpoints: &other_clusters,
                ..full
            }),
            "STB3L-125-ZJ"
        );
        assert!(needs_hardware_version("_TZE204_wbhaespm", "TS0601"));
        assert!(!needs_hardware_version("_TZE200_wbhaespm", "TS0601"));
        // An interviewed descriptor carries the versions as Basic interview facts.
        let descriptor: crate::radio::Descriptor = serde_json::from_value(json!({
            "ieee": "0x00124b0000000001",
            "manufacturer": "_TZE204_wbhaespm",
            "model": "TS0601",
            "endpoint": 1,
            "clusters": [0x0000, 0x0004, 0x0005, 0xef00],
            "profile_id": 0x0104,
            "device_id": 0x0051,
            "device_version": 1,
            "output_clusters": [0x000a, 0x0019],
            "interview_attributes": [
                {"endpoint": 1, "cluster": 0, "attribute": 1, "data_type": 0x20, "value": 74},
                {"endpoint": 1, "cluster": 0, "attribute": 3, "data_type": 0x20, "value": 1}
            ]
        }))
        .unwrap();
        assert!(descriptor.validate());
        assert_eq!(device_for(&descriptor).unwrap().model, "ZXB3-125");
        let mut older = descriptor.clone();
        older.interview_attributes[0].value = 70;
        assert_eq!(device_for(&older).unwrap().model, "STB3L-125-ZJ");
        // Without a matching fingerprint the zigbeeModel list selects; a fingerprint of a
        // definition without imported datapoints wins over it.
        assert_eq!(device("_TZ3000_unknown", "TS0049").unwrap().model, "TS0049");
        assert!(device("_TZ3000_cjfmu5he", "TS0049").is_none());
        assert_eq!(device("AOYAN  ", "AY-302Z").unwrap().model, "CS-201Z");
    }

    #[test]
    fn whitelabel_names_are_not_fingerprints() {
        // Whitelabel-only manufacturer names select nothing; the real fingerprints still do.
        assert!(device("_TZ3218_o1slgs0r", "TS011F").is_none());
        assert!(device("_TZE204_drs6j6m5", "TS0601").is_none());
        assert_eq!(
            device("_TZE200_drs6j6m5", "TS0601").unwrap().model,
            "TS0601_light"
        );
    }

    #[test]
    fn write_aliases_write_the_datapoint_and_never_decode_it() {
        // ZHT-002: dp 1 reads state; system_mode writes dp 1 (bool) and reads dp 2.
        let thermostat = model("ZHT-002");
        assert_eq!(thermostat.datapoint(1).unwrap().name, "state");
        let writer = thermostat.named("system_mode").unwrap();
        assert_eq!((writer.dp, writer.write.is_some()), (1, true));
        let wire = prepare(thermostat, "tuya.set", &json!({"system_mode": "heat"}), 4).unwrap();
        let bytes = hex::decode(wire["payload_hex"].as_str().unwrap()).unwrap();
        assert_eq!(bytes, [0, 4, 1, 1, 0, 1, 1]);
        assert_eq!(
            thermostat.datapoint(2).unwrap().decode(&json!(1)),
            Some(json!("manual"))
        );
        let capability = thermostat.capability();
        assert_eq!(
            capability["properties"]["system_mode"]["access"],
            "read_write"
        );
        assert_eq!(
            capability["commands"]["tuya.set"]["arguments"]["properties"]["system_mode"]["enum"],
            json!(["off", "heat"])
        );
        // THAH202001: dp 2 has no imported decoder; preset and system_mode only write it.
        let thaleos = model("THAH202001");
        assert!(thaleos.datapoint(2).is_none());
        let wire = prepare(thaleos, "tuya.set", &json!({"system_mode": "off"}), 5).unwrap();
        let bytes = hex::decode(wire["payload_hex"].as_str().unwrap()).unwrap();
        assert_eq!(bytes, [0, 5, 2, 4, 0, 1, 4]);
        let capability = thaleos.capability();
        assert_eq!(capability["properties"]["preset"]["access"], "write");
        assert!(
            capability["commands"]["tuya.set"]["arguments"]["properties"]
                .get("preset")
                .is_some()
        );
    }

    #[test]
    fn a_skipped_first_entry_reserves_its_datapoint() {
        // Upstream decodes dp 104 with its device file's nameless converter object
        // (`tuyaActionSceneSwitch`), now transcribed: dp 104 reads the press and the scene
        // switch, and the later scene_switch entry only writes it.
        let sensor = model("B08LRT-Z10T");
        let presses = sensor.datapoint(104).unwrap();
        assert_eq!(
            presses.decode_all(&json!(2)),
            [
                ("action", json!("long_press")),
                ("scene_switch", json!("long_press"))
            ]
        );
        assert!(presses.decode_all(&json!(3)).is_empty());
        let scene = sensor.named("scene_switch").unwrap();
        assert_eq!((scene.dp, scene.write.is_some()), (104, true));
        assert!(!std::ptr::eq(scene, presses));
        // The watering timer's dp 1 reads through a local converter; state only writes it.
        let timer = model("PSBZS A1");
        assert!(timer.datapoint(1).is_none());
        assert_eq!(timer.named("state").unwrap().dp, 1);
        assert_eq!(timer.capability()["properties"]["state"]["access"], "write");
    }

    #[test]
    fn signed_scaled_and_text_converters_follow_upstream() {
        // tubularMotorDirection: an enum lookup, and text "back" reads reversed.
        let direction = model("BL82-TYZ1").named("motor_direction").unwrap();
        assert_eq!(direction.decode(&json!(1)), Some(json!("reversed")));
        assert_eq!(direction.decode(&json!("back")), Some(json!("reversed")));
        assert_eq!(direction.decode(&json!("forward")), Some(json!("normal")));
        assert_eq!(direction.decode(&json!(7)), None);
        assert_eq!(direction.wire(&json!("reversed")).unwrap(), (4, vec![1]));
        assert_eq!(direction.names(), ["normal", "reversed"]);
        // localTemperatureCalibration (4096) and _256.
        let calibration = model("TS0601_thermostat_fancoil")
            .named("local_temperature_calibration")
            .unwrap();
        assert_eq!(calibration.decode(&json!(4095)), Some(json!(-1)));
        assert_eq!(calibration.decode(&json!(5)), Some(json!(5)));
        assert_eq!(calibration.encode(&json!(-3)).unwrap(), 4093);
        let small = model("ZHT-SR")
            .named("local_temperature_calibration")
            .unwrap();
        assert_eq!(small.decode(&json!(254)), Some(json!(-2)));
        assert_eq!(small.encode(&json!(-2)).unwrap(), 254);
        // Negative power readings.
        let power = model("TS0601_3_phase_clamp_meter").named("power").unwrap();
        assert_eq!(power.decode(&json!(0x1999_9990)), Some(json!(-12)));
        assert_eq!(power.decode(&json!(1500)), Some(json!(1500)));
        assert!(power.write.is_none());
        // divideByFromOnly: scaled reads, unscaled writes.
        let sensitivity = model("ZY-M100-24G").named("motion_sensitivity").unwrap();
        assert_eq!(sensitivity.decode(&json!(25)), Some(json!(2.5)));
        assert_eq!(sensitivity.encode(&json!(7)).unwrap(), 7);
        // `new tuya.Enum(N)` lookups.
        let delay = model("FK-BV05").named("weather_delay").unwrap();
        assert_eq!(delay.wire(&json!("48h")).unwrap(), (4, vec![2]));
    }

    /// The datapoint entry, top-level or read as one of several properties, that reads `name`.
    fn reader(device: &Device, name: &str) -> &'static Datapoint {
        device.sources(name).next().unwrap()
    }

    #[test]
    fn inline_numbers_follow_upstream_arithmetic() {
        // beca.ts BVRF-L001: tenths; writes take whole degrees from 16 to 32.
        let setpoint = model("BVRF-L001")
            .named("current_heating_setpoint")
            .unwrap();
        assert_eq!(setpoint.decode(&json!(215)), Some(json!(21.5)));
        assert_eq!(setpoint.wire(&json!(20)).unwrap(), (2, vec![0, 0, 0, 200]));
        assert!(setpoint.encode(&json!(20.5)).is_err());
        assert!(setpoint.encode(&json!(33)).is_err());
        assert!(setpoint.encode(&json!(15)).is_err());
        assert_eq!(setpoint.write_schema()["minimum"], json!(16.0));
        // avatto.ts 1443ZK: a 32-bit -1 is no reading.
        let unset = model("1443ZK").named("current_heating_setpoint").unwrap();
        assert_eq!(unset.decode(&json!(-1)), None);
        assert_eq!(unset.decode(&json!(205)), Some(json!(20.5)));
        // A countdown in hours to two decimals, written as seconds up to 12 hours, and a fan
        // speed (value + 1) * 51 written as the enum round(v / 51) - 1 from 0 to 4.
        let fan = model("_TZE284_z5jz7wpo");
        let hours = fan.named("countdown_hours").unwrap();
        assert_eq!(hours.decode(&json!(5400)), Some(json!(1.5)));
        assert_eq!(hours.decode(&json!(100)), Some(json!(0.03)));
        assert_eq!(hours.encode(&json!(0.5)).unwrap(), 1800);
        assert_eq!(hours.encode(&json!(13)).unwrap(), 43200);
        let speed = fan.named("speed").unwrap();
        assert_eq!(speed.decode(&json!(0)), Some(json!(51.0)));
        assert_eq!(speed.decode(&json!(4)), Some(json!(255.0)));
        assert_eq!(speed.wire(&json!(255)).unwrap(), (4, vec![4]));
        assert_eq!(speed.wire(&json!(130)).unwrap(), (4, vec![2]));
        assert_eq!(speed.wire(&json!(600)).unwrap(), (4, vec![4]));
        assert_eq!(speed.wire(&json!(0)).unwrap(), (4, vec![0]));
        // tuya.ts TO-DM-W/B: brightness 10-1000 as 0-254, both ways clamped and rounded.
        let dimmer = model("TO-DM-W/B");
        let brightness = dimmer.named("brightness").unwrap();
        for (raw, level) in [(1000, 254), (10, 0), (0, 0), (505, 127), (2000, 254)] {
            assert_eq!(brightness.decode(&json!(raw)), Some(json!(level)), "{raw}");
        }
        assert_eq!(brightness.encode(&json!(254)).unwrap(), 1000);
        assert_eq!(brightness.encode(&json!(127)).unwrap(), 505);
        assert_eq!(brightness.encode(&json!(300)).unwrap(), 1000);
        let minimum = dimmer.named("brightness_min").unwrap();
        assert_eq!(minimum.decode(&json!(0)), Some(json!(1)));
        assert_eq!(minimum.decode(&json!(555)), Some(json!(56)));
        assert_eq!(minimum.encode(&json!(0)).unwrap(), 10);
        // plus1, a valid range, a resolution that changes above 99, clamped tenths.
        let tumble = model("MIR-HE200-TY").named("tumble_switch").unwrap();
        assert_eq!(tumble.decode(&json!(0)), Some(json!(1.0)));
        assert_eq!(tumble.encode(&json!(2)).unwrap(), 1);
        let presence = model("NAS-PS10B2").named("presence_time").unwrap();
        for (raw, read) in [
            (2, None),
            (3, Some(json!(3.0))),
            (600, Some(json!(600.0))),
            (601, None),
        ] {
            assert_eq!(presence.decode(&json!(raw)), read, "{raw}");
        }
        let ph = model("BLE-YL01").named("ph").unwrap();
        assert_eq!(ph.decode(&json!(75)), Some(json!(7.5)));
        assert_eq!(ph.decode(&json!(712)), Some(json!(7.12)));
        assert!(ph.write.is_none());
        let limited = model("TRV603-WZ")
            .named("current_heating_setpoint")
            .unwrap();
        assert_eq!(limited.decode(&json!(400)), Some(json!(35.0)));
        assert_eq!(limited.encode(&json!(40)).unwrap(), 350);
        // A sensitivity of 0 means unset upstream and is no reading.
        let sensitivity = model("ZY-M100-24GV3").named("move_sensitivity").unwrap();
        assert_eq!(sensitivity.decode(&json!(0)), None);
        assert_eq!(sensitivity.decode(&json!(5)), Some(json!(5.0)));
    }

    #[test]
    fn several_properties_read_from_one_datapoint() {
        let decoded = |device: &Device, dp: u8, raw: Value| {
            device
                .datapoint(dp)
                .unwrap()
                .decode_all(&raw)
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect::<Vec<_>>()
        };
        let pair = |k: &str, v: Value| (k.to_owned(), v);
        // tuya.ts MTD285-ZB: presence for any state but 0, which reads none, presence or move.
        let radar = model("MTD285-ZB");
        assert_eq!(
            decoded(radar, 1, json!(0)),
            [pair("presence", json!(false)), pair("state", json!("none"))]
        );
        assert_eq!(
            decoded(radar, 1, json!(5)),
            [pair("presence", json!(true)), pair("state", json!("move"))]
        );
        assert_eq!(
            radar.capability()["properties"]["state"]["enum"],
            json!(["none", "presence", "move"])
        );
        // A smoke detector's state: an unknown state is no reading at all, as upstream throws.
        let smoke = model("TS0601_smoke_co");
        assert_eq!(
            decoded(smoke, 1, json!(0)),
            [
                pair("smoke", json!(true)),
                pair("smoke_state", json!("alarm"))
            ]
        );
        assert_eq!(
            decoded(smoke, 1, json!(2)),
            [
                pair("smoke", json!(false)),
                pair("smoke_state", json!("detecting"))
            ]
        );
        assert!(decoded(smoke, 1, json!(9)).is_empty());
        // Noise: detected for 0, 2 and 3 whatever the state list holds.
        let noise = model("ZY-N1");
        assert_eq!(
            decoded(noise, 101, json!(3)),
            [
                pair("noise_detected", json!(true)),
                pair("noise_state", json!("noise_5min"))
            ]
        );
        assert_eq!(
            decoded(noise, 101, json!(12)),
            [pair("noise_detected", json!(false))]
        );
        // thermostatSystemModeAndPreset: one datapoint reads both; each is written alone.
        let trv = model("TRV601");
        assert_eq!(
            decoded(trv, 1, json!(1)),
            [
                pair("preset", json!("manual")),
                pair("system_mode", json!("auto"))
            ]
        );
        let wire = prepare(trv, "tuya.set", &json!({"system_mode": "heat"}), 3).unwrap();
        assert_eq!(
            hex::decode(wire["payload_hex"].as_str().unwrap()).unwrap(),
            [0, 3, 1, 4, 0, 1, 3]
        );
        let capability = trv.capability();
        assert_eq!(
            capability["properties"]["system_mode"]["access"],
            "read_write"
        );
        assert_eq!(
            capability["properties"]["system_mode"]["enum"],
            json!(["auto", "off", "heat"])
        );
        assert!(capability["properties"].get("datapoint_1").is_none());
        // thermostatSystemModeAndPresetMap reads the running mode too; errorOrBatteryLow
        // publishes the error as reported.
        let me168 = model("ME168_AVATTO");
        assert_eq!(
            decoded(me168, 2, json!(4)),
            [
                pair("running_mode", json!("comfort")),
                pair("system_mode", json!("heat")),
                pair("preset", json!("comfort"))
            ]
        );
        assert_eq!(decoded(me168, 35, json!(1)), [pair("error", json!(1))]);
        // A valve state from a boolean, a number or the text "open".
        let valve = model("BOT-R9V-ZB");
        for (raw, state, running) in [
            (json!(true), "open", "heat"),
            (json!("open"), "open", "heat"),
            (json!(0), "close", "idle"),
        ] {
            assert_eq!(
                decoded(valve, 36, raw),
                [
                    pair("valve_state", json!(state)),
                    pair("running_state", json!(running))
                ]
            );
        }
        // Each property is a reader of its own; none of them writes.
        assert!(reader(radar, "presence").write.is_none());
        assert_eq!(reader(radar, "presence").dp, 1);
    }

    #[test]
    fn bitmaps_bytes_and_text_converters_read_as_upstream() {
        let fault = model("ZSD20").named("fault").unwrap();
        assert_eq!(fault.decode(&json!(0)), Some(json!("No faults")));
        assert_eq!(
            fault.decode(&json!(5)),
            Some(json!("serious fault, probe fault"))
        );
        assert!(fault.write.is_none());
        let meter = model("TS0601_water_meter");
        assert_eq!(
            meter.named("faults").unwrap().decode(&json!(3)),
            Some(json!("battery_alarm,magnetism_alarm"))
        );
        // The last four bytes of an 8-byte report, in thousandths; shorter is no reading.
        let month = meter.named("month_consumption").unwrap();
        assert_eq!(
            month.decode(&json!("000000000000303a")),
            Some(json!(12.346))
        );
        assert_eq!(month.decode(&json!("0000303a")), None);
        // Two threshold records: alarm, protection and value each.
        let din = model("TS0601_din_2");
        let thresholds = din
            .datapoint(17)
            .unwrap()
            .decode_all(&json!("0101001e03000104"));
        assert_eq!(
            thresholds,
            [
                ("threshold_1_protection", json!("ON")),
                ("threshold_1", json!("over_current_threshold")),
                ("threshold_1_value", json!(30)),
                ("threshold_2_protection", json!("OFF")),
                ("threshold_2", json!("over_voltage_threshold")),
                ("threshold_2_value", json!(260)),
            ]
        );
        // phaseVariant1: voltage from bytes 13-14, current from bytes 11-12.
        let phase = model("TS0601_din_1").datapoint(6).unwrap();
        assert_eq!(
            phase.decode_all(&json!("00000000000000000000000384099e")),
            [("voltage", json!(246.2)), ("current", json!(0.9))]
        );
        let info = model("CTL-Mini-DTP-TYZ/AC").named("system_info").unwrap();
        assert_eq!(info.decode(&json!("V1.2\u{0}\u{0} ")), Some(json!("V1.2")));
    }

    #[test]
    fn text_kept_as_bytes_reads_and_writes_in_its_encoding() {
        // tuya.ts M8Pro `convLocal.name`: UTF-8 bytes as four hexadecimal digits each.
        let name = model("M8Pro").named("name_l1").unwrap();
        assert_eq!(name.decode(&json!("004800690021")), Some(json!("Hi!")));
        assert_eq!(
            name.wire(&json!("Hé")).unwrap(),
            (3, b"004800c300a9".to_vec())
        );
        assert_eq!(name.decode(&json!("004800c300a9")), Some(json!("Hé")));
        // zemismart.ts `name`: UTF-8 bytes of the first 12 characters, in a raw datapoint.
        let label = model("ZMS-208US-2").named("name_l1").unwrap();
        assert_eq!(
            label.decode(&json!(hex::encode("Kitchen"))),
            Some(json!("Kitchen"))
        );
        assert_eq!(
            label.wire(&json!("A very long name")).unwrap(),
            (0, b"A very long ".to_vec())
        );
        // zemismart.ts `screenName`: a zero byte and a 16-bit length before the UTF-8 text.
        let screen = model("ZMZ609-2").named("name_l1").unwrap();
        assert_eq!(
            screen.decode(&json!("00000548656c6c6f00")),
            Some(json!("Hello"))
        );
        assert_eq!(
            screen.decode(&json!(hex::encode("Hall\0"))),
            Some(json!("Hall"))
        );
        assert_eq!(
            screen.wire(&json!("Hi")).unwrap(),
            (0, vec![0, 0, 2, b'H', b'i'])
        );
        // zemismart.ts `cycleSchedule`: one byte per character.
        let cycle = model("ZMS-206EU-2").named("cycle_schedule").unwrap();
        assert_eq!(cycle.decode(&json!("41e9")), Some(json!("Aé")));
        // A text beyond one datapoint frame is refused.
        assert!(name.wire(&json!("x".repeat(17))).is_err());
    }

    #[test]
    fn actions_limits_templates_and_text_lookups_write_as_upstream() {
        // `refresh` writes true and every report reads idle.
        let refresh = model("NAS-WV03B").named("refresh").unwrap();
        assert_eq!(refresh.decode(&json!(false)), Some(json!("idle")));
        assert_eq!(refresh.wire(&json!("refresh")).unwrap(), (1, vec![1]));
        assert!(refresh.wire(&json!("idle")).is_err());
        assert_eq!(refresh.write_schema()["enum"], json!(["refresh"]));
        assert_eq!(refresh.names(), ["refresh", "idle"]);
        let dismiss = model("TS0601_vibration_alarm_sensor")
            .named("dismiss_alarm")
            .unwrap();
        assert_eq!(dismiss.wire(&json!("DISMISS")).unwrap(), (4, vec![0]));
        // `setLimit`: a limit cannot be written as 0.
        let limit = model("TS0601_cover_4").named("set_upper_limit").unwrap();
        assert!(limit.wire(&json!(0)).is_err());
        assert_eq!(limit.wire(&json!(1200)).unwrap(), (2, vec![0, 0, 4, 176]));
        // A report interval inside fixed bytes, clamped, doubled on the SDM01.
        let interval = model("SPM01V2").named("data_report_duration").unwrap();
        assert!(model("SPM01V2").datapoint(18).is_none());
        let (kind, data) = interval.wire(&json!(60)).unwrap();
        assert_eq!(kind, 0);
        assert_eq!(
            hex::encode(&data),
            "0101003c030100fd040000b4070100000801003c09000000"
        );
        assert_eq!(&interval.wire(&json!(10)).unwrap().1[18..20], [0, 30]);
        let doubled = model("SDM01").named("data_report_duration").unwrap();
        let data = doubled.wire(&json!(5)).unwrap().1;
        assert_eq!(&data[26..28], [0, 10]);
        assert_eq!(
            model("SPM01V2").capability()["properties"]["data_report_duration"]["access"],
            "write"
        );
        // A lookup of texts: a string report reads as its name.
        let periods = model("_TZE284_6kijc7nd")
            .named("week_program_periods")
            .unwrap();
        assert_eq!(
            periods.decode(&json!("periods_4")),
            Some(json!("periods_4"))
        );
        assert_eq!(periods.decode(&json!("periods_6")), None);
    }

    #[test]
    fn threshold_records_read_breakers_and_thresholds() {
        let breaker = model("STB3L-125-ZJ");
        let d = breaker.datapoint(18).unwrap();
        assert!(d.multi() && matches!(d.write, Some(Wire::Raw)));
        assert_eq!(d.decode(&json!("01000064")), None);
        // Over current ON at 100, over voltage OFF at 250, an unknown id and a truncated tail.
        assert_eq!(
            d.decode_all(&json!("01010064030000fa0901000102")),
            [
                ("over_current_breaker", json!("ON")),
                ("over_current_threshold", json!(100)),
                ("over_voltage_breaker", json!("OFF")),
                ("over_voltage_threshold", json!(250)),
            ]
        );
        let capability = breaker.capability();
        assert_eq!(
            capability["properties"]["leakage_breaker"]["access"],
            "read_write"
        );
        assert_eq!(
            capability["properties"]["insufficient_balance_threshold"]["type"],
            "integer"
        );
        // The first record of a one-record write carries its value in one byte.
        assert_eq!(
            capability["properties"]["over_current_threshold"]["maximum"],
            255
        );
        assert_eq!(
            capability["properties"]["over_voltage_threshold"]["maximum"],
            65535
        );
        assert!(d.properties().contains(&"under_voltage_breaker"));
    }

    #[test]
    fn one_record_threshold_writes_keep_the_observed_pair_at_its_position() {
        let breaker = model("STB3L-125-ZJ");
        let observed = |name: &str| match name {
            "over_current_breaker" => Some(json!("ON")),
            "over_voltage_breaker" => Some(json!("OFF")),
            "overload_threshold" => Some(json!(40)),
            _ => None,
        };
        let set = |arguments: Value| {
            prepare_with(breaker, "tuya.set", &arguments, 0x0102, &observed)
                .map(|w| w["payload_hex"].as_str().unwrap().to_owned())
        };
        // Datapoint 18, raw: a zero record, then over voltage (3) OFF at 260.
        assert_eq!(
            set(json!({"over_voltage_threshold": 260})).unwrap(),
            "0102120000080000000003000104"
        );
        // The first record's value is one byte after a zero byte.
        assert_eq!(
            set(json!({"over_current_threshold": 100})).unwrap(),
            "010212000004".to_owned() + "01010064"
        );
        assert!(set(json!({"over_current_threshold": 300})).is_err());
        // Under voltage (4) is the third record; both halves given, nothing observed needed.
        assert_eq!(
            set(json!({"under_voltage_breaker": "ON", "under_voltage_threshold": 180})).unwrap(),
            "01021200000c".to_owned() + "0000000000000000040100b4"
        );
        // Datapoint 17: overload (3) is first; its breaker takes the observed threshold.
        assert_eq!(
            set(json!({"overload_breaker": "OFF"})).unwrap(),
            "010211000004".to_owned() + "03000028"
        );
        // An unknown pair, two alarms in one write and an invalid state are refused.
        assert!(set(json!({"under_voltage_breaker": "ON"})).is_err());
        assert!(set(json!({"over_current_threshold": 10, "over_voltage_threshold": 250})).is_err());
        assert!(set(json!({"over_voltage_breaker": "MAYBE"})).is_err());
    }

    #[test]
    fn alarm_sets_read_and_write_every_known_record() {
        // Nous D4Z: RS-485 settings and high power (threshold_7) and the electrical alarms with
        // the reporting interval in halves (threshold_8).
        let meter = model("D4Z");
        let set1 = meter.datapoint(17).unwrap();
        assert_eq!(
            set1.decode_all(&json!("03010003040000050501005207010fa0")),
            [
                ("rs485_baud_rate_enabled", json!("ON")),
                ("rs485_baud_rate", json!(9600)),
                ("rs485_address_enabled", json!("OFF")),
                ("rs485_address", json!(5)),
                ("rs485_data_format_enabled", json!("ON")),
                ("rs485_data_format", json!("E81")),
                ("high_power_alarm", json!("ON")),
                ("high_power_threshold", json!(4000)),
            ]
        );
        // A zero baud rate reads as reported; an unknown data format has no name.
        assert_eq!(
            set1.decode_all(&json!("0301000005010063")),
            [
                ("rs485_baud_rate_enabled", json!("ON")),
                ("rs485_baud_rate", json!(0)),
                ("rs485_data_format_enabled", json!("ON")),
            ]
        );
        let set2 = meter.datapoint(18).unwrap();
        assert_eq!(
            set2.decode_all(&json!("0801003c05000000")),
            [
                ("custom_data_reporting_interval", json!("ON")),
                ("data_reporting_interval", json!(30.0)),
                ("phase_loss_alarm", json!("OFF")),
            ]
        );
        let observed = |name: &str| match name {
            "over_current_alarm" => Some(json!("ON")),
            "over_current_threshold" => Some(json!(63)),
            "over_voltage_alarm" => Some(json!("OFF")),
            "phase_loss_alarm" => Some(json!("ON")),
            "custom_data_reporting_interval" => Some(json!("ON")),
            "data_reporting_interval" => Some(json!(30)),
            "rs485_baud_rate_enabled" => Some(json!("ON")),
            "rs485_baud_rate" => Some(json!(9600)),
            _ => None,
        };
        let set = |arguments: Value| {
            prepare_with(meter, "tuya.set", &arguments, 0x0001, &observed)
                .map(|w| w["payload_hex"].as_str().unwrap().to_owned())
        };
        // Every record whose state and value are known, in id order; over voltage takes the
        // new threshold, the interval its halves.
        assert_eq!(
            set(json!({"over_voltage_threshold": 260})).unwrap(),
            "0001120000100101003f03000104050100000801003c"
        );
        // RS-485 baud rates are 1200 times a power of two.
        assert_eq!(
            set(json!({"rs485_baud_rate": 19200})).unwrap(),
            "000111000004".to_owned() + "03010004"
        );
        assert!(set(json!({"rs485_baud_rate": 9000})).is_err());
        assert!(set(json!({"rs485_data_format": "X81"})).is_err());
        // Nothing known for a record set: refused.
        let nothing = |_: &str| None;
        assert!(
            prepare_with(
                meter,
                "tuya.set",
                &json!({"high_power_threshold": 10}),
                1,
                &nothing
            )
            .is_err()
        );
        let schema = meter.capability();
        assert_eq!(
            schema["properties"]["rs485_data_format"]["enum"],
            json!(["N81", "E81", "O81", "N82"])
        );
        assert_eq!(
            schema["properties"]["phase_loss_alarm"]["access"],
            "read_write"
        );
        assert!(schema["properties"].get("phase_loss_threshold").is_none());
    }

    #[test]
    fn fault_bitmaps_schedule_pairs_and_segments_decode_as_upstream() {
        // Bits 0 and 14: magnetism in the first form, negative power in the second.
        let faults = model("STB3L-125-ZJ").datapoint(9).unwrap();
        assert_eq!(
            faults.decode(&json!(0x4001)),
            Some(json!(["short_circuit", "magnetism"]))
        );
        assert_eq!(faults.decode(&json!(0)), Some(json!([])));
        let faults = model("D4Z").datapoint(9).unwrap();
        assert_eq!(
            faults.decode(&json!(0x4001)),
            Some(json!(["short_circuit", "negative_power"]))
        );
        assert!(faults.write.is_none());
        // TRV603-WZ: metadata 7, 4 bytes, 06:30 at 21.0 and 18:00 at 17.0.
        let pairs = model("TRV603-WZ").named("schedule_monday").unwrap();
        assert_eq!(
            pairs.decode(&json!("07043f2ab422")),
            Some(json!("06:30/21.0 18:00/17.0"))
        );
        assert_eq!(pairs.decode(&json!("0705412ab42200")), None);
        assert_eq!(
            pairs.wire(&json!("06:30/21 18:00/17")).unwrap(),
            (0, vec![7, 4, 63, 42, 180, 34])
        );
        assert!(pairs.wire(&json!("06:35/21")).is_err());
        assert!(pairs.wire(&json!("24:00/21")).is_err());
        // TV02: periods ending at 06:00 (20 °C), 18:00 (21.5 °C) and 24:00 (18 °C).
        let segments = model("TV02-Zigbee").named("schedule_monday").unwrap();
        assert_eq!(
            segments.decode(&json!("2400c86c00d79000b4ffffff")),
            Some(json!("06:00/20 18:00/21.5 24:00/18"))
        );
        assert!(segments.write.is_none());
        // AR331 (`trv603ScheduleConverter`): a time that is no time of day reads nothing.
        let day = model("AR331").named("schedule_monday").unwrap();
        assert_eq!(
            day.decode(&json!("01060000c8120000aa160000be170000b4")),
            Some(json!("06:00/20.0 18:00/17.0 22:00/19.0 23:00/18.0"))
        );
        assert_eq!(
            day.decode(&json!("01190000c8120000aa160000be170000b4")),
            None
        );
        assert_eq!(
            day.wire(&json!("06:00/20 18:00/17 22:00/19 23:00/18"))
                .unwrap()
                .1[0],
            1
        );
    }

    #[test]
    fn tuya_devices_are_recognized_by_manufacturer_or_model() {
        assert!(is_tuya("_TZE204_wbhaespm", "TS0601"));
        assert!(is_tuya("_TYZB01_abc", "anything"));
        assert!(is_tuya("Other", "TS011F"));
        assert!(is_tuya("Other", "TS0601\0"));
        assert!(!is_tuya("LUMI", "lumi.sensor_ht"));
        assert!(!is_tuya("Other", "TS-1"));
        assert_eq!(gateway_status_response(), [1, 0, 1]);
    }
}
