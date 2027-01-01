//! Bounded translation of public group wire data into canonical operations.
use crate::model::*;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone)]
pub enum GroupRequest {
    Add {
        name: String,
        id: Option<u16>,
    },
    Rename {
        from: String,
        to: String,
    },
    Remove(String),
    Member {
        device: String,
        group: String,
        endpoint: Value,
        add: bool,
    },
}
pub(super) fn text(value: &Value) -> ApiResult<String> {
    value
        .as_str()
        .filter(|v| !v.trim().is_empty() && v.len() <= 128 && !v.chars().any(char::is_control))
        .map(String::from)
        .ok_or_else(|| ApiError::invalid("identifier must be 1..128 bytes of visible text"))
}
pub(super) fn name(value: &Value) -> ApiResult<String> {
    let value = text(value)?;
    if value.trim() != value || value.contains(['/', '+', '#']) || value == "bridge" {
        return Err(ApiError::invalid(
            "MQTT name must be one topic segment without wildcards or surrounding whitespace",
        ));
    }
    Ok(value)
}
fn shape(value: &Value, keys: &[&str]) -> ApiResult<()> {
    if value.as_object().is_some_and(|v| {
        v.keys()
            .all(|k| k == "transaction" || keys.contains(&k.as_str()))
    }) {
        Ok(())
    } else {
        Err(ApiError::invalid("unsupported group request fields"))
    }
}
pub(super) fn device<'a>(
    inventory: &'a Inventory,
    network: Uuid,
    name: &str,
) -> ApiResult<&'a Resource> {
    let mut found = inventory
        .resources
        .values()
        .filter(|r| r.network_id == network && (r.name == name || r.external_ids.ieee_is(name)));
    let first = found
        .next()
        .ok_or_else(|| ApiError::invalid("unknown MQTT device"))?;
    if found.next().is_some() {
        return Err(ApiError::invalid("ambiguous MQTT device; use IEEE address"));
    }
    Ok(first)
}
pub(super) fn group<'a>(
    inventory: &'a Inventory,
    network: Uuid,
    name: &str,
) -> ApiResult<&'a Group> {
    let mut found = inventory.groups.values().filter(|g| {
        g.network_id == network && (g.name == name || g.zigbee_group_id.to_string() == name)
    });
    let first = found
        .next()
        .ok_or_else(|| ApiError::invalid("unknown MQTT group"))?;
    if found.next().is_some() {
        return Err(ApiError::invalid("ambiguous MQTT group identifier"));
    }
    Ok(first)
}
pub(crate) fn command(
    inventory: &Inventory,
    network: Uuid,
    name: &str,
    verb: &str,
    payload: &Value,
) -> ApiResult<Option<Vec<OperationRequest>>> {
    if !inventory.groups.values().any(|g| {
        g.network_id == network && (g.name == name || g.zigbee_group_id.to_string() == name)
    }) {
        return Ok(None);
    }
    let group = group(inventory, network, name)?;
    if inventory
        .resources
        .values()
        .any(|r| r.network_id == network && (r.name == name || r.external_ids.ieee_is(name)))
    {
        return Err(ApiError::invalid("ambiguous MQTT device/group alias"));
    }
    if verb != "set" {
        return Err(ApiError::invalid("group control accepts only set"));
    }
    Ok(Some(
        set(payload)?
            .into_iter()
            .map(|(action, arguments)| {
                crate::mqtt::envelope("group", &group.id.to_string(), action, arguments)
            })
            .collect(),
    ))
}
/// Z2M-style group `set` payloads: `state`, `brightness`, `color_temp` and `color` (as
/// `{x, y}`, `{hue, saturation}` or `{h, s}`), with optional `transition` seconds, as one
/// group action each in that order. `state: "ON"` with `brightness` is one Move to Level with
/// On/Off; `state: "OFF"` combines with no light property. A transition needs a brightness
/// or colour, or `state` alone, which switches at once.
fn set(payload: &Value) -> ApiResult<Vec<(&'static str, Value)>> {
    let invalid = || ApiError::invalid("unsupported group set payload");
    let fields = payload.as_object().ok_or_else(invalid)?;
    if fields.keys().any(|k| {
        !matches!(
            k.as_str(),
            "state" | "brightness" | "color_temp" | "color" | "transition"
        )
    }) {
        return Err(invalid());
    }
    let on = match fields.get("state") {
        None => None,
        Some(state) => Some(match state.as_str() {
            Some("ON") => true,
            Some("OFF") => false,
            _ => return Err(invalid()),
        }),
    };
    let light = ["brightness", "color_temp", "color"]
        .iter()
        .any(|k| fields.contains_key(*k));
    if on == Some(false) && light {
        return Err(invalid());
    }
    let transition = match fields.get("transition") {
        None => None,
        Some(seconds) => Some(
            seconds
                .as_f64()
                .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 6553.4)
                .map(|v| (v * 1000.0).ceil() as u64)
                .ok_or_else(invalid)?,
        ),
    };
    if transition.is_some() && on.is_none() && !light {
        return Err(invalid());
    }
    let with_transition = |mut arguments: Value| {
        if let Some(ms) = transition {
            arguments["transition_ms"] = json!(ms);
        }
        arguments
    };
    let mut out = vec![];
    match (on, fields.get("brightness")) {
        (on, Some(value)) => {
            let level = crate::json_numbers::unsigned(value)
                .filter(|v| *v <= 254)
                .ok_or_else(invalid)?;
            let arguments = if on == Some(true) {
                json!({"level":level,"with_on_off":true})
            } else {
                json!({"level":level})
            };
            out.push(("group.level.set", with_transition(arguments)));
        }
        (Some(on), None) => out.push(("group.switch.set", json!({"on":on}))),
        (None, None) => {}
    }
    if let Some(value) = fields.get("color_temp") {
        out.push((
            "group.color.temperature.set",
            with_transition(json!({"mired":value})),
        ));
    }
    if let Some(value) = fields.get("color") {
        let color = value
            .as_object()
            .filter(|c| c.len() == 2)
            .ok_or_else(invalid)?;
        let pair = |a: &str, b: &str| Some((color.get(a)?.clone(), color.get(b)?.clone()));
        let (action, arguments) = if let Some((x, y)) = pair("x", "y") {
            ("group.color.xy.set", json!({"x":x,"y":y}))
        } else if let Some((h, s)) = pair("hue", "saturation").or_else(|| pair("h", "s")) {
            ("group.color.hs.set", json!({"hue":h,"saturation":s}))
        } else {
            return Err(invalid());
        };
        out.push((action, with_transition(arguments)));
    }
    if out.is_empty() {
        return Err(invalid());
    }
    Ok(out)
}
pub(super) fn component<'a>(resource: &'a Resource, selector: &Value) -> ApiResult<&'a Component> {
    let endpoint = if selector == "default" {
        resource.components.iter().map(|c| c.endpoint).min()
    } else if let Some(text) = selector.as_str() {
        text.parse::<u8>().ok().or_else(|| {
            resource
                .components
                .iter()
                .find(|c| c.key == text)
                .map(|c| c.endpoint)
        })
    } else {
        crate::json_numbers::unsigned(selector).and_then(|n| u8::try_from(n).ok())
    };
    endpoint
        .and_then(|e| crate::groups::endpoint_component(resource, e))
        .ok_or_else(|| ApiError::invalid("unknown device endpoint"))
}
impl GroupRequest {
    pub fn parse(operation: &str, value: &Value) -> ApiResult<Self> {
        match operation {
            "group/add" => {
                shape(value, &["friendly_name", "id"])?;
                let id = value
                    .get("id")
                    .map(|v| {
                        v.as_str()
                            .and_then(|s| s.parse::<u16>().ok())
                            .filter(|n| (1..=65527).contains(n))
                            .ok_or_else(|| {
                                ApiError::invalid("group ID must be a decimal string in 1..65527")
                            })
                    })
                    .transpose()?;
                Ok(Self::Add {
                    name: name(&value["friendly_name"])?,
                    id,
                })
            }
            "group/rename" => {
                shape(value, &["from", "to", "homeassistant_rename"])?;
                if value
                    .get("homeassistant_rename")
                    .is_some_and(|v| v != false)
                {
                    return Err(ApiError::invalid("HA registry rename is unavailable"));
                }
                Ok(Self::Rename {
                    from: text(&value["from"])?,
                    to: name(&value["to"])?,
                })
            }
            "group/remove" => {
                shape(value, &["id", "force"])?;
                if value.get("force").is_some_and(|v| v != false) {
                    return Err(ApiError::invalid(
                        "forced group deletion cannot establish device cleanup",
                    ));
                }
                Ok(Self::Remove(text(&value["id"])?))
            }
            "group/members/add" | "group/members/remove" => {
                shape(
                    value,
                    &["device", "group", "endpoint", "skip_disable_reporting"],
                )?;
                if value
                    .get("skip_disable_reporting")
                    .is_some_and(|v| v != true)
                {
                    return Err(ApiError::invalid(
                        "automatic reporting suppression is unavailable; retain existing reporting",
                    ));
                }
                let endpoint = value.get("endpoint").cloned().unwrap_or(json!("default"));
                if !endpoint.as_str().is_some_and(|v| {
                    !v.is_empty() && v.len() <= 64 && !v.chars().any(char::is_control)
                }) && !crate::json_numbers::unsigned(&endpoint)
                    .is_some_and(|n| (1..=240).contains(&n))
                {
                    return Err(ApiError::invalid(
                        "endpoint must be a bounded name or integer in 1..240",
                    ));
                }
                Ok(Self::Member {
                    device: text(&value["device"])?,
                    group: text(&value["group"])?,
                    endpoint,
                    add: operation.ends_with("/add"),
                })
            }
            _ => Err(ApiError::invalid("unsupported group operation")),
        }
    }
    pub fn cost(&self) -> usize {
        match self {
            Self::Add { name, .. } => name.capacity(),
            Self::Remove(id) => id.capacity(),
            Self::Rename { from, to } => from.capacity() + to.capacity(),
            Self::Member {
                device,
                group,
                endpoint,
                ..
            } => {
                device.capacity() + group.capacity() + crate::app::scheduling::value_cost(endpoint)
            }
        }
    }
    pub fn canonical(&self) -> Value {
        match self {
            Self::Add { name, id } => json!({"friendly_name":name,"id":id}),
            Self::Rename { from, to } => json!({"from":from,"to":to,"homeassistant_rename":false}),
            Self::Remove(id) => json!({"id":id,"force":false}),
            Self::Member {
                device,
                group,
                endpoint,
                ..
            } => json!({"device":device,"group":group,"endpoint":endpoint}),
        }
    }
    pub fn success(&self, operation: &Value) -> ApiResult<Value> {
        if let Self::Add { name, .. } = self {
            let id = operation["result"]["zigbee_group_id"]
                .as_u64()
                .filter(|n| (1..=65527).contains(n))
                .ok_or_else(ApiError::unavailable)?;
            Ok(json!({"friendly_name":name,"id":id}))
        } else {
            Ok(self.canonical())
        }
    }
    pub fn operation(&self, inventory: &Inventory, network: Uuid) -> ApiResult<OperationRequest> {
        let unique_name = |name: &str, except: Option<Uuid>| {
            if inventory.groups.values().any(|g| {
                g.network_id == network
                    && Some(g.id) != except
                    && (g.name == name || g.zigbee_group_id.to_string() == name)
            }) || inventory.resources.values().any(|r| {
                r.network_id == network && (r.name == name || r.external_ids.ieee_is(name))
            }) {
                Err(ApiError::invalid(
                    "MQTT name already identifies another device or group",
                ))
            } else {
                Ok(())
            }
        };
        match self {
            Self::Add { name, id } => {
                unique_name(name, None)?;
                // The shared allocation skips IDs that would collide with MQTT aliases.
                let id = match id {
                    Some(id) => *id,
                    None => crate::groups::free_zigbee_group_id(inventory, network)?,
                };
                if inventory
                    .resources
                    .values()
                    .any(|r| r.network_id == network && r.name == id.to_string())
                    || inventory
                        .groups
                        .values()
                        .any(|g| g.network_id == network && g.name == id.to_string())
                {
                    return Err(ApiError::invalid("group ID collides with an MQTT alias"));
                }
                Ok(crate::mqtt::envelope(
                    "network",
                    &network.to_string(),
                    "group.create",
                    json!({"name":name,"zigbee_group_id":id,"members":[]}),
                ))
            }
            Self::Rename { from, to } => {
                let group = group(inventory, network, from)?;
                unique_name(to, Some(group.id))?;
                let mut request = crate::mqtt::envelope(
                    "group",
                    &group.id.to_string(),
                    "group.rename",
                    json!({"name":to}),
                );
                request.expected_revision = Some(group.revision.clone());
                Ok(request)
            }
            Self::Remove(name) => {
                let group = group(inventory, network, name)?;
                let mut request = crate::mqtt::envelope(
                    "group",
                    &group.id.to_string(),
                    "group.remove",
                    json!({}),
                );
                request.expected_revision = Some(group.revision.clone());
                Ok(request)
            }
            Self::Member {
                device: name,
                group: group_name,
                endpoint,
                add,
            } => {
                let resource = device(inventory, network, name)?;
                let selected = component(resource, endpoint)?;
                let group = group(inventory, network, group_name)?;
                let same_endpoint = |id: &Uuid| {
                    resource
                        .components
                        .iter()
                        .any(|c| c.id == *id && c.endpoint == selected.endpoint)
                };
                let mut members = group.members.clone();
                if *add {
                    if !members.iter().any(same_endpoint) {
                        members.push(selected.id);
                    }
                } else {
                    members.retain(|id| !same_endpoint(id));
                }
                let mut request = crate::mqtt::envelope(
                    "group",
                    &group.id.to_string(),
                    "group.members.set",
                    json!({"members":members}),
                );
                request.expected_revision = Some(group.revision.clone());
                Ok(request)
            }
        }
    }
}
