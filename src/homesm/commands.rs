//! Commands from HomeSM's catalogue as zeesm operations, checked before anything is sent, and
//! zeesm's operation outcomes as HomeSM's, with their evidence in plain words.

use super::translate::{Control, Mapped, Siren, XY_MAX, percent_level, rgb_to_xy};
use homesm_base::Data;
use homesm_protocol::{OpState, Operation, RpcError, code};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// A command ready for zeesm: its target, action and arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// `component` or `resource`, and its id.
    pub target: (&'static str, String),
    pub action: String,
    pub arguments: Value,
    /// What the command asks for, for its evidence: `on`, `level 60 %`.
    pub wants: String,
    /// Whether the command changes a state the device reports: zeesm then waits for the
    /// device's report of it (`confirm_within_ms`), whose expected state zeesm names.
    pub stateful: bool,
    /// How long, after the device acknowledged, its report may take: a blind moves for a
    /// while. 0 for the usual 3 s.
    pub wait_ms: u64,
}

/// A covering takes up to two minutes to move.
const COVER_WAIT_MS: u64 = 120_000;
/// A sleeping radiator valve or a lock may take a while to report.
const SLOW_WAIT_MS: u64 = 30_000;

/// A plan of one write of a zeesm property, confirmed when the device reports the value.
fn write_plan(write: &super::translate::Write, value: Value, wants: String, wait_ms: u64) -> Plan {
    Plan {
        target: ("component", write.component.to_string()),
        action: write.action.clone(),
        arguments: json!({ write.argument.clone(): value.clone() }),
        wants,
        stateful: true,
        wait_ms,
    }
}

fn text<'a>(args: &'a BTreeMap<String, Data>, name: &str) -> Result<&'a str, RpcError> {
    match args.get(name) {
        Some(Data::Text(t)) => Ok(t.as_str()),
        _ => Err(
            refuse(code::INVALID_ARGUMENTS, format!("{name} is required"))
                .with_data(json!({"argument":name})),
        ),
    }
}

fn refuse(code: i32, message: impl Into<String>) -> RpcError {
    RpcError::new(code, message)
}

fn number(args: &BTreeMap<String, Data>, name: &str) -> Result<Option<f64>, RpcError> {
    match args.get(name) {
        None | Some(Data::Null) => Ok(None),
        Some(Data::Number(n)) if n.is_finite() => Ok(Some(*n)),
        Some(_) => Err(refuse(
            code::INVALID_ARGUMENTS,
            format!("{name} must be a number"),
        )),
    }
}

fn in_range(name: &str, value: f64, min: f64, max: f64) -> Result<f64, RpcError> {
    if value < min || value > max {
        return Err(refuse(
            code::INVALID_ARGUMENTS,
            format!("{name} {value} is outside {min} to {max}"),
        )
        .with_data(json!({"argument":name,"min":min,"max":max})));
    }
    Ok(value)
}

/// The transition in milliseconds: an ISO 8601 duration of at most 10 minutes.
fn transition(args: &BTreeMap<String, Data>) -> Result<Option<u64>, RpcError> {
    match args.get("transition") {
        None | Some(Data::Null) => Ok(None),
        Some(Data::Text(text)) => {
            let ms = homesm_base::time::parse_duration(text).ok_or_else(|| {
                refuse(
                    code::INVALID_ARGUMENTS,
                    "transition must be an ISO 8601 duration such as PT2S",
                )
            })?;
            if !(0..=600_000).contains(&ms) {
                return Err(
                    refuse(code::INVALID_ARGUMENTS, "transition is at most PT10M")
                        .with_data(json!({"argument":"transition","max":"PT10M"})),
                );
            }
            Ok(Some(ms as u64))
        }
        Some(_) => Err(refuse(
            code::INVALID_ARGUMENTS,
            "transition must be a duration",
        )),
    }
}

fn only(args: &BTreeMap<String, Data>, allowed: &[&str]) -> Result<(), RpcError> {
    match args.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(
            refuse(code::INVALID_ARGUMENTS, format!("unknown argument {k}"))
                .with_data(json!({"argument":k})),
        ),
        None => Ok(()),
    }
}

fn with_transition(mut arguments: Value, ms: Option<u64>) -> Value {
    if let Some(ms) = ms {
        arguments["transition_ms"] = json!(ms);
    }
    arguments
}

