//! TI MT/UNPI framing. Wire definitions are recorded in docs/references.md.
//!
//! MT does not escape its start byte (0xFE), so one can appear anywhere in a frame. The
//! deframer reads the transport in chunks into one bounded buffer and takes a frame only where
//! a start byte begins one with a valid length, type and checksum; at a start byte that does
//! not, it moves one byte on and looks for the next. A connection that starts in the middle of
//! a frame, or a damaged byte, costs the frames it touches, not the link. Bytes discarded
//! since the last valid frame are bounded: a line that delivers only garbage still fails.
use anyhow::{Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
pub const MAX_PAYLOAD: usize = 250;
pub const SYS: u8 = 1;
pub const AF: u8 = 4;
pub const ZDO: u8 = 5;
pub const UTIL: u8 = 7;
pub const SREQ: u8 = 1;
pub const AREQ: u8 = 2;
pub const SRSP: u8 = 3;
const SOF: u8 = 0xfe;
/// Start byte, length, the two command bytes, the largest payload and the checksum.
const MAX_FRAME: usize = MAX_PAYLOAD + 5;
/// Held input: at most one incomplete frame (`MAX_FRAME - 1` bytes) and room for a read of
/// at least as much.
const BUFFER: usize = 2 * MAX_FRAME + 2;
/// Bytes the deframer may discard without a valid frame between them (four of the largest
/// frames); one more fails the input as unsynchronized.
pub const DISCARD_LIMIT: usize = 1024;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: u8,
    pub subsystem: u8,
    pub command: u8,
    pub payload: Vec<u8>,
}
impl Frame {
    pub fn request(subsystem: u8, command: u8, payload: Vec<u8>) -> Self {
        Self {
            kind: SREQ,
            subsystem,
            command,
            payload,
        }
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        encode(self.kind, self.subsystem, self.command, &self.payload)
    }
}
/// One MT frame on the wire: bounds checked, start byte, length, the type and subsystem
/// byte, the command, the payload and the checksum over everything after the start byte.
pub fn encode(kind: u8, subsystem: u8, command: u8, payload: &[u8]) -> Result<Vec<u8>> {
    if payload.len() > MAX_PAYLOAD || kind > 3 || subsystem > 31 {
        bail!("invalid MT frame bounds");
    }
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.extend([SOF, payload.len() as u8, (kind << 5) | subsystem, command]);
    out.extend_from_slice(payload);
    out.push(out[1..].iter().fold(0, |a, b| a ^ b));
    Ok(out)
}
/// Why the deframer stopped reading.
#[derive(Debug)]
pub enum ReadError {
    /// The transport ended or failed.
    Closed(std::io::Error),
    /// More than [`DISCARD_LIMIT`] bytes arrived without a valid frame.
    Unsynchronized { discarded: usize },
}
impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed(error) => write!(f, "MT transport closed: {error}"),
            Self::Unsynchronized { discarded } => write!(
                f,
                "MT input unsynchronized: {discarded} bytes without a valid frame"
            ),
        }
    }
}
impl std::error::Error for ReadError {}
/// Reads MT frames from a byte stream (see the module documentation).
pub struct Deframer {
    buffer: [u8; BUFFER],
    start: usize,
    end: usize,
    /// Bytes discarded since the last valid frame.
    discarded: usize,
    /// Framing errors since the deframer started: start bytes that began no valid frame, and
    /// stretches of bytes outside any frame.
    errors: u64,
}
impl Default for Deframer {
    fn default() -> Self {
        Self::new()
    }
}
impl Deframer {
    pub fn new() -> Self {
        Self {
            buffer: [0; BUFFER],
            start: 0,
            end: 0,
            discarded: 0,
            errors: 0,
        }
    }
    /// Framing errors so far.
    pub fn errors(&self) -> u64 {
        self.errors
    }
    /// The next frame. Framing errors are counted and logged and never end the reading; the
    /// transport's end, or more than [`DISCARD_LIMIT`] bytes without a valid frame, does.
    pub async fn read<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
    ) -> std::result::Result<Frame, ReadError> {
        loop {
            if let Some(frame) = self.pop()? {
                return Ok(frame);
            }
            // What is held is one incomplete frame at most; keep it at the front.
            if self.start > 0 {
                self.buffer.copy_within(self.start..self.end, 0);
                self.end -= self.start;
                self.start = 0;
            }
            let read = reader
                .read(&mut self.buffer[self.end..])
                .await
                .map_err(ReadError::Closed)?;
            if read == 0 {
                return Err(ReadError::Closed(std::io::ErrorKind::UnexpectedEof.into()));
            }
            self.end += read;
        }
    }
    /// The next complete frame held, discarding what cannot begin one. The bound applies
    /// byte by byte, so how the input was split into reads does not change the outcome.
    fn pop(&mut self) -> std::result::Result<Option<Frame>, ReadError> {
        loop {
            let held = &self.buffer[self.start..self.end];
            let Some(at) = held.iter().position(|b| *b == SOF) else {
                let count = held.len();
                self.discard(count, "bytes outside a frame")?;
                return Ok(None);
            };
            if at > 0 {
                self.discard(at, "bytes outside a frame")?;
                continue;
            }
            let Some(&length) = held.get(1) else {
                return Ok(None);
            };
            let length = usize::from(length);
            if length > MAX_PAYLOAD {
                self.discard(1, "start byte with an oversized length")?;
                continue;
            }
            let Some(&header) = held.get(2) else {
                return Ok(None);
            };
            // Types 0 to 3 are POLL, SREQ, AREQ and SRSP; 4 to 7 are reserved.
            if header >> 5 > 3 {
                self.discard(1, "start byte with a reserved type")?;
                continue;
            }
            if held.len() < length + 5 {
                return Ok(None);
            }
            if held[1..length + 4].iter().fold(0, |sum, b| sum ^ b) != held[length + 4] {
                self.discard(1, "start byte with a checksum mismatch")?;
                continue;
            }
            let frame = Frame {
                kind: header >> 5,
                subsystem: header & 31,
                command: held[3],
                payload: held[4..length + 4].to_vec(),
            };
            self.start += length + 5;
            self.discarded = 0;
            return Ok(Some(frame));
        }
    }
    /// Discards `count` held bytes as one framing error; fails once more than
    /// [`DISCARD_LIMIT`] bytes were discarded since the last valid frame.
    fn discard(&mut self, count: usize, what: &'static str) -> std::result::Result<(), ReadError> {
        if count == 0 {
            return Ok(());
        }
        self.start += count;
        self.discarded += count;
        self.errors += 1;
        let errors = self.errors;
        // The first error and every hundredth one are warnings; a burst stays a few lines.
        if errors == 1 || errors.is_multiple_of(100) {
            tracing::warn!(errors, count, what, "MT framing error skipped");
        } else {
            tracing::debug!(errors, count, what, "MT framing error skipped");
        }
        if self.discarded > DISCARD_LIMIT {
            return Err(ReadError::Unsynchronized {
                discarded: self.discarded,
            });
        }
        Ok(())
    }
}
pub async fn write<W: AsyncWrite + Unpin>(writer: &mut W, frame: &Frame) -> Result<()> {
    writer.write_all(&frame.encode()?).await?;
    writer.flush().await?;
    Ok(())
}
pub fn u16_at(bytes: &[u8], offset: usize) -> Result<u16> {
    let v = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| anyhow::anyhow!("truncated MT field"))?;
    Ok(u16::from_le_bytes([v[0], v[1]]))
}
pub fn ieee(bytes: &[u8]) -> Result<String> {
    let v = <[u8; 8]>::try_from(bytes).map_err(|_| anyhow::anyhow!("invalid IEEE address"))?;
    Ok(format!("0x{:016x}", u64::from_le_bytes(v)))
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Reads every frame of `bytes`, then the reason reading ended.
    async fn frames(bytes: &[u8]) -> (Vec<Frame>, ReadError) {
        let mut reader = bytes;
        let mut deframer = Deframer::new();
        let mut frames = vec![];
        loop {
            match deframer.read(&mut reader).await {
                Ok(frame) => frames.push(frame),
                Err(error) => return (frames, error),
            }
        }
    }
    /// Golden vectors from TI's MT frame format (SWRA198), the checksums computed by hand:
    /// SYS_PING request 00^21^01 = 20; its response with capabilities 0x007F 02^61^01^7F^00 =
    /// 1D; an AF_DATA_REQUEST to 0x1234 endpoint 1 from endpoint 1, cluster 6, transaction 1,
    /// no options, radius 30 and a three-byte frame, 15; an RPC error naming SYS_PING with
    /// code 2 (invalid command), 41; and SYS_RESET_REQ (soft), 41.
    #[tokio::test]
    async fn golden_vectors_encode_and_decode_byte_for_byte() {
        let ping = [0xfe, 0x00, 0x21, 0x01, 0x20];
        assert_eq!(Frame::request(SYS, 1, vec![]).encode().unwrap(), ping);
        let request = [
            0xfe, 0x0d, 0x24, 0x01, 0x34, 0x12, 0x01, 0x01, 0x06, 0x00, 0x01, 0x00, 0x1e, 0x03,
            0x00, 0x01, 0x00, 0x15,
        ];
        assert_eq!(encode(SREQ, AF, 1, &request[4..17]).unwrap(), request);
        let reset = [0xfe, 0x01, 0x41, 0x00, 0x01, 0x41];
        assert_eq!(encode(AREQ, SYS, 0, &[1]).unwrap(), reset);
        let answer = [0xfe, 0x02, 0x61, 0x01, 0x7f, 0x00, 0x1d];
        let rpc = [0xfe, 0x03, 0x60, 0x00, 0x02, 0x21, 0x01, 0x41];
        let mut wire = answer.to_vec();
        wire.extend(rpc);
        let (decoded, end) = frames(&wire).await;
        assert_eq!(
            decoded,
            [
                Frame {
                    kind: SRSP,
                    subsystem: SYS,
                    command: 1,
                    payload: vec![0x7f, 0],
                },
                Frame {
                    kind: SRSP,
                    subsystem: 0,
                    command: 0,
                    payload: vec![2, 0x21, 1],
                },
            ]
        );
        assert!(matches!(end, ReadError::Closed(_)));
        // Every bound of a frame the host writes is checked.
        assert!(encode(SREQ, SYS, 1, &[0; 251]).is_err());
        assert!(encode(4, SYS, 1, &[]).is_err());
        assert!(encode(SREQ, 32, 1, &[]).is_err());
    }
    /// The answers a Z-Stack coordinator gives an AF_DATA_REQUEST in turn: ZBufferFull (0x11:
    /// 01^64^01^11 = 75), ZMemError (0x10, 74), success (64), then the AF_DATA_CONFIRM of
    /// endpoint 1, transaction 1 (03^44^80^00^01^01 = C7).
    #[tokio::test]
    async fn buffer_shortage_answers_and_the_confirm_decode_in_order() {
        let wire = [
            0xfe, 0x01, 0x64, 0x01, 0x11, 0x75, 0xfe, 0x01, 0x64, 0x01, 0x10, 0x74, 0xfe, 0x01,
            0x64, 0x01, 0x00, 0x64, 0xfe, 0x03, 0x44, 0x80, 0x00, 0x01, 0x01, 0xc7,
        ];
        let (decoded, _) = frames(&wire).await;
        let seen: Vec<_> = decoded
            .iter()
            .map(|f| (f.kind, f.subsystem, f.command, f.payload.clone()))
            .collect();
        assert_eq!(
            seen,
            [
                (SRSP, AF, 1, vec![0x11]),
                (SRSP, AF, 1, vec![0x10]),
                (SRSP, AF, 1, vec![0x00]),
                (AREQ, AF, 0x80, vec![0, 1, 1]),
            ]
        );
    }
    /// A connection that starts inside a frame: the tail's start byte names a length the
    /// following frame's bytes complete, so its checksum fails; the deframer moves one byte on
    /// and finds the SYS_PING response that starts inside it.
    #[tokio::test]
    async fn a_false_start_byte_is_skipped_and_the_frame_inside_it_is_found() {
        let wire = [
            0x5a, 0xfe, 0x05, 0x21, 0x01, 0xfe, 0x02, 0x61, 0x01, 0x7f, 0x00, 0x1d,
        ];
        let mut reader = &wire[..];
        let mut deframer = Deframer::new();
        let frame = deframer.read(&mut reader).await.unwrap();
        assert_eq!(
            (frame.kind, frame.subsystem, frame.command, frame.payload),
            (SRSP, SYS, 1, vec![0x7f, 0])
        );
        // The leading byte, the false start byte and the rest of its tail before the next one.
        assert_eq!(deframer.errors(), 3);
        // An oversized length, a reserved type and a damaged checksum are each skipped too.
        let mut wire = vec![0xfe, 0xfb, 0xfe, 0x00, 0x81, 0x01, 0x80];
        wire.extend([0xfe, 0x00, 0x21, 0x01, 0x21]);
        wire.extend([0xfe, 0x00, 0x21, 0x01, 0x20]);
        let (decoded, end) = frames(&wire).await;
        assert_eq!(decoded, [Frame::request(SYS, 1, vec![])]);
        assert!(matches!(end, ReadError::Closed(_)));
    }
    /// Frames of the largest size with start bytes inside, many in one read and split
    /// across reads of one byte.
    #[tokio::test]
    async fn frames_are_read_in_chunks_of_any_size() {
        let one = Frame {
            kind: AREQ,
            subsystem: ZDO,
            command: 0xc1,
            // 10 to 255, then 0 to 3: the payload holds a start byte.
            payload: (0..250u16).map(|b| (b + 10) as u8).collect(),
        }
        .encode()
        .unwrap();
        let wire: Vec<u8> = std::iter::repeat_n(one.clone(), 5).flatten().collect();
        let (decoded, _) = frames(&wire).await;
        assert_eq!(decoded.len(), 5);
        let (mut host, mut coordinator) = tokio::io::duplex(1);
        let writer = tokio::spawn(async move {
            coordinator.write_all(&wire).await.unwrap();
        });
        let mut deframer = Deframer::new();
        for _ in 0..5 {
            assert_eq!(
                deframer.read(&mut host).await.unwrap().encode().unwrap(),
                one
            );
        }
        writer.await.unwrap();
        assert_eq!(deframer.errors(), 0);
    }
    /// Garbage below the bound is skipped; more than [`DISCARD_LIMIT`] bytes without a valid
    /// frame fail the input, also when they are false start bytes.
    #[tokio::test]
    async fn only_a_run_of_garbage_beyond_the_bound_fails_the_input() {
        let ping = [0xfe, 0x00, 0x21, 0x01, 0x20];
        let mut wire = vec![0x00; DISCARD_LIMIT];
        wire.extend(ping);
        wire.extend(std::iter::repeat_n([0xfe, 0xff], DISCARD_LIMIT / 2).flatten());
        wire.extend(ping);
        let (decoded, end) = frames(&wire).await;
        assert_eq!(decoded.len(), 2);
        assert!(matches!(end, ReadError::Closed(_)));
        let mut dead = vec![0x00; DISCARD_LIMIT + 1];
        dead.extend(ping);
        let (decoded, end) = frames(&dead).await;
        assert!(decoded.is_empty());
        assert!(
            matches!(end, ReadError::Unsynchronized { discarded } if discarded > DISCARD_LIMIT),
            "{end}"
        );
        let false_starts: Vec<u8> = std::iter::repeat_n([0xfe, 0xff], DISCARD_LIMIT / 2 + 1)
            .flatten()
            .collect();
        let (decoded, end) = frames(&false_starts).await;
        assert!(decoded.is_empty());
        assert!(matches!(end, ReadError::Unsynchronized { .. }), "{end}");
    }
}
