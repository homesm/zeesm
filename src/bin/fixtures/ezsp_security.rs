//! Independent wire fixture for documented EZSP security commands.
use anyhow::{Result, bail};
use serde::Deserialize;
use zeesm::coordinator_backup::Key;
/// Link-key table entries the emulated NCP reports (`KEY_TABLE_SIZE`).
pub const KEY_TABLE_SIZE: u16 = 16;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Security {
    pub network: Key,
    pub root: Key,
    pub alternate: Key,
    pub device: Key,
    #[serde(skip)]
    pub reads: u32,
    /// The radio's address, reported as its trust-center address.
    #[serde(skip)]
    pub ieee: u64,
}
impl Security {
    pub fn with_address(mut self, ieee: u64) -> Self {
        self.ieee = ieee;
        self
    }
    pub fn fresh() -> Self {
        Self {
            network: Key::generate(),
            root: Key::generate(),
            alternate: Key::generate(),
            device: Key::generate(),
            reads: 0,
            ieee: 0,
        }
    }
    pub fn load(path: Option<&std::path::Path>) -> Result<Self> {
        match path {
            None => Ok(Self::fresh()),
            Some(p) => {
                use age::secrecy::zeroize::Zeroizing;
                let bytes = Zeroizing::new(std::fs::read(p)?);
                if bytes.len() > 4096 {
                    bail!("fixture security input too large");
                }
                serde_json::from_slice(&bytes)
                    .map_err(|_| anyhow::anyhow!("invalid fixture security input"))
            }
        }
    }
    pub fn reply(
        &mut self,
        id: u16,
        p: &[u8],
        version: u8,
        mode: &str,
        network: (u16, i8),
    ) -> Result<Option<Vec<u8>>> {
        fn status(version: u8, code: u32) -> Vec<u8> {
            if version == 13 {
                vec![code as u8]
            } else {
                code.to_le_bytes().to_vec()
            }
        }
        let mut result = match id {
            0x52 => {
                if p.len() != 1 {
                    bail!("configuration request width");
                }
                let value: u16 = match p[0] {
                    0xd => 5,
                    0x1e => {
                        if mode == "oversized" {
                            257
                        } else {
                            KEY_TABLE_SIZE
                        }
                    }
                    0x11 => 2,
                    0x41 | 0x42 => 1,
                    _ => bail!("unknown security configuration"),
                };
                let mut r = status(version, 0);
                r.extend(value.to_le_bytes());
                r
            }
            0xaa => {
                let mut r = status(version, 0);
                match p {
                    [0xa] => r.extend([2, 0, 0]),
                    [0x23] => {
                        r.push(4);
                        r.extend(
                            (if mode == "stopped-counter-regression" {
                                0u32
                            } else {
                                1000 + self.reads
                            })
                            .to_le_bytes(),
                        );
                    }
                    [0x24] => {
                        r.push(4);
                        r.extend(
                            // Strictly decreasing, so detection does not depend on read parity.
                            (if mode == "aps-counter-regression" {
                                u32::MAX / 2 - self.reads
                            } else {
                                2000 + self.reads
                            })
                            .to_le_bytes(),
                        )
                    }
                    _ => bail!("unknown security value"),
                };
                r
            }
            0x102 => {
                if p.len() != 8 {
                    bail!("token request width");
                }
                let token = u32::from_le_bytes(p[..4].try_into()?);
                if p[4..] != [0, 0, 0, 0] {
                    bail!("token index");
                }
                let mut data = match token {
                    0x1ee64 => {
                        let mut v = network.0.to_le_bytes().to_vec();
                        v.extend([network.1 as u8, 15, 2, 1, 0, 0]);
                        v.extend(0x1122334455667788u64.to_le_bytes());
                        v
                    }
                    0x1e125 => {
                        let mut v = (1u32 << 15).to_le_bytes().to_vec();
                        v.extend([0; 4]);
                        v
                    }
                    _ => bail!("unsupported security token"),
                };
                if mode == "stopped-token-layout" {
                    data.push(0);
                }
                if mode == "stopped-identity-changed" && token == 0x1ee64 {
                    data[8] ^= 1;
                }
                let mut r = status(version, 0);
                r.extend((data.len() as u32).to_le_bytes());
                r.extend(data);
                r
            }
            0x69 => {
                if !p.is_empty() {
                    bail!("security state arguments");
                }
                let mut r = status(version, 0);
                r.extend(0x94u16.to_le_bytes());
                r.extend(
                    if mode == "wrong-trust-center" {
                        0x00124b0000000001u64
                    } else {
                        self.ieee
                    }
                    .to_le_bytes(),
                );
                r
            }
            0x116 => {
                if !p.is_empty() {
                    bail!("network key info arguments");
                }
                self.reads += 1;
                let mut r = 0u32.to_le_bytes().to_vec();
                r.extend([1, u8::from(mode == "alternate"), 7, 8]);
                r.extend(
                    // Strictly decreasing, so detection does not depend on read parity.
                    (if mode == "counter-regression" {
                        u32::MAX / 2 - self.reads
                    } else {
                        1000 + self.reads
                    })
                    .to_le_bytes(),
                );
                r
            }
            0x114 => {
                if p.len() != 18 || p[2..].iter().any(|b| *b != 0) {
                    bail!("export context");
                }
                let key = match (p[0], p[1]) {
                    (1, 0) if mode == "changed-key" && self.reads % 2 == 1 => &self.alternate,
                    (1, 0) => &self.network,
                    (1, 1) => &self.alternate,
                    (2, 0) => &self.root,
                    _ => bail!("export key selection"),
                };
                let mut r = if version == 13 {
                    vec![]
                } else {
                    0u32.to_le_bytes().to_vec()
                };
                r.extend(key.bytes());
                if version == 13 {
                    r.extend(0u32.to_le_bytes())
                } else {
                    r.extend(p)
                };
                r
            }
            0x10f => {
                if p.len() != 1 || u16::from(p[0]) >= KEY_TABLE_SIZE {
                    bail!("key table index");
                }
                // A Zigbee 4.0 device's authentication token takes its own key table entry.
                let occupied = p[0] == 1
                    || (matches!(mode, "duplicate-key" | "authentication-token") && p[0] == 2)
                    || (mode == "key-table-nearly-full" && (1..=9).contains(&p[0]));
                let ieee = if mode == "key-table-nearly-full" {
                    0x00124b0000000000 + u64::from(p[0])
                } else {
                    0x00124b0000000001
                };
                let mut context = [0; 18];
                context[0] = 4;
                context[1] = p[0];
                context[4..12].copy_from_slice(&ieee.to_le_bytes());
                context[13] = 3;
                let mut metadata = vec![];
                // Key metadata bitmask: counters, partner, authorized, sleepy partner and key
                // data; Zigbee 4.0 adds a dynamic-link-key derivation (0x0400), frame counter
                // synchronization (0x0800) and authentication tokens (0x0200).
                metadata.extend(
                    match mode {
                        "missing-counter" => 0x118u16,
                        "zigbee4-keys" => 0x13e | 0x0c00,
                        "authentication-token" if p[0] == 2 => 0x13e | 0x0200,
                        _ => 0x13e,
                    }
                    .to_le_bytes(),
                );
                metadata.extend((500 + self.reads).to_le_bytes());
                metadata.extend(
                    (if mode == "receive-counter-reset" && self.reads > 2 {
                        0u32
                    } else {
                        300 + self.reads
                    })
                    .to_le_bytes(),
                );
                metadata.extend([0, 0]);
                let code: u32 = if !occupied {
                    0x2d
                } else if mode == "key-denied" {
                    0x15
                } else {
                    0
                };
                let mut r = if version == 13 {
                    context[4..12].to_vec()
                } else {
                    let mut r = code.to_le_bytes().to_vec();
                    r.extend(context);
                    r
                };
                r.extend(self.device.bytes());
                r.extend(metadata);
                if version == 13 {
                    r.extend(code.to_le_bytes());
                }
                r
            }
            0x4a => {
                if p.len() != 1 || p[0] > 1 {
                    bail!("child table index");
                }
                let mut r = status(
                    version,
                    if p[0] == 0 {
                        0
                    } else if version == 13 {
                        0x93
                    } else {
                        0x17
                    },
                );
                r.extend(0x00124b0000000001u64.to_le_bytes());
                r.extend([
                    4,
                    if mode == "changed-child" && self.reads.is_multiple_of(2) {
                        0x35
                    } else {
                        0x34
                    },
                    0x12,
                    0,
                    5,
                    7,
                ]);
                r.extend(300u32.to_le_bytes());
                r
            }
            0x112 => {
                if p.len() != 1 {
                    bail!("transient index");
                }
                if mode == "transient" || (mode == "transient-last" && p[0] == 255) {
                    vec![0; 50]
                } else {
                    0x2du32.to_le_bytes().to_vec()
                }
            }
            0xc8 | 0xdd => {
                if p != [0] {
                    bail!("GP index");
                }
                let mut r = status(version, 0);
                r.push(if mode == "green-power" { 1 } else { 0xff });
                r.extend([0; 30]);
                r
            }
            _ => return Ok(None),
        };
        if id == 0x114 && mode == "truncated-key" {
            result.pop();
        }
        Ok(Some(result))
    }
}
