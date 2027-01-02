//! Allocation-free structural inspection before a general CBOR decoder.
use anyhow::{Result, bail};
pub(super) fn inspect(mut bytes: &[u8], index: bool) -> Result<()> {
    fn item(bytes: &mut &[u8], depth: usize, nodes: &mut usize, index: bool) -> Result<()> {
        let maximum = if index { 1000000 } else { 16384 };
        if depth > 16 || *nodes >= maximum {
            bail!("catalog CBOR structure exceeds budget");
        }
        *nodes += 1;
        let (head, tail) = bytes
            .split_first()
            .ok_or_else(|| anyhow::anyhow!("truncated catalog CBOR"))?;
        *bytes = tail;
        let additional = head & 31;
        let argument = match additional {
            0..=23 => additional as u64,
            24..=27 => {
                let width = 1usize << (additional - 24);
                if bytes.len() < width {
                    bail!("truncated CBOR argument");
                }
                let value = bytes[..width]
                    .iter()
                    .fold(0u64, |n, b| (n << 8) | *b as u64);
                *bytes = &bytes[width..];
                value
            }
            _ => bail!("indefinite catalog CBOR is unsupported"),
        };
        match head >> 5 {
            0 | 1 => {}
            2 | 3 => {
                if argument > 4096 || argument > bytes.len() as u64 {
                    bail!("catalog CBOR string exceeds budget");
                }
                *bytes = &bytes[argument as usize..];
            }
            4 | 5 => {
                if argument > if index { 10000 } else { 256 } {
                    bail!("catalog CBOR container exceeds budget");
                }
                let count = argument
                    .checked_mul(if head >> 5 == 5 { 2 } else { 1 })
                    .ok_or_else(|| anyhow::anyhow!("CBOR length overflow"))?;
                if count > bytes.len() as u64 || count > (maximum - *nodes) as u64 {
                    bail!("catalog CBOR node budget exceeded");
                }
                for _ in 0..count {
                    item(bytes, depth + 1, nodes, index)?;
                }
            }
            7 if matches!(additional, 20..=22) => {}
            _ => bail!("unsupported catalog CBOR representation"),
        }
        Ok(())
    }
    item(&mut bytes, 0, &mut 0, index)?;
    if !bytes.is_empty() {
        bail!("trailing catalog CBOR data");
    }
    Ok(())
}
