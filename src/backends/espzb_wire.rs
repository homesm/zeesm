//! ESPZB 1.x wire facts; provenance: docs/references.md. No NCP application code.
use age::secrecy::zeroize::{Zeroize, Zeroizing};
use anyhow::{Result, bail};
pub const MAX_PAYLOAD: usize = 2048;
pub struct Frame {
    pub kind: u8,
    pub id: u16,
    pub sequence: u8,
    pub data: Zeroizing<Vec<u8>>,
}
impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("kind", &self.kind)
            .field("id", &self.id)
            .field("sequence", &self.sequence)
            .field("length", &self.data.len())
            .finish()
    }
}
pub fn crc(bytes: &[u8]) -> u16 {
    let mut value = 0u16;
    for b in bytes {
        value ^= u16::from(*b);
        for _ in 0..8 {
            value = if value & 1 != 0 {
                (value >> 1) ^ 0x8408
            } else {
                value >> 1
            };
        }
    }
    !value
}
pub fn encode(kind: u8, id: u16, sequence: u8, data: &[u8]) -> Result<Vec<u8>> {
    if kind > 2 || sequence == 255 || data.len() > MAX_PAYLOAD {
        bail!("ESPZB frame exceeds bounds");
    }
    let mut raw = Zeroizing::new(Vec::with_capacity(data.len() + 9));
    raw.extend([kind << 4, 0]);
    raw.extend(id.to_le_bytes());
    raw.push(sequence);
    raw.extend((data.len() as u16).to_le_bytes());
    raw.extend(data);
    let checksum = crc(&raw);
    raw.extend(checksum.to_le_bytes());
    let escaped = raw.iter().filter(|b| matches!(b, 0xc0 | 0xdb)).count();
    let mut wire = Vec::with_capacity(raw.len() + escaped + 2);
    wire.push(0xc0);
    for b in raw.iter().copied() {
        match b {
            0xc0 => wire.extend([0xdb, 0xdc]),
            0xdb => wire.extend([0xdb, 0xdd]),
            _ => wire.push(b),
        }
    }
    wire.push(0xc0);
    Ok(wire)
}
#[derive(Default)]
pub struct Decoder {
    data: Zeroizing<Vec<u8>>,
    escaped: bool,
    invalid: bool,
}
impl Decoder {
    pub fn push(&mut self, byte: u8) -> Option<Result<Frame>> {
        if byte == 0xc0 {
            if self.data.is_empty() && !self.invalid && !self.escaped {
                return None;
            }
            let result = if self.invalid || self.escaped {
                Err(anyhow::anyhow!("invalid ESPZB SLIP frame"))
            } else {
                decode(&self.data)
            };
            self.data.zeroize();
            self.escaped = false;
            self.invalid = false;
            return Some(result);
        }
        if self.invalid {
            return None;
        }
        let value = if self.escaped {
            self.escaped = false;
            match byte {
                0xdc => 0xc0,
                0xdd => 0xdb,
                _ => {
                    self.invalid = true;
                    return None;
                }
            }
        } else if byte == 0xdb {
            self.escaped = true;
            return None;
        } else {
            byte
        };
        if self.data.len() == MAX_PAYLOAD + 9 {
            self.invalid = true;
            self.data.zeroize();
        } else {
            self.data.push(value);
        }
        None
    }
}
fn decode(raw: &[u8]) -> Result<Frame> {
    if raw.len() < 9 || raw[0] & 15 != 0 || raw[0] >> 4 > 2 || raw[1] != 0 || raw[4] == 255 {
        bail!("invalid ESPZB header");
    }
    let len = u16::from_le_bytes([raw[5], raw[6]]) as usize;
    if len > MAX_PAYLOAD
        || raw.len() != len + 9
        || crc(&raw[..7 + len]) != u16::from_le_bytes([raw[7 + len], raw[8 + len]])
    {
        bail!("invalid ESPZB frame length or CRC");
    }
    Ok(Frame {
        kind: raw[0] >> 4,
        id: u16::from_le_bytes([raw[2], raw[3]]),
        sequence: raw[4],
        data: Zeroizing::new(raw[7..7 + len].to_vec()),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn espzb_crc_matches_published_check_and_znsp_vector() {
        assert_eq!(crc(b"123456789"), 0xde76);
        assert_eq!(crc(&[0, 0, 9, 0, 9, 7, 0, 0, 0, 20, 0, 0, 0, 0]), 0x45fa);
    }
    #[test]
    fn espzb_stream_recovers_after_corruption_escapes_and_overflow() {
        let data = [0xc0, 0xdb, 0, 255];
        let wire = encode(2, 0x301, 254, &data).unwrap();
        let mut decoder = Decoder::default();
        for byte in [0xc0, 0xdb, 0xff, 0xc0] {
            if let Some(v) = decoder.push(byte) {
                assert!(v.is_err());
            }
        }
        for _ in 0..MAX_PAYLOAD + 100 {
            assert!(decoder.push(1).is_none());
        }
        assert!(decoder.push(0xc0).unwrap().is_err());
        let frames = wire
            .iter()
            .filter_map(|b| decoder.push(*b))
            .collect::<Vec<_>>();
        assert_eq!(frames.len(), 1);
        let f = frames.into_iter().next().unwrap().unwrap();
        assert_eq!(f.data.as_slice(), data);
        assert_eq!(f.id, 0x301);
        let mut raw = vec![0, 0, 0, 0, 0, 0, 0];
        raw.extend([0, 0]);
        assert!(decode(&raw).is_err());
        assert!(encode(0, 0, 255, &[]).is_err());
        assert!(encode(0, 0, 1, &vec![0; MAX_PAYLOAD + 1]).is_err());
    }
}
