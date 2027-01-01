//! Independent device-side ZCL fixture; does not call the daemon's codecs.
use anyhow::{Result, bail};
use std::collections::BTreeMap;
#[derive(Default)]
pub struct Reports(BTreeMap<(u8, u16, u16), Vec<u8>>);
impl Reports {
    pub fn exchange(
        &mut self,
        endpoint: u8,
        cluster: u16,
        frame: &[u8],
        reject: bool,
        mismatch: bool,
        drop_read: bool,
    ) -> Result<Option<Vec<u8>>> {
        if frame.len() < 6 || frame[0] & 7 != 0 || frame[3] != 0 {
            bail!("bad reporting request");
        }
        let attribute = u16::from_le_bytes([frame[4], frame[5]]);
        let (kind, change) = match (cluster, attribute) {
            (6, 0) => (0x10, 0),
            (1026, 0) => (0x29, 2),
            (1029 | 1024, 0) => (0x21, 2),
            (8, 0) | (1, 33) => (0x20, 1),
            (1030, 0) => (0x18, 0),
            (768, 0 | 1) => (0x20, 1),
            (768, 3 | 4 | 7) => (0x21, 2),
            (768, 8) => (0x30, 0),
            _ => bail!("unknown fixture attribute"),
        };
        let key = (endpoint, cluster, attribute);
        if frame[2] == 6 {
            if frame.len() != 11 + change || frame[6] != kind {
                bail!("invalid reporting type/length");
            }
            if reject {
                return Ok(Some(vec![0x18, frame[1], 7, 0x8c, 0, frame[4], frame[5]]));
            }
            let mut value = frame[6..].to_vec();
            if frame[7..11] == [255, 255, 0, 0] {
                value[1..5].copy_from_slice(&[10, 0, 88, 2]);
            }
            if frame[9..11] == [255, 255] {
                self.0.remove(&key);
            } else {
                self.0.insert(key, value);
            }
            Ok(Some(vec![0x18, frame[1], 7, 0]))
        } else if frame[2] == 8 {
            if frame.len() != 6 {
                bail!("invalid reporting read length");
            }
            if drop_read {
                return Ok(None);
            }
            let mut response = vec![0x18, frame[1], 9];
            match self.0.get(&key) {
                Some(value) => {
                    response.extend([0, 0, frame[4], frame[5]]);
                    response.extend(value);
                    if mismatch {
                        response[8] ^= 1;
                    }
                }
                None => response.extend([0x8b, 0, frame[4], frame[5]]),
            }
            Ok(Some(response))
        } else {
            bail!("unsupported reporting command");
        }
    }
}
