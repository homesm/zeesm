//! Correlate decoded observations with admitted command targets and requested values.
//!
//! Every command names the state it changes where the gateway can tell it (on/off, level,
//! colour, reads, groups and scenes). A caller that asks for confirmation
//! (`confirm_within_ms`) also gets the state of commands that change a reported property:
//! a covering's position or tilt, a lock's state, a fan's mode, a thermostat's setpoint or mode,
//! a maker's setting; numbers then match within half a unit of the last decimal asked for.
use crate::model::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

pub fn expectations(inventory: &Inventory, request: &OperationRequest) -> Vec<StateExpectation> {
    let Ok(target) = request.target.id.parse::<Uuid>() else {
        return vec![];
    };
    let mut values = BTreeMap::new();
    let mut add = |id: Uuid, property: &str, value: Option<Value>| {
        values.insert(format!("{id}/{property}"), value);
    };
    match request.action.as_str() {
        "switch.set" => add(target, "on", Some(request.arguments["on"].clone())),
        "switch.toggle" => add(target, "on", None),
        action if crate::color::required_capability(action).is_some() => {
            for (property, value) in crate::color::expected(action, &request.arguments) {
                add(target, property, Some(value));
            }
            if let Some((r, c)) = inventory
                .resources
                .values()
                .find_map(|r| r.components.iter().find(|c| c.id == target).map(|c| (r, c)))
            {
                for other in &r.components {
                    if other.endpoint == c.endpoint
                        && other
                            .capabilities
                            .iter()
                            .any(|cap| cap["id"] == "zeesm.color_mode")
                    {
                        add(
                            other.id,
                            "color_mode",
                            Some(json!(match action {
                                "color.xy.set" => "xy",
                                "color.hs.set" => "hs",
                                _ => "temperature",
                            })),
                        );
                    }
                }
            }
        }
        "level.set" => {
            add(target, "level", Some(request.arguments["level"].clone()));
            if request.arguments["with_on_off"] == true
                && let Some((r, c)) = inventory
                    .resources
                    .values()
                    .find_map(|r| r.components.iter().find(|c| c.id == target).map(|c| (r, c)))
            {
                for other in &r.components {
                    if other.endpoint == c.endpoint
                        && other
                            .capabilities
                            .iter()
                            .any(|cap| cap["id"] == "zeesm.switch")
                    {
                        add(
                            other.id,
                            "on",
                            Some(json!(
                                request.arguments["level"].as_u64().is_some_and(|v| v > 0)
                            )),
                        );
                    }
                }
            }
        }
        "device.refresh" => {
            if let Some(r) = inventory.resources.get(&target) {
                for c in &r.components {
                    for cap in &c.capabilities {
                        for name in cap["properties"]
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|p| p.0)
                        {
                            add(c.id, name, None);
                        }
                    }
                }
            }
        }
        "device.read" => {
            if let Some(c) = inventory
                .resources
                .values()
                .flat_map(|r| &r.components)
                .find(|c| c.id == target)
            {
                for cap in &c.capabilities {
                    if let Some(properties) = cap["properties"].as_object() {
                        for name in properties.keys() {
                            add(c.id, name, None);
                        }
                    }
                }
            }
        }
        "group.switch.set" => {
            if let Some(group) = inventory.groups.get(&target) {
                for c in &group.members {
                    add(*c, "on", Some(request.arguments["on"].clone()));
                }
            }
        }
        // Admission marks the members that receive the command; each expects what the
        // same endpoint command would.
        action if crate::groups::light(action).is_some() => {
            let light = crate::groups::light(action).unwrap();
            let mut control = json!({});
            for (key, value) in request.arguments.as_object().into_iter().flatten() {
                if !matches!(
                    key.as_str(),
                    "members" | "remove_members" | "zigbee_group_id"
                ) {
                    control[key.as_str()] = value.clone();
                }
            }
            let members = &request.arguments["members"];
            for member in members.as_array().into_iter().flatten() {
                let Some(id) = member["component_id"].as_str() else {
                    continue;
                };
                let Ok(id) = id.parse::<Uuid>() else {
                    continue;
                };
                let found = crate::groups::endpoint_control(inventory, id, light.capability);
                let Some((component, _)) = found.filter(|_| member["control"] == true) else {
                    continue;
                };
                let child = OperationRequest {
                    request_id: request.request_id,
                    admit_before: String::new(),
                    target: Target {
                        kind: "component".into(),
                        id: component.to_string(),
                    },
                    action: light.device_action.into(),
                    arguments: control.clone(),
                    timeout_ms: request.timeout_ms,
                    expected_revision: None,
                    confirm_within_ms: None,
                };
                for expected in expectations(inventory, &child) {
                    values.insert(expected.path, expected.expected_value);
                }
            }
        }
        "scene.recall" => {
            if let Some(scene) = inventory.scenes.get(&target) {
                for member in &scene.targets {
                    if let Ok((action, arguments, _)) =
                        crate::scene_values::command(&json!(member.values))
                    {
                        let mut child = request.clone();
                        child.target = Target {
                            kind: "component".into(),
                            id: member.component_id.to_string(),
                        };
                        child.action = action.into();
                        child.arguments = arguments;
                        for expected in expectations(inventory, &child) {
                            values.insert(expected.path, expected.expected_value);
                        }
                    }
                }
            }
        }
        action if request.confirm_within_ms.is_some() => {
            reported_writes(inventory, target, action, &request.arguments, &mut add)
        }
        _ => {}
    }
    values
        .into_iter()
        .map(|(path, expected_value)| StateExpectation {
            path,
            expected_value,
        })
        .collect()
}

