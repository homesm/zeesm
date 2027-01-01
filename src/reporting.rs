//! Typed reporting metadata and admission. Device readback is authoritative.
use crate::{
    model::*,
    profiles::{Mapping, Plan},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// At most this many reporting configurations are recorded per device; a device that has
/// more keeps the first ones recorded and later ones are not added.
pub const CONFIGURED_LIMIT: usize = 64;
/// One reporting configuration the gateway knows a device has: written when the device's own
/// readback confirmed it (a verified `reporting.configure` or a `reporting.read`), or imported
/// with the device from the application that configured it. Entries are kept sorted by
/// endpoint, cluster and attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct Configured {
    pub endpoint: u8,
    pub cluster: u16,
    pub attribute: u16,
    pub minimum_interval_s: u16,
    /// 0 reports on change only.
    pub maximum_interval_s: u16,
    /// The raw reportable change; absent for attributes without one (discrete types).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_raw: Option<u64>,
    /// The manufacturer code of a manufacturer-specific attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<u16>,
}
impl Configured {
    fn key(&self) -> (u8, u16, u16) {
        (self.endpoint, self.cluster, self.attribute)
    }
}
/// Where a component's reportable property lives: endpoint, cluster, attribute and
/// manufacturer code, as [`prepare`] addresses it.
pub fn locate(
    plan: Option<&Plan>,
    component: &Component,
    property: &str,
) -> Option<(u8, u16, u16, Option<u16>)> {
    plan.into_iter()
        .flat_map(|p| p.mappings())
        .filter(|m| m.component == component.key)
        .find_map(|m| {
            attribute(m, property).map(|a| (m.endpoint, m.cluster, a.attribute, a.manufacturer))
        })
}
/// A device's record after a verified readback of one attribute's reporting (`configuration`
/// as the backend reports it): a disabled configuration leaves the record, another one
/// replaces or joins it. `None` when nothing changes, including a new entry past
/// [`CONFIGURED_LIMIT`].
pub fn recorded(
    entries: &[Configured],
    (endpoint, cluster, attribute, manufacturer): (u8, u16, u16, Option<u16>),
    configuration: &Value,
) -> Option<Vec<Configured>> {
    let key = (endpoint, cluster, attribute);
    let position = entries.binary_search_by_key(&key, Configured::key);
    let mut next = entries.to_vec();
    if configuration["mode"] == "disabled" {
        next.remove(position.ok()?);
        return Some(next);
    }
    let entry = Configured {
        endpoint,
        cluster,
        attribute,
        minimum_interval_s: u16::try_from(configuration["minimum_interval_s"].as_u64()?).ok()?,
        maximum_interval_s: u16::try_from(configuration["maximum_interval_s"].as_u64()?).ok()?,
        change_raw: configuration["change_raw"].as_u64(),
        manufacturer,
    };
    match position {
        Ok(at) if next[at] == entry => return None,
        Ok(at) => next[at] = entry,
        Err(_) if next.len() >= CONFIGURED_LIMIT => return None,
        Err(at) => next.insert(at, entry),
    }
    Some(next)
}

