//! Window coverings whose position does not follow the ZCL rule. ZCL lift and tilt percentages
//! are closed percentages and the `zeesm.cover` capability reports open percentages, so most
//! coverings are inverted once. Devices listed here differ (protocol facts as documented by
//! zigbee-herdsman-converters, MIT, commit fff5ded: `coverInverted`, lumi.ts
//! `lumi_curtain_position`, `lumi_curtain_position_tilt`, `lumi_curtain_status`,
//! `lumi_curtain_position_state` and fromZigbee.ts `curtain_position_analog_output`); the table
//! form and code are original.
use anyhow::{Result, bail};
use serde_json::{Value, json};

// Generated tables keep their generator layout; cargo fmt leaves them alone.
#[rustfmt::skip]
#[path = "cover_models.rs"]
mod models;

/// Lift and tilt attributes carry the open percentage.
pub const OPEN: u8 = 1;
/// The motor reports and takes its open percentage as the Analog Output present value.
pub const ANALOG: u8 = 2;
/// Multistate Output reports the motor state (closing, opening, stopped, blocked).
pub const STATUS: u8 = 4;
/// Stop is a Multistate Output write of 2 rather than the Window Covering stop command.
pub const MULTISTATE_STOP: u8 = 8;
/// The motor reports its open percentage as the Analog Output present value but takes the
/// Window Covering commands (fromZigbee.ts `curtain_position_analog_output`).
pub const ANALOG_REPORT: u8 = 16;

pub const WINDOW_COVERING: u16 = 0x0102;
pub const ANALOG_OUTPUT: u16 = 0x000d;
pub const MULTISTATE_OUTPUT: u16 = 0x0013;
pub const PRESENT_VALUE: u16 = 0x0055;
pub const POSITION_PRIMITIVE: &str = "cover.analog_position";
pub const STATUS_PRIMITIVE: &str = "cover.motor_state";
pub const MOTOR_STATES: [&str; 4] = ["closing", "opening", "stopped", "blocked"];

/// The kind bits of an interviewed (manufacturer name, model ID); 0 for ordinary coverings.
pub fn kind(manufacturer: &str, model: &str) -> u8 {
    let manufacturer = manufacturer.trim_end_matches('\0');
    let model = model.trim_end_matches('\0');
    let find = |m: &str| {
        models::MODELS
            .binary_search_by(|(id, name, ..)| (*id, *name).cmp(&(model, m)))
            .ok()
            .map(|i| models::MODELS[i].2)
    };
    find(manufacturer).or_else(|| find("")).unwrap_or(0)
}

/// Every listed Zigbee model ID.
pub fn zigbee_models() -> impl Iterator<Item = &'static str> {
    models::MODELS.iter().map(|(id, ..)| *id)
}
/// The open percentage a lift or tilt report means for this device, from the value the
/// standard (inverting) decoding produced.
pub fn reading(kind: u8, value: Value) -> Value {
    match value.as_i64() {
        Some(v) if kind & OPEN != 0 => json!(100 - v),
        _ => value,
    }
}
/// Analog Output present value as an open percentage, rounded to a whole percent.
pub fn analog_position(raw: &Value) -> Option<Value> {
    let v = raw.as_f64().filter(|v| v.is_finite())?;
    (-0.5..=100.5)
        .contains(&v)
        .then(|| json!(v.round().clamp(0.0, 100.0) as i64))
}
pub fn motor_state(raw: &Value) -> Option<Value> {
    let v = raw.as_u64()?;
    MOTOR_STATES.get(usize::try_from(v).ok()?).map(|s| json!(s))
}

/// The open percentage argument this device's lift or tilt command takes, given the one the
/// caller asked for: open-percentage devices take it as is, which the standard (inverting)
/// encoding reaches when given its complement.
pub fn argument(kind: u8, action: &str, arguments: &Value) -> Value {
    let name = match action {
        "cover.position.set" => "position",
        "cover.tilt.set" => "tilt",
        _ => return arguments.clone(),
    };
    let mut arguments = arguments.clone();
    if kind & OPEN != 0
        && let Some(v) = arguments[name].as_i64()
        && (0..=100).contains(&v)
    {
        arguments[name] = json!(100 - v);
    }
    arguments
}

