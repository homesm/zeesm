//! Static ZCL cluster definitions and typed value encoding for every standard cluster.
//! The tables live in read-only memory (`zcl_spec.rs` is generated); lookups allocate nothing.
use anyhow::{Result, bail, ensure};
use serde_json::Value;

use zeesm_tables::zcl as spec;
pub use zeesm_tables::zcl::{Attribute, Cluster, Command, Parameter, REPORT, WRITE};

/// The cluster-wide mapping attribute: every defined attribute of the cluster.
pub const ALL_ATTRIBUTES: u16 = 0xffff;
/// Mapping primitive for generic exposure of a standard cluster.
pub const PRIMITIVE: &str = "zcl.cluster";

pub fn clusters() -> &'static [Cluster] {
    &spec::CLUSTERS
}
pub fn cluster(id: u16) -> Option<&'static Cluster> {
    spec::CLUSTERS
        .binary_search_by_key(&id, |c| c.id)
        .ok()
        .map(|i| &spec::CLUSTERS[i])
}
/// Clusters exposed generically when no semantic profile claims them. Identity,
/// group/scene/OTA management, commissioning and tunnelling clusters have dedicated owners.
pub fn exposed(id: u16) -> bool {
    !matches!(
        id,
        0x0000 | 0x0004 | 0x0005 | 0x0015 | 0x0019 | 0x0021
            ..=0x0025 | 0x003d | 0x0600 | 0x0601 | 0x0614 | 0x0615 | 0x0617 | 0x0704 | 0x1000
    ) && cluster(id).is_some()
}
pub fn capability_id(cluster: &Cluster) -> String {
    format!("zeesm.zcl.{}@1", cluster.key)
}
/// Cluster for a generic capability identifier `zeesm.zcl.<key>@1`.
pub fn capability_cluster(id: &str) -> Option<&'static Cluster> {
    let key = id.strip_prefix("zeesm.zcl.")?.strip_suffix("@1")?;
    spec::CLUSTERS.iter().find(|c| c.key == key)
}
/// Commands whose parameters all have scalar encodings can be sent generically.
pub fn sendable(command: &Command) -> bool {
    command
        .parameters
        .iter()
        .all(|p| json_type(p.kind).is_some() && p.kind != 0x38)
}
/// Generic capability: every attribute with a scalar type as a property, plus
/// typed attribute writes and cluster commands where the cluster defines them.
pub fn capability(cluster: &Cluster) -> Value {
    let mut properties = serde_json::Map::new();
    for a in cluster.attributes {
        if let Some(kind) = json_type(a.kind) {
            properties.insert(
                a.name.into(),
                serde_json::json!({"type":kind,"access":if a.writable(){"read_write"}else{"read"},"zcl_attribute":a.id,"zcl_type":a.kind}),
            );
        }
    }
    let writable = cluster
        .attributes
        .iter()
        .filter(|a| a.writable() && json_type(a.kind).is_some() && a.kind != 0x38)
        .map(|a| a.name)
        .collect::<Vec<_>>();
    let commands_list = cluster
        .commands
        .iter()
        .filter(|c| sendable(c))
        .map(|c| c.name)
        .collect::<Vec<_>>();
    let mut commands = serde_json::Map::new();
    if !writable.is_empty() {
        commands.insert(
            "zcl.write".into(),
            serde_json::json!({"arguments":{"attribute":{"type":"string","enum":writable},"value":{}},"permission":"control","idempotent":true}),
        );
    }
    if !commands_list.is_empty() {
        commands.insert(
            "zcl.command".into(),
            serde_json::json!({"arguments":{"command":{"type":"string","enum":commands_list},"arguments":{"type":"object"}},"permission":"control","idempotent":false}),
        );
    }
    serde_json::json!({"id":format!("zeesm.zcl.{}",cluster.key),"schema_major":1,"cluster":cluster.name,"cluster_id":cluster.id,"properties":properties,"commands":commands,"events":{}})
}
/// Generic decoding keeps the wire value: booleans, integers (enums and bitmaps as
/// numbers), floats and strings. Unknown attributes are not exposed.
pub fn decode(cluster: u16, attribute: u16, value: &Value) -> Option<(&'static str, Value)> {
    let a = self::cluster(cluster)?.attribute(attribute)?;
    json_type(a.kind)?;
    let value = match (a.kind, value) {
        (0x10, Value::Number(n)) => Value::Bool(n.as_u64()? != 0),
        (_, v) => v.clone(),
    };
    Some((a.name.get(), value))
}