pub struct Attribute {
    pub property: &'static str,
    pub attribute: u16,
    pub data_type: u8,
    pub change_bytes: usize,
    pub change_max: u64,
    pub change_unit: &'static str,
    /// Manufacturer code for manufacturer-specific attributes.
    pub manufacturer: Option<u16>,
}
/// Reporting shape of a ZCL type: discrete types take no change threshold; analog integers
/// take one of the attribute's width (bounded by the shared raw limit); floating-point
/// thresholds are fixed at zero.
pub fn shape(kind: u16) -> Option<(u8, usize, u64, &'static str)> {
    let limit = 65534u64;
    Some(match kind {
        0x08..=0x10 | 0x18..=0x1f | 0x30 | 0x31 => (kind as u8, 0, 0, "not applicable"),
        0x20..=0x27 => {
            let bytes = (kind - 0x1f) as usize;
            let max = if bytes >= 8 {
                u64::MAX
            } else {
                (1u64 << (8 * bytes)) - 2
            };
            (kind as u8, bytes, max.min(limit), "one raw device unit")
        }
        0x28..=0x2f => {
            let bytes = (kind - 0x27) as usize;
            (
                (kind as u8),
                bytes,
                ((1u64 << (8 * bytes - 1)) - 1).min(limit),
                "one raw device unit",
            )
        }
        0x38 => (0x38, 2, 0, "zero only for floating-point attributes"),
        0x39 => (0x39, 4, 0, "zero only for floating-point attributes"),
        0x3a => (0x3a, 8, 0, "zero only for floating-point attributes"),
        _ => return None,
    })
}
fn from_spec(cluster: u16, attribute: u16, property: &'static str) -> Option<Attribute> {
    let a = crate::zcl_types::cluster(cluster)?.attribute(attribute)?;
    let (data_type, change_bytes, change_max, change_unit) = shape(a.kind)?;
    Some(Attribute {
        property,
        attribute,
        data_type,
        change_bytes,
        change_max,
        change_unit,
        manufacturer: None,
    })
}
/// Reporting metadata of one mapped property.
pub fn attribute(m: &Mapping, property: &str) -> Option<Attribute> {
    attributes(m).find(|a| a.property == property)
}
/// Reportable properties of one mapping: the fixed standard primitives, a friendly
/// capability's first property per attribute, or a generic cluster's reportable attributes.
pub fn attributes(m: &Mapping) -> Box<dyn Iterator<Item = Attribute> + '_> {
    if let Some(s) = crate::zcl_semantic::by_primitive(&m.primitive) {
        return Box::new(
            s.properties
                .iter()
                .find(|p| p.attribute == m.attribute)
                .and_then(|p| from_spec(m.cluster, m.attribute, p.name))
                .into_iter(),
        );
    }
    // Imported manufacturer attributes whose definitions configure reporting.
    if m.primitive == crate::vendor::PRIMITIVE {
        return Box::new(
            crate::vendor::by_capability(&m.capability)
                .into_iter()
                .flat_map(|v| v.attributes())
                .filter(|a| {
                    a.cluster == m.cluster
                        && a.attribute == m.attribute
                        && a.reporting.is_some()
                        && a.endpoint.is_none_or(|e| e == m.endpoint)
                })
                .filter_map(|a| {
                    let (data_type, change_bytes, change_max, change_unit) = shape(a.kind.into())?;
                    Some(Attribute {
                        property: a.name.get(),
                        attribute: a.attribute,
                        data_type,
                        change_bytes,
                        change_max,
                        change_unit,
                        manufacturer: a.manufacturer,
                    })
                })
                .collect::<Vec<_>>()
                .into_iter(),
        );
    }
    if m.primitive == crate::zcl_types::PRIMITIVE {
        return Box::new(
            crate::zcl_types::cluster(m.cluster)
                .into_iter()
                .flat_map(|c| c.attributes)
                .filter(|a| a.reportable())
                .filter_map(|a| from_spec(m.cluster, a.id, a.name.get())),
        );
    }
    Box::new(
        primitive(&m.primitive)
            .map(|mut a| {
                a.attribute = m.attribute;
                a
            })
            .into_iter(),
    )
}
fn primitive(primitive: &str) -> Option<Attribute> {
    let (property, data_type, change_bytes, change_max, change_unit) = match primitive {
        "zcl.on_off" => ("on", 0x10, 0, 0, "not applicable"),
        "zcl.temperature" => (
            "temperature",
            0x29,
            2,
            32767,
            "0.01 °C, before profile scaling",
        ),
        "zcl.humidity" => (
            "humidity",
            0x21,
            2,
            65534,
            "0.01 percentage point, before profile scaling",
        ),
        "zcl.level" => ("level", 0x20, 1, 254, "one level step"),
        "zcl.color_x" => ("color_x", 0x21, 2, 65279, "1/65536 coordinate"),
        "zcl.color_y" => ("color_y", 0x21, 2, 65279, "1/65536 coordinate"),
        "zcl.color_hue" => ("hue", 0x20, 1, 254, "360/254 degree"),
        "zcl.color_saturation" => ("saturation", 0x20, 1, 254, "100/254 percentage point"),
        "zcl.color_temperature" => ("color_temperature_mired", 0x21, 2, 65279, "one mired"),
        "zcl.color_mode" => ("color_mode", 0x30, 0, 0, "not applicable"),
        "zcl.battery" => (
            "battery",
            0x20,
            1,
            254,
            "0.5 percentage point, before profile scaling",
        ),
        crate::measurement::VOLTAGE_PRIMITIVE => {
            (crate::measurement::VOLTAGE_PROPERTY, 0x20, 1, 254, "100 mV")
        }
        "zcl.illuminance" => (
            "illuminance",
            0x21,
            2,
            65534,
            "one raw logarithmic Zigbee unit",
        ),
        "zcl.occupancy" => ("occupancy", 0x18, 0, 0, "not applicable"),
        _ => return None,
    };
    Some(Attribute {
        property,
        attribute: 0,
        data_type,
        change_bytes,
        change_max,
        change_unit,
        manufacturer: None,
    })
}
pub fn options(resource: &Resource, plan: Option<&Plan>) -> Vec<Value> {
    plan.into_iter().flat_map(|p| p.mappings()).flat_map(|m| {
        let c = resource.components.iter().find(|c| c.key == m.component);
        attributes(m).filter_map(move |a| {
            let c = c?;
            Some(json!({"component_id":c.id,"component_key":c.key,"property":a.property,"cluster":m.cluster,"attribute":a.attribute,"data_type":a.data_type,"change_required":a.change_bytes>0,"change_max":a.change_max,"change_unit":a.change_unit}))
        })
    }).take(512).collect()
}
pub fn prepare(
    plan: Option<&Plan>,
    component: &Component,
    request: &OperationRequest,
) -> ApiResult<Value> {
    let property = request.arguments["property"]
        .as_str()
        .ok_or_else(|| ApiError::invalid("property required"))?;
    let (m, a) = plan
        .into_iter()
        .flat_map(|p| p.mappings())
        .filter(|m| m.component == component.key)
        .find_map(|m| attribute(m, property).map(|a| (m, a)))
        .ok_or_else(|| {
            ApiError::new(
                422,
                "unsupported_reporting",
                "no validated reporting mapping for this property",
            )
        })?;
    if request.action == "reporting.configure" {
        let min = request.arguments["minimum_interval_s"]
            .as_u64()
            .ok_or_else(|| ApiError::invalid("minimum interval required"))?;
        let max = request.arguments["maximum_interval_s"]
            .as_u64()
            .ok_or_else(|| ApiError::invalid("maximum interval required"))?;
        if min > 65535
            || max > 65535
            || (min == 65535 && max != 0)
            || (max != 0 && max != 65535 && min > max)
        {
            return Err(ApiError::invalid("invalid reporting interval relationship"));
        }
        if a.change_bytes == 0 {
            if request.arguments.get("change_raw").is_some() {
                return Err(ApiError::invalid(
                    "discrete attributes do not accept a change threshold",
                ));
            }
        } else if request.arguments["change_raw"]
            .as_u64()
            .is_none_or(|c| c > a.change_max)
        {
            return Err(ApiError::invalid(
                "analog attributes require an in-range raw change threshold",
            ));
        }
        if a.change_bytes > 0
            && (min == 65535 || max == 65535)
            && request.arguments["change_raw"] != 0
        {
            return Err(ApiError::invalid(
                "disabling reporting or restoring defaults requires a zero change threshold",
            ));
        }
    }
    let mut args = request.arguments.clone();
    // A manufacturer attribute can map on another endpoint than its component's.
    args["endpoint"] = json!(m.endpoint);
    args["cluster"] = json!(m.cluster);
    args["attribute"] = json!(a.attribute);
    args["data_type"] = json!(a.data_type);
    args["change_bytes"] = json!(a.change_bytes);
    if let Some(code) = a.manufacturer {
        args["manufacturer"] = json!(code);
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configuration(min: u16, max: u16, change: Option<u64>) -> Value {
        let mut v = json!({"data_type":0x29,"minimum_interval_s":min,"maximum_interval_s":max,
            "mode":if max==65535{"disabled"}else if max==0{"change_only"}else{"periodic_and_change"}});
        if let Some(c) = change {
            v["change_raw"] = json!(c);
        }
        v
    }

    #[test]
    fn verified_readbacks_replace_join_and_leave_the_record_in_order() {
        let temperature = (1, 0x0402, 0, None);
        let first = recorded(&[], temperature, &configuration(10, 300, Some(50))).unwrap();
        assert_eq!(
            first,
            vec![Configured {
                endpoint: 1,
                cluster: 0x0402,
                attribute: 0,
                minimum_interval_s: 10,
                maximum_interval_s: 300,
                change_raw: Some(50),
                manufacturer: None,
            }]
        );
        // The same readback changes nothing; another one replaces the entry.
        assert_eq!(
            recorded(&first, temperature, &configuration(10, 300, Some(50))),
            None
        );
        let replaced = recorded(&first, temperature, &configuration(30, 600, Some(10))).unwrap();
        assert_eq!(replaced.len(), 1);
        assert_eq!(replaced[0].minimum_interval_s, 30);
        // A discrete attribute on an earlier endpoint joins in order, without a change.
        let switch = recorded(&replaced, (1, 0x0006, 0, None), &configuration(0, 0, None)).unwrap();
        assert_eq!(
            switch
                .iter()
                .map(|c| (c.cluster, c.change_raw))
                .collect::<Vec<_>>(),
            vec![(0x0006, None), (0x0402, Some(10))]
        );
        // Disabled reporting leaves the record; disabling an unknown one changes nothing.
        let disabled = recorded(&switch, temperature, &configuration(0, 65535, Some(0))).unwrap();
        assert_eq!(disabled.len(), 1);
        assert_eq!(disabled[0].cluster, 0x0006);
        assert_eq!(
            recorded(
                &disabled,
                (2, 0x0006, 0, None),
                &configuration(0, 65535, None)
            ),
            None
        );
        // A malformed readback is never recorded.
        assert_eq!(
            recorded(&[], temperature, &json!({"mode":"periodic_and_change"})),
            None
        );
    }

    #[test]
    fn a_full_record_keeps_its_entries_and_still_takes_changes() {
        let mut entries = vec![];
        for attribute in 0..CONFIGURED_LIMIT as u16 {
            entries = recorded(
                &entries,
                (1, 0xfc00, attribute, Some(0x115f)),
                &configuration(1, 60, Some(1)),
            )
            .unwrap();
        }
        assert_eq!(entries.len(), CONFIGURED_LIMIT);
        assert_eq!(
            recorded(
                &entries,
                (1, 0xfc00, 999, None),
                &configuration(1, 60, Some(1))
            ),
            None
        );
        let changed = recorded(
            &entries,
            (1, 0xfc00, 3, Some(0x115f)),
            &configuration(5, 60, Some(1)),
        )
        .unwrap();
        assert_eq!(changed[3].minimum_interval_s, 5);
        assert_eq!(changed[3].manufacturer, Some(0x115f));
    }
}
