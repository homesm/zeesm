//! ZCL8 scene extension records, sections 3.7.2.4 and 5.2.2.5.
use super::{protocol::Failure, zcl};
use serde_json::{Value, json};
use std::{collections::BTreeMap, ops::Range};
pub(super) struct Field {
    pub cluster: u16,
    pub bytes: Vec<u8>,
    pub expected: Vec<(u16, u8, u64)>,
    /// Where a stored extension set holds this field's value.
    held: Held,
}
/// The part of an extension set that carries a requested value.
enum Held {
    /// These bytes of the set, as sent.
    Bytes(Range<usize>),
    /// A color temperature: ColorTemperatureMireds in a set of 13 bytes or more, otherwise
    /// CurrentX and CurrentY, the XY of that white, from a device that keeps only those.
    Temperature,
}
impl Field {
    /// Whether the extension set a device stored for this field's cluster holds its value.
    fn held_in(&self, stored: &[u8]) -> bool {
        let range = match &self.held {
            Held::Bytes(range) => range.clone(),
            Held::Temperature if stored.len() >= 13 => 11..13,
            Held::Temperature => 0..4,
        };
        stored
            .get(range.clone())
            .is_some_and(|value| self.bytes.get(range) == Some(value))
    }
}
/// The Color Control extension field set through ColorTemperatureMireds (ZCL7 and later):
/// CurrentX, CurrentY, EnhancedCurrentHue, CurrentSaturation, ColorLoopActive,
/// ColorLoopDirection, ColorLoopTime and ColorTemperatureMireds, 13 bytes. The color loop
/// stays off.
fn color_set(x: u16, y: u16, enhanced_hue: u16, saturation: u8, mired: u16) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(13);
    bytes.extend(x.to_le_bytes());
    bytes.extend(y.to_le_bytes());
    bytes.extend(enhanced_hue.to_le_bytes());
    bytes.extend([saturation, 0, 0]);
    bytes.extend(0u16.to_le_bytes());
    bytes.extend(mired.to_le_bytes());
    bytes
}
pub(super) fn fields(values: &Value) -> Result<Vec<Field>, Failure> {
    let object = values
        .as_object()
        .ok_or_else(|| Failure::rejected("scene values missing"))?;
    let mut result = vec![];
    let mut count = 0;
    if let Some(on) = object.get("on") {
        let on = on
            .as_bool()
            .ok_or_else(|| Failure::rejected("invalid scene on/off value"))?;
        result.push(Field {
            cluster: 6,
            bytes: vec![u8::from(on)],
            expected: vec![(0, 0x10, u64::from(on))],
            held: Held::Bytes(0..1),
        });
        count += 1;
    }
    if let Some(level) = object.get("level") {
        let level = level
            .as_u64()
            .filter(|v| *v <= 254)
            .ok_or_else(|| Failure::rejected("invalid scene level"))?;
        result.push(Field {
            cluster: 8,
            bytes: vec![level as u8],
            expected: vec![(0, 0x20, level)],
            held: Held::Bytes(0..1),
        });
        count += 1;
    }
    if object.contains_key("color_x") || object.contains_key("color_y") {
        let (_, bytes) = crate::color::payload(
            "color.xy.set",
            &json!({"x":values["color_x"],"y":values["color_y"]}),
        )
        .map_err(Failure::rejected)?;
        let x = u64::from(u16::from_le_bytes([bytes[0], bytes[1]]));
        let y = u64::from(u16::from_le_bytes([bytes[2], bytes[3]]));
        result.push(Field {
            cluster: 768,
            bytes: bytes[..4].to_vec(),
            expected: vec![(3, 0x21, x), (4, 0x21, y), (8, 0x30, 1)],
            held: Held::Bytes(0..4),
        });
        count += 2;
    }
    if object.contains_key("hue") || object.contains_key("saturation") {
        // The ordinary command's quantization: the enhanced hue's high byte is CurrentHue.
        let (_, bytes) = crate::color::payload(
            "color.hs.set",
            &json!({"hue":values["hue"],"saturation":values["saturation"]}),
        )
        .map_err(Failure::rejected)?;
        let (hue, saturation) = (bytes[0], bytes[1]);
        result.push(Field {
            cluster: 768,
            bytes: color_set(0, 0, u16::from(hue) << 8, saturation, 0),
            expected: vec![
                (0, 0x20, u64::from(hue)),
                (1, 0x20, u64::from(saturation)),
                (8, 0x30, 0),
            ],
            // The enhanced hue's high byte, which is the ordinary hue, and the saturation.
            held: Held::Bytes(5..7),
        });
        count += 2;
    }
    if let Some(mired) = object.get("color_temperature_mired") {
        let (_, bytes) = crate::color::payload("color.temperature.set", &json!({"mired":mired}))
            .map_err(Failure::rejected)?;
        let mired = u16::from_le_bytes([bytes[0], bytes[1]]);
        let (x, y) = crate::color::mired_xy(mired);
        result.push(Field {
            cluster: 768,
            bytes: color_set(x, y, 0, 0, mired),
            expected: vec![(7, 0x21, u64::from(mired)), (8, 0x30, 2)],
            held: Held::Temperature,
        });
        count += 1;
    }
    if count != object.len() || result.is_empty() {
        return Err(Failure::rejected("unsupported device scene extension"));
    }
    if result.iter().filter(|f| f.cluster == 768).count() > 1 {
        return Err(Failure::rejected(
            "a device scene stores one color mode per endpoint",
        ));
    }
    Ok(result)
}
pub(super) fn encode(fields: &[Field]) -> Vec<u8> {
    let mut result = vec![];
    for field in fields {
        result.extend(field.cluster.to_le_bytes());
        result.push(field.bytes.len() as u8);
        result.extend(&field.bytes);
    }
    result
}
pub(super) fn decode(mut bytes: &[u8]) -> Result<BTreeMap<u16, Vec<u8>>, Failure> {
    let mut fields = BTreeMap::new();
    while !bytes.is_empty() {
        if bytes.len() < 3 {
            return Err(Failure::unknown("truncated scene extension"));
        }
        let cluster = u16::from_le_bytes([bytes[0], bytes[1]]);
        let len = bytes[2] as usize;
        let value = bytes
            .get(3..3 + len)
            .ok_or_else(|| Failure::unknown("truncated scene value"))?;
        if fields.insert(cluster, value.to_vec()).is_some() {
            return Err(Failure::unknown("duplicate scene extension"));
        }
        bytes = &bytes[3 + len..];
    }
    Ok(fields)
}
/// The values a stored scene holds, in the keys of `like` (the values the gateway observed for
/// the endpoint, which say the colour mode): on/off, level and the colour of that mode, from
/// the extension sets a device stored with Store Scene. A value whose set the device did not
/// store, or holds as invalid, keeps `like`'s.
pub(super) fn stored_values(stored: &BTreeMap<u16, Vec<u8>>, like: &Value) -> Value {
    let mut values = like.clone();
    let Some(object) = values.as_object_mut() else {
        return values;
    };
    let word = |bytes: &[u8], at: usize| {
        bytes
            .get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    if let Some(on) = stored.get(&6).and_then(|b| b.first()).filter(|v| **v <= 1)
        && object.contains_key("on")
    {
        object.insert("on".into(), json!(*on == 1));
    }
    if let Some(level) = stored.get(&8).and_then(|b| b.first()).filter(|v| **v < 255)
        && object.contains_key("level")
    {
        object.insert("level".into(), json!(level));
    }
    if let Some(color) = stored.get(&768) {
        if object.contains_key("color_x")
            && let (Some(x), Some(y)) = (word(color, 0), word(color, 2))
            && x <= 65279
            && y <= 65279
        {
            object.insert("color_x".into(), json!(f64::from(x) / 65536.0));
            object.insert("color_y".into(), json!(f64::from(y) / 65536.0));
        }
        if object.contains_key("color_temperature_mired")
            && let Some(mired) = word(color, 11).filter(|m| (1..=65279).contains(m))
        {
            object.insert("color_temperature_mired".into(), json!(mired));
        }
        if object.contains_key("hue")
            && let (Some(hue), Some(saturation)) = (color.get(5), color.get(6))
            && *hue < 255
            && *saturation < 255
        {
            object.insert("hue".into(), json!(f64::from(*hue) * 360.0 / 254.0));
            object.insert(
                "saturation".into(),
                json!(f64::from(*saturation) * 100.0 / 254.0),
            );
        }
    }
    values
}
/// Whether a stored scene's extension sets hold every requested value at its ZCL position.
/// A device may add sets for clusters the request left out, with its own values, and may keep
/// a shorter Color Control set than it was sent.
pub(super) fn holds(stored: &BTreeMap<u16, Vec<u8>>, fields: &[Field]) -> bool {
    fields.iter().all(|field| {
        stored
            .get(&field.cluster)
            .is_some_and(|bytes| field.held_in(bytes))
    })
}
pub(super) fn matches(packet: &zcl::Packet, field: &Field) -> Result<bool, Failure> {
    let values = zcl::typed_attributes(packet).map_err(Failure::unknown)?;
    Ok(field.expected.iter().all(|(id, kind, value)| {
        values.iter().filter(|v| v.0 == *id).count() == 1
            && values
                .iter()
                .any(|(a, t, v)| a == id && t == kind && v.as_u64() == Some(*value))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scene_a_light_stored_itself_reads_as_the_values_the_gateway_observed() {
        let mut stored = BTreeMap::new();
        stored.insert(6, vec![1]);
        stored.insert(8, vec![180]);
        // The ZCL7 set: xy, enhanced hue, saturation, loop and mired 370.
        stored.insert(768, color_set(32768, 16384, 127 << 8, 200, 370));
        let xy = stored_values(
            &stored,
            &json!({"on":false,"level":10,"color_x":0.1,"color_y":0.1}),
        );
        assert_eq!(
            xy,
            json!({"on":true,"level":180,"color_x":0.5,"color_y":0.25})
        );
        assert_eq!(
            stored_values(&stored, &json!({"color_temperature_mired":250})),
            json!({"color_temperature_mired":370})
        );
        let hs = stored_values(&stored, &json!({"hue":0,"saturation":0}));
        assert_eq!(hs["saturation"], json!(200.0 * 100.0 / 254.0));
        // A set the light did not store, or holds as invalid, keeps what was observed.
        let mut short = BTreeMap::new();
        short.insert(8, vec![255]);
        assert_eq!(
            stored_values(&short, &json!({"on":true,"level":42})),
            json!({"on":true,"level":42})
        );
    }

    #[test]
    fn hue_saturation_and_temperature_use_the_full_color_set() {
        let hs = fields(&json!({"on":true,"hue":180,"saturation":50})).unwrap();
        assert_eq!(hs.len(), 2);
        let color = hs.iter().find(|f| f.cluster == 768).unwrap();
        // 180 degrees and 50 % quantize as the ordinary command does: 127 and 127.
        assert_eq!(color.bytes, [0, 0, 0, 0, 0, 127, 127, 0, 0, 0, 0, 0, 0]);
        assert_eq!(
            color.expected,
            [(0, 0x20, 127), (1, 0x20, 127), (8, 0x30, 0)]
        );
        let ct = fields(&json!({"color_temperature_mired":370})).unwrap();
        let (x, y) = crate::color::mired_xy(370);
        let mut expected = x.to_le_bytes().to_vec();
        expected.extend(y.to_le_bytes());
        expected.extend([0, 0, 0, 0, 0, 0, 0]);
        expected.extend(370u16.to_le_bytes());
        assert_eq!(ct[0].bytes, expected);
        assert_eq!(ct[0].expected, [(7, 0x21, 370), (8, 0x30, 2)]);
        let encoded = encode(&ct);
        assert_eq!(&encoded[..3], [0x00, 0x03, 13]);
        assert_eq!(decode(&encoded).unwrap()[&768], expected);
    }

    #[test]
    fn a_stored_scene_holds_each_requested_value_at_its_position() {
        let ct = fields(&json!({"on":true,"color_temperature_mired":370})).unwrap();
        let sent = decode(&encode(&ct)).unwrap();
        assert!(holds(&sent, &ct));
        // A device that adds a Level Control set of its own still holds the scene.
        let mut more = sent.clone();
        more.insert(8, vec![254]);
        assert!(holds(&more, &ct));
        // Another on/off value, a missing set or another temperature is not the scene.
        let mut off = sent.clone();
        off.insert(6, vec![0]);
        assert!(!holds(&off, &ct));
        let mut missing = sent.clone();
        missing.remove(&6);
        assert!(!holds(&missing, &ct));
        let mut warmer = sent.clone();
        warmer.get_mut(&768).unwrap()[11..13].copy_from_slice(&454u16.to_le_bytes());
        assert!(!holds(&warmer, &ct));
        // A device that keeps only CurrentX and CurrentY holds the XY of that white, and
        // nothing else.
        let mut xy_only = sent.clone();
        xy_only.get_mut(&768).unwrap().truncate(4);
        assert!(holds(&xy_only, &ct));
        xy_only.get_mut(&768).unwrap()[0] ^= 1;
        assert!(!holds(&xy_only, &ct));
        let mut short = sent.clone();
        short.get_mut(&768).unwrap().truncate(3);
        assert!(!holds(&short, &ct));
        // Hue and saturation are compared on the enhanced hue's high byte and saturation.
        let hs = fields(&json!({"hue":180,"saturation":50})).unwrap();
        let mut stored = decode(&encode(&hs)).unwrap();
        assert!(holds(&stored, &hs));
        stored.get_mut(&768).unwrap()[4] = 0x40;
        assert!(
            holds(&stored, &hs),
            "the low byte of the enhanced hue is the device's"
        );
        stored.get_mut(&768).unwrap()[6] = 1;
        assert!(!holds(&stored, &hs));
    }

    #[test]
    fn one_color_mode_per_endpoint_and_known_values_only() {
        let two = json!({"color_x":0.3,"color_y":0.3,"color_temperature_mired":250});
        assert!(fields(&two).is_err());
        assert!(fields(&json!({"hue":400,"saturation":10})).is_err());
        assert!(fields(&json!({"color_temperature_mired":0})).is_err());
        assert!(fields(&json!({"on":true,"effect":1})).is_err());
    }

    #[test]
    fn a_warm_white_lies_on_the_planckian_locus() {
        // 2,700 K (370 mired) is near x 0.46, y 0.41; 6,500 K (154 mired) near 0.31, 0.32.
        let (x, y) = crate::color::mired_xy(370);
        assert!((f64::from(x) / 65536.0 - 0.4599).abs() < 0.005, "{x}");
        assert!((f64::from(y) / 65536.0 - 0.4106).abs() < 0.005, "{y}");
        let (x, y) = crate::color::mired_xy(154);
        assert!((f64::from(x) / 65536.0 - 0.3135).abs() < 0.005, "{x}");
        assert!((f64::from(y) / 65536.0 - 0.3237).abs() < 0.005, "{y}");
    }
}
