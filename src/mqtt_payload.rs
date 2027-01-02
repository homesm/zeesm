//! Retain only the canonical fields used by MQTT projection; bound encoding before queueing.
use serde::{Serialize, Serializer, ser::SerializeSeq};
use serde_json::{Value, json};
use std::io::Write;

pub(super) fn resource(mut value: Value) -> Value {
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|key, _| {
            matches!(
                key.as_str(),
                "id" | "network_id"
                    | "name"
                    | "components"
                    | "availability"
                    | "external_ids"
                    | "model"
                    | "manufacturer"
                    | "ha_exposure"
                    | "interview"
                    | "left_at"
            )
        });
    }
    for component in value["components"].as_array_mut().into_iter().flatten() {
        if let Some(fields) = component.as_object_mut() {
            fields.retain(|key, _| {
                matches!(key.as_str(), "id" | "key" | "endpoint" | "capabilities")
            });
        }
        for capability in component["capabilities"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            let temperature = capability["id"] == "zeesm.color_temperature";
            let button = capability["id"] == "zeesm.button";
            let cover = capability["id"] == "zeesm.cover";
            if let Some(fields) = capability.as_object_mut() {
                // Temperature bounds are part of MQTT exposes. Other command
                // validation uses the complete canonical resource inside the app.
                fields.retain(|key, _| {
                    key == "id"
                        || (temperature && key == "commands")
                        || (button && key == "events")
                        || (cover && key == "properties")
                });
            }
            // Which covering values the device has (`crate::cover::device_limits`), by name.
            if cover && let Some(properties) = capability["properties"].as_object_mut() {
                for schema in properties.values_mut() {
                    *schema = json!({});
                }
            }
        }
    }
    value
}
/// Zigbee2MQTT's `linkquality` state field: the device's last-hop LQI, from `lqi` keyed by
/// resource ID. A device whose LQI is unknown gets no field rather than null.
pub(super) fn link_quality(
    data: &mut serde_json::Map<String, Value>,
    resource: &Value,
    lqi: &Value,
) {
    if let Some(value) = resource["id"]
        .as_str()
        .and_then(|id| lqi.get(id))
        .and_then(Value::as_u64)
        .filter(|value| *value <= 255)
    {
        data.insert("linkquality".into(), value.into());
    }
}
/// A reading as MQTT carries it: its value and quality. A value observed before the gateway's
/// current run (`stale`) is still the device's last observation, which MQTT clients keep
/// showing after a restart (a battery reports a few times a day); whether the device is
/// reachable is its availability topic.
pub(super) fn observation(value: &Value) -> Value {
    json!({"value":value["value"],"quality":value["quality"].clone()})
}
pub(super) fn encode(value: &impl Serialize, limit: usize) -> anyhow::Result<Vec<u8>> {
    struct Output {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit - self.bytes.len() {
                return Err(std::io::Error::other("MQTT payload exceeds byte budget"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Output {
        bytes: vec![],
        limit,
    };
    serde_json::to_writer(&mut output, value)?;
    Ok(output.bytes)
}
pub(super) struct Inventory<'a> {
    pub resources: &'a [Value],
    pub network: String,
    /// The network's backend reports last-hop LQI, so every device exposes `linkquality`.
    pub linkquality: bool,
    /// What the gateway knows of each device beyond its components, by resource ID.
    pub facts: &'a Value,
    /// The connector's readings, for fields that exist once reported (battery voltage).
    pub state: &'a Value,
    /// Interview operations in progress and the resource each interviews.
    pub interviews: &'a std::collections::BTreeMap<uuid::Uuid, String>,
    /// Each device's endpoints by resource ID: their clusters and confirmed bindings.
    pub endpoints: &'a Value,
    /// The confirmed scenes of each group member component.
    pub scenes: &'a std::collections::BTreeMap<String, Vec<Value>>,
}
/// A device's `endpoints`: those the gateway read with their clusters and bindings, each with
/// the scenes of the groups its components belong to.
fn endpoints(
    endpoints: &Value,
    resource: &Value,
    scenes: &std::collections::BTreeMap<String, Vec<Value>>,
) -> Value {
    let Value::Object(mut own) = endpoints.clone() else {
        return json!({});
    };
    for endpoint in own.values_mut() {
        endpoint["scenes"] = json!([]);
    }
    for component in resource["components"].as_array().into_iter().flatten() {
        let (Some(listed), Some(endpoint)) = (
            component["id"].as_str().and_then(|id| scenes.get(id)),
            own.get_mut(&component["endpoint"].to_string()),
        ) else {
            continue;
        };
        if let Some(stored) = endpoint["scenes"].as_array_mut() {
            for scene in listed {
                if !stored.contains(scene) {
                    stored.push(scene.clone());
                }
            }
        }
    }
    Value::Object(own)
}
impl Serialize for Inventory<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(None)?;
        for resource in self
            .resources
            .iter()
            .filter(|r| r["network_id"] == self.network)
        {
            let facts = &self.facts[resource["id"].as_str().unwrap_or("")];
            let mut exposes = crate::mqtt_model::exposes(resource, self.state);
            if self.linkquality {
                exposes.push(crate::mqtt_model::link_quality_expose());
            }
            // The `update` state field of OTA devices follows `supports_ota`, as upstream.
            let ota = facts["ota"] == true;
            if facts["identify"] == true {
                exposes.push(json!({"type":"enum","name":"identify","property":"identify","label":"Identify","access":2,"values":["identify"],"category":"config"}));
            }
            let ieee = &resource["external_ids"]["ieee"];
            let interviewing = self
                .interviews
                .values()
                .any(|id| resource["id"] == id.as_str());
            let state = match (interviewing, resource["interview"].as_str()) {
                (true, _) => "IN_PROGRESS",
                (false, Some("complete")) => "SUCCESSFUL",
                _ => "FAILED",
            };
            // zeesm never disables a device and has no converter options.
            let mut device = json!({"ieee_address":ieee,"friendly_name":ieee,
                "type":facts["type"].as_str().unwrap_or("Unknown"),
                "supported":!resource["components"].as_array().is_none_or(|c|c.is_empty()),
                "disabled":false,"interviewing":interviewing,
                "interview_completed":resource["interview"]=="complete",
                "interview_state":state,
                "manufacturer":resource["manufacturer"],"model_id":resource["model"],
                "definition":{"model":resource["model"],"vendor":resource["manufacturer"],"description":resource["name"],
                    "exposes":exposes,"supports_ota":ota,"options":[]},
                "endpoints":endpoints(&self.endpoints[resource["id"].as_str().unwrap_or("")], resource, self.scenes)});
            if let Some(firmware) = facts["firmware"].as_str() {
                device["software_build_id"] = json!(firmware);
            }
            if let Some(code) = facts["date_code"].as_str() {
                device["date_code"] = json!(code);
            }
            if let Some(address) = facts["network_address"].as_u64() {
                device["network_address"] = json!(address);
            }
            // A device reporting its battery runs on one; otherwise the source is not known.
            if resource["components"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|c| c["capabilities"].as_array().into_iter().flatten())
                .any(|c| c["id"] == "zeesm.battery")
            {
                device["power_source"] = json!("Battery");
            }
            sequence.serialize_element(&device)?;
        }
        sequence.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A battery reading from before the gateway restarted keeps its value for MQTT; a reading
    /// the gateway does not know stays unknown.
    #[test]
    fn a_reading_from_before_a_restart_keeps_its_value() {
        let stale = json!({"value":100.0,"quality":"known","stale":true,"observed_at":"2026-10-21T21:57:01Z"});
        assert_eq!(
            observation(&stale),
            json!({"value":100.0,"quality":"known"})
        );
        let unknown = json!({"value":null,"quality":"unknown","stale":false});
        assert_eq!(
            observation(&unknown),
            json!({"value":null,"quality":"unknown"})
        );
    }

    #[test]
    fn state_payloads_carry_link_quality_only_when_it_is_known() {
        let resource = json!({"id":"r1"});
        let mut data = serde_json::Map::new();
        link_quality(&mut data, &resource, &json!({"r1":200,"r2":90}));
        assert_eq!(data.get("linkquality"), Some(&json!(200)));
        for lqi in [
            json!({}),
            json!({"r2":90}),
            json!({"r1":null}),
            json!({"r1":256}),
            Value::Null,
        ] {
            let mut data = serde_json::Map::new();
            link_quality(&mut data, &resource, &lqi);
            assert!(data.is_empty(), "{lqi}");
        }
        let mut data = serde_json::Map::new();
        link_quality(&mut data, &json!({}), &json!({"r1":200}));
        assert!(data.is_empty());
    }

    #[test]
    fn endpoints_carry_clusters_bindings_and_their_components_group_scenes() {
        let resource = json!({"id":"r1","network_id":"n","external_ids":{"ieee":"0x01"},
            "components":[{"id":"c1","endpoint":1},{"id":"c2","endpoint":2},{"id":"c3","endpoint":1}]});
        let facts = json!({"r1":{
            "1":{"bindings":[{"cluster":"genOnOff","target":{"type":"group","id":7}}],
                "clusters":{"input":["genBasic","genOnOff"],"output":["genOta"]}},
            "2":{"bindings":[],"clusters":{"input":["genOnOff"],"output":[]}}}});
        let scene = json!({"id":3,"name":"Evening"});
        // Two components of endpoint 1 in the same group list the scene once.
        let scenes = std::collections::BTreeMap::from([
            ("c1".to_owned(), vec![scene.clone()]),
            ("c3".to_owned(), vec![scene.clone()]),
            ("elsewhere".to_owned(), vec![json!({"id":9,"name":"Other"})]),
        ]);
        let resources = vec![resource];
        let bytes = encode(
            &Inventory {
                resources: &resources,
                network: "n".into(),
                linkquality: false,
                facts: &Value::Null,
                state: &Value::Null,
                interviews: &Default::default(),
                endpoints: &facts,
                scenes: &scenes,
            },
            64 * 1024,
        )
        .unwrap();
        let devices: Value = serde_json::from_slice(&bytes).unwrap();
        let endpoints = &devices[0]["endpoints"];
        assert_eq!(endpoints["1"]["scenes"], json!([scene]));
        assert_eq!(endpoints["2"]["scenes"], json!([]));
        assert_eq!(endpoints["1"]["clusters"]["output"], json!(["genOta"]));
        assert_eq!(
            endpoints["1"]["bindings"][0]["target"],
            json!({"type":"group","id":7})
        );
        assert_eq!(devices[0]["interview_state"], "FAILED");
        // A device the gateway has read nothing about has no endpoints.
        let bare = endpoints_of(&json!({"id":"r2","components":[]}), &facts, &scenes);
        assert_eq!(bare, json!({}));
    }
    fn endpoints_of(
        resource: &Value,
        facts: &Value,
        scenes: &std::collections::BTreeMap<String, Vec<Value>>,
    ) -> Value {
        endpoints(&facts[resource["id"].as_str().unwrap()], resource, scenes)
    }

    #[test]
    fn inventories_expose_link_quality_only_where_the_backend_reports_it() {
        let device = json!({"id":"r1","network_id":"n","external_ids":{"ieee":"0x01"}});
        let resources = vec![device];
        for reported in [true, false] {
            let bytes = encode(
                &Inventory {
                    resources: &resources,
                    network: "n".into(),
                    linkquality: reported,
                    facts: &Value::Null,
                    state: &Value::Null,
                    interviews: &Default::default(),
                    endpoints: &Value::Null,
                    scenes: &Default::default(),
                },
                64 * 1024,
            )
            .unwrap();
            let devices: Value = serde_json::from_slice(&bytes).unwrap();
            let exposes = devices[0]["definition"]["exposes"].as_array().unwrap();
            let expose = exposes.iter().find(|e| e["property"] == "linkquality");
            assert_eq!(expose.is_some(), reported, "{devices}");
            if let Some(expose) = expose {
                assert_eq!(expose["type"], "numeric");
                assert_eq!(expose["name"], "linkquality");
                assert_eq!(expose["access"], 1);
                assert_eq!(expose["unit"], "lqi");
                assert_eq!(expose["value_min"], 0);
                assert_eq!(expose["value_max"], 255);
            }
        }
    }
}
