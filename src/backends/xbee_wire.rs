//! Digi API framing; API mode is explicit and never guessed from an arbitrary serial port.
use anyhow::{Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
pub const MAX_FRAME: usize = 512;
#[derive(Clone, Debug)]
pub struct Frame {
    pub data: Vec<u8>,
}
impl Frame {
    pub fn encode(&self, escaped: bool) -> Result<Vec<u8>> {
        if self.data.is_empty() || self.data.len() > MAX_FRAME {
            bail!("XBee frame exceeds size budget");
        }
        let checksum =
            0xffu8.wrapping_sub(self.data.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)));
        let mut bytes = Vec::with_capacity((self.data.len() + 3) * 2 + 1);
        bytes.push(0x7e);
        for b in (self.data.len() as u16)
            .to_be_bytes()
            .into_iter()
            .chain(self.data.iter().copied())
            .chain(std::iter::once(checksum))
        {
            if escaped && matches!(b, 0x7e | 0x7d | 0x11 | 0x13) {
                bytes.extend([0x7d, b ^ 0x20]);
            } else {
                bytes.push(b);
            }
        }
        Ok(bytes)
    }
}
async fn byte<R: AsyncRead + Unpin>(reader: &mut R, escaped: bool) -> Result<u8> {
    let b = reader.read_u8().await?;
    if escaped && b == 0x7d {
        let escaped = reader.read_u8().await? ^ 0x20;
        if !matches!(escaped, 0x7e | 0x7d | 0x11 | 0x13) {
            bail!("invalid XBee escape sequence");
        }
        Ok(escaped)
    } else if escaped && matches!(b, 0x7e | 0x11 | 0x13) {
        bail!("unescaped reserved XBee byte");
    } else {
        Ok(b)
    }
}
pub async fn read<R: AsyncRead + Unpin>(reader: &mut R, escaped: bool) -> Result<Frame> {
    let mut found = false;
    for _ in 0..512 {
        if reader.read_u8().await? == 0x7e {
            found = true;
            break;
        }
    }
    if !found {
        bail!("XBee frame delimiter missing");
    }
    let length =
        u16::from_be_bytes([byte(reader, escaped).await?, byte(reader, escaped).await?]) as usize;
    if length == 0 || length > MAX_FRAME {
        bail!("XBee frame length outside budget");
    }
    let mut data = Vec::with_capacity(length);
    let mut sum = 0u8;
    for _ in 0..length {
        let b = byte(reader, escaped).await?;
        sum = sum.wrapping_add(b);
        data.push(b);
    }
    if sum.wrapping_add(byte(reader, escaped).await?) != 0xff {
        bail!("XBee frame checksum mismatch");
    }
    Ok(Frame { data })
}
pub async fn write<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &Frame,
    escaped: bool,
) -> Result<()> {
    writer.write_all(&frame.encode(escaped)?).await?;
    writer.flush().await?;
    Ok(())
}
