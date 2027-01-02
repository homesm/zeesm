//! Canonical scene values share the units and limits of ordinary commands.
use crate::model::*;
use serde_json::{Value, json};
use uuid::Uuid;

/// The radio stores one scene per endpoint/group/scene key. Merge component
/// values before transmission so independent capabilities cannot overwrite it.
pub fn coalesce(members: Vec<Value>, removals: Vec<Value>) -> ApiResult<(Vec<Value>, Vec<Value>)> {
    let mut active = Vec::<Value>::new();
    let mut removed = Vec::<Value>::new();
    for (member, remove) in members
        .into_iter()
        .map(|v| (v, false))
        .chain(removals.into_iter().map(|v| (v, true)))
    {
        let index = active
            .iter()
            .position(|v| v["ieee"] == member["ieee"] && v["endpoint"] == member["endpoint"]);
        let destination = if let Some(index) = index {
            &mut active[index]
        } else {
            let collection = if remove { &mut removed } else { &mut active };
            if let Some(index) = collection
                .iter()
                .position(|v| v["ieee"] == member["ieee"] && v["endpoint"] == member["endpoint"])
            {
                &mut collection[index]
            } else {
                collection.push(json!({"component_id":member["component_id"],"component_ids":[],"ieee":member["ieee"],"endpoint":member["endpoint"],"values":{}}));
                collection.last_mut().unwrap()
            }
        };
        destination["component_ids"]
            .as_array_mut()
            .unwrap()
            .push(member["component_id"].clone());
        if !remove {
            for (key, value) in member["values"]
                .as_object()
                .ok_or_else(|| ApiError::invalid("scene values missing"))?
            {
                if destination["values"]
                    .as_object_mut()
                    .unwrap()
                    .insert(key.clone(), value.clone())
                    .is_some()
                {
                    return Err(ApiError::invalid(
                        "scene contains duplicate values for a physical endpoint",
                    ));
                }
            }
        }
    }
    Ok((active, removed))
}
pub fn outcomes(destination: &mut Vec<Value>, member: &Value, status: &str, evidence: &str) {
    if let Some(ids) = member["component_ids"].as_array() {
        destination.extend(
            ids.iter()
                .map(|id| json!({"component_id":id,"status":status,"evidence":evidence})),
        );
    } else {
        destination.push(
            json!({"component_id":member["component_id"],"status":status,"evidence":evidence}),
        );
    }
}

