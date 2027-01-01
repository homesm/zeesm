//! ASH v2 frames with CRC-CCITT, data randomization and reserved-byte handling.
use age::secrecy::zeroize::{Zeroize, Zeroizing};
use anyhow::{Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
pub const MAX_DATA: usize = 220;
#[derive(Clone)]
pub struct Frame {
    pub control: u8,
    pub data: Vec<u8>,
}
impl Drop for Frame {
    fn drop(&mut self) {
        self.data.zeroize();
    }
}
impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("control", &self.control)
            .field("length", &self.data.len())
            .finish()
    }
}
/// CRC-CCITT (polynomial 0x1021, MSB first) of each byte value, computed at compile time.
const CRC_TABLE: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut value = 0;
    while value < 256 {
        let mut crc = (value as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[value] = crc;
        value += 1;
    }
    table
};
fn crc(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0xffff, |crc, b| {
        (crc << 8) ^ CRC_TABLE[usize::from((crc >> 8) as u8 ^ b)]
    })
}
/// UG101 data randomization: the pseudo-random sequence (seed 0x42, feedback 0xB8) XORed
/// into the data field, computed at compile time for the largest DATA frame.
const RANDOM: [u8; MAX_DATA] = {
    let mut table = [0u8; MAX_DATA];
    let mut seed = 0x42u8;
    let mut at = 0;
    while at < MAX_DATA {
        table[at] = seed;
        seed = if seed & 1 == 1 {
            (seed >> 1) ^ 0xb8
        } else {
            seed >> 1
        };
        at += 1;
    }
    table
};
/// Callers pass at most `MAX_DATA` bytes: `valid` bounds every DATA field first.
fn randomize(data: &mut [u8]) {
    debug_assert!(data.len() <= RANDOM.len());
    for (b, r) in data.iter_mut().zip(RANDOM.iter()) {
        *b ^= *r;
    }
}
fn valid(control: u8, length: usize) -> bool {
    if control < 0x80 {
        (3..=MAX_DATA).contains(&length)
    } else if matches!(control & 0xf0, 0x80 | 0xa0) || control == 0xc0 {
        length == 0
    } else if matches!(control, 0xc1 | 0xc2) {
        length == 2
    } else {
        false
    }
}
/// An ACK (100x) or NAK (101x) control byte with the reserved bit 4 set. UG101 defines no
/// such frame; one with an intact CRC is a protocol violation, which `read` still returns so
/// the link can discard and count it.
pub fn reserved(control: u8) -> bool {
    matches!(control & 0xf0, 0x90 | 0xb0)
}
/// Bytes UG101 escapes: flag, escape, XON, XOFF, substitute and cancel.
fn stuffed(b: u8) -> bool {
    matches!(b, 0x7e | 0x7d | 0x11 | 0x13 | 0x18 | 0x1a)
}
/// A frame without data (ACK, NAK, RST) encoded on the stack: control byte and CRC, each
/// escaped where needed, and the flag.
pub struct Control {
    bytes: [u8; 7],
    length: usize,
}
impl Control {
    pub fn new(control: u8) -> Result<Self> {
        if control < 0x80 || !valid(control, 0) {
            bail!("invalid ASH control frame {control:#04x}");
        }
        let [high, low] = crc(&[control]).to_be_bytes();
        let mut bytes = [0; 7];
        let mut length = 0;
        for b in [control, high, low] {
            if stuffed(b) {
                bytes[length] = 0x7d;
                bytes[length + 1] = b ^ 0x20;
                length += 2;
            } else {
                bytes[length] = b;
                length += 1;
            }
        }
        bytes[length] = 0x7e;
        Ok(Self {
            bytes,
            length: length + 1,
        })
    }
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
}
impl Frame {
    pub fn encode(&self) -> Result<Vec<u8>> {
        if !valid(self.control, self.data.len()) {
            bail!("invalid ASH frame type or length");
        }
        let mut raw = Zeroizing::new(Vec::with_capacity(self.data.len() + 3));
        raw.push(self.control);
        raw.extend(&self.data);
        if self.control < 0x80 {
            randomize(&mut raw[1..]);
        }
        let checksum = crc(&raw).to_be_bytes();
        raw.extend(checksum);
        let escaped = raw.iter().filter(|b| stuffed(**b)).count();
        let mut bytes = Vec::with_capacity(raw.len() + escaped + 1);
        for &b in raw.iter() {
            if stuffed(b) {
                bytes.extend([0x7d, b ^ 0x20]);
            } else {
                bytes.push(b);
            }
        }
        bytes.push(0x7e);
        Ok(bytes)
    }
}
/// Frame content (every byte except idle flags and wake-up bytes) that one read may take
/// without completing a frame, valid or damaged. Idle flags and wake-up bytes between frames
/// count toward nothing; a peer streaming garbage without flags still fails here.
const RUN_BYTES: usize = 4096;
/// A damaged delimited frame returns None so the owner can NAK it without losing alignment.
pub async fn read<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Frame>> {
    let mut raw = Zeroizing::new(Vec::with_capacity(MAX_DATA + 3));
    let mut escaped = false;
    let mut damaged = false;
    let mut run = 0usize;
    loop {
        let b = reader.read_u8().await?;
        match b {
            0x7e => {
                if damaged || escaped {
                    return Ok(None);
                }
                if raw.is_empty() {
                    continue;
                }
                break;
            }
            0xff if raw.is_empty() && !escaped && !damaged => continue,
            _ => {}
        }
        run += 1;
        if run > RUN_BYTES {
            bail!("no ASH frame within {RUN_BYTES} bytes");
        }
        match b {
            // XON and XOFF may arrive anywhere, also between an escape and the byte it
            // escapes; they are stripped and leave the escape pending.
            0x11 | 0x13 => continue,
            0x7d => {
                // An escape cannot escape another escape: the frame is damaged.
                if escaped {
                    damaged = true;
                    raw.zeroize();
                    escaped = false;
                } else {
                    escaped = true;
                }
                continue;
            }
            0x18 => {
                damaged = true;
                raw.zeroize();
                escaped = false;
                continue;
            }
            0x1a => {
                raw.zeroize();
                damaged = false;
                escaped = false;
                continue;
            }
            _ => {}
        }
        if damaged {
            continue;
        }
        if raw.len() >= MAX_DATA + 3 {
            damaged = true;
            raw.zeroize();
            continue;
        }
        raw.push(if escaped { b ^ 0x20 } else { b });
        escaped = false;
    }
    if raw.len() < 3 {
        return Ok(None);
    }
    let n = raw.len() - 2;
    if crc(&raw[..n]) != u16::from_be_bytes([raw[n], raw[n + 1]])
        || !(valid(raw[0], n - 1) || (reserved(raw[0]) && n == 1))
    {
        return Ok(None);
    }
    let control = raw[0];
    let mut data = raw[1..n].to_vec();
    if control < 0x80 {
        randomize(&mut data);
    }
    Ok(Some(Frame { control, data }))
}
pub async fn write<W: AsyncWrite + Unpin>(writer: &mut W, frame: &Frame) -> Result<()> {
    let encoded = Zeroizing::new(frame.encode()?);
    writer.write_all(&encoded).await?;
    writer.flush().await?;
    Ok(())
}
/// Write an ACK, NAK or RST frame without allocating.
pub async fn write_control<W: AsyncWrite + Unpin>(writer: &mut W, control: u8) -> Result<()> {
    writer.write_all(Control::new(control)?.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    async fn decode(bytes: &[u8]) -> Result<Option<Frame>> {
        read(&mut &bytes[..]).await
    }
    fn frame(control: u8, data: &[u8]) -> Frame {
        Frame {
            control,
            data: data.to_vec(),
        }
    }
    /// UG101 reset: the host's RST frame after a cancel byte, and the NCP's RSTACK (version 2,
    /// power-on reset), whose data is never randomized.
    #[tokio::test]
    async fn reset_frames_match_their_golden_bytes() {
        let rst = frame(0xc0, &[]).encode().unwrap();
        assert_eq!(rst, [0xc0, 0x38, 0xbc, 0x7e]);
        let mut wire = vec![0x1a];
        wire.extend(&rst);
        let decoded = decode(&wire).await.unwrap().unwrap();
        assert_eq!((decoded.control, decoded.data.len()), (0xc0, 0));
        let rstack = [0xc1, 0x02, 0x02, 0x9b, 0x7b, 0x7e];
        let decoded = decode(&rstack).await.unwrap().unwrap();
        assert_eq!(
            (decoded.control, decoded.data.as_slice()),
            (0xc1, &[2, 2][..])
        );
        assert_eq!(decoded.encode().unwrap(), rstack);
    }
    /// Control frames encoded on the stack match the encoder byte for byte, including UG101's
    /// ACK example and frames whose CRC needs escaping; reserved and DATA controls are refused.
    #[test]
    fn control_frames_match_their_golden_bytes() {
        assert_eq!(
            Control::new(0x81).unwrap().as_bytes(),
            [0x81, 0x60, 0x59, 0x7e]
        );
        assert_eq!(
            Control::new(0xc0).unwrap().as_bytes(),
            [0xc0, 0x38, 0xbc, 0x7e]
        );
        let mut escaped = 0;
        for control in (0x80..=0x8f).chain(0xa0..=0xaf).chain([0xc0]) {
            let encoded = frame(control, &[]).encode().unwrap();
            escaped += usize::from(encoded.len() > 4);
            assert_eq!(Control::new(control).unwrap().as_bytes(), encoded);
        }
        assert!(escaped > 0, "no control frame needed escaping");
        for control in [0x00, 0x25, 0x91, 0x9f, 0xb0, 0xbf, 0xc1, 0xc2, 0xff] {
            assert!(Control::new(control).is_err(), "{control:#04x}");
        }
    }
    /// The compile-time tables give UG101's CRC and the first bytes of its pseudo-random
    /// sequence (0x42, 0x21, 0xA8, 0x54, 0x2A).
    #[test]
    fn crc_and_randomization_tables_match_the_bitwise_definitions() {
        for value in 0..=255u8 {
            let mut bitwise = 0xffffu16 ^ (u16::from(value) << 8);
            for _ in 0..8 {
                bitwise = if bitwise & 0x8000 != 0 {
                    (bitwise << 1) ^ 0x1021
                } else {
                    bitwise << 1
                };
            }
            assert_eq!(crc(&[value]), bitwise, "{value:#04x}");
        }
        let mut zeros = [0u8; 5];
        randomize(&mut zeros);
        assert_eq!(zeros, [0x42, 0x21, 0xa8, 0x54, 0x2a]);
    }
    /// An ACK or NAK with the reserved bit set and an intact CRC is read as a frame, so the
    /// link can discard and count it; the encoder never produces one.
    #[tokio::test]
    async fn reserved_acknowledgements_are_read_and_never_encoded() {
        for control in [0x91, 0x99, 0xb2, 0xbf] {
            assert!(reserved(control));
            assert!(frame(control, &[]).encode().is_err());
            let mut wire = vec![];
            for b in [control].into_iter().chain(crc(&[control]).to_be_bytes()) {
                if stuffed(b) {
                    wire.extend([0x7d, b ^ 0x20]);
                } else {
                    wire.push(b);
                }
            }
            wire.push(0x7e);
            let decoded = decode(&wire).await.unwrap().unwrap();
            assert_eq!((decoded.control, decoded.data.len()), (control, 0));
        }
        for control in [0x81, 0x89, 0xa1, 0xa9, 0xc0, 0x25] {
            assert!(!reserved(control), "{control:#04x}");
        }
    }
    /// The legacy EZSP version command in DATA frames: UG101's DATA(2, 5) example and the
    /// frames this host sends first (desired version 2 and 19).
    #[tokio::test]
    async fn version_commands_in_data_frames_match_their_golden_bytes() {
        let cases: [(u8, [u8; 4], [u8; 8]); 3] = [
            (
                0x25,
                [0, 0, 0, 2],
                [0x25, 0x42, 0x21, 0xa8, 0x56, 0xa6, 0x09, 0x7e],
            ),
            (
                0x00,
                [0, 0, 0, 2],
                [0x00, 0x42, 0x21, 0xa8, 0x56, 0x8d, 0xea, 0x7e],
            ),
            (
                0x00,
                [0, 0, 0, 19],
                [0x00, 0x42, 0x21, 0xa8, 0x47, 0x8f, 0xfa, 0x7e],
            ),
        ];
        for (control, data, wire) in cases {
            assert_eq!(frame(control, &data).encode().unwrap(), wire);
            let decoded = decode(&wire).await.unwrap().unwrap();
            assert_eq!(
                (decoded.control, decoded.data.as_slice()),
                (control, &data[..])
            );
        }
    }
    /// Data that randomizes into all six reserved bytes, a CRC whose low byte is a flag, and
    /// the same frame retransmitted, whose CRC covers the changed control byte.
    #[tokio::test]
    async fn reserved_bytes_are_escaped_and_a_retransmission_has_its_own_crc() {
        let clear = [0x3c, 0x5c, 0xb9, 0x47, 0x32, 0x0f, 0x41];
        let first = [
            0x00, 0x7d, 0x5e, 0x7d, 0x5d, 0x7d, 0x31, 0x7d, 0x33, 0x7d, 0x38, 0x7d, 0x3a, 0xf3,
            0x7b, 0x7d, 0x5e, 0x7e,
        ];
        let again = [
            0x08, 0x7d, 0x5e, 0x7d, 0x5d, 0x7d, 0x31, 0x7d, 0x33, 0x7d, 0x38, 0x7d, 0x3a, 0xf3,
            0x65, 0xa4, 0x7e,
        ];
        for (control, wire) in [(0x00, &first[..]), (0x08, &again[..])] {
            assert_eq!(frame(control, &clear).encode().unwrap(), wire);
            let decoded = decode(wire).await.unwrap().unwrap();
            assert_eq!(
                (decoded.control, decoded.data.as_slice()),
                (control, &clear[..])
            );
        }
    }
    /// XON and XOFF between an escape and the escaped byte are stripped without ending the
    /// escape, so the frame still decodes.
    #[tokio::test]
    async fn flow_control_inside_an_escape_keeps_the_escape() {
        let clear = [0x3c, 0x5c, 0xb9, 0x47, 0x32, 0x0f, 0x41];
        let encoded = frame(0x00, &clear).encode().unwrap();
        let mut wire = vec![];
        let mut flow = [0x11, 0x13].into_iter().cycle();
        for b in encoded {
            wire.push(b);
            if b == 0x7d {
                wire.extend(flow.next());
            }
        }
        assert!(wire.windows(2).any(|w| w == [0x7d, 0x11]));
        assert!(wire.windows(2).any(|w| w == [0x7d, 0x13]));
        let decoded = decode(&wire).await.unwrap().unwrap();
        assert_eq!(decoded.data, clear);
    }
    /// An escape followed by another escape damages the frame; the next frame still decodes.
    #[tokio::test]
    async fn a_double_escape_damages_only_its_frame() {
        let clear = [0x3c, 0x5c, 0xb9, 0x47, 0x32, 0x0f, 0x41];
        let encoded = frame(0x00, &clear).encode().unwrap();
        let mut wire = encoded.clone();
        // [0x00, 0x7d, 0x5e, ...]: a second escape before the escaped byte.
        wire.insert(2, 0x7d);
        wire.extend(&encoded);
        let mut reader = &wire[..];
        assert!(read(&mut reader).await.unwrap().is_none());
        assert_eq!(read(&mut reader).await.unwrap().unwrap().data, clear);
    }
    /// Idle flags and wake-up bytes between frames count toward no budget; frame content
    /// without a flag does.
    #[tokio::test]
    async fn idle_flags_and_wake_up_bytes_never_exhaust_a_budget() {
        let encoded = frame(0x81, &[]).encode().unwrap();
        for filler in [0x7e, 0xff] {
            let mut wire = vec![filler; 3 * RUN_BYTES];
            wire.extend(&encoded);
            let decoded = decode(&wire).await.unwrap().unwrap();
            assert_eq!(decoded.control, 0x81);
        }
        // Cancelled partial frames are content: an endless run of them fails, as does
        // garbage without any flag.
        let mut cancelled = vec![];
        while cancelled.len() <= RUN_BYTES {
            cancelled.extend([0x25, 0x42, 0x21, 0x1a]);
        }
        cancelled.extend(&encoded);
        assert!(decode(&cancelled).await.is_err());
        let mut garbage = vec![0x00; RUN_BYTES + 1];
        garbage.extend(&encoded);
        assert!(decode(&garbage).await.is_err());
        // A cancelled frame followed by a whole one within the budget decodes.
        let mut once = vec![0x25, 0x42, 0x1a];
        once.extend(&encoded);
        assert_eq!(decode(&once).await.unwrap().unwrap().control, 0x81);
    }
    /// A frame longer than the largest DATA frame is damaged, not an error, so the link can
    /// NAK it and stay aligned.
    #[tokio::test]
    async fn an_oversized_frame_is_damaged() {
        let mut wire = vec![0x00; MAX_DATA + 10];
        wire.push(0x7e);
        wire.extend(frame(0x81, &[]).encode().unwrap());
        let mut reader = &wire[..];
        assert!(read(&mut reader).await.unwrap().is_none());
        assert_eq!(read(&mut reader).await.unwrap().unwrap().control, 0x81);
    }
}
