//! Reduced group metadata and indexed publication for affected member readings.
use super::*;
use serde::{Serialize, Serializer, ser::SerializeSeq};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Groups {
    items: BTreeMap<String, Value>,
    scenes: BTreeMap<String, Value>,
    members: BTreeMap<String, BTreeSet<String>>,
    dirty: BTreeSet<String>,
}
impl Groups {
    pub fn change(&mut self, kind: &str, id: &str, mut value: Value) -> bool {
        match kind {
            "group.upsert" => {
                let Some(id) = value["id"].as_str().map(String::from) else {
                    return false;
                };
                if let Some(fields) = value.as_object_mut() {
                    fields.retain(|key, _| {
                        matches!(
                            key.as_str(),
                            "id" | "name"
                                | "zigbee_group_id"
                                | "members"
                                | "confirmed_members"
                                | "status"
                                | "revision"
                                | "observed_revision"
                        )
                    });
                }
                self.unindex(&id);
                for member in value["members"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    self.members
                        .entry(member.into())
                        .or_default()
                        .insert(id.clone());
                }
                self.items.insert(id.clone(), value);
                self.dirty.insert(id);
            }
            "group.removed" => {
                self.unindex(id);
                self.items.remove(id);
                self.dirty.remove(id);
            }
            "scene.upsert" => {
                let Some(id) = value["id"].as_str().map(String::from) else {
                    return false;
                };
                if value["removed_at"].is_null() && value["execution"] == "device" {
                    if let Some(fields) = value.as_object_mut() {
                        fields.retain(|key, _| {
                            matches!(
                                key.as_str(),
                                "group_id" | "zigbee_scene_id" | "name" | "status"
                            )
                        });
                    }
                    self.scenes.insert(id, value);
                } else {
                    self.scenes.remove(&id);
                }
            }
            "scene.removed" => {
                self.scenes.remove(id);
            }
            _ => return false,
        }
        true
    }
    fn unindex(&mut self, id: &str) {
        if let Some(group) = self.items.get(id) {
            for member in group["members"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if let Some(groups) = self.members.get_mut(member) {
                    groups.remove(id);
                    if groups.is_empty() {
                        self.members.remove(member);
                    }
                }
            }
        }
    }
}
/// Mark the groups of every component on the reading's endpoint: a light's level is a
/// separate component on the group member's endpoint.
/// The confirmed scenes of each confirmed member component's groups, as `{id, name}`, for the
/// endpoints of `bridge/devices`.
pub(super) fn member_scenes(cache: &Cache) -> BTreeMap<String, Vec<Value>> {
    let mut scenes = BTreeMap::<String, Vec<Value>>::new();
    for (id, group) in &cache.groups.items {
        let stored = cache
            .groups
            .scenes
            .values()
            .filter(|s| s["group_id"] == *id && s["status"] == "confirmed")
            .map(|s| json!({"id":s["zigbee_scene_id"],"name":s["name"]}))
            .collect::<Vec<_>>();
        if stored.is_empty() {
            continue;
        }
        for member in group["confirmed_members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            scenes
                .entry(member.to_owned())
                .or_default()
                .extend(stored.iter().cloned());
        }
    }
    scenes
}
pub(super) fn mark(cache: &mut Cache, component: &str) {
    let groups = &mut cache.groups;
    if groups.members.is_empty() {
        return;
    }
    let Some(index) = cache.components.get(component) else {
        return;
    };
    let Some(components) = cache.resources[*index]["components"].as_array() else {
        return;
    };
    let Some(own) = components.iter().find(|c| c["id"] == component) else {
        return;
    };
    for sibling in components {
        if sibling["endpoint"] != own["endpoint"] {
            continue;
        }
        let Some(id) = sibling["id"].as_str() else {
            continue;
        };
        if let Some(ids) = groups.members.get(id) {
            groups.dirty.extend(ids.iter().cloned());
        }
    }
}
/// The level component on a group member's endpoint, when that endpoint has one.
fn level_component<'a>(cache: &'a Cache, member: &str) -> Option<&'a str> {
    let index = *cache.components.get(member)?;
    let components = cache.resources[index]["components"].as_array()?;
    let own = components.iter().find(|c| c["id"] == member)?;
    for component in components {
        if component["endpoint"] != own["endpoint"] {
            continue;
        }
        for capability in component["capabilities"].as_array().into_iter().flatten() {
            if capability["id"] == "zeesm.level" {
                return component["id"].as_str();
            }
        }
    }
    None
}
/// Group brightness is absent when no member endpoint has a level. Otherwise it is the
/// members' common level when a confirmed group's fresh known readings all agree, and null
/// when they differ or any is unknown, following the on/off rule.
fn brightness(cache: &Cache, group: &Value) -> Option<Value> {
    let mut offered = false;
    let mut known = true;
    let mut levels = BTreeSet::new();
    for member in group["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let Some(level) = level_component(cache, member) else {
            continue;
        };
        offered = true;
        let observation = &cache.state[format!("{level}/level")];
        let available = cache
            .components
            .get(member)
            .is_some_and(|index| cache.resources[*index]["availability"] == "online");
        match observation["value"].as_u64() {
            Some(value) if available && observation["quality"] == "known" => {
                levels.insert(value);
            }
            _ => known = false,
        }
    }
    if !offered {
        return None;
    }
    let agreed = known && levels.len() == 1 && group["status"] == "confirmed";
    Some(match levels.first() {
        Some(level) if agreed => json!(level),
        _ => Value::Null,
    })
}
fn member(cache: &Cache, id: &str) -> Option<Value> {
    let resource = &cache.resources[*cache.components.get(id)?];
    let component = resource["components"]
        .as_array()?
        .iter()
        .find(|c| c["id"] == id)?;
    Some(json!({"ieee_address":resource["external_ids"]["ieee"],"endpoint":component["endpoint"]}))
}
struct Inventory<'a>(&'a Cache);
impl Serialize for Inventory<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let cache = self.0;
        let mut sequence = serializer.serialize_seq(Some(cache.groups.items.len()))?;
        for (id, group) in &cache.groups.items {
            let members = group["confirmed_members"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(|m| member(cache, m))
                .collect::<Vec<_>>();
            let scenes = cache
                .groups
                .scenes
                .values()
                .filter(|s| s["group_id"] == *id && s["status"] == "confirmed")
                .map(|s| json!({"id":s["zigbee_scene_id"],"name":s["name"]}))
                .collect::<Vec<_>>();
            sequence.serialize_element(&json!({"id":group["zigbee_group_id"],"friendly_name":group["zigbee_group_id"].to_string(),"description":group["name"],"members":members,"scenes":scenes,"zeesm":{"status":group["status"],"membership_confirmed":group["observed_revision"]==group["revision"]}}))?;
        }
        sequence.end()
    }
}
fn state(cache: &Cache, group: &Value) -> Value {
    let mut any_on = false;
    let mut all_known = true;
    let mut count = 0;
    for member in group["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        count += 1;
        let observation = &cache.state[format!("{member}/on")];
        let available = cache
            .components
            .get(member)
            .is_some_and(|index| cache.resources[*index]["availability"] == "online");
        if available && observation["quality"] == "known" {
            match observation["value"].as_bool() {
                Some(on) => any_on |= on,
                None => all_known = false,
            }
        } else {
            all_known = false;
        }
    }
    let value = if group["status"] != "confirmed" || count == 0 {
        Value::Null
    } else if any_on {
        json!("ON")
    } else if all_known {
        json!("OFF")
    } else {
        Value::Null
    };
    let mut state = json!({"state":value});
    if let Some(brightness) = brightness(cache, group) {
        state["brightness"] = brightness;
    }
    state
}
pub(super) async fn publish(
    client: &AsyncClient,
    base: &str,
    settings: &Settings,
    cache: &mut Cache,
    inventory: bool,
) -> bool {
    if inventory {
        let Ok(bytes) = payload::encode(&Inventory(cache), wire::INVENTORY_BYTES - 1024) else {
            return false;
        };
        if client
            .publish_inventory(format!("{base}/bridge/groups"), bytes)
            .await
            .is_err()
        {
            return false;
        }
        if settings.discovery && !cache.removed {
            let id = cache.network.to_string();
            let context = crate::mqtt_entities::Context {
                network: &id,
                base,
                prefix: &settings.prefix,
                bridge: &settings.availability,
                ota_updates: settings.ota_updates,
                linkquality: false,
                health: settings.health.is_some(),
            };
            for (_, entity) in entities(cache, &context) {
                if !super::publish(
                    client,
                    &entity.topic,
                    entity.payload,
                    true,
                    QoS::AtLeastOnce,
                )
                .await
                {
                    return false;
                }
            }
        }
        cache
            .groups
            .dirty
            .extend(cache.groups.items.keys().cloned());
    }
    while let Some(id) = cache.groups.dirty.pop_first() {
        if let Some(group) = cache.groups.items.get(&id)
            && !super::publish(
                client,
                &format!("{base}/{}", group["zigbee_group_id"]),
                state(cache, group),
                settings.retain,
                QoS::AtMostOnce,
            )
            .await
        {
            cache.groups.dirty.insert(id);
            return false;
        }
    }
    true
}
/// Every group's state topic, owned while state is retained.
pub(super) fn state_topics(cache: &Cache, base: &str) -> Vec<String> {
    cache
        .groups
        .items
        .values()
        .map(|g| format!("{base}/{}", g["zigbee_group_id"]))
        .collect()
}
/// What the members' endpoints offer: a level, colour models and the colour temperature range
/// every member with one supports.
struct Offer {
    switch: bool,
    level: bool,
    xy: bool,
    hs: bool,
    temperature: Option<(u64, u64)>,
    temperature_members: usize,
}
fn offer(cache: &Cache, group: &Value) -> Offer {
    let mut out = Offer {
        switch: false,
        level: false,
        xy: false,
        hs: false,
        temperature: None,
        temperature_members: 0,
    };
    let mut range: Option<(u64, u64)> = None;
    let mut disjoint = false;
    for member in group["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let Some(index) = cache.components.get(member) else {
            continue;
        };
        let components = cache.resources[*index]["components"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let Some(own) = components.iter().find(|c| c["id"] == member) else {
            continue;
        };
        for component in components
            .iter()
            .filter(|c| c["endpoint"] == own["endpoint"])
        {
            for capability in component["capabilities"].as_array().into_iter().flatten() {
                match capability["id"].as_str() {
                    Some("zeesm.switch") => out.switch = true,
                    Some("zeesm.level") => out.level = true,
                    Some("zeesm.color_xy") => out.xy = true,
                    Some("zeesm.color_hs") => out.hs = true,
                    Some("zeesm.color_temperature") => {
                        let command = &capability["commands"]["color.temperature.set"];
                        let mired = &command["arguments"]["mired"];
                        if command["available"] == false {
                            continue;
                        }
                        let (Some(min), Some(max)) =
                            (mired["minimum"].as_u64(), mired["maximum"].as_u64())
                        else {
                            continue;
                        };
                        out.temperature_members += 1;
                        range = Some(match range {
                            None => (min, max),
                            Some((a, b)) => (a.max(min), b.min(max)),
                        });
                        disjoint |= range.is_some_and(|(a, b)| a > b);
                    }
                    _ => {}
                }
            }
        }
    }
    out.temperature = range.filter(|_| !disjoint);
    out
}
/// Home Assistant entities of groups: a light, or a switch for on/off members only, on a
/// device per group, and a scene entity per confirmed device scene. Paired with the group ID
/// that owns each record.
pub(super) fn entities(
    cache: &Cache,
    context: &crate::mqtt_entities::Context,
) -> Vec<(Uuid, crate::mqtt_entities::Entity)> {
    let mut out = vec![];
    for (id, group) in &cache.groups.items {
        let Ok(owner) = id.parse::<Uuid>() else {
            continue;
        };
        let number = &group["zigbee_group_id"];
        let offer = offer(cache, group);
        if !offer.switch && !offer.level {
            continue;
        }
        let device = json!({"identifiers":[format!("zeesm_{}_group_{id}",context.network)],
            "name":group["name"],"manufacturer":"zeesm","model":"Group",
            "via_device":crate::mqtt_entities::bridge_identifier(context.network)});
        let availability = json!([{"topic":context.bridge,"value_template":crate::mqtt_entities::AVAILABILITY_TEMPLATE}]);
        let topic = format!("{}/{number}", context.base);
        let light = offer.level || offer.xy || offer.hs || offer.temperature.is_some();
        let domain = if light { "light" } else { "switch" };
        let object = format!("{id}_{domain}");
        let mut payload = json!({"name":null,"unique_id":format!("zeesm_{}_{object}",context.network),
            "availability":availability,"device":device,"origin":crate::mqtt_entities::origin(),
            "state_topic":topic,"command_topic":format!("{topic}/set")});
        if light {
            let mut modes = vec![];
            if offer.xy {
                modes.push("xy");
            }
            if offer.hs {
                modes.push("hs");
            }
            if let Some((min, max)) = offer.temperature {
                modes.push("color_temp");
                payload["min_mireds"] = json!(min);
                payload["max_mireds"] = json!(max);
            }
            if modes.is_empty() {
                modes.push(if offer.level { "brightness" } else { "onoff" });
            }
            payload["schema"] = json!("json");
            payload["brightness"] = json!(offer.level);
            payload["brightness_scale"] = json!(254);
            payload["flash"] = json!(false);
            payload["supported_color_modes"] = json!(modes);
        } else {
            payload["value_template"] = json!(crate::mqtt_entities::AVAILABILITY_TEMPLATE);
            payload["payload_on"] = json!("{\"state\": \"ON\"}");
            payload["payload_off"] = json!("{\"state\": \"OFF\"}");
            payload["state_on"] = json!("ON");
            payload["state_off"] = json!("OFF");
        }
        out.push((
            owner,
            crate::mqtt_entities::Entity {
                topic: format!("{}/{domain}/zeesm_{object}/config", context.prefix),
                payload,
                role: Default::default(),
            },
        ));
        for scene in cache
            .groups
            .scenes
            .values()
            .filter(|s| s["group_id"] == id.as_str() && s["status"] == "confirmed")
        {
            let Some(scene_id) = scene["zigbee_scene_id"].as_u64() else {
                continue;
            };
            let object = format!("{id}_scene_{scene_id}");
            out.push((
                owner,
                crate::mqtt_entities::Entity {
                    topic: format!("{}/scene/zeesm_{object}/config", context.prefix),
                    payload: json!({"name":scene["name"],"unique_id":format!("zeesm_{}_{object}",context.network),
                        "availability":availability,"device":device,"origin":crate::mqtt_entities::origin(),
                        "command_topic":format!("{topic}/set"),
                        "payload_on":json!({"scene_recall":scene_id}).to_string()}),
                    role: Default::default(),
                },
            ));
        }
    }
    out
}
/// Discovery topics of [`entities`] with their owners.
pub(super) fn discovery_topics(
    cache: &Cache,
    context: &crate::mqtt_entities::Context,
) -> Vec<(Uuid, String)> {
    entities(cache, context)
        .into_iter()
        .map(|(owner, entity)| (owner, entity.topic))
        .collect()
}