/// Checks a command against the part's capability and builds the zeesm operation. A command the
/// part does not have is refused with 1002, wrong arguments with 1003; nothing is sent.
pub fn plan(
    mapped: &Mapped,
    part: &str,
    capability: &str,
    command: &str,
    args: &BTreeMap<String, Data>,
) -> Result<Plan, RpcError> {
    let has = mapped
        .device
        .parts
        .iter()
        .find(|p| p.part == part)
        .ok_or_else(|| {
            refuse(
                code::UNSUPPORTED_COMMAND,
                format!("the device has no part {part}"),
            )
        })?
        .capabilities
        .iter()
        .find(|c| c.capability == capability)
        .ok_or_else(|| {
            refuse(
                code::UNSUPPORTED_COMMAND,
                format!("part {part} has no {capability}"),
            )
        })?;
    let control = mapped
        .controls
        .get(&(part.to_owned(), capability.to_owned()))
        .ok_or_else(|| {
            refuse(
                code::UNSUPPORTED_COMMAND,
                format!("{capability} on this device takes no commands"),
            )
        })?;
    let component = |id: &uuid::Uuid| ("component", id.to_string());
    match (control, command) {
        (Control::Switch(id), "turn_on" | "turn_off") => {
            only(args, &[])?;
            let on = command == "turn_on";
            Ok(Plan {
                target: component(id),
                action: "switch.set".into(),
                arguments: json!({"on": on}),
                wants: if on { "on" } else { "off" }.into(),
                stateful: true,
                wait_ms: 0,
            })
        }
        (Control::Switch(id), "toggle") => {
            only(args, &[])?;
            Ok(Plan {
                target: component(id),
                action: "switch.toggle".into(),
                arguments: json!({}),
                wants: "toggled".into(),
                stateful: true,
                wait_ms: 0,
            })
        }
        (Control::Level(id), "set_level") => {
            only(args, &["level", "transition"])?;
            let level = number(args, "level")?.ok_or_else(|| {
                refuse(code::INVALID_ARGUMENTS, "level is required")
                    .with_data(json!({"argument":"level"}))
            })?;
            let level = in_range("level", level, 0.0, 100.0)?;
            Ok(Plan {
                target: component(id),
                action: "level.set".into(),
                // A level sets the level, not on and off: a light that is off takes it and
                // comes on at it (HomeSM's quiet hours set a light's level, then turn it on).
                arguments: with_transition(
                    json!({"level": percent_level(level), "execute_if_off": true}),
                    transition(args)?,
                ),
                wants: format!("level {} %", level.round()),
                stateful: true,
                wait_ms: 0,
            })
        }
        (
            Control::ColorTemperature {
                component: id,
                mireds,
            },
            "set_color_temperature",
        ) => {
            only(args, &["kelvin", "transition"])?;
            let Some((low, high)) = mireds else {
                return Err(refuse(
                    code::UNSUPPORTED_COMMAND,
                    "the lamp's colour temperature range is not known; interview it again",
                ));
            };
            let kelvin = number(args, "kelvin")?.ok_or_else(|| {
                refuse(code::INVALID_ARGUMENTS, "kelvin is required")
                    .with_data(json!({"argument":"kelvin"}))
            })?;
            let limits = has.limits.get("kelvin");
            let min = limits.and_then(|l| l.min).unwrap_or(1000.0);
            let max = limits.and_then(|l| l.max).unwrap_or(10_000.0);
            if kelvin < min || kelvin > max {
                let (word, limit) = if kelvin > max {
                    ("above", max)
                } else {
                    ("below", min)
                };
                return Err(refuse(
                    code::INVALID_ARGUMENTS,
                    format!("kelvin {kelvin} is {word} this lamp's limit of {limit}"),
                )
                .with_data(json!({"argument":"kelvin","min":min,"max":max})));
            }
            let mired = (1_000_000.0 / kelvin)
                .round()
                .clamp(f64::from(*low), f64::from(*high)) as u64;
            Ok(Plan {
                target: component(id),
                action: "color.temperature.set".into(),
                arguments: with_transition(json!({"mired": mired}), transition(args)?),
                wants: format!("{} K", kelvin.round()),
                stateful: true,
                wait_ms: 0,
            })
        }
        (Control::Color { xy, hs }, "set_color") => {
            only(args, &["color", "transition"])?;
            let Some(Data::Color(color)) = args.get("color") else {
                return Err(refuse(code::INVALID_ARGUMENTS, "color is required")
                    .with_data(json!({"argument":"color"})));
            };
            if !color.is_valid() {
                return Err(refuse(
                    code::INVALID_ARGUMENTS,
                    "color must hold exactly one of xy, hs or rgb, in range",
                )
                .with_data(json!({"argument":"color"})));
            }
            let ms = transition(args)?;
            match (xy, hs) {
                (Some(id), _) if color.hs.is_none() || hs.is_none() => {
                    let (x, y) = match color.xy {
                        Some([x, y]) => (x, y),
                        None => {
                            let (r, g, b) = color.to_rgb().ok_or_else(|| {
                                refuse(code::INVALID_ARGUMENTS, "color cannot be converted")
                            })?;
                            rgb_to_xy(r, g, b)
                        }
                    };
                    Ok(Plan {
                        target: component(id),
                        action: "color.xy.set".into(),
                        arguments: with_transition(
                            json!({"x": x.clamp(0.0, XY_MAX), "y": y.clamp(0.0, XY_MAX)}),
                            ms,
                        ),
                        wants: "the new colour".into(),
                        stateful: true,
                        wait_ms: 0,
                    })
                }
                (_, Some(id)) => {
                    let (h, s) = color.to_hs().ok_or_else(|| {
                        refuse(code::INVALID_ARGUMENTS, "color cannot be converted")
                    })?;
                    Ok(Plan {
                        target: component(id),
                        action: "color.hs.set".into(),
                        arguments: with_transition(
                            json!({"hue": h.clamp(0.0, 360.0), "saturation": s.clamp(0.0, 100.0)}),
                            ms,
                        ),
                        wants: "the new colour".into(),
                        stateful: true,
                        wait_ms: 0,
                    })
                }
                _ => Err(refuse(
                    code::UNSUPPORTED_COMMAND,
                    "the lamp takes no colour commands",
                )),
            }
        }
        (Control::Identify, "identify") => {
            only(args, &["duration"])?;
            let seconds = match args.get("duration") {
                None | Some(Data::Null) => 10,
                Some(Data::Text(text)) => {
                    let ms = homesm_base::time::parse_duration(text).ok_or_else(|| {
                        refuse(
                            code::INVALID_ARGUMENTS,
                            "duration must be an ISO 8601 duration such as PT10S",
                        )
                    })?;
                    if !(0..=300_000).contains(&ms) {
                        return Err(refuse(code::INVALID_ARGUMENTS, "duration is at most PT5M")
                            .with_data(json!({"argument":"duration","max":"PT5M"})));
                    }
                    // Zigbee devices identify for at most 60 s at a time.
                    ((ms + 999) / 1000).clamp(1, 60) as u64
                }
                Some(_) => {
                    return Err(refuse(
                        code::INVALID_ARGUMENTS,
                        "duration must be a duration",
                    ));
                }
            };
            Ok(Plan {
                target: ("resource", mapped.resource.to_string()),
                action: "device.identify".into(),
                arguments: json!({"identify_time": seconds}),
                wants: format!("identify for {seconds} s"),
                stateful: false,
                wait_ms: 0,
            })
        }
        (
            Control::Cover {
                component: id,
                tilt,
            },
            _,
        ) => {
            let plan = |action: &str, arguments: Value, wants: String, stateful| Plan {
                target: component(id),
                action: action.into(),
                arguments,
                wants,
                stateful,
                wait_ms: COVER_WAIT_MS,
            };
            match command {
                "open" => {
                    only(args, &[])?;
                    Ok(plan("cover.open", json!({}), "it is open".into(), true))
                }
                "close" => {
                    only(args, &[])?;
                    Ok(plan("cover.close", json!({}), "it is closed".into(), true))
                }
                "stop" => {
                    only(args, &[])?;
                    Ok(plan("cover.stop", json!({}), "it stopped".into(), false))
                }
                "set_position" | "set_tilt" => {
                    let name = if command == "set_position" {
                        "position"
                    } else {
                        "tilt"
                    };
                    if name == "tilt" && !tilt {
                        return Err(refuse(
                            code::UNSUPPORTED_COMMAND,
                            "this covering has no slats to tilt",
                        ));
                    }
                    only(args, &[name])?;
                    let value = number(args, name)?.ok_or_else(|| {
                        refuse(code::INVALID_ARGUMENTS, format!("{name} is required"))
                            .with_data(json!({"argument":name}))
                    })?;
                    let value = in_range(name, value, 0.0, 100.0)?.round() as u64;
                    let action = if name == "position" {
                        "cover.position.set"
                    } else {
                        "cover.tilt.set"
                    };
                    Ok(plan(
                        action,
                        json!({ name: value }),
                        format!("{name} {value} % open"),
                        true,
                    ))
                }
                _ => Err(refuse(
                    code::UNSUPPORTED_COMMAND,
                    format!("{capability} has no command {command}"),
                )),
            }
        }
        (Control::VendorCover(cover), _) => {
            if !["open", "close", "stop", "set_position"].contains(&command) {
                return Err(refuse(
                    code::UNSUPPORTED_COMMAND,
                    format!("this covering takes no {command}"),
                ));
            }
            only(
                args,
                if command == "set_position" {
                    &["position"]
                } else {
                    &[]
                },
            )?;
            let position = |value: u64| {
                cover
                    .position
                    .as_ref()
                    .map(|w| write_plan(w, json!(value), format!("{value} % open"), COVER_WAIT_MS))
            };
            let motor = |index: usize, wants: &str| {
                cover.motor.as_ref().map(|(w, words)| {
                    let mut plan = write_plan(w, json!(words[index]), wants.into(), COVER_WAIT_MS);
                    // The motor word is a command, not a state the device reports.
                    plan.stateful = false;
                    plan
                })
            };
            let plan = match command {
                "open" => motor(0, "it opens").or_else(|| position(100)),
                "close" => motor(1, "it closes").or_else(|| position(0)),
                "stop" => motor(2, "it stopped"),
                "set_position" => {
                    let value = number(args, "position")?.ok_or_else(|| {
                        refuse(code::INVALID_ARGUMENTS, "position is required")
                            .with_data(json!({"argument":"position"}))
                    })?;
                    position(in_range("position", value, 0.0, 100.0)?.round() as u64)
                }
                _ => None,
            };
            plan.ok_or_else(|| {
                refuse(
                    code::UNSUPPORTED_COMMAND,
                    format!("this covering takes no {command}"),
                )
            })
        }
        (Control::Thermostat(t), "set_setpoint") => {
            only(args, &["setpoint"])?;
            let write = t.setpoint.as_ref().ok_or_else(|| {
                refuse(
                    code::UNSUPPORTED_COMMAND,
                    "the setpoint of this thermostat is not settable",
                )
            })?;
            let value = number(args, "setpoint")?.ok_or_else(|| {
                refuse(code::INVALID_ARGUMENTS, "setpoint is required")
                    .with_data(json!({"argument":"setpoint"}))
            })?;
            let value = in_range("setpoint", value, 4.0, 35.0)?;
            let (min, max) = t.range;
            if value < min || value > max {
                return Err(refuse(
                    code::INVALID_ARGUMENTS,
                    format!("setpoint {value} is outside the {min} to {max} °C of this thermostat"),
                )
                .with_data(json!({"argument":"setpoint","min":min,"max":max})));
            }
            Ok(write_plan(
                write,
                json!(value),
                format!("{value} °C"),
                SLOW_WAIT_MS,
            ))
        }
        (Control::Thermostat(t), "set_mode") => {
            only(args, &["mode"])?;
            let mode = text(args, "mode")?;
            let (write, modes) = t.mode.as_ref().ok_or_else(|| {
                refuse(
                    code::UNSUPPORTED_COMMAND,
                    "the mode of this thermostat is not settable",
                )
            })?;
            // A Thermostat cluster names every system mode in the words of the catalogue.
            let word = if modes.is_empty() {
                ["off", "heat", "cool", "auto", "fan_only", "dry"]
                    .contains(&mode)
                    .then(|| mode.to_owned())
            } else {
                modes
                    .iter()
                    .find(|(m, _)| *m == mode)
                    .map(|(_, w)| w.clone())
            };
            let word = word.ok_or_else(|| {
                refuse(code::INVALID_ARGUMENTS, format!("this thermostat has no mode {mode}"))
                    .with_data(json!({"argument":"mode","options":modes.iter().map(|(m, _)| *m).collect::<Vec<_>>()}))
            })?;
            Ok(write_plan(
                write,
                json!(word),
                format!("mode {mode}"),
                SLOW_WAIT_MS,
            ))
        }
        (Control::Lock(id), "lock" | "unlock") => {
            only(args, &[])?;
            let state = if command == "lock" {
                "locked"
            } else {
                "unlocked"
            };
            Ok(Plan {
                target: component(id),
                action: format!("lock.{command}"),
                arguments: json!({}),
                wants: format!("it is {state}"),
                stateful: true,
                wait_ms: SLOW_WAIT_MS,
            })
        }
        (
            Control::Fan {
                component: id,
                modes,
            },
            "set_speed" | "set_mode",
        ) => {
            let (word, wants) = if command == "set_speed" {
                only(args, &["speed"])?;
                let speed = number(args, "speed")?.ok_or_else(|| {
                    refuse(code::INVALID_ARGUMENTS, "speed is required")
                        .with_data(json!({"argument":"speed"}))
                })?;
                let speed = in_range("speed", speed, 0.0, 100.0)?;
                // The Fan Control cluster has modes, not speeds: the nearest one.
                let word = match speed {
                    s if s <= 0.0 => "off",
                    s if s <= 33.0 => "low",
                    s if s <= 67.0 => "medium",
                    _ => "high",
                };
                (word.to_owned(), format!("speed {word}"))
            } else {
                only(args, &["mode"])?;
                let mode = text(args, "mode")?;
                (mode.to_owned(), format!("mode {mode}"))
            };
            if !modes.contains(&word) {
                return Err(refuse(
                    code::INVALID_ARGUMENTS,
                    format!("this fan has no mode {word}"),
                )
                .with_data(json!({"argument":"mode","options":modes})));
            }
            Ok(Plan {
                target: component(id),
                action: "fan.mode.set".into(),
                arguments: json!({"fan_mode": word}),
                wants,
                stateful: true,
                wait_ms: 0,
            })
        }
        (Control::Siren(siren), "start" | "stop") => {
            only(
                args,
                if command == "start" {
                    &["duration"]
                } else {
                    &[]
                },
            )?;
            match siren {
                Siren::Warning(id) => {
                    let (action, arguments, wants) = if command == "start" {
                        let seconds = match args.get("duration") {
                            None | Some(Data::Null) => 60,
                            Some(Data::Text(text)) => {
                                let ms = homesm_base::time::parse_duration(text)
                                    .filter(|ms| (1..=1_800_000).contains(ms))
                                    .ok_or_else(|| {
                                        refuse(code::INVALID_ARGUMENTS, "duration is PT1S to PT30M")
                                            .with_data(json!({"argument":"duration","max":"PT30M"}))
                                    })?;
                                ((ms + 999) / 1000) as u64
                            }
                            Some(_) => {
                                return Err(refuse(
                                    code::INVALID_ARGUMENTS,
                                    "duration must be a duration",
                                ));
                            }
                        };
                        (
                            "warning.start",
                            json!({"mode":"emergency","duration":seconds}),
                            format!("sounding for {seconds} s"),
                        )
                    } else {
                        ("warning.stop", json!({}), "silent".to_owned())
                    };
                    // A warning device reports no state: its acknowledgement confirms.
                    Ok(Plan {
                        target: component(id),
                        action: action.into(),
                        arguments,
                        wants,
                        stateful: false,
                        wait_ms: 0,
                    })
                }
                Siren::Setting { write, on, off } => {
                    let (value, wants) = if command == "start" {
                        (on, "sounding")
                    } else {
                        (off, "silent")
                    };
                    Ok(write_plan(write, value.clone(), wants.into(), 0))
                }
            }
        }
        _ => Err(refuse(
            code::UNSUPPORTED_COMMAND,
            format!("{capability} has no command {command}"),
        )),
    }
}

