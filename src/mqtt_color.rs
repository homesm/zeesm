//! Endpoint-scoped MQTT color projection; validation and device limits remain in the app.
use crate::model::OperationRequest;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn endpoints(resource: &Value) -> BTreeMap<u64, BTreeMap<&str, &Value>> {
    let mut endpoints: BTreeMap<u64, BTreeMap<&str, &Value>> = BTreeMap::new();
    for component in resource["components"].as_array().into_iter().flatten() {
        for cap in component["capabilities"].as_array().into_iter().flatten() {
            if let Some(
                id @ ("zeesm.color_xy"
                | "zeesm.color_hs"
                | "zeesm.color_temperature"
                | "zeesm.color_mode"),
            ) = cap["id"].as_str()
            {
                endpoints
                    .entry(component["endpoint"].as_u64().unwrap_or(0))
                    .or_default()
                    .insert(id, component);
            }
        }
    }
    endpoints
}
fn key(base: &str, endpoint: u64, multiple: bool) -> String {
    if multiple {
        format!("{base}_{endpoint}")
    } else {
        base.into()
    }
}
fn cap<'a>(component: &'a Value, id: &str) -> &'a Value {
    component["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap()
}
pub fn state(resource: &Value, observations: &Value, data: &mut serde_json::Map<String, Value>) {
    let endpoints = endpoints(resource);
    let multiple = endpoints.len() > 1;
    for (endpoint, components) in &endpoints {
        let value = |id: &str, property: &str| {
            let Some(component) = components.get(id) else {
                return Value::Null;
            };
            let observation =
                &observations[format!("{}/{}", component["id"].as_str().unwrap(), property)];
            if observation["quality"] == "known" {
                observation["value"].clone()
            } else {
                Value::Null
            }
        };
        let mut color = serde_json::Map::new();
        for (id, fields) in [
            ("zeesm.color_xy", [("x", "color_x"), ("y", "color_y")]),
            (
                "zeesm.color_hs",
                [("hue", "hue"), ("saturation", "saturation")],
            ),
        ] {
            if components.contains_key(id) {
                for (field, property) in fields {
                    color.insert(field.into(), value(id, property));
                }
            }
        }
        // Home Assistant's JSON light reads hue and saturation as `h` and `s`.
        if components.contains_key("zeesm.color_hs") {
            color.insert("h".into(), value("zeesm.color_hs", "hue"));
            color.insert("s".into(), value("zeesm.color_hs", "saturation"));
        }
        if !color.is_empty() {
            data.insert(key("color", *endpoint, multiple), Value::Object(color));
        }
        if components.contains_key("zeesm.color_temperature") {
            data.insert(
                key("color_temp", *endpoint, multiple),
                value("zeesm.color_temperature", "color_temperature_mired"),
            );
        }
        if components.contains_key("zeesm.color_mode") {
            let mode = value("zeesm.color_mode", "color_mode");
            data.insert(
                key("color_mode", *endpoint, multiple),
                if mode == "temperature" {
                    json!("color_temp")
                } else {
                    mode
                },
            );
        }
    }
}
/// Endpoints with colour metadata.
pub fn color_endpoints(resource: &Value) -> std::collections::BTreeSet<u64> {
    endpoints(resource).into_keys().collect()
}
/// The device's own key for an endpoint-relative colour key (`color`, `color_temp`,
/// `color_mode`) sent to `<device>/<endpoint>/set`.
pub fn endpoint_key(resource: &Value, endpoint: u64, name: &str) -> Option<String> {
    let endpoints = endpoints(resource);
    let multiple = endpoints.len() > 1;
    let components = endpoints.get(&endpoint)?;
    let present = match name {
        "color" => {
            components.contains_key("zeesm.color_xy") || components.contains_key("zeesm.color_hs")
        }
        "color_temp" => components.contains_key("zeesm.color_temperature"),
        "color_mode" => components.contains_key("zeesm.color_mode"),
        _ => false,
    };
    present.then(|| key(name, endpoint, multiple))
}
/// The component a colour key reads (`/get`).
pub fn component_of<'a>(resource: &'a Value, name: &str) -> Option<&'a str> {
    let endpoints = endpoints(resource);
    let multiple = endpoints.len() > 1;
    for (endpoint, components) in endpoints {
        let component = if name == key("color", endpoint, multiple) {
            components
                .get("zeesm.color_xy")
                .or_else(|| components.get("zeesm.color_hs"))
        } else if name == key("color_temp", endpoint, multiple) {
            components.get("zeesm.color_temperature")
        } else if name == key("color_mode", endpoint, multiple) {
            components.get("zeesm.color_mode")
        } else {
            continue;
        };
        return component.and_then(|c| c["id"].as_str());
    }
    None
}
/// Colour commands of one endpoint, removing their keys from `rest`: `color` as `{x, y}`,
/// `{hue, saturation}` or Home Assistant's `{h, s}`, and `color_temp` in mired.
pub fn commands(
    resource: &Value,
    endpoint: u64,
    rest: &mut serde_json::Map<String, Value>,
    transition: Option<u64>,
) -> Result<Vec<OperationRequest>, String> {
    let endpoints = endpoints(resource);
    let multiple = endpoints.len() > 1;
    let Some(components) = endpoints.get(&endpoint) else {
        return Ok(vec![]);
    };
    let mut out = vec![];
    let id = |capability: &str| {
        components
            .get(capability)
            .and_then(|c| c["id"].as_str())
            .ok_or_else(|| format!("this endpoint has no {capability} capability"))
    };
    let with_transition = |mut arguments: Value| {
        if let Some(ms) = transition {
            arguments["transition_ms"] = json!(ms);
        }
        arguments
    };
    if let Some(value) = rest.remove(&key("color", endpoint, multiple)) {
        let color = value
            .as_object()
            .filter(|c| c.len() == 2)
            .ok_or("color takes {x, y}, {hue, saturation} or {h, s}")?;
        let pair = |a: &str, b: &str| Some((color.get(a)?.clone(), color.get(b)?.clone()));
        let (capability, action, arguments) = if let Some((x, y)) = pair("x", "y") {
            ("zeesm.color_xy", "color.xy.set", json!({"x":x,"y":y}))
        } else if let Some((h, s)) = pair("hue", "saturation").or_else(|| pair("h", "s")) {
            (
                "zeesm.color_hs",
                "color.hs.set",
                json!({"hue":h,"saturation":s}),
            )
        } else {
            return Err("color takes {x, y}, {hue, saturation} or {h, s}".into());
        };
        out.push(super::mqtt::envelope(
            "component",
            id(capability)?,
            action,
            with_transition(arguments),
        ));
    }
    if let Some(value) = rest.remove(&key("color_temp", endpoint, multiple)) {
        out.push(super::mqtt::envelope(
            "component",
            id("zeesm.color_temperature")?,
            "color.temperature.set",
            with_transition(json!({"mired":value})),
        ));
    }
    Ok(out)
}
pub fn exposes(resource: &Value) -> Vec<Value> {
    let endpoints = endpoints(resource);
    let multiple = endpoints.len() > 1;
    let mut result = vec![];
    for (endpoint, components) in endpoints {
        for (id, name, label, features) in [
            (
                "zeesm.color_xy",
                "color_xy",
                "Color (X/Y)",
                json!([{"type":"numeric","name":"x","property":"x","access":7,"value_min":0,"value_max":crate::color::XY_MAX},{"type":"numeric","name":"y","property":"y","access":7,"value_min":0,"value_max":crate::color::XY_MAX}]),
            ),
            (
                "zeesm.color_hs",
                "color_hs",
                "Color (hue/saturation)",
                json!([{"type":"numeric","name":"hue","property":"hue","access":7,"unit":"°","value_min":0,"value_max":360},{"type":"numeric","name":"saturation","property":"saturation","access":7,"unit":"%","value_min":0,"value_max":100}]),
            ),
        ] {
            if components.contains_key(id) {
                let mut expose = json!({"type":"composite","name":name,"property":key("color",endpoint,multiple),"label":label,"access":7,"features":features});
                if multiple {
                    expose["endpoint"] = json!(endpoint.to_string());
                }
                result.push(expose);
            }
        }
        if let Some(component) = components.get("zeesm.color_temperature") {
            let command =
                &cap(component, "zeesm.color_temperature")["commands"]["color.temperature.set"];
            let mut expose = json!({"type":"numeric","name":"color_temp","property":key("color_temp",endpoint,multiple),"label":"Color temperature","unit":"mired","access":if command["available"]==false {5}else{7},"value_min":command["arguments"]["mired"]["minimum"],"value_max":command["arguments"]["mired"]["maximum"]});
            if multiple {
                expose["endpoint"] = json!(endpoint.to_string());
            }
            result.push(expose);
        }
    }
    result
}
