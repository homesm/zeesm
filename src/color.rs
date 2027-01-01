//! Standard color units, device limits and wire quantization shared by consumers.
use crate::{model::*, radio::Descriptor};
use serde_json::{Value, json};

pub const XY_MAX: f64 = 65279.0 / 65536.0;
pub fn required_capability(action: &str) -> Option<&'static str> {
    match action {
        "color.xy.set" => Some("zeesm.color_xy"),
        "color.hs.set" => Some("zeesm.color_hs"),
        "color.temperature.set" => Some("zeesm.color_temperature"),
        _ => None,
    }
}
pub fn arguments(action: &str) -> Value {
    let mut properties = match action {
        "color.xy.set" => {
            json!({"x":{"type":"number","minimum":0,"maximum":XY_MAX},"y":{"type":"number","minimum":0,"maximum":XY_MAX}})
        }
        "color.hs.set" => {
            json!({"hue":{"type":"number","minimum":0,"maximum":360},"saturation":{"type":"number","minimum":0,"maximum":100}})
        }
        "color.temperature.set" => json!({"mired":{"type":"integer","minimum":1,"maximum":65279}}),
        _ => return json!({}),
    };
    let required = properties
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    properties["transition_ms"] = json!({"type":"integer","minimum":0,"maximum":6553400});
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
pub fn capability(id: &str) -> Option<Value> {
    let (name, properties, action) = match id {
        "zeesm.color_xy@1" => (
            "zeesm.color_xy",
            json!({"color_x":{"type":"number","minimum":0,"maximum":XY_MAX,"access":"read"},"color_y":{"type":"number","minimum":0,"maximum":XY_MAX,"access":"read"}}),
            Some("color.xy.set"),
        ),
        "zeesm.color_hs@1" => (
            "zeesm.color_hs",
            json!({"hue":{"type":"number","unit":"°","minimum":0,"maximum":360,"access":"read"},"saturation":{"type":"number","unit":"%","minimum":0,"maximum":100,"access":"read"}}),
            Some("color.hs.set"),
        ),
        "zeesm.color_temperature@1" => (
            "zeesm.color_temperature",
            json!({"color_temperature_mired":{"type":"integer","unit":"mired","minimum":1,"maximum":65279,"access":"read"}}),
            Some("color.temperature.set"),
        ),
        "zeesm.color_mode@1" => (
            "zeesm.color_mode",
            json!({"color_mode":{"type":"string","enum":["hs","xy","temperature"],"access":"read"}}),
            None,
        ),
        _ => return None,
    };
    let mut commands = json!({});
    if let Some(action) = action {
        commands[action] = json!({"arguments":arguments(action)["properties"],"permission":"control","idempotent":true});
    }
    Some(
        json!({"id":name,"schema_major":1,"properties":properties,"commands":commands,"events":{}}),
    )
}
pub fn temperature_range(descriptor: &Descriptor, endpoint: u8) -> Option<(u16, u16)> {
    let fact = |attribute| {
        descriptor
            .interview_attributes
            .iter()
            .find(|a| {
                a.endpoint == endpoint
                    && a.cluster == 0x0300
                    && a.attribute == attribute
                    && a.data_type == 0x21
            })
            .map(|a| a.value)
    };
    let low = fact(0x400b)?.max(1);
    let high = fact(0x400c)?;
    (low <= high && high <= 65279).then_some((low as u16, high as u16))
}
pub fn device_limits(capability: &mut Value, descriptor: &Descriptor, endpoint: u8) {
    if capability["id"] != "zeesm.color_temperature" {
        return;
    }
    let command = &mut capability["commands"]["color.temperature.set"];
    if let Some((low, high)) = temperature_range(descriptor, endpoint) {
        command["arguments"]["mired"]["minimum"] = json!(low);
        command["arguments"]["mired"]["maximum"] = json!(high);
    } else {
        command["available"] = json!(false);
        command["unavailable_reason"] = json!("color_temperature_range_unverified");
    }
}
pub fn validate(component: &Component, request: &OperationRequest) -> ApiResult<()> {
    let id = required_capability(&request.action)
        .ok_or_else(|| ApiError::invalid("unknown color command"))?;
    let cap = component
        .capabilities
        .iter()
        .find(|cap| cap["id"] == id)
        .ok_or_else(|| {
            ApiError::new(
                422,
                "unsupported_action",
                "color mode is not supported by this component",
            )
        })?;
    let command = &cap["commands"][&request.action];
    if command["available"] == false {
        return Err(ApiError::new(
            422,
            "invalid_device_range",
            "Color temperature limits are missing or inconsistent. Re-interview the device.",
        ));
    }
    if request.action == "color.temperature.set" {
        let value = request.arguments["mired"]
            .as_u64()
            .ok_or_else(|| ApiError::invalid("integer mired required"))?;
        let property = &command["arguments"]["mired"];
        if value < property["minimum"].as_u64().unwrap_or(1)
            || value > property["maximum"].as_u64().unwrap_or(65279)
        {
            return Err(ApiError::invalid(
                "color temperature is outside the interviewed physical range",
            ));
        }
    }
    Ok(())
}
/// The CIE 1931 xy chromaticity of an sRGB (D65) colour, 0-255 per channel; black has none.
pub fn rgb_xy(r: u8, g: u8, b: u8) -> Option<(f64, f64)> {
    let linear = |c: u8| {
        let c = f64::from(c) / 255.0;
        if c > 0.04045 {
            ((c + 0.055) / 1.055).powf(2.4)
        } else {
            c / 12.92
        }
    };
    let (r, g, b) = (linear(r), linear(g), linear(b));
    let x = r * 0.4124564 + g * 0.3575761 + b * 0.1804375;
    let y = r * 0.2126729 + g * 0.7151522 + b * 0.072175;
    let z = r * 0.0193339 + g * 0.119192 + b * 0.9503041;
    let sum = x + y + z;
    (sum > 0.0).then(|| (x / sum, y / sum))
}
/// The CIE 1931 chromaticity of a white of `mired` on the Planckian locus, quantized as
/// CurrentX/CurrentY. ZCL keeps a scene's color temperature as XY as well, so a device that
/// restores a stored scene from its XY values shows the same white. Temperatures outside
/// 1,667-25,000 K use the nearest end of the approximation (Kim et al., 2002).
pub fn mired_xy(mired: u16) -> (u16, u16) {
    let kelvin = (1_000_000.0 / f64::from(mired.max(1))).clamp(1667.0, 25000.0);
    let (t, t2, t3) = (kelvin, kelvin * kelvin, kelvin * kelvin * kelvin);
    let x = if kelvin <= 4000.0 {
        -0.266_123_9e9 / t3 - 0.234_358_9e6 / t2 + 0.877_695_6e3 / t + 0.179_910
    } else {
        -3.025_846_9e9 / t3 + 2.107_037_9e6 / t2 + 0.222_634_7e3 / t + 0.240_390
    };
    let (x2, x3) = (x * x, x * x * x);
    let y = if kelvin <= 2222.0 {
        -1.106_381_4 * x3 - 1.348_110_20 * x2 + 2.185_558_32 * x - 0.202_196_83
    } else if kelvin <= 4000.0 {
        -0.954_947_6 * x3 - 1.374_185_93 * x2 + 2.091_370_15 * x - 0.167_488_67
    } else {
        3.081_758_0 * x3 - 5.873_386_70 * x2 + 3.751_129_97 * x - 0.370_014_83
    };
    let wire = |v: f64| (v.clamp(0.0, XY_MAX) * 65536.0).round() as u16;
    (wire(x), wire(y))
}
fn quantized(value: &Value, scale: f64, maximum: f64) -> anyhow::Result<u16> {
    let value = value
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.0 && *v <= maximum)
        .ok_or_else(|| anyhow::anyhow!("invalid color value"))?;
    Ok((value * scale).round() as u16)
}
pub fn payload(action: &str, arguments: &Value) -> anyhow::Result<(u8, Vec<u8>)> {
    let (id, mut bytes) = match action {
        "color.xy.set" => {
            let mut bytes = quantized(&arguments["x"], 65536.0, XY_MAX)?
                .to_le_bytes()
                .to_vec();
            bytes.extend(quantized(&arguments["y"], 65536.0, XY_MAX)?.to_le_bytes());
            (7, bytes)
        }
        "color.hs.set" => (
            6,
            vec![
                quantized(&arguments["hue"], 254.0 / 360.0, 360.0)? as u8,
                quantized(&arguments["saturation"], 254.0 / 100.0, 100.0)? as u8,
            ],
        ),
        "color.temperature.set" => {
            let value = arguments["mired"]
                .as_u64()
                .filter(|v| (1..=65279).contains(v))
                .ok_or_else(|| anyhow::anyhow!("invalid color temperature"))?;
            (10, (value as u16).to_le_bytes().to_vec())
        }
        _ => anyhow::bail!("unknown color command"),
    };
    let transition = arguments.get("transition_ms").map_or(Ok(0), |v| {
        v.as_u64()
            .filter(|v| *v <= 6553400)
            .ok_or_else(|| anyhow::anyhow!("invalid color transition"))
    })?;
    bytes.extend((transition.div_ceil(100) as u16).to_le_bytes());
    // Respect the device's configured Options; these commands do not change OnOff.
    bytes.extend([0, 0]);
    Ok((id, bytes))
}
pub fn expected(action: &str, arguments: &Value) -> Vec<(&'static str, Value)> {
    let Ok((_, bytes)) = payload(action, arguments) else {
        return vec![];
    };
    match action {
        "color.xy.set" => vec![
            (
                "color_x",
                json!(u16::from_le_bytes([bytes[0], bytes[1]]) as f64 / 65536.0),
            ),
            (
                "color_y",
                json!(u16::from_le_bytes([bytes[2], bytes[3]]) as f64 / 65536.0),
            ),
        ],
        "color.hs.set" => vec![
            ("hue", json!(bytes[0] as f64 * 360.0 / 254.0)),
            ("saturation", json!(bytes[1] as f64 * 100.0 / 254.0)),
        ],
        "color.temperature.set" => vec![("color_temperature_mired", arguments["mired"].clone())],
        _ => vec![],
    }
}
