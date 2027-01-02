//! Independent Z-Stack 3 NV and BDB formation model for creation and restore tests: NV items
//! and Z-Stack 3.x.0 table sub-items persist across host sessions and soft resets, a reset
//! applies the startup options, and BDB formation starts a coordinator from the configured
//! items and creates the network information base in the ARM (aligned) layout. The startup
//! options behave as Z-Stack 3.x.0 build 20260310 on a CC2674P10 measured (SLZB-Ultima3,
//! 2026-10-15): a reset with the clear-state bit (0x02) set clears the network state and
//! returns EXTADDR, in NV memory and as SYS_GET_EXTADDR answers, to the factory address; the
//! reset then clears the clear-configuration bit (0x01) and keeps the clear-state bit and the
//! item, so every later reset clears again until BDB formation clears the bit. An EXTADDR write
//! changes the address SYS_GET_EXTADDR answers at once (measured with the clear-state bit
//! pending), and a reset loads the address NV memory holds. The
//! device and key tables exist from the coordinator's first start at the [`Sizes`] the firmware
//! was built with, as Z-Stack initialises its NV tables when it starts; the clear-state option
//! empties them without removing them. Like Z-Stack 3.x.0 on a CC2674P10 (hardware capture 2026-10-12), the
//! formed network information base reaches NV memory only [`NIB_SAVE_DELAY`] after the
//! coordinator reports its started state; until then NV holds the unformed one (PAN ID 0xffff,
//! channel 0), and a reset before the save loses it. A joining device gets an address entry
//! and a seed-derived trust-center entry at the end of its table, as Z-Stack fills it. A started
//! coordinator reports the identity it formed with; one that resumes a saved network takes its
//! channel, PAN ID and extended PAN ID from the saved information base, as Z-Stack does. Like
//! Z-Stack 3.x.0 on a CC2674P10 (hardware 2026-10-13), a BDB formation with a PAN ID or extended
//! PAN ID that a [`Neighbour`] beacons on the formation channel is never answered and never
//! starts a coordinator. No production encoder is used.
use anyhow::{Result, ensure};
use std::collections::BTreeMap;

const APP_CNF: u8 = 0x0f;
const SYS: u8 = 0x01;
const ZDO: u8 = 0x05;
const STARTUP_OPTION: u16 = 0x0003;
const EXTENDED_PAN_ID: u16 = 0x002d;
const ACTIVE_KEY_INFO: u16 = 0x003a;
const BDB_NODE_ON_NETWORK: u16 = 0x0055;
const CONFIGURED_ZSTACK3: u16 = 0x0060;
const PRECFGKEY: u16 = 0x0062;
const PANID: u16 = 0x0083;
const CHANLIST: u16 = 0x0084;
const NIB: u16 = 0x0021;
const LINK_KEY_TABLE: u16 = 0x004c;
const TCLK_SEED: u16 = 0x0101;
/// The network key item; hosts read its length to tell the structure layouts apart (24 bytes
/// aligned, 21 packed).
const NWKKEY: u16 = 0x0082;
const APP_CNF_NOTIFICATION: u8 = 0x80;
const ZDO_STATE_CHANGE: u8 = 0xc0;
/// The coordinator's own IEEE address, read when Z-Stack starts.
const EXTADDR: u16 = 0x0001;
/// STARTUP_OPTION bits: restore the configuration items' defaults, and clear the network state.
const CLEAR_CONFIG: u8 = 0x01;
const CLEAR_STATE: u8 = 0x02;
/// Z-Stack 3.x.0 tables: address manager, trust-center link keys, APS key data, security
/// material.
const ADDRMGR: u16 = 1;
const TCLK: u16 = 4;
const KEY_DATA: u16 = 6;
const MATERIAL: u16 = 7;
/// Security material entries, on every build the model knows.
const MATERIALS: u16 = 4;
/// Z-Stack 3.0.x keeps the same tables as legacy NV items: the address manager as one item of
/// entries, and one item per entry from fixed starts for the others.
const LEGACY_ADDRMGR: u16 = 0x0023;
const LEGACY_TCLK: u16 = 0x0111;
const LEGACY_KEY_DATA: u16 = 0x0201;
const LEGACY_MATERIAL: u16 = 0x0075;

