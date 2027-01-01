//! HDLC-lite framing used by Spinel radio co-processors: flag 0x7E, escape 0x7D with
//! XOR 0x20, and a CRC-16/X.25 frame check sequence sent little-endian.

pub const FLAG: u8 = 0x7e;
const ESCAPE: u8 = 0x7d;
const XON: u8 = 0x11;
const XOFF: u8 = 0x13;
/// Largest decoded frame accepted (Spinel header, property and a 127-byte PSDU with metadata).
pub const MAX_FRAME: usize = 1300;

pub fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0xffffu16;
    for &byte in data {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x8408
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn push_escaped(out: &mut Vec<u8>, byte: u8) {
    if matches!(byte, FLAG | ESCAPE | XON | XOFF | 0xf8) {
        out.extend([ESCAPE, byte ^ 0x20]);
    } else {
        out.push(byte);
    }
}

/// Encode one frame between flags.
pub fn encode(frame: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(frame.len() + 8);
    out.push(FLAG);
    for &byte in frame {
        push_escaped(&mut out, byte);
    }
    for byte in crc16(frame).to_le_bytes() {
        push_escaped(&mut out, byte);
    }
    out.push(FLAG);
    out
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decoded {
    Frame(Vec<u8>),
    /// Bad checksum, oversize or malformed escape: the frame is dropped and counted.
    Invalid,
}

/// Incremental decoder with a bounded buffer.
#[derive(Default)]
pub struct Decoder {
    buffer: Vec<u8>,
    escaped: bool,
    overflow: bool,
}
impl Decoder {
    pub fn push(&mut self, byte: u8) -> Option<Decoded> {
        if byte == FLAG {
            let invalid = self.overflow || self.escaped;
            let frame = std::mem::take(&mut self.buffer);
            self.escaped = false;
            self.overflow = false;
            if invalid {
                return Some(Decoded::Invalid);
            }
            if frame.is_empty() {
                return None;
            }
            if frame.len() < 3 {
                return Some(Decoded::Invalid);
            }
            let (body, fcs) = frame.split_at(frame.len() - 2);
            return Some(if crc16(body).to_le_bytes() == fcs {
                Decoded::Frame(body.to_vec())
            } else {
                Decoded::Invalid
            });
        }
        if self.overflow {
            return None;
        }
        // Software flow control: an unescaped XON or XOFF belongs to the serial link, never
        // to a frame, whose own such bytes are always escaped.
        if !self.escaped && matches!(byte, XON | XOFF) {
            return None;
        }
        let byte = if self.escaped {
            self.escaped = false;
            byte ^ 0x20
        } else if byte == ESCAPE {
            self.escaped = true;
            return None;
        } else {
            byte
        };
        if self.buffer.len() >= MAX_FRAME + 2 {
            self.overflow = true;
            self.buffer.clear();
        } else {
            self.buffer.push(byte);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_x25_check_value() {
        assert_eq!(crc16(b"123456789"), 0x906e);
    }

    #[test]
    fn flow_control_bytes_between_and_inside_frames_are_ignored() {
        let frame = [0x81, 0x06, 0x00, 0x11, 0x13];
        let mut stream = vec![0x13];
        let encoded = encode(&frame);
        // XOFF and XON arrive in the middle of the frame and between frames.
        stream.extend(&encoded[..3]);
        stream.extend([0x13, 0x11]);
        stream.extend(&encoded[3..]);
        stream.push(0x11);
        let mut decoder = Decoder::default();
        let decoded: Vec<_> = stream.iter().filter_map(|b| decoder.push(*b)).collect();
        assert_eq!(decoded, [Decoded::Frame(frame.to_vec())]);
    }

    #[test]
    fn frames_round_trip_with_escapes_and_reject_corruption() {
        let frame = [0x81, 0x02, 0x7e, 0x7d, 0x11, 0x00];
        let encoded = encode(&frame);
        let mut decoder = Decoder::default();
        let decoded: Vec<_> = encoded.iter().filter_map(|b| decoder.push(*b)).collect();
        assert_eq!(decoded, [Decoded::Frame(frame.to_vec())]);
        let mut corrupt = encoded.clone();
        corrupt[2] ^= 1;
        let decoded: Vec<_> = corrupt.iter().filter_map(|b| decoder.push(*b)).collect();
        assert_eq!(decoded, [Decoded::Invalid]);
        let mut huge = vec![FLAG];
        huge.extend(std::iter::repeat_n(0x55, MAX_FRAME + 10));
        huge.push(FLAG);
        let decoded: Vec<_> = huge.iter().filter_map(|b| decoder.push(*b)).collect();
        assert_eq!(decoded, [Decoded::Invalid]);
        let decoded: Vec<_> = encoded.iter().filter_map(|b| decoder.push(*b)).collect();
        assert_eq!(decoded, [Decoded::Frame(frame.to_vec())]);
    }
}
