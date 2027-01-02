//! Generic standard-cluster operations: typed attribute reads and writes and cluster
//! commands on components that expose a `zeesm.zcl.<cluster>@1` capability. Admission
//! validates names and values against the static definitions and replaces the
//! arguments with wire fields every backend shares.
use crate::model::{ApiError, ApiResult, Component};
use crate::zcl_types::{self, Cluster};
use serde_json::{Value, json};

pub const ACTIONS: [&str; 3] = ["zcl.read", "zcl.write", "zcl.command"];
/// Attributes per Read Attributes request; keeps responses within small APS payloads.
pub const READ_CHUNK: usize = 8;

pub fn cluster_of(component: &Component) -> Option<&'static Cluster> {
    component.capabilities.iter().find_map(|c| {
        c["id"]
            .as_str()
            .and_then(|id| zcl_types::capability_cluster(&format!("{id}@1")))
    })
}
/// Whether the component offers the action (writes and commands only where defined).
pub fn offers(component: &Component, action: &str) -> bool {
    let Some(cluster) = cluster_of(component) else {
        return false;
    };
    match action {
        "zcl.read" => true,
        "zcl.write" => cluster
            .attributes
            .iter()
            .any(|a| a.writable() && zcl_types::json_type(a.kind).is_some() && a.kind != 0x38),
        "zcl.command" => cluster.commands.iter().any(zcl_types::sendable),
        _ => false,
    }
}
/// What one generic action accepts on this component, for action discovery: every
/// scalar attribute with its data type and declared access (`zcl.read`), the attributes
/// a write can encode with their value schema (`zcl.write`), or the sendable commands
/// with typed argument schemas (`zcl.command`). Built on request from the static
/// definitions of the component's one cluster; nothing is retained.
pub fn describe(component: &Component, action: &str) -> Option<Value> {
    let cluster = cluster_of(component)?;
    let mut description = json!({"cluster":cluster.name,"cluster_id":cluster.id});
    match action {
        "zcl.read" => {
            let attributes = cluster
                .attributes
                .iter()
                .filter(|a| zcl_types::json_type(a.kind).is_some())
                .filter_map(|a| {
                    let data_type = zcl_types::type_name(a.kind)?;
                    let access = if a.writable() { "read_write" } else { "read" };
                    Some(json!({"name":a.name,"id":a.id,"data_type":data_type,"access":access}))
                })
                .collect::<Vec<_>>();
            description["attributes"] = Value::Array(attributes);
        }
        "zcl.write" => {
            let attributes = cluster
                .attributes
                .iter()
                .filter(|a| a.writable())
                .filter_map(|a| {
                    let data_type = zcl_types::type_name(a.kind)?;
                    let schema = zcl_types::value_schema(a.kind)?;
                    Some(json!({"name":a.name,"id":a.id,"data_type":data_type,"schema":schema}))
                })
                .collect::<Vec<_>>();
            description["attributes"] = Value::Array(attributes);
        }
        "zcl.command" => {
            let commands = cluster
                .commands
                .iter()
                .filter(|c| zcl_types::sendable(c))
                .filter_map(|c| {
                    let arguments = c
                        .parameters
                        .iter()
                        .map(|p| {
                            let data_type = zcl_types::type_name(p.kind)?;
                            let schema = zcl_types::value_schema(p.kind)?;
                            Some(json!({"name":p.name,"data_type":data_type,"schema":schema}))
                        })
                        .collect::<Option<Vec<_>>>()?;
                    Some(json!({"name":c.name,"id":c.id,"arguments":arguments}))
                })
                .collect::<Vec<_>>();
            description["commands"] = Value::Array(commands);
        }
        _ => return None,
    }
    Some(description)
}
/// Validate the request and return the backend wire arguments.
pub fn prepare(component: &Component, action: &str, arguments: &Value) -> ApiResult<Value> {
    let cluster = cluster_of(component).ok_or_else(|| {
        ApiError::new(
            422,
            "unsupported_action",
            "component has no generic standard cluster capability",
        )
    })?;
    match action {
        "zcl.read" => {
            let names = match arguments.get("attributes") {
                None => cluster
                    .attributes
                    .iter()
                    .filter(|a| zcl_types::json_type(a.kind).is_some())
                    .map(|a| a.id)
                    .collect::<Vec<_>>(),
                Some(Value::Array(list)) if !list.is_empty() && list.len() <= 32 => list
                    .iter()
                    .map(|n| {
                        n.as_str()
                            .and_then(|n| cluster.attribute_named(n))
                            .filter(|a| zcl_types::json_type(a.kind).is_some())
                            .map(|a| a.id)
                            .ok_or_else(|| ApiError::invalid("unknown or unreadable attribute"))
                    })
                    .collect::<ApiResult<Vec<_>>>()?,
                _ => return Err(ApiError::invalid("attributes must list 1..32 names")),
            };
            Ok(json!({"cluster":cluster.id,"attributes":names}))
        }
        "zcl.write" => {
            let name = arguments["attribute"]
                .as_str()
                .ok_or_else(|| ApiError::invalid("attribute required"))?;
            let a = cluster
                .attribute_named(name)
                .filter(|a| a.writable() && a.kind != 0x38)
                .ok_or_else(|| ApiError::invalid("attribute is not writable"))?;
            let bytes = zcl_types::encode(a.kind, &arguments["value"])
                .map_err(|e| ApiError::invalid(format!("invalid value: {e}")))?;
            Ok(
                json!({"cluster":cluster.id,"attribute":a.id,"type":a.kind,"value":arguments["value"],"value_hex":hex::encode(bytes)}),
            )
        }
        "zcl.command" => {
            let name = arguments["command"]
                .as_str()
                .ok_or_else(|| ApiError::invalid("command required"))?;
            let command = cluster
                .command_named(name)
                .filter(|c| zcl_types::sendable(c))
                .ok_or_else(|| ApiError::invalid("unknown or unsupported command"))?;
            let empty = json!({});
            let values = arguments.get("arguments").unwrap_or(&empty);
            let object = values
                .as_object()
                .ok_or_else(|| ApiError::invalid("arguments must be an object"))?;
            if object
                .keys()
                .any(|k| !command.parameters.iter().any(|p| p.name == k))
            {
                return Err(ApiError::invalid("unknown command argument"));
            }
            let mut payload = vec![];
            for p in command.parameters {
                let value = object
                    .get(p.name.get())
                    .ok_or_else(|| ApiError::invalid(format!("argument {} required", p.name)))?;
                payload.extend(
                    zcl_types::encode(p.kind, value)
                        .map_err(|e| ApiError::invalid(format!("invalid {}: {e}", p.name)))?,
                );
            }
            Ok(
                json!({"cluster":cluster.id,"command":command.id,"name":command.name,"payload_hex":hex::encode(payload)}),
            )
        }
        _ => Err(ApiError::invalid("unknown generic action")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn component(cluster: u16) -> Component {
        let c = zcl_types::cluster(cluster).unwrap();
        Component {
            id: uuid::Uuid::nil(),
            key: c.key.into(),
            endpoint: 1,
            capabilities: vec![zcl_types::capability(c).into()],
        }
    }
    #[test]
    fn generic_actions_validate_names_types_and_encode_wire_fields() {
        let thermostat = component(0x0201);
        assert!(offers(&thermostat, "zcl.write"));
        let write = prepare(
            &thermostat,
            "zcl.write",
            &json!({"attribute":"occupied_heating_setpoint","value":2150}),
        )
        .unwrap();
        assert_eq!(write["value_hex"], "6608");
        assert!(
            prepare(
                &thermostat,
                "zcl.write",
                &json!({"attribute":"local_temperature","value":1})
            )
            .is_err()
        );
        let cover = component(0x0102);
        let command = prepare(
            &cover,
            "zcl.command",
            &json!({"command":"go_to_lift_percentage","arguments":{"percentageliftvalue":40}}),
        )
        .unwrap();
        assert_eq!(command["command"], 5);
        assert_eq!(command["payload_hex"], "28");
        assert!(
            prepare(
                &cover,
                "zcl.command",
                &json!({"command":"go_to_lift_percentage"})
            )
            .is_err()
        );
        let read = prepare(
            &cover,
            "zcl.read",
            &json!({"attributes":["current_position_lift_percentage"]}),
        )
        .unwrap();
        assert_eq!(read["attributes"], json!([8]));
        assert!(prepare(&cover, "zcl.read", &json!({"attributes":["nope"]})).is_err());
    }
    #[test]
    fn discovery_descriptions_list_typed_attributes_and_commands() {
        let identify = component(0x0003);
        let read = describe(&identify, "zcl.read").unwrap();
        assert_eq!(read["cluster_id"], 3);
        assert_eq!(
            read["attributes"],
            json!([{"name":"identify_time","id":0,"data_type":"uint16","access":"read_write"}])
        );
        let write = describe(&identify, "zcl.write").unwrap();
        assert_eq!(
            write["attributes"][0]["schema"],
            json!({"type":"integer","minimum":0,"maximum":65535})
        );
        let identify_commands = describe(&identify, "zcl.command").unwrap();
        let effect = identify_commands["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "trigger_effect")
            .unwrap();
        assert_eq!(effect["id"], 0x40);
        assert_eq!(effect["arguments"][0]["data_type"], "enum8");
        assert_eq!(effect["arguments"][1]["name"], "effectvariant");
        // Every described write and command is admitted with values its schema allows.
        let thermostat = component(0x0201);
        let writes = describe(&thermostat, "zcl.write").unwrap();
        for attribute in writes["attributes"].as_array().unwrap() {
            let value = match attribute["schema"]["type"].as_str().unwrap() {
                "boolean" => json!(true),
                "string" => json!("a"),
                _ => attribute["schema"]["maximum"].clone(),
            };
            let request = json!({"attribute":attribute["name"],"value":value});
            assert!(
                prepare(&thermostat, "zcl.write", &request).is_ok(),
                "{request}"
            );
        }
        let commands = describe(&thermostat, "zcl.command").unwrap();
        for command in commands["commands"].as_array().unwrap() {
            let mut arguments = serde_json::Map::new();
            for argument in command["arguments"].as_array().unwrap() {
                let name = argument["name"].as_str().unwrap().to_owned();
                let minimum = argument["schema"]["minimum"].clone();
                arguments.insert(name, minimum);
            }
            let request = json!({"command":command["name"],"arguments":arguments});
            assert!(
                prepare(&thermostat, "zcl.command", &request).is_ok(),
                "{request}"
            );
        }
        assert!(describe(&thermostat, "device.read").is_none());
    }
}