/// The table sizes a Z-Stack build has: address manager entries, trust-center link key
/// entries, APS key data entries and link key table slots.
#[derive(Clone, Copy)]
pub struct Sizes {
    pub devices: u16,
    pub trust_center: u16,
    pub aps_keys: u16,
    pub link_slots: u16,
}
impl Sizes {
    /// `devices,trust_center,aps_keys,link_slots`, each 1 to 1,000.
    pub fn parse(value: &str) -> std::result::Result<Self, String> {
        let numbers = value
            .split(',')
            .map(|n| n.parse::<u16>().map_err(|e| e.to_string()))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        match numbers[..] {
            [devices, trust_center, aps_keys, link_slots]
                if numbers.iter().all(|n| (1..=1000).contains(n)) =>
            {
                Ok(Self {
                    devices,
                    trust_center,
                    aps_keys,
                    link_slots,
                })
            }
            _ => Err("expected four sizes from 1 to 1000".into()),
        }
    }
}
fn empty_address() -> Vec<u8> {
    let mut e = vec![0, 0xff, 0xfe, 0xff];
    e.extend([0xff; 8]);
    e
}
/// Z-Stack on hardware had not saved the formed network information base 1.7 s after
/// reporting the started coordinator and had saved it 3.3 s after.
const NIB_SAVE_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

/// A router of a network beaconing on one channel, heard by a formation on that channel.
pub struct Neighbour {
    pub channel: u8,
    pub pan_id: u16,
    /// NV (little-endian) byte order.
    pub extended_pan_id: Option<[u8; 8]>,
}