/// The scene values of a group's lights now, from the gateway's observations: for each member
/// endpoint, its on/off, its level and its colour in the colour mode it reports (xy, hue and
/// saturation, or colour temperature), or where it reports none the colour last set (colour
/// temperature or xy, whichever was reported later), each on the component that carries it.
/// Values never reported are left out, and so is an endpoint with none.
pub fn current(inventory: &Inventory, group: &Group) -> Vec<crate::scenes::Values> {
    let mut values = vec![];
    let mut endpoints = std::collections::BTreeSet::new();
    for member in &group.members {
        let Some(r) = inventory
            .resources
            .values()
            .find(|r| r.components.iter().any(|c| c.id == *member))
        else {
            continue;
        };
        let endpoint = r
            .components
            .iter()
            .find(|c| c.id == *member)
            .map(|c| c.endpoint);
        if r.left_at.is_some() || !endpoint.is_some_and(|e| endpoints.insert((r.id, e))) {
            continue;
        }
        let observed = |c: &Component, property: &str| {
            inventory
                .state
                .get(&format!("{}/{property}", c.id))
                .filter(|o| o.quality == "known" && !o.value.is_null())
        };
        let carries = |c: &Component, id: &str| c.capabilities.iter().any(|cap| cap["id"] == id);
        let mut color: Option<(Uuid, Value, Option<Stamp>)> = None;
        let on_endpoint = || r.components.iter().filter(|c| Some(c.endpoint) == endpoint);
        let mode = on_endpoint()
            .filter(|c| carries(c, "zeesm.color_mode"))
            .find_map(|c| observed(c, "color_mode"))
            .and_then(|o| o.value.as_str().map(str::to_owned));
        for c in on_endpoint() {
            let mut add = |entries: Value| {
                if let Some(entries) = entries.as_object() {
                    values.push(crate::scenes::Values {
                        component_id: c.id,
                        values: entries.clone().into_iter().collect(),
                    });
                }
            };
            if carries(c, "zeesm.switch")
                && let Some(on) = observed(c, "on").filter(|o| o.value.is_boolean())
            {
                add(json!({"on": on.value}));
            }
            if carries(c, "zeesm.level")
                && let Some(level) = observed(c, "level").and_then(|o| o.value.as_u64())
                && level <= 254
            {
                add(json!({"level": level}));
            }
            // The mode the light reports decides; without one, the colour set later.
            let wanted = |this: &str,
                          at: Option<Stamp>,
                          color: &Option<(Uuid, Value, Option<Stamp>)>| {
                match mode.as_deref() {
                    Some(mode) => mode == this,
                    None => this != "hs" && color.as_ref().is_none_or(|(_, _, seen)| at >= *seen),
                }
            };
            if carries(c, "zeesm.color_temperature")
                && let Some(mired) = observed(c, "color_temperature_mired")
                && mired
                    .value
                    .as_u64()
                    .is_some_and(|m| (1..=65279).contains(&m))
                && wanted("temperature", mired.observed_at, &color)
            {
                color = Some((
                    c.id,
                    json!({"color_temperature_mired": mired.value}),
                    mired.observed_at,
                ));
            }
            if carries(c, "zeesm.color_xy")
                && let (Some(x), Some(y)) = (observed(c, "color_x"), observed(c, "color_y"))
                && x.value.is_number()
                && y.value.is_number()
                && wanted("xy", x.observed_at, &color)
            {
                color = Some((
                    c.id,
                    json!({"color_x": x.value, "color_y": y.value}),
                    x.observed_at,
                ));
            }
            if carries(c, "zeesm.color_hs")
                && let (Some(hue), Some(saturation)) =
                    (observed(c, "hue"), observed(c, "saturation"))
                && hue.value.is_number()
                && saturation.value.is_number()
                && wanted("hs", hue.observed_at, &color)
            {
                color = Some((
                    c.id,
                    json!({"hue": hue.value, "saturation": saturation.value}),
                    hue.observed_at,
                ));
            }
        }
        if let Some((component, entries, _)) = color
            && let Some(entries) = entries.as_object()
        {
            values.push(crate::scenes::Values {
                component_id: component,
                values: entries.clone().into_iter().collect(),
            });
        }
    }
    values
}