/// Replace a prepared cover command for motors that move through Analog Output: open, close
/// and position become present-value writes, and stop a Multistate Output write where the
/// motor needs it. Other devices and actions keep the prepared Window Covering command.
pub fn adapt(kind: u8, action: &str, arguments: &Value, prepared: Value) -> Result<Value> {
    let write = |cluster: u16, kind: u8, value: Value| -> Result<Value> {
        let bytes = crate::zcl_types::encode(kind.into(), &value)?;
        Ok(
            json!({"op":"zcl.write","cluster":cluster,"attribute":PRESENT_VALUE,"type":kind,"value":value,"value_hex":hex::encode(bytes)}),
        )
    };
    if kind & ANALOG == 0 {
        return Ok(prepared);
    }
    match action {
        "cover.open" => write(ANALOG_OUTPUT, 0x39, json!(100.0)),
        "cover.close" => write(ANALOG_OUTPUT, 0x39, json!(0.0)),
        "cover.position.set" => {
            let Some(v) = arguments["position"]
                .as_i64()
                .filter(|v| (0..=100).contains(v))
            else {
                bail!("position must be between 0 and 100");
            };
            write(ANALOG_OUTPUT, 0x39, json!(v as f64))
        }
        "cover.stop" if kind & MULTISTATE_STOP != 0 => write(MULTISTATE_OUTPUT, 0x21, json!(2)),
        "cover.tilt.set" => bail!("this covering has no tilt"),
        _ => Ok(prepared),
    }
}

/// Fit the cover capability to the device: a motor state where it reports one, and no tilt
/// on motors that only move through Analog Output.
pub fn device_limits(capability: &mut Value, kind: u8, window_covering: bool) {
    if capability["id"] != "zeesm.cover" || kind == 0 {
        return;
    }
    if kind & STATUS != 0 {
        capability["properties"]["motor_state"] = json!({"type":"string","enum":MOTOR_STATES,
            "label":"Motor state","access":"read"});
    }
    if kind & ANALOG != 0 && !window_covering {
        if let Some(p) = capability["properties"].as_object_mut() {
            p.remove("tilt");
        }
        if let Some(c) = capability["commands"].as_object_mut() {
            c.remove("cover.tilt.set");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_adaptations_follow_the_device_kind() {
        assert!(
            models::MODELS
                .windows(2)
                .all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1))
        );
        // Aqara roller shade (open percentage) and curtain motor (Analog Output).
        let shade = kind("LUMI", "lumi.curtain.acn018");
        assert_eq!(shade, OPEN);
        let motor = kind("LUMI", "lumi.curtain.acn002");
        assert_eq!(motor, ANALOG | STATUS | MULTISTATE_STOP);
        assert_eq!(kind("IKEA of Sweden", "FYRTUR block-out roller blind"), 0);
        // The standard decoding read 30 % closed as 70 % open; the shade meant 30 % open.
        assert_eq!(reading(shade, json!(70)), json!(30));
        assert_eq!(reading(0, json!(70)), json!(70));
        assert_eq!(
            argument(shade, "cover.position.set", &json!({"position":30})),
            json!({"position":70})
        );
        assert_eq!(analog_position(&json!(42.6)), Some(json!(43)));
        assert_eq!(analog_position(&json!(250.0)), None);
        assert_eq!(motor_state(&json!(3)), Some(json!("blocked")));
        let wc = json!({"op":"zcl.command","cluster":WINDOW_COVERING,"command":2});
        let stop = adapt(motor, "cover.stop", &json!({}), wc.clone()).unwrap();
        assert_eq!(
            (stop["cluster"].clone(), stop["value"].clone()),
            (json!(MULTISTATE_OUTPUT), json!(2))
        );
        let set = adapt(
            motor,
            "cover.position.set",
            &json!({"position":40}),
            wc.clone(),
        )
        .unwrap();
        assert_eq!(
            (set["cluster"].clone(), set["type"].clone()),
            (json!(ANALOG_OUTPUT), json!(0x39))
        );
        assert_eq!(
            adapt(shade, "cover.stop", &json!({}), wc.clone()).unwrap(),
            wc
        );
        assert!(adapt(motor, "cover.tilt.set", &json!({"tilt":5}), wc).is_err());
        let mut capability = crate::model::capability("zeesm.cover@1");
        device_limits(&mut capability, motor, false);
        assert!(capability["properties"]["motor_state"].is_object());
        assert!(capability["commands"]["cover.tilt.set"].is_null());
    }
}
