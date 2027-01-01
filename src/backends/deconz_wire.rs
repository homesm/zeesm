//! deCONZ SLIP framing and the documented 16-bit additive checksum.
use anyhow::{Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
pub const MAX_FRAME: usize = 512;
#[derive(Clone, Debug)]
pub struct Frame {
    pub command: u8,
    pub sequence: u8,
    pub status: u8,
    pub payload: Vec<u8>,
}
impl Frame {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let length = self.payload.len() + 5;
        if length > MAX_FRAME {
            bail!("deCONZ frame exceeds budget");
        }
        let mut raw = vec![self.command, self.sequence, self.status];
        raw.extend((length as u16).to_le_bytes());
        raw.extend(&self.payload);
        let crc = 0u16.wrapping_sub(raw.iter().fold(0u16, |a, b| a.wrapping_add(*b as u16)));
        raw.extend(crc.to_le_bytes());
        let mut slip = vec![0xc0];
        for b in raw {
            match b {
                0xc0 => slip.extend([0xdb, 0xdc]),
                0xdb => slip.extend([0xdb, 0xdd]),
                _ => slip.push(b),
            }
        }
        slip.push(0xc0);
        Ok(slip)
    }
    pub fn data(&self) -> Result<&[u8]> {
        if self.payload.len() < 2
            || u16::from_le_bytes([self.payload[0], self.payload[1]]) as usize
                != self.payload.len() - 2
        {
            bail!("deCONZ payload length mismatch");
        }
        Ok(&self.payload[2..])
    }
    pub fn request(command: u8, data: &[u8]) -> Self {
        let mut payload = (data.len() as u16).to_le_bytes().to_vec();
        payload.extend(data);
        Self {
            command,
            sequence: 0,
            status: 0,
            payload,
        }
    }
}
pub async fn read<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Frame> {
    let mut raw = Vec::with_capacity(128);
    let mut escape = false;
    let mut empty = 0;
    loop {
        let b = reader.read_u8().await?;
        if b == 0xc0 {
            if escape {
                bail!("truncated deCONZ escape");
            }
            if raw.is_empty() {
                empty += 1;
                if empty > 512 {
                    bail!("deCONZ empty-frame budget exhausted");
                }
                continue;
            }
            break;
        }
        let byte = if escape {
            escape = false;
            match b {
                0xdc => 0xc0,
                0xdd => 0xdb,
                _ => bail!("invalid deCONZ escape"),
            }
        } else if b == 0xdb {
            escape = true;
            continue;
        } else {
            b
        };
        if raw.len() >= MAX_FRAME + 2 {
            bail!("deCONZ frame exceeds budget");
        }
        raw.push(byte);
    }
    if raw.len() < 7 {
        bail!("truncated deCONZ frame");
    }
    let n = raw.len() - 2;
    if u16::from_le_bytes([raw[3], raw[4]]) as usize != n {
        bail!("deCONZ frame length mismatch");
    }
    let sum = raw[..n].iter().fold(0u16, |a, b| a.wrapping_add(*b as u16));
    if sum.wrapping_add(u16::from_le_bytes([raw[n], raw[n + 1]])) != 0 {
        bail!("deCONZ checksum mismatch");
    }
    Ok(Frame {
        command: raw[0],
        sequence: raw[1],
        status: raw[2],
        payload: raw[5..n].to_vec(),
    })
}
pub async fn write<W: AsyncWrite + Unpin>(writer: &mut W, frame: &Frame) -> Result<()> {
    writer.write_all(&frame.encode()?).await?;
    writer.flush().await?;
    Ok(())
}
