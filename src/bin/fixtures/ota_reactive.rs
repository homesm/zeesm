//! Reactive OTA Upgrade client for the native wire fixtures (EZSP, Z-Stack, deCONZ, XBee and the
//! host stack's RCP emulator). Each gateway frame yields the device's next frames immediately;
//! no production encoder or parser is used.
use anyhow::{Result, ensure};

pub struct Client {
    sequence: u8,
    pub version: u32,
    offered: Option<(u32, u32)>,
    image: Vec<u8>,
    waits: u32,
}
const MANUFACTURER: u16 = 0x1234;
const IMAGE_TYPE: u16 = 0x5678;
impl Default for Client {
    fn default() -> Self {
        Self {
            sequence: 0x40,
            version: 0x0100_0000,
            offered: None,
            image: vec![],
            waits: 0,
        }
    }
}
fn le32(p: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(p[i..i + 4].try_into().unwrap())
}
impl Client {
    fn frame(&mut self, command: u8, payload: Vec<u8>) -> Vec<u8> {
        self.sequence = self.sequence.wrapping_add(1);
        let mut out = vec![0x01, self.sequence, command];
        out.extend(payload);
        out
    }
    fn identity(version: u32) -> Vec<u8> {
        let mut p = MANUFACTURER.to_le_bytes().to_vec();
        p.extend(IMAGE_TYPE.to_le_bytes());
        p.extend(version.to_le_bytes());
        p
    }
    fn query(&mut self) -> Vec<u8> {
        let mut p = vec![0];
        p.extend(Self::identity(self.version));
        self.frame(0x01, p)
    }
    fn block(&mut self, version: u32) -> Vec<u8> {
        let mut p = vec![0];
        p.extend(Self::identity(version));
        p.extend((self.image.len() as u32).to_le_bytes());
        p.push(64);
        self.frame(0x03, p)
    }
    /// Frames the device sends in reaction to one gateway OTA frame.
    pub fn react(
        &mut self,
        zcl: &[u8],
        mode: &str,
        received: Option<&std::path::Path>,
    ) -> Result<Vec<Vec<u8>>> {
        // A read of the client's attributes (global, server to client) is answered client to
        // server: current file version, manufacturer ID and image type ID, any other
        // UNSUPPORTED_ATTRIBUTE.
        if zcl.len() >= 3 && zcl[0] & 0x0b == 0x08 && zcl[2] == 0x00 {
            ensure!(zcl.len() % 2 == 1, "invalid attribute read");
            let mut out = vec![0x10, zcl[1], 0x01];
            for id in zcl[3..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
            {
                out.extend(id.to_le_bytes());
                match id {
                    0x0002 => {
                        out.extend([0x00, 0x23]);
                        out.extend(self.version.to_le_bytes());
                    }
                    0x0007 => {
                        out.extend([0x00, 0x21]);
                        out.extend(MANUFACTURER.to_le_bytes());
                    }
                    0x0008 => {
                        out.extend([0x00, 0x21]);
                        out.extend(IMAGE_TYPE.to_le_bytes());
                    }
                    _ => out.push(0x86),
                }
            }
            return Ok(vec![out]);
        }
        ensure!(
            zcl.len() >= 3 && zcl[0] & 0x0b == 0x09,
            "OTA server frames are cluster-specific and server to client"
        );
        let p = &zcl[3..];
        Ok(match zcl[2] {
            0x00 => vec![self.query()],
            0x02 if p == [0x98] => vec![],
            0x02 => {
                ensure!(p.len() == 13 && p[0] == 0, "invalid query response");
                self.offered = Some((le32(p, 5), le32(p, 9)));
                self.image.clear();
                vec![self.block(le32(p, 5))]
            }
            0x05 => {
                let (version, size) = self.offered.ok_or_else(|| anyhow::anyhow!("no offer"))?;
                match p.first() {
                    Some(0x00) => {
                        ensure!(
                            p.len() == 14 + p[13] as usize
                                && le32(p, 9) as usize == self.image.len(),
                            "invalid image block"
                        );
                        self.image.extend(&p[14..]);
                    }
                    Some(0x97) => {
                        self.waits += 1;
                        ensure!(self.waits < 50, "unbounded WAIT_FOR_DATA");
                    }
                    _ => return Ok(vec![]),
                }
                if (self.image.len() as u32) < size {
                    return Ok(vec![self.block(version)]);
                }
                if let Some(path) = received {
                    std::fs::write(path, &self.image)?;
                }
                let mut end = vec![if mode == "reject" { 0x96 } else { 0 }];
                end.extend(Self::identity(version));
                vec![self.frame(0x06, end)]
            }
            0x07 => {
                ensure!(p.len() == 16, "invalid upgrade end response");
                // Reboot with the applied image, then query as a device does after restart.
                if let Some((version, _)) = self.offered.take() {
                    self.version = version;
                }
                vec![self.query()]
            }
            _ => vec![],
        })
    }
}
