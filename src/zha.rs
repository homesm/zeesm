//! Versioned HA projection. No HA object model or Zigbee execution lives here.
use crate::model::*;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub const METHODS: &[&str] = &[
    "zha.hello",
    "zha.inventory.page",
    "zha.state.get",
    "zha.actions.list",
    "zha.command",
    "zha.manage",
    "zha.operations.get",
    "zha.operations.cancel",
    "zha.subscribe",
    "zha.unsubscribe",
];
pub enum Request {
    Query {
        collection: String,
        id: Option<String>,
        limit: usize,
        cursor: Option<String>,
    },
    Changes {
        after: Option<Cursor>,
        filter: crate::stream_filter::Filter,
    },
    Submit {
        request: OperationRequest,
        manage: bool,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    rpc_major: u32,
    entity_schema: u32,
}

pub fn hello(params: &Value, info: Value) -> ApiResult<Value> {
    let p: Hello = serde_json::from_value(params.clone())
        .map_err(|_| ApiError::invalid("rpc_major and entity_schema required"))?;
    if p.rpc_major != 1 || p.entity_schema != 1 {
        return Err(ApiError::new(
            409,
            "incompatible_version",
            "supported RPC major and entity schema are 1",
        ));
    }
    Ok(
        json!({"rpc_major":1,"entity_schema":1,"server":info,"methods":METHODS,"domains":["switch","sensor","binary_sensor","number"],"limits":{"message_bytes":262144,"subscriptions":8,"snapshot_seconds":10},"real_ha_verified":false}),
    )
}

pub fn blocked(resource: &Resource, owned: &crate::mqtt_discovery::Ownership) -> bool {
    owned.resources.contains(&resource.id)
        || owned.unknown_networks.contains(&resource.network_id)
        || owned.unshared_networks.contains(&resource.network_id)
}

pub fn resource(value: &mut Value, owned: &crate::mqtt_discovery::Ownership) {
    let Ok(r) = serde_json::from_value::<Resource>(value.clone()) else {
        return;
    };
    let reason = if owned.unshared_networks.contains(&r.network_id) {
        Some("network_not_shared")
    } else if r.ha_exposure != HaExposure::Zha {
        Some("exposure_not_selected")
    } else if blocked(&r, owned) {
        Some("mqtt_discovery_cleanup_pending")
    } else if r.components.is_empty() {
        Some("device_unresolved")
    } else {
        None
    };
    let mut entities = vec![];
    for c in &r.components {
        for (cap, property, domain, class, unit) in [
            ("zeesm.switch", "on", "switch", None, None),
            ("zeesm.level", "level", "number", None, None),
            (
                "zeesm.temperature",
                "temperature",
                "sensor",
                Some("temperature"),
                Some("°C"),
            ),
            (
                "zeesm.humidity",
                "humidity",
                "sensor",
                Some("humidity"),
                Some("%"),
            ),
            (
                "zeesm.battery",
                "battery",
                "sensor",
                Some("battery"),
                Some("%"),
            ),
            (
                "zeesm.illuminance",
                "illuminance",
                "sensor",
                Some("illuminance"),
                Some("lx"),
            ),
            (
                "zeesm.occupancy",
                "occupancy",
                "binary_sensor",
                Some("occupancy"),
                None,
            ),
        ] {
            if !c.capabilities.iter().any(|v| v["id"] == cap) {
                continue;
            }
            let commands = match property {
                "on" => json!(["switch.set", "switch.toggle"]),
                "level" => json!(["level.set"]),
                _ => json!([]),
            };
            entities.push(json!({"id":Uuid::new_v5(&c.id,property.as_bytes()),"unique_id":format!("zeesm_{}_{}",c.id,property),"role":format!("{}:{property}",c.key),"component_id":c.id,"endpoint":c.endpoint,"property":property,"domain":domain,"device_class":class,"unit":unit,"state_path":format!("{}/{property}",c.id),"commands":commands}));
        }
    }
    value["zha"] = json!({"schema_major":1,"exposed":reason.is_none(),"blocked_reason":reason,"entities":entities});
}

pub fn project(value: &mut Value, owned: &crate::mqtt_discovery::Ownership) {
    if let Some(items) = value.get_mut("items").and_then(Value::as_array_mut) {
        for item in items {
            if item.get("components").is_some() {
                resource(item, owned);
            }
        }
    }
    if let Some(items) = value.get_mut("resources").and_then(Value::as_array_mut) {
        for item in items {
            resource(item, owned);
        }
    }
    if let Some(changes) = value.get_mut("changes").and_then(Value::as_array_mut) {
        for change in changes {
            if change["kind"] == "resource.upsert" {
                resource(&mut change["data"], owned);
            }
        }
    }
}

pub fn schemas() -> Value {
    json!({
        "ZhaHello":crate::actions::object(json!({"rpc_major":{"const":1},"entity_schema":{"const":1}}),&["rpc_major","entity_schema"]),
        "ZhaEntity":crate::actions::object(json!({
            "id":{"type":"string","format":"uuid"},"unique_id":{"type":"string","maxLength":256},"role":{"type":"string"},
            "component_id":{"type":"string","format":"uuid"},"endpoint":{"type":"integer","minimum":1,"maximum":242},
            "property":{"enum":["on","level","temperature","humidity","battery","illuminance","occupancy"]},
            "domain":{"enum":["switch","sensor","binary_sensor","number"]},"device_class":{"type":["string","null"]},
            "unit":{"type":["string","null"]},"state_path":{"type":"string"},"commands":{"type":"array","items":{"type":"string"}}
        }),&["id","unique_id","role","component_id","endpoint","property","domain","device_class","unit","state_path","commands"]),
        "ZhaProjection":crate::actions::object(json!({"schema_major":{"const":1},"exposed":{"type":"boolean"},"blocked_reason":{"enum":[null,"exposure_not_selected","mqtt_discovery_cleanup_pending","device_unresolved"]},"entities":{"type":"array","maxItems":32768,"items":{"$ref":"#/components/schemas/ZhaEntity"}}}),&["schema_major","exposed","blocked_reason","entities"])
    })
}