fn clip(text: String) -> String {
    if text.len() <= 300 {
        return text;
    }
    let mut end = 297;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

/// The plain-words reason of a zeesm operation error.
fn reason(error: &Value) -> String {
    let message = error["message"].as_str().unwrap_or_default();
    let code = error["code"].as_str().unwrap_or_default();
    let text = match code {
        "device_not_ready" => {
            "The device has not been heard since the network started; try again once it reports."
                .to_owned()
        }
        "request_expired" | "operation_expired" => {
            "The command was not sent before its deadline.".to_owned()
        }
        _ if !message.is_empty() => {
            let mut m = message.to_owned();
            if !m.ends_with('.') {
                m.push('.');
            }
            m
        }
        _ if !code.is_empty() => format!("The radio reported {}.", code.replace('_', " ")),
        _ => "The command failed.".to_owned(),
    };
    clip(text)
}

/// The HomeSM outcome of a finished zeesm command operation, or `None` while it runs.
pub fn outcome(op_id: &str, operation: &Value, wants: &str, stateful: bool) -> Option<Operation> {
    let status = operation["status"].as_str().unwrap_or_default();
    let evidence: Vec<&Value> = operation["evidence"]
        .as_array()
        .map(|e| e.iter().collect())
        .unwrap_or_default();
    let kinds = |kind: &str| {
        evidence
            .iter()
            .filter(|e| e["kind"] == kind)
            .collect::<Vec<_>>()
    };
    let observed = kinds("observed_state");
    let answered = !kinds("protocol_response").is_empty();
    let transmitted = !kinds("transmitted").is_empty() || !kinds("transport_ack").is_empty();
    let confirmation = observed.last().and_then(|o| o["confirmation"].as_str());
    let op = match status {
        "queued" | "running" => return None,
        "succeeded" => match confirmation {
            Some("matched") | Some("observed") => Operation::new(op_id, OpState::Confirmed)
                .evidence(clip(format!(
                    "The device reported {wants} after the command."
                ))),
            Some("conflicting") => Operation::new(op_id, OpState::Failed).error(clip(format!(
                "The device reported a different state than {wants} after the command."
            ))),
            Some("partial") => Operation::new(op_id, OpState::Sent)
                .evidence("The device reported part of the new state after the command."),
            _ if answered && !stateful => Operation::new(op_id, OpState::Confirmed)
                .evidence("The device acknowledged the command."),
            _ if answered => Operation::new(op_id, OpState::Sent)
                .evidence("The device acknowledged the command but did not report its new state."),
            _ if transmitted => Operation::new(op_id, OpState::Sent)
                .evidence("The radio sent the command; the device does not confirm it."),
            _ => Operation::new(op_id, OpState::Sent).evidence("The radio accepted the command."),
        },
        "failed" => Operation::new(op_id, OpState::Failed).error(reason(&operation["error"])),
        "expired" => Operation::new(op_id, OpState::Failed)
            .error("The command was not sent before its deadline."),
        "cancelled" => Operation::new(op_id, OpState::Cancelled),
        _ => {
            let mut op = Operation::new(op_id, OpState::Unknown);
            op = if transmitted || answered {
                op.evidence("The command went out; no answer came before the deadline.")
            } else {
                op.evidence("No answer came before the deadline.")
            };
            if operation["error"].is_object() {
                op = op.error(reason(&operation["error"]));
            }
            op
        }
    };
    Some(op)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::homesm::translate::{Mapped, map};
    use homesm_protocol::Availability;

    fn lamp() -> Mapped {
        let r = json!({"id":"6f4f4d43-0a4c-4d37-9d61-2f2d3e5c8a01","network_id":"ed977a34-3374-4351-a328-53d363f0a376",
            "external_ids":{"ieee":"0x000b57fffe8a1c22"},"manufacturer":"IKEA of Sweden","model":"bulb","availability":"online",
            "components":[
                {"id":"11111111-1111-5111-8111-111111111111","key":"ep1.switch","endpoint":1,"capabilities":[crate::model::capability("zeesm.switch@1")]},
                {"id":"22222222-2222-5222-8222-222222222222","key":"ep1.level","endpoint":1,"capabilities":[crate::model::capability("zeesm.level@1")]},
                {"id":"33333333-3333-5333-8333-333333333333","key":"ep1.ct","endpoint":1,"capabilities":[{"id":"zeesm.color_temperature",
                    "properties":{"color_temperature_mired":{"type":"integer"}},"commands":{"color.temperature.set":{"arguments":{"mired":{"minimum":250,"maximum":454}}}}}]}]});
        let endpoints =
            [json!({"id":1,"profile_id":260,"device_id":0x010C,"input_clusters":[0,3,6,8,768]})];
        map(&r, &endpoints, None, &|_| None, Availability::Online).unwrap()
    }
    fn args(pairs: &[(&str, Data)]) -> BTreeMap<String, Data> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    #[test]
    fn commands_become_zeesm_operations() {
        let m = lamp();
        let p = plan(&m, "main", "onoff", "turn_on", &args(&[])).unwrap();
        assert_eq!(
            (p.action.as_str(), p.arguments.clone()),
            ("switch.set", json!({"on":true}))
        );
        let p = plan(
            &m,
            "main",
            "level",
            "set_level",
            &args(&[
                ("level", Data::Number(60.0)),
                ("transition", Data::Text("PT2S".into())),
            ]),
        )
        .unwrap();
        assert_eq!(
            p.arguments,
            json!({"level":153,"transition_ms":2000,"execute_if_off":true})
        );
        let p = plan(
            &m,
            "main",
            "color_temperature",
            "set_color_temperature",
            &args(&[("kelvin", Data::Number(2700.0))]),
        )
        .unwrap();
        assert_eq!(p.arguments, json!({"mired":370}));
        let p = plan(
            &m,
            "main",
            "identify",
            "identify",
            &args(&[("duration", Data::Text("PT5M".into()))]),
        )
        .unwrap();
        assert_eq!(
            (p.target.0, p.arguments.clone()),
            ("resource", json!({"identify_time":60}))
        );
    }

    #[test]
    fn wrong_commands_are_refused_before_anything_is_sent() {
        let m = lamp();
        let e = plan(
            &m,
            "main",
            "color_temperature",
            "set_color_temperature",
            &args(&[("kelvin", Data::Number(6500.0))]),
        )
        .unwrap_err();
        assert_eq!(e.code, code::INVALID_ARGUMENTS);
        assert_eq!(e.message, "kelvin 6500 is above this lamp's limit of 4000");
        let e = plan(
            &m,
            "main",
            "level",
            "set_level",
            &args(&[("level", Data::Number(101.0))]),
        )
        .unwrap_err();
        assert_eq!(e.code, code::INVALID_ARGUMENTS);
        let e = plan(
            &m,
            "main",
            "level",
            "set_level",
            &args(&[("level", Data::Number(5.0)), ("speed", Data::Number(1.0))]),
        )
        .unwrap_err();
        assert_eq!(e.code, code::INVALID_ARGUMENTS);
        assert_eq!(
            plan(&m, "main", "color", "set_color", &args(&[]))
                .unwrap_err()
                .code,
            code::UNSUPPORTED_COMMAND
        );
        assert_eq!(
            plan(&m, "main", "onoff", "dim", &args(&[]))
                .unwrap_err()
                .code,
            code::UNSUPPORTED_COMMAND
        );
        assert_eq!(
            plan(&m, "ep2", "onoff", "turn_on", &args(&[]))
                .unwrap_err()
                .code,
            code::UNSUPPORTED_COMMAND
        );
        assert_eq!(
            plan(&m, "main", "signal", "identify", &args(&[]))
                .unwrap_err()
                .code,
            code::UNSUPPORTED_COMMAND
        );
    }

    #[test]
    fn maker_settings_are_written_and_confirmed_by_their_report() {
        let cap = json!({"id":"zeesm.tuya.trv","properties":{
            "current_heating_setpoint":{"type":"number","unit":"°C"},
            "system_mode":{"type":"string","enum":["heat","off"]},
            "position":{"type":"number","unit":"%"},
            "state":{"type":"string","enum":["OPEN","STOP","CLOSE"]},
            "alarm":{"type":"boolean"}},
            "commands":{"tuya.set":{"arguments":{"type":"object","properties":{
                "current_heating_setpoint":{"type":"number","minimum":5,"maximum":30},
                "system_mode":{"type":"string","enum":["heat","off"]},
                "position":{"type":"number","minimum":0,"maximum":100},
                "state":{"type":"string","enum":["OPEN","STOP","CLOSE"]},
                "alarm":{"type":"boolean"}}}}}});
        let r = json!({"id":"6f4f4d43-0a4c-4d37-9d61-2f2d3e5c8a01","network_id":"ed977a34-3374-4351-a328-53d363f0a376",
            "external_ids":{"ieee":"0x000b57fffe8a1c23"},"manufacturer":"_TZE200_x","model":"TS0601","availability":"online",
            "components":[{"id":"11111111-1111-5111-8111-111111111111","key":"ep1.tuya","endpoint":1,"capabilities":[cap]}]});
        let m = map(&r, &[], None, &|_| None, Availability::Online).unwrap();
        let p = plan(
            &m,
            "main",
            "thermostat",
            "set_setpoint",
            &args(&[("setpoint", Data::Number(21.0))]),
        )
        .unwrap();
        assert_eq!(
            (p.action.as_str(), p.arguments.clone()),
            ("tuya.set", json!({"current_heating_setpoint":21.0}))
        );
        assert!(p.stateful);
        // Above the device's own 30 °C.
        let e = plan(
            &m,
            "main",
            "thermostat",
            "set_setpoint",
            &args(&[("setpoint", Data::Number(32.0))]),
        )
        .unwrap_err();
        assert_eq!(e.code, code::INVALID_ARGUMENTS);
        let p = plan(
            &m,
            "main",
            "thermostat",
            "set_mode",
            &args(&[("mode", Data::Text("off".into()))]),
        )
        .unwrap();
        assert_eq!(p.arguments, json!({"system_mode":"off"}));
        let e = plan(
            &m,
            "main",
            "thermostat",
            "set_mode",
            &args(&[("mode", Data::Text("cool".into()))]),
        )
        .unwrap_err();
        assert_eq!(e.code, code::INVALID_ARGUMENTS);
        // A covering's motor word is a command; its position is a state it reports.
        let p = plan(&m, "main", "window_covering", "stop", &args(&[])).unwrap();
        assert_eq!(
            (p.arguments.clone(), p.stateful),
            (json!({"state":"STOP"}), false)
        );
        let p = plan(
            &m,
            "main",
            "window_covering",
            "set_position",
            &args(&[("position", Data::Number(30.0))]),
        )
        .unwrap();
        assert_eq!(
            (p.arguments.clone(), p.stateful),
            (json!({"position":30}), true)
        );
        assert_eq!(
            plan(
                &m,
                "main",
                "window_covering",
                "set_tilt",
                &args(&[("tilt", Data::Number(3.0))])
            )
            .unwrap_err()
            .code,
            code::UNSUPPORTED_COMMAND
        );
        let p = plan(&m, "main", "siren", "start", &args(&[])).unwrap();
        assert_eq!(p.arguments, json!({"alarm":true}));
        assert!(p.stateful);
    }

    #[test]
    fn outcomes_say_what_they_rest_on() {
        let observed = json!({"status":"succeeded","evidence":[{"kind":"protocol_response"},{"kind":"observed_state","confirmation":"matched"}]});
        let op = outcome("op_1", &observed, "on", true).unwrap();
        assert_eq!(op.state, OpState::Confirmed);
        assert_eq!(
            op.evidence.as_deref(),
            Some("The device reported on after the command.")
        );
        let answered = json!({"status":"succeeded","evidence":[{"kind":"protocol_response"}]});
        assert_eq!(
            outcome("op_1", &answered, "on", true).unwrap().state,
            OpState::Sent
        );
        assert_eq!(
            outcome("op_1", &answered, "identify", false).unwrap().state,
            OpState::Confirmed
        );
        let failed = json!({"status":"failed","error":{"code":"delivery_failed","message":"The device did not acknowledge the frame"}});
        let op = outcome("op_1", &failed, "on", true).unwrap();
        assert_eq!(
            (op.state, op.error.as_deref()),
            (
                OpState::Failed,
                Some("The device did not acknowledge the frame.")
            )
        );
        assert_eq!(
            outcome("op_1", &json!({"status":"expired"}), "on", true)
                .unwrap()
                .state,
            OpState::Failed
        );
        assert_eq!(
            outcome(
                "op_1",
                &json!({"status":"unknown","evidence":[{"kind":"transmitted"}]}),
                "on",
                true
            )
            .unwrap()
            .state,
            OpState::Unknown
        );
        assert!(outcome("op_1", &json!({"status":"running"}), "on", true).is_none());
        let conflicting = json!({"status":"succeeded","evidence":[{"kind":"observed_state","confirmation":"conflicting"}]});
        assert_eq!(
            outcome("op_1", &conflicting, "on", true).unwrap().state,
            OpState::Failed
        );
    }
}