pub struct Nv {
    items: BTreeMap<u16, Vec<u8>>,
    /// Sub-items of the Z-Stack NV system: (item, sub-item).
    tables: BTreeMap<(u16, u16), Vec<u8>>,
    /// Running as a formed coordinator (ZDO state 9).
    started: bool,
    /// The running network's channel, PAN ID and extended PAN ID (NV byte order).
    channel: u8,
    pan_id: [u8; 2],
    extended_pan_id: [u8; 8],
    primary: u32,
    neighbour: Option<Neighbour>,
    /// The formed network information base and when Z-Stack saves it to NV memory.
    saving: Option<(std::time::Instant, Vec<u8>)>,
    /// The address the hardware was made with, which Z-Stack takes when NV holds no other.
    factory: u64,
    /// The address the coordinator answers with: EXTADDR as of the last reset or write.
    address: u64,
    /// Z-Stack 3.0.x: device tables are legacy NV items.
    legacy: bool,
    /// The host protocol other host applications use (`--full-host-protocol`).
    full: bool,
    /// Callbacks (subsystem, command, payload) the last reply started, sent after it.
    callbacks: Vec<(u8, u8, Vec<u8>)>,
    sizes: Sizes,
}
impl Nv {
    /// `blank`: factory-new; `occupied`: a formed and configured foreign network on channel 11.
    /// `legacy` models Z-Stack 3.0.x tables; `full` the host protocol other host applications
    /// use: NV then holds STARTUP_OPTION and NWKKEY from the start, as on Z-Stack. EXTADDR holds
    /// the `factory` address from the start in both.
    pub fn new(
        mode: &str,
        legacy: bool,
        neighbour: Option<Neighbour>,
        full: bool,
        sizes: Sizes,
        factory: u64,
    ) -> Self {
        let mut nv = Self {
            items: BTreeMap::new(),
            tables: BTreeMap::new(),
            started: false,
            channel: 0,
            pan_id: [0xff; 2],
            extended_pan_id: [0; 8],
            primary: 0,
            neighbour,
            saving: None,
            factory,
            address: factory,
            legacy,
            full,
            callbacks: vec![],
            sizes,
        };
        nv.items.insert(EXTADDR, factory.to_le_bytes().to_vec());
        nv.empty_tables();
        if full {
            nv.items.insert(STARTUP_OPTION, vec![0]);
            nv.items.insert(NWKKEY, vec![0; 24]);
        }
        if mode == "occupied" {
            nv.pan_id = 0x1111u16.to_le_bytes();
            nv.extended_pan_id = [0xdd, 0x0d, 0xf0, 0xad, 0xde, 0, 0, 0x11];
            nv.items.insert(PANID, nv.pan_id.to_vec());
            nv.items
                .insert(EXTENDED_PAN_ID, nv.extended_pan_id.to_vec());
            nv.items
                .insert(CHANLIST, (1u32 << 11).to_le_bytes().to_vec());
            let mut key = vec![0];
            key.extend([0x5a; 16]);
            nv.items.insert(ACTIVE_KEY_INFO, key);
            nv.items.insert(BDB_NODE_ON_NETWORK, vec![1]);
            nv.items.insert(CONFIGURED_ZSTACK3, vec![0x55]);
            nv.started = true;
            nv.channel = 11;
            // The foreign network's saved information base (aligned layout).
            let mut nib = vec![0; 116];
            nib[12] = 5;
            nib[24] = 11;
            nib[36..38].copy_from_slice(&nv.pan_id);
            nib[40..44].copy_from_slice(&(1u32 << 11).to_le_bytes());
            nib[57..65].copy_from_slice(&nv.extended_pan_id);
            nv.items.insert(NIB, nib);
        }
        nv
    }
    /// Saves the formed network information base once its time has come.
    fn settle(&mut self) {
        if let Some((at, _)) = &self.saving
            && std::time::Instant::now() >= *at
            && let Some((_, nib)) = self.saving.take()
        {
            self.items.insert(NIB, nib);
        }
    }
    /// Soft reset: networking stops and the startup options apply. A formed network information
    /// base not yet saved is lost.
    pub fn reset(&mut self) {
        self.settle();
        self.saving = None;
        let option = self
            .items
            .get(&STARTUP_OPTION)
            .and_then(|v| v.first().copied())
            .unwrap_or(0);
        if option & CLEAR_STATE != 0 {
            for id in [ACTIVE_KEY_INFO, BDB_NODE_ON_NETWORK, NIB] {
                self.items.remove(&id);
            }
            self.empty_tables();
        }
        if option & CLEAR_CONFIG != 0 {
            for id in [PANID, EXTENDED_PAN_ID, CHANLIST, PRECFGKEY] {
                self.items.remove(&id);
            }
        }
        // Either option returns EXTADDR to the factory address: with the configuration defaults
        // (SLZB-Ultima3, 2026-10-14) and at every reset while the clear-state bit is pending
        // (2026-10-15). Z-Stack also recreates a deleted EXTADDR from the hardware address.
        if option & (CLEAR_STATE | CLEAR_CONFIG) != 0 || !self.items.contains_key(&EXTADDR) {
            self.items
                .insert(EXTADDR, self.factory.to_le_bytes().to_vec());
        }
        // Z-Stack keeps the item, clears the configuration bit it applied and keeps the
        // clear-state bit until a formation (STARTUP_OPTION read 0x02 after a reset with 0x03).
        if let Some(value) = self.items.get_mut(&STARTUP_OPTION)
            && let Some(first) = value.first_mut()
        {
            *first &= !CLEAR_CONFIG;
        }
        self.started = false;
        self.address = self.extaddr().unwrap_or(self.factory);
    }
    /// The address the EXTADDR item holds, when it is a whole address.
    fn extaddr(&self) -> Option<u64> {
        self.items
            .get(&EXTADDR)
            .and_then(|v| <[u8; 8]>::try_from(v.as_slice()).ok())
            .map(u64::from_le_bytes)
    }
    /// After a host wrote item `id`: an EXTADDR write changes the address the coordinator
    /// answers with at once, as SYS_GET_EXTADDR did on the CC2674P10 (2026-10-15).
    fn written(&mut self, id: u16) {
        if id == EXTADDR
            && let Some(address) = self.extaddr()
        {
            self.address = address;
        }
    }
    /// The device and key tables at the build's sizes, every entry empty: the link key table,
    /// and the address manager, trust-center, APS key data and security material tables, as
    /// Z-Stack 3.x.0 sub-items or Z-Stack 3.0.x items.
    fn empty_tables(&mut self) {
        let s = self.sizes;
        // Two-byte header, then empty entries (address index 0xfffe), aligned.
        let mut links = vec![0, 0];
        for _ in 0..s.link_slots {
            links.extend([0xfe, 0xff, 0, 0, 0, 0]);
        }
        self.items.insert(LINK_KEY_TABLE, links);
        if self.legacy {
            let addresses = (0..s.devices).flat_map(|_| empty_address()).collect();
            self.items.insert(LEGACY_ADDRMGR, addresses);
            for (start, count, length) in [
                (LEGACY_TCLK, s.trust_center, 20),
                (LEGACY_KEY_DATA, s.aps_keys, 24),
                (LEGACY_MATERIAL, MATERIALS, 12),
            ] {
                for id in start..start + count {
                    self.items.insert(id, vec![0; length]);
                }
            }
            return;
        }
        self.tables.clear();
        for (item, capacity) in [
            (ADDRMGR, s.devices),
            (TCLK, s.trust_center),
            (KEY_DATA, s.aps_keys),
            (MATERIAL, MATERIALS),
        ] {
            for sub in 0..capacity {
                let empty = match item {
                    ADDRMGR => empty_address(),
                    TCLK => vec![0; 20],
                    KEY_DATA => vec![0; 24],
                    _ => vec![0; 12],
                };
                self.tables.insert((item, sub), empty);
            }
        }
    }
    /// Network state a formation creates: the information base (aligned layout) and a link key
    /// seed in the tables the coordinator holds since it started. Existing items are kept.
    fn form(&mut self) {
        let pan = self.items.get(&PANID).cloned().unwrap_or(vec![0, 0]);
        let ext = self
            .items
            .get(&EXTENDED_PAN_ID)
            .cloned()
            .unwrap_or(vec![0; 8]);
        let mut nib = vec![0; 116];
        nib[12] = 5; // security level
        // Unformed: device address 0xfffe, channel 0, PAN ID 0xffff, no channel list.
        nib[22..24].copy_from_slice(&[0xfe, 0xff]);
        nib[36..38].copy_from_slice(&[0xff, 0xff]);
        nib[57..65].copy_from_slice(&ext);
        let mut formed = nib.clone();
        formed[22..24].copy_from_slice(&[0, 0]);
        formed[24] = self.channel;
        formed[36..38].copy_from_slice(&pan);
        formed[40..44].copy_from_slice(&(1u32 << self.channel).to_le_bytes());
        if self.full {
            // nwkKeyLoaded: Z-Stack loads the network key into the information base it saves.
            formed[65] = 1;
        }
        if let std::collections::btree_map::Entry::Vacant(slot) = self.items.entry(NIB) {
            slot.insert(nib);
            self.saving = Some((std::time::Instant::now() + NIB_SAVE_DELAY, formed));
        }
        self.items
            .entry(TCLK_SEED)
            .or_insert_with(|| rand::random::<[u8; 16]>().to_vec());
        // Like Z-Stack 3.x.0 on hardware, formation records the network's counter in the
        // second entry, so a restore that writes the first leaves a duplicate unless it handles it.
        let mut material = 1u32.to_le_bytes().to_vec();
        material.extend(&ext);
        if self.legacy {
            self.items.insert(LEGACY_MATERIAL + 1, material);
        } else {
            self.tables.insert((MATERIAL, 1), material);
        }
    }
    /// The address the coordinator answers with (SYS_GET_EXTADDR).
    pub fn address(&self) -> u64 {
        self.address
    }
    /// Running as a formed coordinator (ZDO state 9).
    pub fn started(&self) -> bool {
        self.started
    }
    /// The callbacks the last reply started, in order.
    pub fn take_callbacks(&mut self) -> Vec<(u8, u8, Vec<u8>)> {
        std::mem::take(&mut self.callbacks)
    }
    /// The channels BDB formation forms on: the configured channel list, else the primary set.
    fn formation_mask(&self) -> u32 {
        self.items
            .get(&CHANLIST)
            .map(|v| u32::from_le_bytes(v[..4].try_into().unwrap()))
            .unwrap_or(self.primary)
    }
    /// A BDB formation request this coordinator leaves unanswered without starting: the
    /// configured PAN ID or extended PAN ID is one a neighbour beacons on the formation channel.
    pub fn formation_unanswered(&self, subsystem: u8, command: u8) -> bool {
        let Some(neighbour) = &self.neighbour else {
            return false;
        };
        (subsystem, command) == (APP_CNF, 0x05)
            && self.formation_mask() & (1 << neighbour.channel) != 0
            && (self.items.get(&PANID).map(Vec::as_slice)
                == Some(neighbour.pan_id.to_le_bytes().as_slice())
                || neighbour.extended_pan_id.is_some_and(|extended| {
                    self.items.get(&EXTENDED_PAN_ID).map(Vec::as_slice) == Some(extended.as_slice())
                }))
    }
    /// A device joins: it takes the first free address entry and a trust-center entry derived
    /// from the seed at the end of the table.
    pub fn join(&mut self, ieee: u64, nwk: u16) {
        if !self.started || !self.items.contains_key(&TCLK_SEED) {
            return;
        }
        let address = ieee.to_le_bytes();
        if self.legacy {
            self.join_legacy(address, nwk);
            return;
        }
        let devices = self.sizes.devices;
        let entry = |i: u16| self.tables.get(&(ADDRMGR, i)).cloned();
        if (0..devices).any(|i| entry(i).is_some_and(|e| e[4..12] == address)) {
            return;
        }
        if let Some(i) = (0..devices).find(|i| entry(*i).is_some_and(|e| e[0] == 0)) {
            let mut e = vec![0x03, 0xff];
            e.extend(nwk.to_le_bytes());
            e.extend(address);
            self.tables.insert((ADDRMGR, i), e);
        }
        let mut t = 0u32.to_le_bytes().to_vec();
        t.extend(0u32.to_le_bytes());
        t.extend(address);
        t.extend([2, 0, 7, 0]);
        self.tables.insert((TCLK, self.sizes.trust_center - 1), t);
    }
    /// A device joins a Z-Stack 3.0.x network: the first free entry of the address manager item
    /// and a seed-derived trust-center item.
    fn join_legacy(&mut self, address: [u8; 8], nwk: u16) {
        let Some(table) = self.items.get_mut(&LEGACY_ADDRMGR) else {
            return;
        };
        if table.chunks(12).any(|e| e[4..12] == address) {
            return;
        }
        if let Some(at) = table.chunks(12).position(|e| e[0] == 0) {
            let entry = &mut table[at * 12..at * 12 + 12];
            entry[0] = 0x03;
            entry[1] = 0xff;
            entry[2..4].copy_from_slice(&nwk.to_le_bytes());
            entry[4..12].copy_from_slice(&address);
        }
        let mut t = 0u32.to_le_bytes().to_vec();
        t.extend(0u32.to_le_bytes());
        t.extend(address);
        t.extend([2, 0, 7, 0]);
        self.items
            .insert(LEGACY_TCLK + self.sizes.trust_center - 1, t);
    }
    pub fn reply(&mut self, subsystem: u8, command: u8, p: &[u8]) -> Result<Option<Vec<u8>>> {
        self.settle();
        let id = || -> Result<u16> {
            ensure!(p.len() >= 2, "NV item id");
            Ok(u16::from_le_bytes([p[0], p[1]]))
        };
        Ok(Some(match (subsystem, command) {
            (SYS, 0x13) => {
                let length = self.items.get(&id()?).map_or(0, Vec::len) as u16;
                length.to_le_bytes().to_vec()
            }
            (SYS, 0x08) => match self.items.get(&id()?) {
                Some(value) => {
                    let offset = *p.get(2).unwrap_or(&0) as usize;
                    let data = value.get(offset..).unwrap_or_default();
                    let mut r = vec![0, data.len() as u8];
                    r.extend(data);
                    r
                }
                None => vec![0x0a],
            },
            (SYS, 0x1c) => {
                ensure!(p.len() == 4, "NV read");
                let offset = usize::from(u16::from_le_bytes([p[2], p[3]]));
                match self.items.get(&id()?) {
                    Some(value) if offset < value.len() => {
                        let data = &value[offset..value.len().min(offset + 200)];
                        let mut r = vec![0, data.len() as u8];
                        r.extend(data);
                        r
                    }
                    _ => vec![0x0a, 0],
                }
            }
            (SYS, 0x32..=0x34) => {
                ensure!(
                    p.len() >= 5 && p[0] == 1,
                    "only the Z-Stack NV system is modelled"
                );
                let key = (
                    u16::from_le_bytes([p[1], p[2]]),
                    u16::from_le_bytes([p[3], p[4]]),
                );
                match command {
                    0x32 => (self.tables.get(&key).map_or(0, Vec::len) as u32)
                        .to_le_bytes()
                        .to_vec(),
                    0x33 => {
                        ensure!(p.len() == 8 && p[5..7] == [0, 0], "NV table read");
                        match self.tables.get(&key) {
                            Some(row) if usize::from(p[7]) == row.len() => {
                                let mut r = vec![0, row.len() as u8];
                                r.extend(row);
                                r
                            }
                            _ => vec![0x0a, 0],
                        }
                    }
                    _ => {
                        ensure!(
                            p.len() >= 8 && p.len() == 8 + usize::from(p[7]),
                            "NV table write"
                        );
                        let offset = usize::from(u16::from_le_bytes([p[5], p[6]]));
                        match self.tables.get_mut(&key) {
                            Some(row) if offset + usize::from(p[7]) <= row.len() => {
                                row[offset..offset + usize::from(p[7])].copy_from_slice(&p[8..]);
                                vec![0]
                            }
                            _ => vec![0x0a],
                        }
                    }
                }
            }
            (SYS, 0x12) => vec![if self.items.remove(&id()?).is_some() {
                0
            } else {
                0x0a
            }],
            (SYS, 0x07) => {
                ensure!(p.len() >= 5, "NV item init");
                let length = u16::from_le_bytes([p[2], p[3]]) as usize;
                let id = id()?;
                match self.items.entry(id) {
                    std::collections::btree_map::Entry::Occupied(_) => vec![0],
                    std::collections::btree_map::Entry::Vacant(slot) => {
                        let mut value = p[5..].to_vec();
                        value.resize(length, 0);
                        slot.insert(value);
                        self.written(id);
                        vec![9]
                    }
                }
            }
            (SYS, 0x1d) => {
                ensure!(p.len() >= 6, "NV write");
                let offset = u16::from_le_bytes([p[2], p[3]]) as usize;
                let length = u16::from_le_bytes([p[4], p[5]]) as usize;
                let data = &p[6..];
                ensure!(data.len() == length, "NV write length");
                let id = id()?;
                match self.items.get_mut(&id) {
                    Some(value) if offset + length <= value.len() => {
                        value[offset..offset + length].copy_from_slice(data);
                        self.written(id);
                        vec![0]
                    }
                    _ => vec![0x0a],
                }
            }
            (APP_CNF, 0x08) => {
                ensure!(p.len() == 5, "BDB channel");
                if p[0] == 1 {
                    self.primary = u32::from_le_bytes(p[1..5].try_into()?);
                }
                vec![0]
            }
            (APP_CNF, 0x05) => {
                ensure!(p == [0x04], "only BDB formation is modelled");
                let Some(key) = self.items.get(&PRECFGKEY).cloned() else {
                    return Ok(Some(vec![1]));
                };
                let mask = self.formation_mask();
                // zeesm's backend forms on one channel; Z-Stack chooses one of a mask, here
                // the lowest, for other host applications.
                ensure!(
                    mask.count_ones() == 1 || (self.full && mask != 0),
                    "formation needs one channel"
                );
                self.channel = mask.trailing_zeros() as u8;
                let pan_id = self.items.get(&PANID).cloned().unwrap_or(vec![0, 0]);
                let extended = self
                    .items
                    .get(&EXTENDED_PAN_ID)
                    .cloned()
                    .unwrap_or(vec![0; 8]);
                self.pan_id = pan_id.as_slice().try_into()?;
                self.extended_pan_id = extended.as_slice().try_into()?;
                let mut active = vec![0];
                active.extend(&key);
                self.items.insert(ACTIVE_KEY_INFO, active);
                self.items.insert(BDB_NODE_ON_NETWORK, vec![1]);
                self.form();
                self.started = true;
                // Formation clears the pending clear-state bit: after a formation Z-Stack kept
                // its network across resets (SLZB-Ultima3, 2026-10-14).
                if let Some(value) = self.items.get_mut(&STARTUP_OPTION)
                    && let Some(first) = value.first_mut()
                {
                    *first &= !CLEAR_STATE;
                }
                if self.full {
                    // BDB formation in progress, ZDO starting and started as coordinator, then
                    // formation done with no commissioning modes left.
                    self.callbacks = vec![
                        (APP_CNF, APP_CNF_NOTIFICATION, vec![1, 0x04, 0x04]),
                        (ZDO, ZDO_STATE_CHANGE, vec![8]),
                        (ZDO, ZDO_STATE_CHANGE, vec![9]),
                        (APP_CNF, APP_CNF_NOTIFICATION, vec![0, 0x04, 0]),
                    ];
                }
                vec![0]
            }
            (ZDO, 0x40) => {
                // StartupFromApp: resume the saved network (0) with the channel and identity of
                // its saved information base, or report that none exists.
                // zeesm's backend marks the network it saved; Z-Stack itself resumes any saved
                // formed information base, as other host applications rely on.
                let formed = self
                    .items
                    .get(&NIB)
                    .is_some_and(|nib| nib.len() == 116 && nib[36..38] != [0xff, 0xff]);
                let saved = if self.full {
                    formed
                } else {
                    self.items.get(&CONFIGURED_ZSTACK3) == Some(&vec![0x55])
                        && self.items.get(&BDB_NODE_ON_NETWORK) == Some(&vec![1])
                };
                match self.items.get(&NIB) {
                    Some(nib) if saved => {
                        ensure!(nib.len() == 116, "the model keeps the aligned layout");
                        self.channel = nib[24];
                        self.pan_id = nib[36..38].try_into()?;
                        self.extended_pan_id = nib[57..65].try_into()?;
                        self.started = true;
                        if self.full {
                            self.callbacks = vec![
                                (ZDO, ZDO_STATE_CHANGE, vec![8]),
                                (ZDO, ZDO_STATE_CHANGE, vec![9]),
                            ];
                        }
                        vec![0]
                    }
                    _ => vec![2],
                }
            }
            (ZDO, 0x50) => {
                let mut r = vec![0, 0, if self.started { 9 } else { 0 }];
                if self.started {
                    r.extend(self.pan_id);
                    r.extend([0xff, 0xff]);
                    r.extend(self.extended_pan_id);
                    r.extend([0; 8]);
                    r.push(self.channel);
                } else {
                    r.extend([0xfe, 0xff, 0xff, 0xff]);
                    r.extend([0; 16]);
                    r.push(0);
                }
                r
            }
            _ => return Ok(None),
        }))
    }
}