/// JSON schema type for a ZCL data type, or `None` when the generic surface does not
/// expose it (structured, array and buffer types).
pub fn json_type(kind: u16) -> Option<&'static str> {
    Some(match kind {
        0x10 => "boolean",
        0x08..=0x0f | 0x18..=0x1f | 0x20..=0x2f | 0x30 | 0x31 | 0xe0..=0xe2 | 0xe8..=0xea => {
            "integer"
        }
        0x38..=0x3a => "number",
        0x41..=0x44 | 0xf0 | 0xf1 => "string",
        _ => return None,
    })
}
/// Short ZCL data type name of a scalar type, for display next to its JSON type.
pub fn type_name(kind: u16) -> Option<&'static str> {
    const DATA: [&str; 8] = [
        "data8", "data16", "data24", "data32", "data40", "data48", "data56", "data64",
    ];
    const BITMAP: [&str; 8] = [
        "bitmap8", "bitmap16", "bitmap24", "bitmap32", "bitmap40", "bitmap48", "bitmap56",
        "bitmap64",
    ];
    const UNSIGNED: [&str; 8] = [
        "uint8", "uint16", "uint24", "uint32", "uint40", "uint48", "uint56", "uint64",
    ];
    const SIGNED: [&str; 8] = [
        "int8", "int16", "int24", "int32", "int40", "int48", "int56", "int64",
    ];
    Some(match kind {
        0x08..=0x0f => DATA[usize::from(kind - 0x08)],
        0x10 => "bool",
        0x18..=0x1f => BITMAP[usize::from(kind - 0x18)],
        0x20..=0x27 => UNSIGNED[usize::from(kind - 0x20)],
        0x28..=0x2f => SIGNED[usize::from(kind - 0x28)],
        0x30 => "enum8",
        0x31 => "enum16",
        0x38 => "semi",
        0x39 => "single",
        0x3a => "double",
        0x41 => "octet_string",
        0x42 => "char_string",
        0x43 => "long_octet_string",
        0x44 => "long_char_string",
        0xe0 => "time_of_day",
        0xe1 => "date",
        0xe2 => "utc_time",
        0xe8 => "cluster_id",
        0xe9 => "attribute_id",
        0xea => "bacnet_oid",
        0xf0 => "ieee_address",
        0xf1 => "security_key",
        _ => return None,
    })
}
/// JSON schema of the values `encode` accepts for a type, or `None` when the generic
/// surface cannot encode it (semi-precision, long strings and security keys).
pub fn value_schema(kind: u16) -> Option<Value> {
    use serde_json::json;
    Some(match kind {
        0x10 => json!({"type":"boolean"}),
        0x28..=0x2f => {
            let bits = width(kind)? as u32 * 8;
            let (minimum, maximum) = if bits < 64 {
                (-(1i64 << (bits - 1)), (1i64 << (bits - 1)) - 1)
            } else {
                (i64::MIN, i64::MAX)
            };
            json!({"type":"integer","minimum":minimum,"maximum":maximum})
        }
        0x39 | 0x3a => json!({"type":"number"}),
        0x41 | 0x42 => json!({"type":"string","maxLength":254}),
        0xf0 => json!({"type":"string","format":"hex64","minLength":18,"maxLength":18}),
        0x38 | 0x43 | 0x44 | 0xf1 => return None,
        _ if json_type(kind) == Some("integer") => {
            let bytes = width(kind)?;
            let maximum = if bytes < 8 {
                (1u64 << (bytes * 8)) - 1
            } else {
                u64::MAX
            };
            json!({"type":"integer","minimum":0,"maximum":maximum})
        }
        _ => return None,
    })
}
fn width(kind: u16) -> Option<usize> {
    Some(match kind {
        0x08..=0x0f => (kind - 0x08 + 1) as usize,
        0x10 => 1,
        0x18..=0x1f => (kind - 0x18 + 1) as usize,
        0x20..=0x27 => (kind - 0x20 + 1) as usize,
        0x28..=0x2f => (kind - 0x28 + 1) as usize,
        0x30 => 1,
        0x31 => 2,
        0xe0..=0xe2 => 4,
        0xe8 | 0xe9 => 2,
        0xea => 4,
        _ => return None,
    })
}
/// Encode one value of a scalar ZCL type in little-endian wire order.
pub fn encode(kind: u16, value: &Value) -> Result<Vec<u8>> {
    match kind {
        0x10 => Ok(vec![u8::from(
            value
                .as_bool()
                .ok_or_else(|| anyhow::anyhow!("boolean required"))?,
        )]),
        0x28..=0x2f => {
            let n = value
                .as_i64()
                .ok_or_else(|| anyhow::anyhow!("integer required"))?;
            let bytes = width(kind).unwrap();
            let bits = bytes as u32 * 8;
            if bits < 64 {
                let limit = 1i64 << (bits - 1);
                ensure!((-limit..limit).contains(&n), "integer out of range");
            }
            Ok(n.to_le_bytes()[..bytes].to_vec())
        }
        0x38 => bail!("semi-precision values are not writable through the generic surface"),
        0x39 => {
            let n = value
                .as_f64()
                .filter(|v| v.is_finite())
                .ok_or_else(|| anyhow::anyhow!("finite number required"))?;
            Ok((n as f32).to_le_bytes().to_vec())
        }
        0x3a => {
            let n = value
                .as_f64()
                .filter(|v| v.is_finite())
                .ok_or_else(|| anyhow::anyhow!("finite number required"))?;
            Ok(n.to_le_bytes().to_vec())
        }
        0x41 | 0x42 => {
            let s = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("string required"))?;
            ensure!(s.len() < 255, "string too long");
            let mut out = vec![s.len() as u8];
            out.extend(s.as_bytes());
            Ok(out)
        }
        0xf0 => {
            let s = value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("IEEE address required"))?;
            let n = u64::from_str_radix(s.trim_start_matches("0x"), 16)?;
            ensure!(
                s.starts_with("0x") && s.len() == 18,
                "IEEE address required"
            );
            Ok(n.to_le_bytes().to_vec())
        }
        _ => {
            let bytes = width(kind).ok_or_else(|| anyhow::anyhow!("unsupported ZCL type"))?;
            let n = value
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("unsigned integer required"))?;
            if bytes < 8 {
                ensure!(n < 1u64 << (bytes * 8), "integer out of range");
            }
            Ok(n.to_le_bytes()[..bytes].to_vec())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn standard_clusters_are_sorted_named_and_typed() {
        assert!(clusters().windows(2).all(|w| w[0].id < w[1].id));
        assert!(clusters().len() >= 120);
        let pressure = cluster(0x0403).unwrap();
        assert_eq!(pressure.name, "msPressureMeasurement");
        assert_eq!(pressure.attribute(0).unwrap().name, "measured_value");
        let thermostat = cluster(0x0201).unwrap();
        assert!(
            thermostat
                .attribute_named("occupied_heating_setpoint")
                .unwrap()
                .writable()
        );
        assert!(cluster(0x0102).unwrap().command_named("up_open").is_some());
        assert!(
            cluster(0xef00).is_none(),
            "manufacturer clusters belong to handlers"
        );
    }
    #[test]
    fn scalar_values_encode_in_wire_order_with_range_checks() {
        assert_eq!(encode(0x29, &json!(-2)).unwrap(), vec![0xfe, 0xff]);
        assert_eq!(encode(0x21, &json!(2000)).unwrap(), vec![0xd0, 0x07]);
        assert!(encode(0x20, &json!(256)).is_err());
        assert_eq!(encode(0x10, &json!(true)).unwrap(), vec![1]);
        assert_eq!(encode(0x42, &json!("ab")).unwrap(), vec![2, b'a', b'b']);
        assert_eq!(
            encode(0xf0, &json!("0x00124b0000000001")).unwrap(),
            0x00124b0000000001u64.to_le_bytes()
        );
    }
    #[test]
    fn value_schemas_describe_exactly_what_the_encoder_accepts() {
        assert_eq!(
            value_schema(0x21).unwrap(),
            json!({"type":"integer","minimum":0,"maximum":65535})
        );
        assert_eq!(
            value_schema(0x29).unwrap(),
            json!({"type":"integer","minimum":-32768,"maximum":32767})
        );
        assert_eq!(type_name(0x29), Some("int16"));
        assert_eq!(type_name(0x30), Some("enum8"));
        for kind in [0x38, 0x43, 0x44, 0xf1, 0x48, 0x4c] {
            assert!(value_schema(kind).is_none(), "{kind:#x}");
        }
        for kind in 0..=0xffu16 {
            let Some(schema) = value_schema(kind) else {
                continue;
            };
            assert_eq!(schema["type"], json_type(kind).unwrap(), "{kind:#x}");
            assert!(type_name(kind).is_some(), "{kind:#x}");
            if schema["type"] == "integer" {
                assert!(encode(kind, &schema["minimum"]).is_ok(), "{kind:#x}");
                assert!(encode(kind, &schema["maximum"]).is_ok(), "{kind:#x}");
                if let Some(above) = schema["maximum"].as_i64().and_then(|m| m.checked_add(1)) {
                    assert!(encode(kind, &json!(above)).is_err(), "{kind:#x}");
                }
            }
        }
    }
}
