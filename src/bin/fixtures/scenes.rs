//! Independent endpoint scene table fixture, checked against ZCL8 section 3.7.
use anyhow::{Result, bail};
#[derive(Clone)]
pub struct Scene {
    pub on: Option<bool>,
    pub level: Option<u8>,
    pub xy: Option<(u16, u16)>,
    /// Hue (the enhanced hue's high byte) and saturation, recalled in hue/saturation mode.
    pub hs: Option<(u8, u8)>,
    /// Color temperature, recalled in color temperature mode.
    pub mired: Option<u16>,
    bytes: Vec<u8>,
}
impl Scene {
    pub fn parse(frame: &[u8], endpoint: u8, level: bool, color: u16) -> Result<Self> {
        if frame.len() < 9 || frame[6..9] != [0, 0, 0] {
            bail!("invalid scene transition/name fixture");
        }
        let mut result = Self {
            on: None,
            level: None,
            xy: None,
            hs: None,
            mired: None,
            bytes: frame[9..].to_vec(),
        };
        let mut p = &frame[9..];
        let mut colored = false;
        while !p.is_empty() {
            if p.len() < 3 || p.len() < 3 + usize::from(p[2]) {
                bail!("truncated fixture scene extension");
            }
            let cluster = u16::from_le_bytes([p[0], p[1]]);
            let len = p[2] as usize;
            let v = &p[3..3 + len];
            let word = |offset: usize| u16::from_le_bytes([v[offset], v[offset + 1]]);
            match cluster {
                6 if len == 1 && v[0] <= 1 && result.on.is_none() => result.on = Some(v[0] == 1),
                8 if len == 1 && v[0] < 255 && result.level.is_none() && endpoint == 1 && level => {
                    result.level = Some(v[0])
                }
                768 if len == 4 && !colored && endpoint == 1 && color & 8 != 0 => {
                    let (x, y) = (word(0), word(2));
                    if x > 65279 || y > 65279 {
                        bail!("invalid fixture scene color");
                    }
                    result.xy = Some((x, y));
                    colored = true;
                }
                // The ZCL7 set through ColorTemperatureMireds. This fixture recalls a nonzero
                // temperature in temperature mode and otherwise the enhanced hue and saturation.
                768 if len == 13 && !colored && endpoint == 1 => {
                    let (x, y, hue, saturation, mired) =
                        (word(0), word(2), word(4), v[6], word(11));
                    if x > 65279 || y > 65279 || v[7..11] != [0, 0, 0, 0] {
                        bail!("invalid fixture scene color set");
                    }
                    if mired != 0 {
                        if color & 16 == 0 || !(153..=500).contains(&mired) {
                            bail!("unsupported fixture scene color temperature");
                        }
                        result.mired = Some(mired);
                    } else {
                        if color & 1 == 0 || hue >> 8 == 255 || saturation == 255 {
                            bail!("unsupported fixture scene hue/saturation");
                        }
                        result.hs = Some(((hue >> 8) as u8, saturation));
                    }
                    colored = true;
                }
                _ => bail!("unsupported or duplicate fixture scene extension"),
            }
            p = &p[3 + len..];
        }
        if result.bytes.is_empty() {
            bail!("empty fixture scene");
        }
        Ok(result)
    }
    /// What Store Scene stores of an endpoint now: its on/off, its level where it has one,
    /// and where it has Color Control the whole ZCL7 set (x, y, enhanced hue, saturation, no
    /// colour loop, colour temperature), recalled in the colour mode it was in (`color`: x, y,
    /// hue, saturation, mired, mode).
    pub fn current(
        on: Option<bool>,
        level: Option<u8>,
        color: Option<(u16, u16, u8, u8, u16, u8)>,
    ) -> Self {
        let mut bytes = vec![];
        if let Some(on) = on {
            bytes.extend([6, 0, 1, u8::from(on)]);
        }
        if let Some(level) = level {
            bytes.extend([8, 0, 1, level]);
        }
        let (mut xy, mut hs, mut mired) = (None, None, None);
        if let Some((x, y, hue, saturation, temperature, mode)) = color {
            bytes.extend([0, 3, 13]);
            bytes.extend(x.to_le_bytes());
            bytes.extend(y.to_le_bytes());
            bytes.extend((u16::from(hue) << 8).to_le_bytes());
            bytes.extend([saturation, 0, 0, 0, 0]);
            bytes.extend(temperature.to_le_bytes());
            match mode {
                0 => hs = Some((hue, saturation)),
                2 => mired = Some(temperature),
                _ => xy = Some((x, y)),
            }
        }
        Self {
            on,
            level,
            xy,
            hs,
            mired,
            bytes,
        }
    }
    pub fn view(&self, fault: &str) -> Vec<u8> {
        let mut bytes = self.bytes.clone();
        match fault {
            "mismatch" => bytes[3] ^= 1,
            "duplicate" => bytes.extend_from_slice(&self.bytes[..3 + usize::from(self.bytes[2])]),
            "truncated" => {
                bytes.pop();
            }
            _ => {}
        }
        bytes
    }
}
