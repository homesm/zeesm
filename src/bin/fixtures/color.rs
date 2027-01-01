//! Independent device-side capability facts. Wire IDs/types are checked against
//! the pinned MIT zigbee-herdsman cluster table; no production decoder is used.
#[derive(Clone)]
pub struct Color {
    pub hue: u8,
    pub saturation: u8,
    pub x: u16,
    pub y: u16,
    pub mired: u16,
    pub mode: u8,
}
impl Default for Color {
    fn default() -> Self {
        Self {
            hue: 0,
            saturation: 127,
            x: 19661,
            y: 19661,
            mired: 250,
            mode: 1,
        }
    }
}
impl Color {
    pub fn read(
        &self,
        attribute: u16,
        capabilities: u16,
        metadata_mode: &str,
        invalid: bool,
    ) -> Vec<u8> {
        let (bit, kind, value) = match attribute {
            0 => (1, 0x20, if invalid { 255 } else { u16::from(self.hue) }),
            1 => (
                1,
                0x20,
                if invalid {
                    255
                } else {
                    u16::from(self.saturation)
                },
            ),
            3 => (8, 0x21, if invalid { 65535 } else { self.x }),
            4 => (8, 0x21, if invalid { 65535 } else { self.y }),
            7 => (16, 0x21, if invalid { 0 } else { self.mired }),
            8 => (0, 0x30, if invalid { 255 } else { u16::from(self.mode) }),
            _ => return metadata(attribute, capabilities, metadata_mode),
        };
        if bit != 0 && capabilities & bit == 0 {
            return vec![0x86];
        }
        let mut reply = vec![0, kind, value as u8];
        if kind == 0x21 {
            reply.push((value >> 8) as u8);
        }
        reply
    }
    pub fn command(
        &mut self,
        frame: &[u8],
        capabilities: u16,
        fault: &str,
    ) -> anyhow::Result<Vec<Vec<u8>>> {
        use anyhow::bail;
        if frame.len() < 3 || frame[0] != 1 {
            bail!("invalid color command frame");
        }
        let (command, seq) = (frame[2], frame[1]);
        let (bit, length) = match command {
            6 => (1, 9),
            7 => (8, 11),
            10 => (16, 9),
            _ => bail!("unknown color command"),
        };
        if frame.len() != length
            || frame[length - 2..] != [0, 0]
            || frame[length - 4..length - 2] == [255, 255]
        {
            bail!("invalid color payload/options/transition");
        }
        let word = |offset| u16::from_le_bytes([frame[offset], frame[offset + 1]]);
        if (command == 6 && (frame[3] == 255 || frame[4] == 255))
            || (command == 7 && (word(3) > 65279 || word(5) > 65279))
            || (command == 10 && !(153..=500).contains(&word(3)))
        {
            bail!("out of range color fixture command");
        }
        if capabilities & bit == 0 || fault == "reject" {
            return Ok(vec![vec![0x18, seq, 0x0b, command, 0x87]]);
        }
        match command {
            6 => {
                self.hue = frame[3];
                self.saturation = frame[4];
                self.mode = 0;
            }
            7 => {
                self.x = word(3);
                self.y = word(5);
                self.mode = 1;
            }
            _ => {
                self.mired = word(3);
                self.mode = 2;
            }
        }
        if fault == "mismatch" {
            match command {
                6 => self.hue = if self.hue == 0 { 1 } else { 0 },
                7 => self.x = if self.x == 0 { 1 } else { 0 },
                _ => self.mired = if self.mired == 250 { 251 } else { 250 },
            }
        }
        if fault == "drop" {
            return Ok(vec![]);
        }
        let mut result = vec![vec![0x18, seq, 0x0b, command, 0]];
        if fault != "no-reports" {
            let attrs: &[u16] = match command {
                6 => &[0, 1, 8],
                7 => &[3, 4, 8],
                _ => &[7, 8],
            };
            let mut report = vec![0x18, seq, 0x0a];
            for attribute in attrs {
                report.extend(attribute.to_le_bytes());
                if fault == "wrong-value-type" && *attribute != 8 {
                    report.extend([0x10, 1]);
                } else if fault == "out-of-range" && *attribute != 8 {
                    report.extend([0x21, 0, 255]);
                } else {
                    report.extend(&self.read(*attribute, capabilities, "normal", false)[1..]);
                }
            }
            result.push(report);
        }
        Ok(result)
    }
}
pub fn metadata(attribute: u16, capabilities: u16, mode: &str) -> Vec<u8> {
    if mode == "unsupported" {
        return vec![0x86];
    }
    let (kind, value) = match attribute {
        0x400a if mode == "missing" => return vec![0x86],
        0x400a => (if mode == "wrong-type" { 0x21 } else { 0x19 }, capabilities),
        0x400b => (0x21, if mode == "invalid-range" { 500 } else { 153 }),
        0x400c => (0x21, if mode == "invalid-range" { 153 } else { 500 }),
        _ => return vec![0x86],
    };
    let mut reply = vec![0, kind];
    reply.extend(value.to_le_bytes());
    reply
}