pub fn schema() -> Value {
    let object = crate::actions::object;
    json!({"oneOf":[
        object(json!({"on":{"type":"boolean"}}),&["on"]),
        object(json!({"level":{"type":"integer","minimum":0,"maximum":254}}),&["level"]),
        object(json!({"color_x":{"type":"number","minimum":0,"maximum":crate::color::XY_MAX},"color_y":{"type":"number","minimum":0,"maximum":crate::color::XY_MAX}}),&["color_x","color_y"]),
        object(json!({"hue":{"type":"number","minimum":0,"maximum":360},"saturation":{"type":"number","minimum":0,"maximum":100}}),&["hue","saturation"]),
        object(json!({"color_temperature_mired":{"type":"integer","minimum":1,"maximum":65279}}),&["color_temperature_mired"])
    ]})
}
pub fn command(values: &Value) -> ApiResult<(&'static str, Value, &'static str)> {
    if values.get("on").is_some() {
        Ok(("switch.set", json!({"on":values["on"]}), "zeesm.switch"))
    } else if values.get("level").is_some() {
        Ok(("level.set", json!({"level":values["level"]}), "zeesm.level"))
    } else if values.get("color_x").is_some() {
        Ok((
            "color.xy.set",
            json!({"x":values["color_x"],"y":values["color_y"]}),
            "zeesm.color_xy",
        ))
    } else if values.get("hue").is_some() {
        Ok((
            "color.hs.set",
            json!({"hue":values["hue"],"saturation":values["saturation"]}),
            "zeesm.color_hs",
        ))
    } else if values.get("color_temperature_mired").is_some() {
        Ok((
            "color.temperature.set",
            json!({"mired":values["color_temperature_mired"]}),
            "zeesm.color_temperature",
        ))
    } else {
        Err(ApiError::invalid("unsupported scene values"))
    }
}
pub fn validate(
    component: &Component,
    request: &OperationRequest,
    values: &Value,
) -> ApiResult<()> {
    let (action, arguments, capability) = command(values)?;
    if !component
        .capabilities
        .iter()
        .any(|cap| cap["id"] == capability)
    {
        return Err(ApiError::new(
            422,
            "unsupported_values",
            "scene values must match advertised writable capabilities",
        ));
    }
    if crate::color::required_capability(action).is_some() {
        let mut child = request.clone();
        child.action = action.into();
        child.arguments = arguments;
        crate::color::validate(component, &child)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIGHT: Uuid = Uuid::from_u128(1);
    const SWITCH: Uuid = Uuid::from_u128(2);
    const LEVEL: Uuid = Uuid::from_u128(3);
    const COLOR: Uuid = Uuid::from_u128(4);
    const TEMPERATURE: Uuid = Uuid::from_u128(5);

    fn reading(value: Value, at: &str) -> Observation {
        Observation {
            value,
            quality: "known".into(),
            observed_at: Stamp::parse(at),
            source: crate::model::shared("zigbee.report".into()),
            revision: 1,
            stale: false,
        }
    }

    #[test]
    fn the_lights_now_are_their_on_off_level_and_the_colour_last_set() {
        let component = |id: Uuid, capability: &str| Component {
            id,
            key: capability.into(),
            endpoint: 1,
            capabilities: vec![json!({"id":capability,"properties":{}}).into()],
        };
        let mut inventory = Inventory::default();
        inventory.resources.insert(
            LIGHT,
            Resource {
                ha_exposure: HaExposure::default(),
                interview: InterviewStatus::Complete,
                custom_name: false,
                left_at: None,
                availability_settings: None,
                joined_at: None,
                id: LIGHT,
                network_id: Uuid::nil(),
                revision: "1".into(),
                name: "Lamp".into(),
                external_ids: ExternalIds::ieee_only("0x00124b0000000001"),
                components: vec![
                    component(SWITCH, "zeesm.switch"),
                    component(LEVEL, "zeesm.level"),
                    component(COLOR, "zeesm.color_xy"),
                    component(TEMPERATURE, "zeesm.color_temperature"),
                ],
                availability: "online".into(),
                manufacturer: "Acme".into(),
                model: "L1".into(),
                profile_id: "test".into(),
            },
        );
        let state = &mut inventory.state;
        state.insert(
            format!("{SWITCH}/on"),
            reading(json!(true), "2026-11-08T10:00:00Z"),
        );
        state.insert(
            format!("{LEVEL}/level"),
            reading(json!(180), "2026-11-08T10:00:00Z"),
        );
        state.insert(
            format!("{COLOR}/color_x"),
            reading(json!(0.5), "2026-11-08T10:00:01Z"),
        );
        state.insert(
            format!("{COLOR}/color_y"),
            reading(json!(0.25), "2026-11-08T10:00:01Z"),
        );
        state.insert(
            format!("{TEMPERATURE}/color_temperature_mired"),
            reading(json!(370), "2026-11-08T10:00:02Z"),
        );
        let group = Group {
            id: Uuid::from_u128(9),
            network_id: Uuid::nil(),
            name: "Room".into(),
            revision: "1".into(),
            zigbee_group_id: 1,
            members: vec![SWITCH],
            pending_removals: vec![],
            confirmed_members: vec![SWITCH],
            observed_revision: None,
            status: "confirmed".into(),
            outcomes: vec![],
            left_on_devices: vec![],
            controller: None,
        };
        let values = |inventory: &Inventory| -> Vec<(Uuid, Value)> {
            current(inventory, &group)
                .into_iter()
                .map(|v| (v.component_id, json!(v.values)))
                .collect()
        };
        // The colour temperature was set after the xy colour.
        assert_eq!(
            values(&inventory),
            [
                (SWITCH, json!({"on":true})),
                (LEVEL, json!({"level":180})),
                (TEMPERATURE, json!({"color_temperature_mired":370}))
            ]
        );
        // Then the xy colour again: it is the one.
        inventory.state.insert(
            format!("{COLOR}/color_x"),
            reading(json!(0.3), "2026-11-08T10:00:03Z"),
        );
        assert_eq!(
            values(&inventory)[2],
            (COLOR, json!({"color_x":0.3,"color_y":0.25}))
        );
        // A light that reports its colour mode is stored in that mode.
        let mode = Uuid::from_u128(6);
        inventory
            .resources
            .get_mut(&LIGHT)
            .unwrap()
            .components
            .push(component(mode, "zeesm.color_mode"));
        inventory.state.insert(
            format!("{mode}/color_mode"),
            reading(json!("temperature"), "2026-11-08T10:00:00Z"),
        );
        assert_eq!(
            values(&inventory)[2],
            (TEMPERATURE, json!({"color_temperature_mired":370}))
        );
        // A light that reported nothing gives nothing.
        inventory.state = Default::default();
        assert!(values(&inventory).is_empty());
    }
}
