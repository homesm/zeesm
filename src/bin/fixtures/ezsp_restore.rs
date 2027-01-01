//! Independent persisted NCP state for restore tests. No production encoder/decoder is used.
use anyhow::{Result, ensure};
use std::collections::BTreeMap;
use zeesm::coordinator_backup::Key;
#[derive(Default)]
pub struct Restored {
    pub formed: bool,
    network_counter: u32,
    aps_counter: u32,
    /// The counter tokens the stack resumes from after a reset; in EmberZNet 8.0 mode they
    /// count blocks of 4096 frames.
    stored_network: u32,
    stored_aps: u32,
    ember8: bool,
    key: Option<Key>,
    root: Option<Key>,
    sequence: u8,
    flags: u16,
    extended: u16,
    parameters: Vec<u8>,
    keys: BTreeMap<u8, (Vec<u8>, Key)>,
    children: BTreeMap<u8, Vec<u8>>,
    child_flags: BTreeMap<u8, u8>,
    management: [u8; 8],
    /// Runtime stack profile configuration; NCP firmware defaults to 0 (not Zigbee PRO), and
    /// formation persists whatever is configured.
    stack_profile: u8,
    /// `lost-readback`: refuse the first reconnection after formation once.
    pub drop_next_session: bool,
    /// The radio's address, used as its own trust-center address.
    pub ieee: u64,
    /// Frames the network sends each time networking starts (formation, or networkInit of a
    /// formed network), advancing both outgoing counters.
    traffic: u32,
    /// Formations whose network exports a wrong network key at readback; each formation
    /// takes one, and an erase keeps the rest.
    readback_faults: u32,
    /// The network formed now exports a wrong network key.
    faulty: bool,
    /// Where each networking start appends the outgoing counters it uses: NWK from and to
    /// (exclusive), then APS from and to.
    counter_log: Option<std::path::PathBuf>,
}
fn status(version: u8, code: u32) -> Vec<u8> {
    if version == 13 {
        vec![code as u8]
    } else {
        code.to_le_bytes().to_vec()
    }
}
fn u32_at(p: &[u8]) -> u32 {
    u32::from_le_bytes(p[..4].try_into().unwrap())
}
impl Restored {
    /// `occupied`: the radio already holds a foreign PRO coordinator network (channel 15,
    /// PAN 0x1111) that creation must not overwrite without an erase confirmation.
    pub fn new(mode: &str, ieee: u64) -> Self {
        let mut restored = Self {
            ieee,
            ..Self::default()
        };
        if mode == "occupied" {
            let mut parameters = vec![0xdd, 0x0d, 0xf0, 0xad, 0xde, 0x5e, 0xee, 0x0e];
            parameters.extend(0x1111u16.to_le_bytes());
            parameters.extend([8, 15, 0, 0, 0, 0]);
            parameters.extend((1u32 << 15).to_le_bytes());
            restored.management[..4].copy_from_slice(&parameters[16..]);
            restored.parameters = parameters;
            restored.key = Some(Key::generate());
            restored.root = Some(Key::generate());
            restored.flags = 0x94;
            restored.stack_profile = 2;
            restored.formed = true;
        }
        restored
    }
    /// Simulated traffic, one-shot readback faults and the counter log of restore-retry tests.
    pub fn with_attempts(
        mut self,
        traffic: u32,
        readback_faults: u32,
        counter_log: Option<std::path::PathBuf>,
    ) -> Self {
        self.traffic = traffic;
        self.readback_faults = readback_faults;
        self.counter_log = counter_log;
        self
    }
    /// Networking started on the formed network: the counters it uses are logged, and its
    /// traffic advances both outgoing counters, which the stack persists ahead as EmberZNet
    /// does (EmberZNet 8.0 stores the next 4,096-frame block; earlier firmware the counter).
    pub fn networking(&mut self) -> Result<()> {
        if !self.formed {
            return Ok(());
        }
        let (network, aps) = (self.network_counter, self.aps_counter);
        self.network_counter = network.saturating_add(self.traffic);
        self.aps_counter = aps.saturating_add(self.traffic);
        if self.traffic > 0 {
            if self.ember8 {
                self.stored_network = self.stored_network.max((self.network_counter >> 12) + 1);
                self.stored_aps = self.stored_aps.max((self.aps_counter >> 12) + 1);
            } else {
                self.stored_network = self.network_counter;
                self.stored_aps = self.aps_counter;
            }
        }
        if let Some(path) = &self.counter_log {
            use std::io::Write;
            writeln!(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)?,
                "{network} {} {aps} {}",
                self.network_counter,
                self.aps_counter
            )?;
        }
        Ok(())
    }
    pub fn reset(&mut self) {
        let block = if self.ember8 { 1 << 12 } else { 1 };
        self.network_counter = self.stored_network.saturating_mul(block);
        self.aps_counter = self.stored_aps.saturating_mul(block);
        // EmberZNet 8.0 does not keep refusing leave requests across a reset.
        if self.ember8 {
            self.extended &= !0x0100;
        }
        self.children
            .retain(|index, _| self.child_flags.get(index) == Some(&0x80));
    }

    pub fn reply(&mut self, id: u16, p: &[u8], version: u8, mode: &str) -> Result<Option<Vec<u8>>> {
        let mut out = status(version, 0);
        self.ember8 = mode == "no-aps-counter" && version >= 14;
        match id {
            0x52 if p == [0x1e] && mode == "small-table" => out.extend(1u16.to_le_bytes()),
            0xab if p.first().is_some_and(|v| [0x0a, 0x23, 0x24].contains(v)) => {
                if p[0] == 0x0a {
                    ensure!(p.len() == 4 && p[1] == 2, "extended width");
                    self.extended = u16::from_le_bytes([p[2], p[3]]);
                } else {
                    ensure!(
                        !self.formed && p.len() == 6 && p[1] == 4,
                        "counter width/state"
                    );
                    // EmberZNet 8.0 sets only the running counter; a reset resumes from the token.
                    let value = u32_at(&p[2..]);
                    if p[0] == 0x23 {
                        self.network_counter = value;
                        if !self.ember8 {
                            self.stored_network = value;
                        }
                    } else {
                        self.aps_counter = value;
                        if !self.ember8 {
                            self.stored_aps = value;
                        }
                    }
                }
            }
            // tokenFactoryReset: network tokens return to SDK defaults; no response fields.
            0x77 => {
                ensure!(version >= 13 && p.len() == 2, "token factory reset width");
                let drop_next_session = self.drop_next_session;
                *self = Self {
                    drop_next_session,
                    ieee: self.ieee,
                    traffic: self.traffic,
                    readback_faults: self.readback_faults,
                    counter_log: self.counter_log.take(),
                    ..Self::default()
                };
                return Ok(Some(vec![]));
            }
            // clearKeyTable
            0xb1 => self.keys.clear(),
            // leaveNetwork: the coordinator forgets its network.
            0x20 => {
                ensure!(p.len() == usize::from(version >= 14), "leave width");
                self.formed = false;
                self.faulty = false;
                self.parameters.clear();
            }
            0x53 => {
                ensure!(p.len() == 3, "configuration width");
                if p[0] == 0x0c && !self.formed {
                    self.stack_profile = p[1];
                }
            }
            0x68 => {
                ensure!(
                    !self.formed && p.len() == 43,
                    "initial security width/state"
                );
                let flags = u16::from_le_bytes([p[0], p[1]]);
                ensure!(
                    flags & 0x1b40 == 0x1b40 && p[35..] == self.ieee.to_le_bytes(),
                    "initial security policy"
                );
                self.flags = (flags & 0x84) | 0x10;
                self.root = Some(Key::from_bytes(&p[2..18])?);
                self.key = Some(Key::from_bytes(&p[18..34])?);
                self.sequence = p[34];
                // EmberZNet 8.0 clears the extended security bitmask here.
                if self.ember8 {
                    self.extended = 0;
                }
            }
            0x10e => {
                ensure!(
                    !self.formed && self.key.is_some() && p.len() == 25 && p[0] < 16,
                    "link key import width/state"
                );
                if mode == "reject-key" {
                    return Ok(Some(0x15u32.to_le_bytes().to_vec()));
                }
                self.keys
                    .insert(p[0], (p[1..9].to_vec(), Key::from_bytes(&p[9..])?));
                out = vec![0; 4];
            }
            0x1e => {
                ensure!(
                    !self.formed && self.key.is_some() && p.len() == 20,
                    "form network width/state"
                );
                self.parameters = p.to_vec();
                self.parameters[15] = 0; // Real firmware ignores this at formation.
                // EmberZNet 8.0 stores every 2.4 GHz channel whatever mask it was given.
                if mode == "no-aps-counter" && version >= 14 {
                    self.parameters[16..].copy_from_slice(&0x07ff_f800u32.to_le_bytes());
                }
                self.management[..4].copy_from_slice(&self.parameters[16..]);
                self.formed = true;
                self.drop_next_session = mode == "lost-readback";
                self.faulty = self.readback_faults > 0;
                self.readback_faults = self.readback_faults.saturating_sub(1);
                self.networking()?;
            }
            0xac => {
                ensure!(
                    self.formed && p.len() == 19 && p[0] < 2,
                    "child width/state"
                );
                self.children.insert(p[0], p[1..].to_vec());
                self.child_flags.insert(p[0], 0); // SDK persistence quirk.
            }
            0x102 | 0x103 => {
                ensure!(p.len() >= 8, "token header");
                let token = u32_at(p);
                let index = u32_at(&p[4..]);
                let mut data = match token {
                    // SDK default node data until formation: PAN 0xFFFF, unknown node type.
                    0x1ee64 if !self.formed => {
                        ensure!(index == 0, "node token index");
                        let mut node = vec![0xff, 0xff, 0xff, 0, 0, 0, 0, 0];
                        node.extend([0; 8]);
                        node
                    }
                    0x1ee64 => {
                        ensure!(index == 0, "node token state");
                        let mut node = self.parameters[8..10].to_vec();
                        node.extend([
                            self.parameters[10],
                            self.parameters[11],
                            self.stack_profile,
                            1,
                            0,
                            0,
                        ]);
                        node.extend(&self.parameters[..8]);
                        node
                    }
                    0x1e125 => {
                        ensure!(index == 0, "management index");
                        self.management.to_vec()
                    }
                    // NVM3KEY_STACK_NONCE_COUNTER and NVM3KEY_STACK_APS_FRAME_COUNTER: the
                    // outgoing counters the stack resumes from.
                    0x1e563 | 0x1e123 => {
                        ensure!(index == 0, "counter token index");
                        if mode == "hidden-ahead-counters" {
                            u32::MAX - 1
                        } else if token == 0x1e563 {
                            self.stored_network
                        } else {
                            self.stored_aps
                        }
                        .to_le_bytes()
                        .to_vec()
                    }
                    0x10580 => {
                        ensure!(index < 2, "child token index");
                        let mut v = vec![0; 11];
                        if let Some(c) = self.children.get(&(index as u8)) {
                            v[..8].copy_from_slice(&c[..8]);
                            v[8..10].copy_from_slice(&c[9..11]);
                            v[10] = self.child_flags[&(index as u8)];
                        }
                        if mode == "child-token-mismatch" && self.formed {
                            v[0] ^= 1;
                        }
                        v
                    }
                    _ => anyhow::bail!("unknown token"),
                };
                if id == 0x102 {
                    ensure!(p.len() == 8, "token read width");
                    if mode == "token-layout" {
                        data.push(0);
                    }
                    out.extend((data.len() as u32).to_le_bytes());
                    out.extend(data);
                } else {
                    ensure!(
                        p.len() == 12 + data.len() && u32_at(&p[8..]) as usize == data.len(),
                        "token write width"
                    );
                    if token == 0x1e563 || token == 0x1e123 {
                        ensure!(!self.formed, "counter token write state");
                        if token == 0x1e563 {
                            self.stored_network = u32_at(&p[12..]);
                        } else {
                            self.stored_aps = u32_at(&p[12..]);
                        }
                    } else if token == 0x1e125 {
                        self.management.copy_from_slice(&p[12..]);
                        self.parameters[16..].copy_from_slice(&p[12..16]);
                        self.parameters[15] = p[18];
                    } else {
                        ensure!(
                            p[12..22] == data[..10] && p[22] == 0x80,
                            "invalid child token patch"
                        );
                        self.child_flags.insert(index as u8, 0x80);
                    }
                }
            }
            0x28 if self.formed => {
                out.push(1);
                out.extend(&self.parameters);
            }
            0x69 if self.formed => {
                // EmberZNet 8.0 also reports 0x0060 in the current security state.
                let extra = if mode == "no-aps-counter" { 0x60 } else { 0 };
                out.extend((self.flags | extra).to_le_bytes());
                out.extend(self.ieee.to_le_bytes());
            }
            0xaa if p == [0x0a] => {
                out.push(2);
                out.extend(self.extended.to_le_bytes());
            }
            // EmberZNet 8.0 reports neither outgoing counter through getValue.
            0xaa if (p == [0x23] || p == [0x24])
                && matches!(mode, "no-aps-counter" | "hidden-ahead-counters")
                && version >= 14 =>
            {
                out = status(version, 0x21);
            }
            0xaa if p == [0x23] => {
                out.push(4);
                out.extend(
                    if mode == "ahead-counters" {
                        u32::MAX - 1
                    } else {
                        self.network_counter
                    }
                    .to_le_bytes(),
                );
            }
            0xaa if p == [0x24] => {
                out.push(4);
                out.extend(self.aps_counter.to_le_bytes());
            }
            0x116 => {
                out = vec![0; 4];
                out.extend([u8::from(self.key.is_some()), 0, self.sequence, 0]);
                out.extend(
                    if mode == "low-counter" {
                        0
                    } else {
                        self.network_counter
                    }
                    .to_le_bytes(),
                );
            }
            0x114 if self.formed => {
                ensure!(p.len() == 18, "export context");
                let key = if p[0] == 1 {
                    self.key.as_ref()
                } else {
                    self.root.as_ref()
                }
                .ok_or_else(|| anyhow::anyhow!("missing key"))?;
                let mut bytes = key.bytes().to_vec();
                if (mode == "wrong-readback-key" || self.faulty) && p[0] == 1 {
                    bytes[0] ^= 1;
                }
                out = if version == 13 {
                    bytes
                } else {
                    let mut o = vec![0; 4];
                    o.extend(bytes);
                    o.extend(p);
                    o
                };
                if version == 13 {
                    out.extend([0; 4]);
                }
            }
            0x10f => {
                ensure!(p.len() == 1 && p[0] < 16, "key index");
                let entry = self.keys.get(&p[0]);
                let code: u32 = if entry.is_some() { 0 } else { 0x2d };
                let mut context = [0; 18];
                context[0] = 4;
                context[1] = p[0];
                context[13] = 3;
                if let Some((ieee, _)) = entry {
                    context[4..12].copy_from_slice(ieee);
                }
                out = if version == 13 {
                    context[4..12].to_vec()
                } else {
                    let mut o = code.to_le_bytes().to_vec();
                    o.extend(context);
                    o
                };
                if let Some((_, key)) = entry {
                    out.extend(key.bytes());
                } else {
                    out.extend([0; 16]);
                }
                out.extend(0x13eu16.to_le_bytes());
                out.extend(self.aps_counter.to_le_bytes());
                out.extend(0u32.to_le_bytes());
                out.extend([0; 2]);
                if version == 13 {
                    out.extend(code.to_le_bytes());
                }
            }
            0x4a => {
                ensure!(p.len() == 1 && p[0] < 2, "child index");
                if let Some(child) = self.children.get(&p[0]) {
                    out.extend(child);
                } else {
                    out = status(version, if version == 13 { 0x93 } else { 0x17 });
                    out.extend([0; 18]);
                }
            }
            _ => return Ok(None),
        }
        Ok(Some(out))
    }
}