/// What a command that changes reported properties asks of them, for a caller that waits for
/// the device's report: a covering opened (position 100) or closed (0), a lock locked or
/// unlocked, and every argument the component reports as a property of the same name (a
/// position, a setpoint, a mode, a maker's setting).
fn reported_writes(
    inventory: &Inventory,
    target: Uuid,
    action: &str,
    arguments: &Value,
    add: &mut impl FnMut(Uuid, &str, Option<Value>),
) {
    let Some(component) = inventory
        .resources
        .values()
        .flat_map(|r| &r.components)
        .find(|c| c.id == target)
    else {
        return;
    };
    let reports = |property: &str| {
        component
            .capabilities
            .iter()
            .any(|cap| cap["properties"].get(property).is_some())
    };
    let fixed = match action {
        "cover.open" => Some(("position", json!(100))),
        "cover.close" => Some(("position", json!(0))),
        "lock.lock" => Some(("lock_state", json!("locked"))),
        "lock.unlock" => Some(("lock_state", json!("unlocked"))),
        _ => None,
    };
    if let Some((property, value)) = fixed {
        if reports(property) {
            add(target, property, Some(value));
        }
        return;
    }
    for (property, value) in arguments.as_object().into_iter().flatten() {
        if reports(property) {
            add(target, property, Some(value.clone()));
        }
    }
}

/// Whether a reported value is the one asked for. With `tolerant`, a number also matches within
/// half a unit of the last decimal the request gave: a setpoint of 21.5 read back as 21.49 or
/// 21.54, a position of 30 as 30.4, an xy of 0.3127 as 0.31268.
pub fn same(wanted: &Value, reported: &Value, tolerant: bool) -> bool {
    if wanted == reported {
        return true;
    }
    if !tolerant {
        return false;
    }
    let (Some(a), Some(b)) = (wanted.as_f64(), reported.as_f64()) else {
        return false;
    };
    let text = wanted.to_string();
    // A number written with an exponent is compared as it is.
    if text.contains(['e', 'E']) {
        return a == b;
    }
    let decimals = text.split_once('.').map_or(0, |(_, d)| d.len().min(9));
    (a - b).abs() <= 0.5 * 10f64.powi(-(decimals as i32)) + 1e-12
}

/// Whether the device reported every state the operation expects since `since`: each expected
/// value matched (within the tolerance of [`same`]), and some report of each path that
/// expects none.
pub fn settled<'a>(
    op: &Operation,
    observation: impl Fn(&str) -> Option<&'a Observation>,
    since: Stamp,
) -> bool {
    !op.state_expectations.is_empty()
        && op.state_expectations.iter().all(|target| {
            fresh(observation(&target.path), Some(since)).is_some_and(|o| {
                target
                    .expected_value
                    .as_ref()
                    .is_none_or(|v| same(v, &o.value, true))
            })
        })
}

fn fresh(observation: Option<&Observation>, since: Option<Stamp>) -> Option<&Observation> {
    observation.filter(|o| {
        o.quality == "known"
            && !o.stale
            && !o.value.is_null()
            && since.is_none_or(|since| o.observed_at.is_some_and(|at| at >= since))
    })
}

