//! A draft local profile and the support file from a device's support recording. The draft
//! composes (`compose = true`), so what already works keeps working, and adds one entry per
//! Tuya datapoint or manufacturer attribute the device reported that nothing interpreted.
//! Names are placeholders; each entry lists the steps in which its value changed. A
//! datapoint's meaning is never guessed from its number.
use crate::model::Resource;
use crate::profiles::{Profile, property_key};
use crate::radio::Descriptor;
use crate::support::{Kind, Recording};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// The largest support file served.
pub const BUNDLE_BYTES: usize = 2 * 1024 * 1024;
/// Distinct values listed per entry.
const VALUES_SHOWN: usize = 6;
/// `same_as` candidates the draft names, and the datapoints a recording must have seen
/// before it names any: with fewer, almost every definition of the model would qualify.
const CANDIDATES: usize = 3;
const CANDIDATE_DATAPOINTS: usize = 3;

/// A file-name-safe part: letters, digits, `.`, `_` and `-`, at most 48 bytes.
pub fn file_name_part(text: &str) -> String {
    let part = text
        .trim_end_matches('\0')
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect::<String>();
    if part.trim_matches(['_', '.']).is_empty() {
        "device".into()
    } else {
        part
    }
}
/// A profile ID segment: lowercase letters, digits and single underscores.
fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text
        .trim_end_matches('\0')
        .chars()
        .flat_map(char::to_lowercase)
    {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
        if out.len() >= 48 {
            break;
        }
    }
    let out = out.trim_end_matches('_').to_owned();
    if out.is_empty() { "device".into() } else { out }
}
fn quoted(text: &str) -> String {
    toml::Value::String(text.to_owned()).to_string()
}
/// The next patch version of `x.y.z`, or the version with `.1` appended.
fn next_version(version: &str) -> String {
    let parts = version.split('.').collect::<Vec<_>>();
    if let [major, minor, patch] = parts.as_slice()
        && let Ok(patch) = patch.parse::<u64>()
    {
        return format!("{major}.{minor}.{}", patch + 1);
    }
    format!("{version}.1")
}
/// What the recording shows of one datapoint or attribute.
#[derive(Default)]
struct Seen {
    /// The wire type a frame carried, if one did.
    wire: Option<u8>,
    values: Vec<Value>,
    last: Option<Value>,
    /// Step keys during which the value changed.
    changed: Vec<String>,
    interpreted: bool,
    endpoint: u8,
    manufacturer: Option<u16>,
}
impl Seen {
    fn observe(&mut self, value: Value, step: Option<&str>) {
        if self.last.as_ref() != Some(&value) {
            let label = step.unwrap_or("before any step").to_owned();
            if !self.changed.contains(&label) {
                self.changed.push(label);
            }
        }
        if !self.values.contains(&value) && self.values.len() < VALUES_SHOWN {
            self.values.push(value.clone());
        }
        self.last = Some(value);
    }
    fn comment(&self, what: &str) -> String {
        let values = self
            .values
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "# {what}: changed during {}; values seen: {values}\n",
            self.changed.join(", ")
        )
    }
}
/// Tuya datapoints of a frame payload with their wire types: `(dp, type, value)`.
fn tuya_records(payload: &[u8]) -> Vec<(u8, u8, Value)> {
    let mut out = vec![];
    let Some(mut bytes) = payload.get(2..) else {
        return out;
    };
    while bytes.len() >= 4 && out.len() < crate::profiles::LOCAL_LIMIT {
        let (dp, kind, len) = (
            bytes[0],
            bytes[1],
            u16::from_be_bytes([bytes[2], bytes[3]]) as usize,
        );
        let Some(data) = bytes.get(4..4 + len) else {
            break;
        };
        let value = match (kind, len) {
            (1, 1) => json!(data[0] != 0),
            (2, 4) => json!(i32::from_be_bytes([data[0], data[1], data[2], data[3]])),
            (3, _) => json!(String::from_utf8_lossy(data)),
            (4, 1) => json!(data[0]),
            (5, 1 | 2 | 4) => {
                let mut raw = [0u8; 4];
                raw[4 - len..].copy_from_slice(data);
                json!(u32::from_be_bytes(raw))
            }
            (0, _) => json!(hex::encode(data)),
            _ => {
                bytes = &bytes[4 + len..];
                continue;
            }
        };
        out.push((dp, kind, value));
        bytes = &bytes[4 + len..];
    }
    out
}
fn datapoint_type(wire: Option<u8>, values: &[Value]) -> &'static str {
    match wire {
        Some(0) => "raw",
        Some(1) => "bool",
        Some(2) => "value",
        Some(3) => "string",
        Some(4) => "enum",
        Some(5) => "bitmap",
        _ => match values.first() {
            Some(Value::Bool(_)) => "bool",
            Some(Value::String(_)) => "string",
            _ => "value",
        },
    }
}
/// Whether a manufacturer cluster or an attribute its standard cluster does not define.
fn manufacturer_attribute(cluster: u16, attribute: u16, manufacturer: Option<u16>) -> bool {
    cluster >= 0xfc00
        || manufacturer.is_some()
        || crate::zcl_types::cluster(cluster).is_some_and(|c| c.attribute(attribute).is_none())
}
/// The draft profile for a device, as `{"source", "notes", "same_as"}`.
pub fn draft(
    d: &Descriptor,
    resource: &Resource,
    base: Option<&Profile>,
    recording: Option<&Recording>,
) -> Result<Value> {
    let manufacturer = d.manufacturer.trim_end_matches('\0');
    let model = d.model.trim_end_matches('\0');
    if manufacturer.is_empty()
        || model.is_empty()
        || model == crate::radio::UNIDENTIFIED_MODEL
        || manufacturer == crate::radio::UNKNOWN_MANUFACTURER
    {
        bail!("the device's manufacturer and model are unknown; interview it again first");
    }
    let mut notes = vec![];
    let steps = recording
        .map(|r| r.steps.iter().map(|s| s.key.clone()).collect::<Vec<_>>())
        .unwrap_or_default();
    let step_key = |index: Option<usize>| index.and_then(|i| steps.get(i).map(String::as_str));
    let mut datapoints: BTreeMap<u8, Seen> = BTreeMap::new();
    let mut attributes: BTreeMap<(u16, u16), Seen> = BTreeMap::new();
    let mut types: BTreeMap<(u16, u16), u8> = BTreeMap::new();
    let tuya_endpoint = d
        .endpoints()
        .iter()
        .find(|e| e.input_clusters.contains(&crate::tuya::CLUSTER))
        .map(|e| e.id);
    match recording {
        None => notes.push(
            "No recording: the draft holds the device's fingerprint only. Record the device while using it to find what it reports.".to_owned(),
        ),
        Some(r) => {
            for discovered in &r.discovery {
                let cluster = discovered["cluster"].as_u64().unwrap_or(0) as u16;
                for a in discovered["attributes"].as_array().into_iter().flatten() {
                    if let (Some(id), Some(kind)) = (a["id"].as_u64(), a["data_type"].as_u64()) {
                        types.insert((cluster, id as u16), kind as u8);
                    }
                }
            }
            for record in &r.records {
                let step = step_key(record.step);
                match &record.kind {
                    Kind::Frame {
                        inbound: true,
                        cluster,
                        zcl: Some(zcl),
                        payload,
                        endpoint,
                        redacted: false,
                        ..
                    } => {
                        let Some((_, offset)) = crate::support::Zcl::parse(payload) else {
                            continue;
                        };
                        let body = &payload[offset..];
                        if *cluster == crate::tuya::CLUSTER
                            && zcl.frame_type == 1
                            && matches!(zcl.command, 0x01 | 0x02 | 0x05 | 0x06)
                        {
                            for (dp, kind, _) in tuya_records(body) {
                                let seen = datapoints.entry(dp).or_default();
                                seen.wire = Some(kind);
                                seen.endpoint = *endpoint;
                            }
                        } else if zcl.frame_type == 0 && matches!(zcl.command, 0x01 | 0x0a) {
                            let packet = crate::backends::zcl::Packet {
                                frame_type: 0,
                                server_to_client: zcl.server_to_client,
                                disable_default_response: false,
                                manufacturer: zcl.manufacturer,
                                sequence: zcl.sequence,
                                command: zcl.command,
                                payload: body.to_vec(),
                            };
                            // A truncated frame decodes as far as it goes.
                            for (id, kind, _) in crate::backends::zcl::typed_attributes(&packet)
                                .unwrap_or_default()
                            {
                                types.insert((*cluster, id), kind);
                                if manufacturer_attribute(*cluster, id, zcl.manufacturer) {
                                    let seen = attributes.entry((*cluster, id)).or_default();
                                    seen.manufacturer = seen.manufacturer.or(zcl.manufacturer);
                                    seen.endpoint = *endpoint;
                                }
                            }
                        }
                    }
                    Kind::Reading {
                        endpoint,
                        cluster,
                        attribute,
                        value,
                        interpreted,
                        redacted: false,
                    } => {
                        if *cluster == crate::tuya::CLUSTER && *attribute <= 255 {
                            let seen = datapoints.entry(*attribute as u8).or_default();
                            seen.endpoint = *endpoint;
                            seen.interpreted |= !interpreted.is_empty();
                            seen.observe(value.clone(), step);
                        } else if manufacturer_attribute(*cluster, *attribute, None) {
                            let seen = attributes.entry((*cluster, *attribute)).or_default();
                            seen.endpoint = *endpoint;
                            seen.interpreted |= !interpreted.is_empty();
                            seen.observe(value.clone(), step);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    // Entries an installed local profile already describes stay as it describes them.
    let described_dp = |dp: u8| base.is_some_and(|b| b.datapoints.iter().any(|x| x.dp == dp));
    let described_attribute = |c: u16, a: u16| {
        base.is_some_and(|b| {
            b.attributes
                .iter()
                .any(|x| (x.cluster, x.attribute) == (c, a))
        })
    };
    datapoints
        .retain(|dp, seen| !seen.interpreted && !seen.values.is_empty() && !described_dp(*dp));
    attributes.retain(|(c, a), seen| {
        !seen.interpreted && !seen.values.is_empty() && !described_attribute(*c, *a)
    });
    let (id, version) = match base {
        Some(b) => {
            if !b.mappings.is_empty() || !b.events.is_empty() || !b.setup.is_empty() || !b.compose {
                notes.push(format!(
                    "The device uses local profile {} {}, which has its own mappings, events or setup. Copy them from its source into this draft.",
                    b.id, b.version
                ));
            }
            (b.id.clone(), next_version(&b.version))
        }
        None => (
            format!(
                "{}{}.{}",
                crate::profiles::LOCAL_PREFIX,
                slug(manufacturer),
                slug(model)
            ),
            "1.0.0".to_owned(),
        ),
    };
    let primary = d
        .endpoints()
        .into_iter()
        .next()
        .expect("a descriptor has an endpoint");
    let mut source = String::new();
    let _ = writeln!(
        source,
        "# Draft profile from a support recording of {} {}. Review every entry before\n# installing it: property and value names are placeholders.",
        manufacturer.replace('\n', " "),
        model.replace('\n', " ")
    );
    let _ = writeln!(source, "schema_version = 1");
    let _ = writeln!(source, "id = {}", quoted(&id));
    let _ = writeln!(source, "version = {}", quoted(&version));
    let _ = writeln!(source, "runtime_api = 1");
    let _ = writeln!(source, "vendor = {}", quoted(&resource.manufacturer));
    let _ = writeln!(source, "model = {}", quoted(&resource.model));
    let _ = writeln!(
        source,
        "description = {}",
        quoted("Draft from a device support recording; physical compatibility unverified.")
    );
    let _ = writeln!(source, "compose = true");
    let base_datapoints = base.map_or(&[][..], |b| b.datapoints.as_slice());
    let base_attributes = base.map_or(&[][..], |b| b.attributes.as_slice());
    let has_datapoints = !datapoints.is_empty() || !base_datapoints.is_empty();
    let has_attributes = !attributes.is_empty() || !base_attributes.is_empty();
    if !has_datapoints && !has_attributes {
        let _ = writeln!(source, "components = []");
    }
    let _ = writeln!(source, "mappings = []");
    let _ = writeln!(source, "\n[[matches]]");
    let _ = writeln!(source, "manufacturer = {}", quoted(manufacturer));
    let _ = writeln!(source, "model = {}", quoted(model));
    let _ = writeln!(source, "endpoint = {}", primary.id);
    let _ = writeln!(
        source,
        "input_clusters = [{}]",
        primary
            .input_clusters
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    let datapoint_component = base_datapoints
        .first()
        .map_or("datapoints".to_owned(), |d| d.component.clone());
    let attribute_component = base_attributes
        .first()
        .map_or("manufacturer_attributes".to_owned(), |a| {
            a.component.clone()
        });
    if has_datapoints {
        let _ = writeln!(
            source,
            "\n[[components]]\nkey = {}\ncapabilities = [\"zeesm.datapoints@1\"]",
            quoted(&datapoint_component)
        );
    }
    if has_attributes && attribute_component != datapoint_component {
        let _ = writeln!(
            source,
            "\n[[components]]\nkey = {}\ncapabilities = [\"zeesm.attributes@1\"]",
            quoted(&attribute_component)
        );
    }
    for d in base_datapoints {
        source.push('\n');
        source.push_str(&toml_table("datapoints", d));
    }
    for (dp, seen) in &datapoints {
        let kind = datapoint_type(seen.wire, &seen.values);
        if seen.wire.is_none() {
            notes.push(format!(
                "Datapoint {dp} arrived only as decoded values; its type {kind} was inferred from them."
            ));
        }
        let endpoint = tuya_endpoint.unwrap_or(seen.endpoint.max(1));
        let _ = write!(source, "\n{}", seen.comment(&format!("datapoint {dp}")));
        let _ = writeln!(
            source,
            "[[datapoints]]\ncomponent = {}\nendpoint = {endpoint}\ndp = {dp}\nproperty = \"dp_{dp}\"\ntype = \"{kind}\"\naccess = \"read\"",
            quoted(&datapoint_component)
        );
        if kind == "enum" {
            let names = seen
                .values
                .iter()
                .filter_map(Value::as_u64)
                .filter(|v| *v <= 255)
                .map(|v| format!("{{ name = \"value_{v}\", value = {v} }}"))
                .collect::<Vec<_>>();
            let _ = writeln!(source, "values = [{}]", names.join(", "));
        }
    }
    for a in base_attributes {
        source.push('\n');
        source.push_str(&toml_table("attributes", a));
    }
    for ((cluster, attribute), seen) in &attributes {
        let Some(kind) = types.get(&(*cluster, *attribute)).copied() else {
            notes.push(format!(
                "Attribute 0x{attribute:04x} of cluster 0x{cluster:04x} was reported but its data type is unknown; run Discover with the device awake, then create the draft again."
            ));
            continue;
        };
        if !matches!(kind, 0x10 | 0x18..=0x1b | 0x20..=0x23 | 0x28..=0x2b | 0x30 | 0x31 | 0x39 | 0x42)
        {
            notes.push(format!(
                "Attribute 0x{attribute:04x} of cluster 0x{cluster:04x} has data type 0x{kind:02x}, which profiles do not describe."
            ));
            continue;
        }
        let property = format!("attribute_{cluster:04x}_{attribute:04x}");
        debug_assert!(property_key(&property));
        let _ = write!(
            source,
            "\n{}",
            seen.comment(&format!(
                "attribute 0x{attribute:04x} of cluster 0x{cluster:04x}"
            ))
        );
        let _ = writeln!(
            source,
            "[[attributes]]\ncomponent = {}\nendpoint = {}\ncluster = 0x{cluster:04X}\nattribute = 0x{attribute:04X}",
            quoted(&attribute_component),
            seen.endpoint.max(1)
        );
        if let Some(code) = seen.manufacturer {
            let _ = writeln!(source, "manufacturer_code = 0x{code:04X}");
        }
        let _ = writeln!(
            source,
            "data_type = 0x{kind:02X}\nproperty = \"{property}\"\naccess = \"read\""
        );
    }
    let candidates = same_as_candidates(model, &datapoints);
    for c in &candidates {
        notes.push(format!(
            "If the device is a rebadged {} {}, a profile with same_as = {{ manufacturer = {}, model = {} }} and no entries reuses its whole interpretation.",
            c["vendor"].as_str().unwrap_or_default(),
            c["model_name"].as_str().unwrap_or_default(),
            quoted(c["manufacturer"].as_str().unwrap_or_default()),
            quoted(c["model"].as_str().unwrap_or_default()),
        ));
    }
    Ok(json!({"source":source,"notes":notes,"same_as":candidates}))
}
/// One datapoint or attribute already described, written back as a TOML table.
fn toml_table(name: &str, value: &impl serde::Serialize) -> String {
    let mut table = toml::map::Map::new();
    table.insert(
        name.to_owned(),
        toml::Value::Array(vec![
            toml::Value::try_from(value).expect("profile entries are TOML values"),
        ]),
    );
    toml::to_string(&table).expect("a table of TOML values serializes")
}
/// Imported Tuya definitions, by a fingerprint of the same model, that report every
/// datapoint the recording saw with the type the definition states for writing it.
fn same_as_candidates(model: &str, datapoints: &BTreeMap<u8, Seen>) -> Vec<Value> {
    if datapoints.len() < CANDIDATE_DATAPOINTS {
        return vec![];
    }
    let same_type = |seen: &Seen, wire: Option<crate::tuya::Wire>| {
        use crate::tuya::Wire;
        let observed = datapoint_type(seen.wire, &seen.values);
        match wire {
            None => true,
            Some(Wire::Bool) => observed == "bool",
            Some(Wire::Value) => observed == "value",
            Some(Wire::Enum) => observed == "enum",
            Some(Wire::String) => observed == "string",
            Some(Wire::Raw) => observed == "raw",
        }
    };
    let mut out = vec![];
    let mut seen_devices = vec![];
    for f in crate::tuya::fingerprints() {
        if f.model.get() != model || seen_devices.contains(&f.device) {
            continue;
        }
        let Some(device) = crate::tuya::devices().get(f.device as usize) else {
            continue;
        };
        seen_devices.push(f.device);
        if datapoints.iter().all(|(dp, seen)| {
            device
                .datapoint(*dp)
                .is_some_and(|d| same_type(seen, d.write))
        }) {
            out.push(
                json!({"manufacturer":f.manufacturer.get(),"model":f.model.get(),
                "vendor":device.vendor.get(),"model_name":device.model.get()}),
            );
            if out.len() == CANDIDATES {
                break;
            }
        }
    }
    out
}
/// The support file: the device, its interpretation, the recording and the draft.
#[allow(clippy::too_many_arguments)]
pub fn bundle(
    d: &Descriptor,
    resource: &Resource,
    assignment: Option<&String>,
    profile_version: Option<&str>,
    backend: &str,
    firmware: Option<&str>,
    recording: Option<&Recording>,
    draft: Value,
) -> Value {
    let ieee_prefix = recording.map(Recording::ieee_prefix).or_else(|| {
        resource
            .external_ids
            .ieee()
            .and_then(crate::support::ieee_value)
            .map(|v| {
                let b = v.to_be_bytes();
                format!("{:02x}:{:02x}:{:02x}", b[0], b[1], b[2])
            })
    });
    let recording = recording.map(|r| {
        let mut value = r.summary();
        value["records"] = json!(
            r.records
                .iter()
                .map(crate::support::Record::json)
                .collect::<Vec<_>>()
        );
        value
    });
    json!({
        "format":"zeesm-support-bundle","version":1,"generated_at":crate::model::now(),
        "gateway":{"version":env!("CARGO_PKG_VERSION"),"source_commit":option_env!("ZEESM_SOURCE_COMMIT")},
        "network":{"backend":backend,"firmware":firmware},
        "device":{
            "manufacturer":d.manufacturer,"model":d.model,"firmware":d.firmware,
            "identity_bytes":d.identity_bytes.iter().map(|(k, v)| (k.to_string(), json!(hex::encode(v)))).collect::<serde_json::Map<_, _>>(),
            "ieee_prefix":ieee_prefix,"node":d.node,"endpoints":d.endpoints(),
            "interview_attributes":d.interview_attributes,
            "interpretation":{"profile_id":resource.profile_id,"profile_version":profile_version,"assignment":assignment,
                "components":resource.components.iter().map(|c| json!({"key":c.key,"endpoint":c.endpoint,
                    "capabilities":c.capabilities.iter().map(|v| v["id"].clone()).collect::<Vec<_>>()})).collect::<Vec<_>>()}
        },
        "recording":recording,
        "draft":draft,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use uuid::Uuid;

    const IEEE: &str = "0x00124b0001020304";
    fn descriptor(model: &str, clusters: Vec<u16>) -> Descriptor {
        Descriptor::from(crate::radio::Description {
            ieee: IEEE.into(),
            manufacturer: "_TZE200_zeesmdraft".into(),
            model: model.into(),
            endpoint: 1,
            clusters,
            profile_id: Some(0x0104),
            device_id: Some(0x0051),
            device_version: None,
            output_clusters: vec![],
            firmware: None,
            identity_bytes: Default::default(),
            interview_attributes: vec![],
            additional_endpoints: vec![],
            node: None,
        })
    }
    fn resource() -> Resource {
        serde_json::from_value(json!({"id":Uuid::nil(),"network_id":Uuid::nil(),"name":"Draft device",
            "manufacturer":"_TZE200_zeesmdraft","model":"TS0601","external_ids":{"ieee":IEEE},
            "components":[],"profile_id":"standard.clusters","revision":"1","availability":"online"}))
        .unwrap()
    }
    fn report(cluster: u16, attribute: u16, value: Value) -> crate::radio::Report {
        crate::radio::Report {
            ieee: IEEE.into(),
            endpoint: 1,
            cluster,
            attribute,
            value,
        }
    }

    #[test]
    fn datapoints_get_placeholder_names_with_the_steps_that_changed_them() {
        let recorder = crate::support::Recorder::new();
        let id = Uuid::new_v4();
        recorder
            .start(id, Uuid::nil(), IEEE, Duration::from_secs(600))
            .unwrap();
        recorder.reading(id, &report(0xef00, 1, json!(false)), vec![]);
        recorder.step(id, "press_once", None).unwrap();
        // A Tuya report frame of dp 1 (bool) true and dp 4 (enum) 2.
        let frame = [
            0x09, 0x10, 0x02, 0x00, 0x05, 0x01, 0x01, 0x00, 0x01, 0x01, 0x04, 0x04, 0x00, 0x01,
            0x02,
        ];
        recorder.frame(
            IEEE,
            true,
            Some(0x0104),
            1,
            0xef00,
            &frame,
            Default::default(),
        );
        recorder.reading(id, &report(0xef00, 1, json!(true)), vec![]);
        recorder.reading(id, &report(0xef00, 4, json!(2)), vec![]);
        recorder.step(id, "change_mode", None).unwrap();
        recorder.reading(id, &report(0xef00, 4, json!(0)), vec![]);
        // An interpreted datapoint is left alone.
        recorder.reading(id, &report(0xef00, 9, json!(3)), vec!["battery".into()]);
        let recording = recorder.snapshot(id).unwrap();
        let d = descriptor("TS0601", vec![0, 4, 5, 0xef00]);
        let value = draft(&d, &resource(), None, Some(&recording)).unwrap();
        let source = value["source"].as_str().unwrap();
        let profile =
            crate::local_profiles::parse(source).unwrap_or_else(|e| panic!("{e}\n{source}"));
        assert!(profile.compose);
        assert_eq!(profile.id, "local.tze200_zeesmdraft.ts0601");
        let dp1 = profile.datapoints.iter().find(|d| d.dp == 1).unwrap();
        assert_eq!(dp1.kind, crate::profiles::DatapointType::Bool);
        assert_eq!(dp1.property, "dp_1");
        let dp4 = profile.datapoints.iter().find(|d| d.dp == 4).unwrap();
        assert_eq!(dp4.kind, crate::profiles::DatapointType::Enum);
        assert_eq!(dp4.values.len(), 2);
        assert!(!profile.datapoints.iter().any(|d| d.dp == 9));
        assert!(
            source.contains("# datapoint 1: changed during before any step, press_once"),
            "{source}"
        );
        assert!(
            source.contains("# datapoint 4: changed during press_once, change_mode"),
            "{source}"
        );
        assert!(profile.matches[0].model.as_deref() == Some("TS0601"));
    }

    #[test]
    fn manufacturer_attributes_need_a_data_type_from_frames_or_discovery() {
        let recorder = crate::support::Recorder::new();
        let id = Uuid::new_v4();
        recorder
            .start(id, Uuid::nil(), IEEE, Duration::from_secs(600))
            .unwrap();
        // A manufacturer-specific report of 0xfcc0/0x0009, uint8 1.
        let frame = [0x1c, 0x5f, 0x11, 0x03, 0x0a, 0x09, 0x00, 0x20, 0x01];
        recorder.frame(
            IEEE,
            true,
            Some(0x0104),
            1,
            0xfcc0,
            &frame,
            Default::default(),
        );
        recorder.reading(id, &report(0xfcc0, 9, json!(1)), vec![]);
        recorder.reading(id, &report(0xfc11, 2, json!(5)), vec![]);
        let recording = recorder.snapshot(id).unwrap();
        let d = descriptor("lumi.example", vec![0, 6]);
        let value = draft(&d, &resource(), None, Some(&recording)).unwrap();
        let source = value["source"].as_str().unwrap();
        let profile =
            crate::local_profiles::parse(source).unwrap_or_else(|e| panic!("{e}\n{source}"));
        assert_eq!(profile.attributes.len(), 1);
        let a = &profile.attributes[0];
        assert_eq!((a.cluster, a.attribute, a.data_type), (0xfcc0, 9, 0x20));
        assert_eq!(a.manufacturer_code, Some(0x115f));
        assert_eq!(a.property, "attribute_fcc0_0009");
        let notes = value["notes"].to_string();
        assert!(notes.contains("0x0002 of cluster 0xfc11"), "{notes}");
        // Discovery supplies the missing type.
        recorder.discovery(
            id,
            vec![json!({"endpoint":1,"cluster":0xfc11,"attributes":[{"id":2,"data_type":0x21}]})],
        );
        let recording = recorder.snapshot(id).unwrap();
        let value = draft(&d, &resource(), None, Some(&recording)).unwrap();
        let profile = crate::local_profiles::parse(value["source"].as_str().unwrap()).unwrap();
        assert_eq!(profile.attributes.len(), 2);
    }

    #[test]
    fn a_device_without_identity_or_recording_gets_a_refusal_or_a_fingerprint_only_draft() {
        let mut d = descriptor(crate::radio::UNIDENTIFIED_MODEL, vec![0]);
        d.manufacturer = crate::radio::UNKNOWN_MANUFACTURER.into();
        assert!(draft(&d, &resource(), None, None).is_err());
        let d = descriptor("TS0601", vec![0, 4, 5, 0xef00]);
        let value = draft(&d, &resource(), None, None).unwrap();
        let profile = crate::local_profiles::parse(value["source"].as_str().unwrap()).unwrap();
        assert!(profile.components.is_empty() && profile.compose);
        assert!(value["notes"][0].as_str().unwrap().contains("No recording"));
    }

    #[test]
    fn same_as_candidates_need_three_datapoints_of_the_stated_types() {
        // A TS0601 definition with three datapoints written as booleans or values.
        let (device, dps) = crate::tuya::fingerprints()
            .iter()
            .filter(|f| f.model.get() == "TS0601")
            .filter_map(|f| crate::tuya::devices().get(f.device as usize))
            .find_map(|d| {
                let dps = d
                    .datapoints
                    .iter()
                    .filter(|p| {
                        matches!(
                            p.write,
                            Some(crate::tuya::Wire::Bool | crate::tuya::Wire::Value)
                        )
                    })
                    .map(|p| (p.dp, p.write))
                    .take(3)
                    .collect::<Vec<_>>();
                (dps.len() == 3).then_some((d, dps))
            })
            .unwrap();
        let seen = |entries: &[(u8, Option<crate::tuya::Wire>)]| {
            entries
                .iter()
                .map(|(dp, wire)| {
                    let mut seen = Seen::default();
                    let value = match wire {
                        Some(crate::tuya::Wire::Bool) => json!(true),
                        _ => json!(10),
                    };
                    seen.observe(value, Some("step"));
                    (*dp, seen)
                })
                .collect::<BTreeMap<_, _>>()
        };
        assert!(same_as_candidates("TS0601", &seen(&dps[..2])).is_empty());
        // Every candidate's definition reports each datapoint, written with the type seen.
        let definition = |c: &Value| {
            crate::tuya::fingerprints()
                .iter()
                .find(|f| f.manufacturer.get() == c["manufacturer"] && f.model.get() == c["model"])
                .and_then(|f| crate::tuya::devices().get(f.device as usize))
                .unwrap()
        };
        let fits = |c: &Value, observed: &BTreeMap<u8, Seen>| {
            observed.iter().all(|(dp, seen)| {
                definition(c).datapoint(*dp).is_some_and(|d| {
                    d.write.is_none_or(|w| {
                        let kind = datapoint_type(seen.wire, &seen.values);
                        matches!(
                            (w, kind),
                            (crate::tuya::Wire::Bool, "bool") | (crate::tuya::Wire::Value, "value")
                        )
                    })
                })
            })
        };
        let observed = seen(&dps);
        let candidates = same_as_candidates("TS0601", &observed);
        assert!(!candidates.is_empty() && candidates.len() <= CANDIDATES);
        assert!(
            candidates.iter().all(|c| fits(c, &observed)),
            "{candidates:?}"
        );
        assert!(
            candidates
                .iter()
                .any(|c| definition(c).key.get() == device.key.get())
                || candidates.len() == CANDIDATES
        );
        // Seeing values where a definition writes booleans rules that definition out.
        let mut values = seen(&dps);
        for seen in values.values_mut() {
            *seen = Seen::default();
            seen.observe(json!(10), Some("step"));
        }
        let candidates = same_as_candidates("TS0601", &values);
        assert!(
            candidates.iter().all(|c| fits(c, &values)),
            "{candidates:?}"
        );
    }

    #[test]
    fn file_names_and_ids_keep_safe_characters_only() {
        assert_eq!(file_name_part("TS0601"), "TS0601");
        assert_eq!(file_name_part("a/b\\c\"d"), "a_b_c_d");
        assert_eq!(file_name_part("///"), "device");
        assert_eq!(slug("_TZE200 Example!!"), "tze200_example");
        assert_eq!(next_version("1.2.3"), "1.2.4");
        assert_eq!(next_version("draft"), "draft.1");
    }

    #[test]
    fn bundles_cut_the_ieee_address_to_its_prefix() {
        let d = descriptor("TS0601", vec![0, 4, 5, 0xef00]);
        let value = bundle(
            &d,
            &resource(),
            None,
            None,
            "emulator",
            None,
            None,
            json!(null),
        );
        assert_eq!(value["device"]["ieee_prefix"], "00:12:4b");
        assert!(!value.to_string().contains("0001020304"));
        assert_eq!(value["format"], "zeesm-support-bundle");
    }
}