pub fn observed(
    op: &Operation,
    observations: &BTreeMap<String, Observation>,
    source: &str,
) -> Option<Value> {
    observed_in(op, |path| observations.get(path), None, source, false)
}

/// The `observed_state` evidence of the observations `observation` gives: only those since
/// `since` when given, numbers matched within the tolerance of [`same`] when `tolerant`.
pub fn observed_in<'a>(
    op: &Operation,
    observation: impl Fn(&str) -> Option<&'a Observation>,
    since: Option<Stamp>,
    source: &str,
    tolerant: bool,
) -> Option<Value> {
    let mut evidence = vec![];
    let mut matched = 0;
    let mut conflicting = false;
    let expected = op
        .state_expectations
        .iter()
        .filter(|v| v.expected_value.is_some())
        .count();
    for target in &op.state_expectations {
        let Some(observation) = fresh(observation(&target.path), since) else {
            continue;
        };
        let matches = target
            .expected_value
            .as_ref()
            .map(|v| same(v, &observation.value, tolerant));
        if matches == Some(true) {
            matched += 1;
        }
        if matches == Some(false) {
            conflicting = true;
        }
        evidence.push(json!({"path":target.path,"value":observation.value,"observation_revision":crate::model::revision_text(observation.revision),"observed_at":observation.observed_at,"matches_requested":matches}));
    }
    if evidence.is_empty() {
        return None;
    }
    let confirmation = if conflicting {
        "conflicting"
    } else if expected == 0 {
        "observed"
    } else if matched == expected {
        "matched"
    } else {
        "partial"
    };
    Some(
        json!({"kind":"observed_state","at":now(),"source":source,"confirmation":confirmation,"observations":evidence}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVICE: Uuid = Uuid::from_u128(1);
    const COVER: Uuid = Uuid::from_u128(2);
    const VALVE: Uuid = Uuid::from_u128(3);

    fn inventory() -> Inventory {
        let component = |id: Uuid, key: &str, properties: Value| Component {
            id,
            key: key.into(),
            endpoint: 1,
            capabilities: vec![json!({"id":"test","properties":properties}).into()],
        };
        let mut inventory = Inventory::default();
        inventory.resources.insert(
            DEVICE,
            Resource {
                ha_exposure: HaExposure::default(),
                interview: InterviewStatus::Complete,
                custom_name: false,
                left_at: None,
                availability_settings: None,
                joined_at: None,
                id: DEVICE,
                network_id: Uuid::nil(),
                revision: "1".into(),
                name: "Valve and blind".into(),
                external_ids: ExternalIds::ieee_only("0x00124b0000000001"),
                components: vec![
                    component(COVER, "ep1.cover", json!({"position":{},"tilt":{}})),
                    component(
                        VALVE,
                        "ep1.tuya",
                        json!({"current_heating_setpoint":{},"system_mode":{},"lock_state":{},"fan_mode":{}}),
                    ),
                ],
                availability: "online".into(),
                manufacturer: "Acme".into(),
                model: "M1".into(),
                profile_id: "test".into(),
            },
        );
        inventory
    }
    fn request(target: Uuid, action: &str, arguments: Value, confirm: bool) -> OperationRequest {
        OperationRequest {
            request_id: Uuid::nil(),
            admit_before: String::new(),
            target: Target {
                kind: "component".into(),
                id: target.to_string(),
            },
            action: action.into(),
            arguments,
            timeout_ms: 1000,
            expected_revision: None,
            confirm_within_ms: confirm.then_some(3000),
        }
    }
    fn expected(
        target: Uuid,
        action: &str,
        arguments: Value,
        confirm: bool,
    ) -> Vec<(String, Value)> {
        expectations(&inventory(), &request(target, action, arguments, confirm))
            .into_iter()
            .map(|e| (e.path, e.expected_value.unwrap_or(Value::Null)))
            .collect()
    }

    #[test]
    fn a_caller_that_waits_for_reports_gets_the_states_of_coverings_locks_fans_thermostats_and_settings()
     {
        let path = |id: Uuid, p: &str| format!("{id}/{p}");
        assert_eq!(
            expected(COVER, "cover.open", json!({}), true),
            [(path(COVER, "position"), json!(100))]
        );
        assert_eq!(
            expected(COVER, "cover.close", json!({}), true),
            [(path(COVER, "position"), json!(0))]
        );
        assert_eq!(
            expected(COVER, "cover.tilt.set", json!({"tilt":25}), true),
            [(path(COVER, "tilt"), json!(25))]
        );
        assert!(expected(COVER, "cover.stop", json!({}), true).is_empty());
        assert_eq!(
            expected(VALVE, "lock.lock", json!({}), true),
            [(path(VALVE, "lock_state"), json!("locked"))]
        );
        assert_eq!(
            expected(VALVE, "fan.mode.set", json!({"fan_mode":"low"}), true),
            [(path(VALVE, "fan_mode"), json!("low"))]
        );
        assert_eq!(
            expected(
                VALVE,
                "tuya.set",
                json!({"current_heating_setpoint":21.5,"system_mode":"heat"}),
                true
            ),
            [
                (path(VALVE, "current_heating_setpoint"), json!(21.5)),
                (path(VALVE, "system_mode"), json!("heat"))
            ]
        );
        // A setting the component does not report, or a covering without a position, names none.
        assert!(expected(VALVE, "tuya.set", json!({"child_lock":true}), true).is_empty());
        assert!(expected(VALVE, "cover.open", json!({}), true).is_empty());
        // Without the wait nothing changes: these commands name no state.
        assert!(expected(COVER, "cover.open", json!({}), false).is_empty());
        assert!(expected(VALVE, "tuya.set", json!({"system_mode":"heat"}), false).is_empty());
    }

    #[test]
    fn numbers_match_within_half_a_unit_of_the_last_decimal_asked_for_only_when_waiting() {
        assert!(same(&json!(21.5), &json!(21.49), true));
        assert!(same(&json!(21.5), &json!(21.54), true));
        assert!(!same(&json!(21.5), &json!(21.6), true));
        assert!(same(&json!(30), &json!(30.4), true));
        assert!(!same(&json!(30), &json!(31), true));
        assert!(same(&json!(0.3127), &json!(0.31268), true));
        assert!(!same(&json!(0.3127), &json!(0.3135), true));
        assert!(same(&json!(100), &json!(100.0), true));
        assert!(!same(&json!("heat"), &json!("cool"), true));
        // Exact, as before, without the wait.
        assert!(!same(&json!(21.5), &json!(21.49), false));
        assert!(same(&json!("heat"), &json!("heat"), false));
    }

    #[test]
    fn a_wait_settles_once_every_expected_state_was_reported_after_the_command() {
        let since = Stamp::parse("2026-11-08T10:00:00.000Z").unwrap();
        let op = Operation {
            progress: None,
            operation_id: Uuid::nil(),
            request_id: Uuid::nil(),
            target: Target {
                kind: "component".into(),
                id: COVER.to_string(),
            },
            action: "cover.position.set".into(),
            status: "running".into(),
            created_at: String::new(),
            updated_at: String::new(),
            deadline: String::new(),
            evidence: vec![],
            state_expectations: vec![StateExpectation {
                path: format!("{COVER}/position"),
                expected_value: Some(json!(40)),
            }],
            outcomes: vec![],
            result: None,
            error: None,
            principal_id: String::new(),
            request_hash: String::new(),
        };
        let reading = |value: Value, at: &str| Observation {
            value,
            quality: "known".into(),
            observed_at: Stamp::parse(at),
            source: crate::model::shared("zigbee.report".into()),
            revision: 1,
            stale: false,
        };
        let earlier = reading(json!(40), "2026-11-08T09:59:59.000Z");
        let moving = reading(json!(20), "2026-11-08T10:00:01.000Z");
        let there = reading(json!(40), "2026-11-08T10:00:05.000Z");
        // A report from before the command, or of a position on the way, is not its end.
        assert!(!settled(&op, |_| Some(&earlier), since));
        assert!(!settled(&op, |_| Some(&moving), since));
        assert!(settled(&op, |_| Some(&there), since));
        let evidence = observed_in(&op, |_| Some(&moving), Some(since), "emulator", true).unwrap();
        assert_eq!(evidence["confirmation"], "conflicting");
        assert_eq!(
            observed_in(&op, |_| Some(&earlier), Some(since), "emulator", true),
            None
        );
    }
}
