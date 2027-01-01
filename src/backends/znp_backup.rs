//! ZNP (Z-Stack 3) coordinator backup capture. A read-only exclusive session reads the network
//! state Z-Stack keeps in NV memory into the portable coordinator record: identity, channel,
//! network key, the persisted network frame counter, the trust-center link key seed and every
//! associated or secured device with its link key and counters. Nothing is written.
//!
//! NV item and table identifiers, the network information base and table entry layouts (packed
//! on 8051 builds, 16-bit aligned on ARM builds) and the seed-derived trust-center link keys
//! follow zigbee-herdsman (MIT, commit 4320ae9, src/adapter/z-stack/adapter/adapter-backup.ts
//! and src/adapter/z-stack/structs); the implementation here is original.
use super::{
    znp_link::Link,
    znp_session::deadline,
    znp_wire::{self as wire, SYS},
};
use crate::{
    config::NetworkConfig,
    coordinator_backup::{
        Backup, Device, Hex, Key, LinkKey, Metadata, NetworkKey, StackSpecific, Zstack,
    },
    model::CoordinatorIdentity,
};
use anyhow::{Context, Result, bail, ensure};
use tokio::time::Instant;

pub(super) const NV_NIB: u16 = 0x0021;
pub(super) const NV_ADDRMGR: u16 = 0x0023;
pub(super) const NV_ACTIVE_KEY_INFO: u16 = 0x003a;
pub(super) const NV_APS_LINK_KEY_TABLE: u16 = 0x004c;
pub(super) const NV_SEC_MATERIAL_START: u16 = 0x0075;
pub(super) const NV_TCLK_SEED: u16 = 0x0101;
pub(super) const NV_TCLK_START: u16 = 0x0111;
pub(super) const NV_APS_KEY_DATA_START: u16 = 0x0201;
/// Z-Stack 3.x.0 keeps its tables as sub-items of the Z-Stack NV system.
const SYSTEM_ZSTACK: u8 = 1;
pub(super) const EX_ADDRMGR: u16 = 1;
pub(super) const EX_TCLK: u16 = 4;
pub(super) const EX_APS_KEY_DATA: u16 = 6;
pub(super) const EX_SEC_MATERIAL: u16 = 7;
/// Z-Stack 3.0.x numbers its per-entry items consecutively from fixed starts.
pub(super) const LEGACY_SEC_MATERIAL: u16 = 12;
pub(super) const LEGACY_TCLK: u16 = 239;
pub(super) const LEGACY_APS_KEY_DATA: u16 = 255;
/// Entries read per table and MT requests per capture at most, on any firmware.
const TABLE_LIMIT: u16 = 1024;
const REQUEST_LIMIT: usize = 4096;
const ITEM_LIMIT: usize = 4096;
/// Address manager users: an associated child and a device with its own security material.
pub(super) const USER_ASSOC: u8 = 0x01;
pub(super) const USER_SECURITY: u8 = 0x02;
/// Trust-center link key states whose key is the seed-derived unique key. A default-key
/// device (0xff) or one joined before Zigbee 3.0 (3) uses a global key instead.
const UNIQUE_KEY_STATES: [u8; 3] = [0, 1, 2];

/// Structure layout of the firmware's NV items: 8051 builds pack fields, ARM builds align
/// 16- and 32-bit fields to two bytes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Layout {
    Packed,
    Aligned,
}
/// Where the device tables live: one item per entry from fixed starts (Z-Stack 3.0.x), or
/// sub-items of the Z-Stack NV system (Z-Stack 3.x.0).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Tables {
    Legacy,
    Extended,
}

/// Fields of the network information base that the portable record needs.
#[derive(Debug, PartialEq)]
pub(super) struct Nib {
    pub(super) layout: Layout,
    security_level: u8,
    pub(super) device_address: u16,
    pub(super) channel: u8,
    pub(super) pan_id: u16,
    channel_list: u32,
    /// NV (little-endian) byte order.
    pub(super) extended_pan_id: [u8; 8],
    update_id: u8,
}
fn le16(raw: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([raw[at], raw[at + 1]])
}
fn le32(raw: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(raw[at..at + 4].try_into().unwrap())
}
fn eui(raw: &[u8], at: usize) -> [u8; 8] {
    raw[at..at + 8].try_into().unwrap()
}
/// Offsets of: device address, channel, PAN ID, channel list, extended PAN ID, update ID.
fn nib_offsets(raw: &[u8]) -> Result<(Layout, [usize; 6])> {
    Ok(match raw.len() {
        110 => (Layout::Packed, [20, 22, 33, 36, 53, 109]),
        116 => (Layout::Aligned, [22, 24, 36, 40, 57, 114]),
        n => bail!("unsupported Z-Stack network information length {n}"),
    })
}
/// A network's identity as the network information base holds it.
pub(super) struct Identity {
    pub(super) channel: u8,
    pub(super) pan_id: u16,
    /// NV (little-endian) byte order.
    pub(super) extended_pan_id: [u8; 8],
    pub(super) channel_list: u32,
    pub(super) update_id: u8,
    pub(super) security_level: u8,
}
/// Gives a formed coordinator's network information base another network's identity: channel,
/// PAN ID, extended PAN ID, channel list, network update ID and security level. Every other
/// field, the coordinator's own network address among them, stays as the formation left it.
pub(super) fn patch_nib(raw: &mut [u8], identity: &Identity) -> Result<()> {
    let (_, o) = nib_offsets(raw)?;
    ensure!(
        le16(raw, o[0]) == 0,
        "network information is not a formed coordinator's"
    );
    raw[12] = identity.security_level;
    raw[o[1]] = identity.channel;
    raw[o[2]..o[2] + 2].copy_from_slice(&identity.pan_id.to_le_bytes());
    raw[o[3]..o[3] + 4].copy_from_slice(&identity.channel_list.to_le_bytes());
    raw[o[4]..o[4] + 8].copy_from_slice(&identity.extended_pan_id);
    raw[o[5]] = identity.update_id;
    Ok(())
}
pub(super) fn nib(raw: &[u8]) -> Result<Nib> {
    let (layout, o) = nib_offsets(raw)?;
    Ok(Nib {
        layout,
        security_level: raw[12],
        device_address: le16(raw, o[0]),
        channel: raw[o[1]],
        pan_id: le16(raw, o[2]),
        channel_list: le32(raw, o[3]),
        extended_pan_id: eui(raw, o[4]),
        update_id: raw[o[5]],
    })
}
fn unset(address: &[u8; 8]) -> bool {
    *address == [0; 8] || *address == [0xff; 8]
}

#[derive(Debug, PartialEq)]
struct Address {
    user: u8,
    nwk: u16,
    /// NV (little-endian) byte order.
    ieee: [u8; 8],
}
pub(super) fn address_length(layout: Layout) -> usize {
    match layout {
        Layout::Packed => 11,
        Layout::Aligned => 12,
    }
}
fn address(raw: &[u8], layout: Layout) -> Result<Option<Address>> {
    ensure!(
        raw.len() == address_length(layout),
        "invalid Z-Stack address manager entry"
    );
    let (nwk, ieee) = match layout {
        Layout::Packed => (1, 3),
        Layout::Aligned => (2, 4),
    };
    let entry = Address {
        user: raw[0],
        nwk: le16(raw, nwk),
        ieee: eui(raw, ieee),
    };
    Ok((entry.user != 0 && !unset(&entry.ieee)).then_some(entry))
}

#[derive(Debug, PartialEq)]
struct Secured {
    /// Index of the address manager entry.
    ami: u16,
    /// Position of the key in the APS key data table (an item ID on Z-Stack 3.0.x).
    key: u16,
}
fn secured(raw: &[u8], layout: Layout) -> Result<Vec<Secured>> {
    let size = match layout {
        Layout::Packed => 5,
        Layout::Aligned => 6,
    };
    // A two-byte header precedes the entries.
    ensure!(
        raw.len() >= 2 && (raw.len() - 2).is_multiple_of(size),
        "invalid Z-Stack link key table"
    );
    Ok(raw[2..]
        .chunks(size)
        .filter_map(|e| {
            let (ami, key, option) = (le16(e, 0), le16(e, 2), e[4]);
            (!(matches!(ami, 0xfffe | 0xffff) || ami == 0 && option == 0))
                .then_some(Secured { ami, key })
        })
        .collect())
}

/// A trust-center link key derived from the seed for one device.
#[derive(Debug, PartialEq)]
struct Tclk {
    tx: u32,
    rx: u32,
    ieee: [u8; 8],
    state: u8,
    shift: u8,
}
fn tclk(raw: &[u8]) -> Result<Option<Tclk>> {
    ensure!(
        matches!(raw.len(), 19 | 20),
        "invalid Z-Stack trust-center link key entry"
    );
    let entry = Tclk {
        tx: le32(raw, 0),
        rx: le32(raw, 4),
        ieee: eui(raw, 8),
        state: raw[16],
        shift: raw[18],
    };
    Ok((entry.ieee != [0; 8]).then_some(entry))
}
/// Z-Stack derives a device's unique key from the seed rotated by the entry's shift and the
/// device address repeated twice in NV order.
pub(super) fn derive(seed: &[u8; 16], shift: u8, ieee: &[u8; 8]) -> [u8; 16] {
    crate::coordinator_migration::zstack_derive(seed, shift, ieee)
}

/// An arbitrary APS link key with its frame counters.
struct KeyData {
    key: [u8; 16],
    tx: u32,
    rx: u32,
}
fn key_data(raw: &[u8]) -> Result<Option<KeyData>> {
    ensure!(raw.len() == 24, "invalid Z-Stack APS key entry");
    let key: [u8; 16] = raw[..16].try_into().unwrap();
    Ok((key != [0; 16]).then_some(KeyData {
        key,
        tx: le32(raw, 16),
        rx: le32(raw, 20),
    }))
}
/// The persisted network frame counter for one extended PAN ID.
fn material(raw: &[u8]) -> Result<Option<(u32, [u8; 8])>> {
    ensure!(raw.len() == 12, "invalid Z-Stack security material entry");
    let pan = eui(raw, 4);
    Ok((pan != [0; 8]).then_some((le32(raw, 0), pan)))
}

pub(super) struct Reader<'a> {
    link: &'a Link,
    expires: Instant,
    requests: usize,
    /// Z-Stack builds without the 16-bit-offset read fall back to the 8-bit one.
    short_reads: bool,
}
impl<'a> Reader<'a> {
    pub(super) fn new(link: &'a Link, expires: Instant) -> Self {
        Self {
            link,
            expires,
            requests: 0,
            short_reads: false,
        }
    }
    async fn sys(&mut self, command: u8, payload: Vec<u8>) -> Result<Vec<u8>> {
        self.requests += 1;
        ensure!(
            self.requests <= REQUEST_LIMIT,
            "Z-Stack backup exceeds its request bound"
        );
        Ok(self
            .link
            .request(SYS, command, payload, self.expires.min(deadline()))
            .await?
            .payload)
    }
    async fn chunk(&mut self, id: u16, offset: usize) -> Result<Vec<u8>> {
        let mut body = id.to_le_bytes().to_vec();
        if !self.short_reads {
            body.extend((offset as u16).to_le_bytes());
            match self.sys(0x1c, body).await {
                Ok(reply) => return Ok(reply),
                Err(error) if offset == 0 && format!("{error:#}").contains("not supported") => {
                    self.short_reads = true;
                    body = id.to_le_bytes().to_vec();
                }
                Err(error) => return Err(error),
            }
        }
        body.push(u8::try_from(offset).context("Z-Stack NV item exceeds 8-bit offsets")?);
        self.sys(0x08, body).await
    }
    /// One complete legacy NV item, or `None` when the firmware has no such item.
    pub(super) async fn item(&mut self, id: u16) -> Result<Option<Vec<u8>>> {
        let length = usize::from(wire::u16_at(
            &self.sys(0x13, id.to_le_bytes().to_vec()).await?,
            0,
        )?);
        if length == 0 {
            return Ok(None);
        }
        ensure!(
            length <= ITEM_LIMIT,
            "Z-Stack NV item {id:#06x} exceeds its bound"
        );
        let mut value = Vec::with_capacity(length);
        while value.len() < length {
            let r = self.chunk(id, value.len()).await?;
            ensure!(
                r.len() >= 2 && r[0] == 0 && r[1] > 0 && r.len() == 2 + usize::from(r[1]),
                "Z-Stack NV item {id:#06x} read failed"
            );
            value.extend_from_slice(&r[2..]);
        }
        ensure!(
            value.len() == length,
            "Z-Stack NV item {id:#06x} length changed"
        );
        Ok(Some(value))
    }
    /// Consecutive legacy items from `start`, ending at the first missing item or once `done`
    /// accepts the entries read so far.
    async fn legacy(
        &mut self,
        start: u16,
        count: u16,
        mut done: impl FnMut(&[u8]) -> bool,
    ) -> Result<Vec<Vec<u8>>> {
        let mut entries = vec![];
        for id in start..start.saturating_add(count.min(TABLE_LIMIT)) {
            match self.item(id).await? {
                Some(value) => {
                    let finished = done(&value);
                    entries.push(value);
                    if finished {
                        break;
                    }
                }
                None => break,
            }
        }
        Ok(entries)
    }
    /// The number of consecutive legacy items from `start` (at most `count`) and their length.
    pub(super) async fn legacy_count(&mut self, start: u16, count: u16) -> Result<(u16, usize)> {
        let (mut items, mut length) = (0u16, 0usize);
        for id in start..start.saturating_add(count.min(TABLE_LIMIT)) {
            let size = usize::from(wire::u16_at(
                &self.sys(0x13, id.to_le_bytes().to_vec()).await?,
                0,
            )?);
            if size == 0 {
                break;
            }
            if items == 0 {
                length = size;
            }
            ensure!(size == length, "Z-Stack table entries differ in length");
            items += 1;
        }
        Ok((items, length))
    }
    /// Length of one sub-item of an extended table, or `None` when it does not exist.
    async fn sub_length(&mut self, item: u16, sub: u16) -> Result<Option<usize>> {
        let mut body = vec![SYSTEM_ZSTACK];
        body.extend(item.to_le_bytes());
        body.extend(sub.to_le_bytes());
        let r = self.sys(0x32, body).await?;
        let length = match r.len() {
            1 => usize::from(r[0]),
            4 => le32(&r, 0) as usize,
            _ => bail!("invalid Z-Stack NV length response"),
        };
        ensure!(length <= 240, "Z-Stack table entry exceeds its bound");
        Ok((length > 0).then_some(length))
    }
    /// Overwrites one existing sub-item of an extended table.
    pub(super) async fn sub_write(&mut self, item: u16, sub: u16, value: &[u8]) -> Result<()> {
        let mut body = vec![SYSTEM_ZSTACK];
        body.extend(item.to_le_bytes());
        body.extend(sub.to_le_bytes());
        body.extend(0u16.to_le_bytes());
        body.push(u8::try_from(value.len())?);
        body.extend(value);
        let r = self.sys(0x34, body).await?;
        ensure!(r.first() == Some(&0), "Z-Stack table write failed");
        Ok(())
    }
    pub(super) async fn sub_read(
        &mut self,
        item: u16,
        sub: u16,
        length: usize,
    ) -> Result<Option<Vec<u8>>> {
        let mut body = vec![SYSTEM_ZSTACK];
        body.extend(item.to_le_bytes());
        body.extend(sub.to_le_bytes());
        body.extend(0u16.to_le_bytes());
        body.push(length as u8);
        let r = self.sys(0x33, body).await?;
        if r.first() != Some(&0) {
            return Ok(None);
        }
        ensure!(
            r.len() == 2 + length && usize::from(r[1]) == length,
            "Z-Stack table entry read failed"
        );
        Ok(Some(r[2..].to_vec()))
    }
    /// Sub-items of an extended table from 0, ending at the first missing sub-item. Every entry
    /// of a table has the first entry's length, so later entries are read without asking.
    async fn extended(&mut self, item: u16) -> Result<Vec<Vec<u8>>> {
        let Some(length) = self.sub_length(item, 0).await? else {
            return Ok(vec![]);
        };
        let mut entries = vec![];
        for sub in 0..TABLE_LIMIT {
            match self.sub_read(item, sub, length).await? {
                Some(entry) => entries.push(entry),
                None => break,
            }
        }
        Ok(entries)
    }
    /// The number of sub-items of an extended table and their length, found by bisecting on
    /// sub-item existence; sub-items are contiguous from 0.
    pub(super) async fn extended_size(&mut self, item: u16) -> Result<Option<(u16, usize)>> {
        let Some(length) = self.sub_length(item, 0).await? else {
            return Ok(None);
        };
        let (mut present, mut missing) = (0u16, TABLE_LIMIT);
        while missing - present > 1 {
            let middle = present + (missing - present) / 2;
            if self.sub_length(item, middle).await?.is_some() {
                present = middle;
            } else {
                missing = middle;
            }
        }
        Ok(Some((missing, length)))
    }
    /// Entries of an extended table read alternately from both ends until `done` accepts one.
    /// Z-Stack fills its trust-center link key table from the end, while restored tables start
    /// at the beginning; scanning both ends skips the empty middle of a sparse table. The
    /// table's size is found first by bisecting on sub-item existence.
    async fn extended_search(
        &mut self,
        item: u16,
        mut done: impl FnMut(&[u8]) -> bool,
    ) -> Result<Vec<Vec<u8>>> {
        let Some((count, length)) = self.extended_size(item).await? else {
            return Ok(vec![]);
        };
        let mut entries = vec![];
        let (mut low, mut high) = (0u16, count);
        while low < high {
            let mut subs = vec![low];
            if high - 1 > low {
                subs.push(high - 1);
            }
            for sub in subs {
                let entry = self
                    .sub_read(item, sub, length)
                    .await?
                    .context("Z-Stack table changed during the backup")?;
                let finished = done(&entry);
                entries.push(entry);
                if finished {
                    return Ok(entries);
                }
            }
            low += 1;
            high -= 1;
        }
        Ok(entries)
    }
    async fn table(
        &mut self,
        tables: Tables,
        extended: u16,
        start: u16,
        count: u16,
    ) -> Result<Vec<Vec<u8>>> {
        match tables {
            Tables::Extended => self.extended(extended).await,
            Tables::Legacy => self.legacy(start, count, |_| false).await,
        }
    }
}

/// Opens an exclusive session to a stopped network's coordinator and captures its backup.
pub async fn capture_stopped(
    config: &NetworkConfig,
    expected: &CoordinatorIdentity,
    expires: Instant,
) -> Result<(Backup, String)> {
    ensure!(
        config.backend == "znp",
        "unsupported Z-Stack backup backend"
    );
    tokio::time::timeout_at(expires, async {
        let link = Link::open(crate::transport::connect(config).await?);
        let result = capture(&link, expected, expires).await;
        link.close();
        result
    })
    .await
    .context("Z-Stack backup deadline elapsed")?
}

async fn capture(
    link: &Link,
    expected: &CoordinatorIdentity,
    expires: Instant,
) -> Result<(Backup, String)> {
    let started = Instant::now();
    let mut r = Reader {
        link,
        expires,
        requests: 0,
        short_reads: false,
    };
    let version = r.sys(2, vec![]).await?;
    ensure!(version.len() >= 5, "invalid coordinator firmware response");
    let tables = match version[1] {
        1 => Tables::Extended,
        2 => Tables::Legacy,
        _ => bail!("Z-Stack 1.2 coordinator backup is not supported"),
    };
    let firmware = super::znp::firmware_identity(&version);
    let mut ieee: [u8; 8] = r
        .sys(4, vec![])
        .await?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid coordinator identity"))?;
    ieee.reverse();
    let nib = nib(&r
        .item(NV_NIB)
        .await?
        .context("coordinator has no network")?)?;
    ensure!(
        nib.device_address == 0,
        "radio is not its network's coordinator"
    );
    let mut extended_pan_id = nib.extended_pan_id;
    extended_pan_id.reverse();
    let key = r
        .item(NV_ACTIVE_KEY_INFO)
        .await?
        .context("coordinator has no network key")?;
    ensure!(key.len() == 17, "invalid Z-Stack network key information");
    let seed: Option<[u8; 16]> = match r.item(NV_TCLK_SEED).await? {
        Some(seed) => Some(
            seed.try_into()
                .map_err(|_| anyhow::anyhow!("invalid Z-Stack link key seed"))?,
        ),
        None => None,
    };

    let frame_counter = {
        let rows = r
            .table(
                tables,
                EX_SEC_MATERIAL,
                NV_SEC_MATERIAL_START,
                LEGACY_SEC_MATERIAL,
            )
            .await?;
        let mut generic = None;
        let mut current = None;
        // Several entries can name the network (formation can add one beside an older entry);
        // the highest is the safe lower bound for a restore.
        for row in &rows {
            if let Some((counter, pan)) = material(row)? {
                if pan == nib.extended_pan_id {
                    current = current.max(Some(counter));
                } else if pan == [0xff; 8] {
                    generic = generic.max(Some(counter));
                }
            }
        }
        current
            .or(generic)
            .context("coordinator has no persisted network frame counter")?
    };

    let addresses = match tables {
        Tables::Extended => {
            let Some((count, length)) = r.extended_size(EX_ADDRMGR).await? else {
                bail!("coordinator has no address manager table");
            };
            // Every entry costs one request; on a slow link the table alone can outlast the
            // deadline, so give up now instead of when the deadline elapses.
            let per_request = started.elapsed() / r.requests.max(1) as u32;
            if Instant::now() + per_request * (u32::from(count) + 16) > expires {
                return Err(crate::backup_radio::DeadlineProjected.into());
            }
            let mut rows = Vec::with_capacity(usize::from(count));
            for sub in 0..count {
                rows.push(
                    r.sub_read(EX_ADDRMGR, sub, length)
                        .await?
                        .context("Z-Stack table changed during the backup")?,
                );
            }
            rows
        }
        Tables::Legacy => {
            let all = r.item(NV_ADDRMGR).await?.unwrap_or_default();
            let size = address_length(nib.layout);
            ensure!(
                all.len().is_multiple_of(size),
                "invalid Z-Stack address manager table"
            );
            all.chunks(size).map(<[u8]>::to_vec).collect()
        }
    };
    let secured = match r.item(NV_APS_LINK_KEY_TABLE).await? {
        Some(raw) => secured(&raw, nib.layout)?,
        None => vec![],
    };
    let key_rows = if secured.is_empty() {
        vec![]
    } else {
        r.table(
            tables,
            EX_APS_KEY_DATA,
            NV_APS_KEY_DATA_START,
            LEGACY_APS_KEY_DATA,
        )
        .await?
    };
    // Seed-derived keys belong to secured devices without an APS key. Tables have hundreds of
    // mostly empty entries, so reading stops once every such device's entry is found.
    let mut wanted = std::collections::BTreeSet::new();
    for (index, row) in addresses.iter().enumerate() {
        if let Some(entry) = address(row, nib.layout)?
            && entry.user & USER_SECURITY != 0
            && !secured.iter().any(|s| usize::from(s.ami) == index)
        {
            wanted.insert(entry.ieee);
        }
    }
    let tclk_rows = if seed.is_some() && !wanted.is_empty() {
        let mut found = |row: &[u8]| {
            if let Ok(Some(entry)) = tclk(row) {
                wanted.remove(&entry.ieee);
            }
            wanted.is_empty()
        };
        match tables {
            Tables::Extended => r.extended_search(EX_TCLK, &mut found).await?,
            Tables::Legacy => r.legacy(NV_TCLK_START, LEGACY_TCLK, &mut found).await?,
        }
    } else {
        vec![]
    };
    let mut derived = vec![];
    for row in &tclk_rows {
        if let Some(entry) = tclk(row)? {
            derived.push(entry);
        }
    }

    let mut devices: Vec<Device> = vec![];
    for (index, row) in addresses.iter().enumerate() {
        let Some(entry) = address(row, nib.layout)? else {
            continue;
        };
        if entry.user & (USER_ASSOC | USER_SECURITY) == 0 {
            continue;
        }
        let mut device_ieee = entry.ieee;
        device_ieee.reverse();
        let device_ieee = Hex(device_ieee);
        if !device_ieee.valid_identity()
            || device_ieee.0 == ieee
            || devices.iter().any(|d| d.ieee_address == device_ieee)
        {
            continue;
        }
        let mut link_key = None;
        if let Some(s) = secured.iter().find(|s| usize::from(s.ami) == index) {
            let position = match tables {
                Tables::Extended => Some(s.key),
                Tables::Legacy => s.key.checked_sub(NV_APS_KEY_DATA_START),
            };
            if let Some(data) = position
                .and_then(|p| key_rows.get(usize::from(p)))
                .map(|row| key_data(row.as_slice()))
                .transpose()?
                .flatten()
            {
                link_key = Some(LinkKey {
                    key: Key::from_bytes(&data.key)?,
                    rx_counter: data.rx,
                    tx_counter: data.tx,
                });
            }
        } else if let (Some(seed), Some(t)) = (&seed, derived.iter().find(|t| t.ieee == entry.ieee))
            && t.shift < 16
            && UNIQUE_KEY_STATES.contains(&t.state)
        {
            link_key = Some(LinkKey {
                key: Key::from_bytes(&derive(seed, t.shift, &entry.ieee))?,
                rx_counter: t.rx,
                tx_counter: t.tx,
            });
        }
        devices.push(Device {
            ieee_address: device_ieee,
            nwk_address: (1..=0xfff7)
                .contains(&entry.nwk)
                .then(|| Hex(entry.nwk.to_be_bytes())),
            is_child: entry.user & USER_ASSOC != 0,
            link_key,
        });
    }

    let mut channel_mask: Vec<u8> = (11..=26)
        .filter(|c| nib.channel_list & (1 << c) != 0)
        .collect();
    if !channel_mask.contains(&nib.channel) {
        channel_mask.push(nib.channel);
        channel_mask.sort_unstable();
    }
    let backup = Backup {
        metadata: Metadata {
            format: "zigpy/open-coordinator-backup".into(),
            version: 1,
            source: format!("zeesm@{}", env!("CARGO_PKG_VERSION")),
            internal: None,
        },
        stack_specific: StackSpecific {
            zstack: Some(Zstack {
                tclk_seed: seed.as_ref().map(|s| Key::from_bytes(s)).transpose()?,
            }),
            ezsp: None,
            zhs: None,
        },
        coordinator_ieee: Hex(ieee),
        pan_id: Hex(nib.pan_id.to_be_bytes()),
        extended_pan_id: Hex(extended_pan_id),
        channel: nib.channel,
        channel_mask,
        security_level: nib.security_level,
        nwk_update_id: nib.update_id,
        network_key: NetworkKey {
            key: Key::from_bytes(&key[1..])?,
            sequence_number: key[0],
            frame_counter,
        },
        devices,
    };
    backup.validate()?;
    ensure!(
        &backup.identity() == expected,
        "Z-Stack backup coordinator identity changed"
    );
    tracing::debug!(
        requests = r.requests,
        milliseconds = started.elapsed().as_millis() as u64,
        devices = backup.devices.len(),
        "Z-Stack coordinator backup captured"
    );
    Ok((backup, firmware))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aligned_nib() -> Vec<u8> {
        let mut raw = vec![0; 116];
        raw[12] = 5;
        raw[24] = 15;
        raw[36..38].copy_from_slice(&0x1a62u16.to_le_bytes());
        raw[40..44].copy_from_slice(&(1u32 << 15).to_le_bytes());
        raw[57..65].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        raw[114] = 3;
        raw
    }

    #[test]
    fn network_information_follows_the_packed_and_aligned_layouts() {
        let aligned = nib(&aligned_nib()).unwrap();
        assert_eq!(aligned.layout, Layout::Aligned);
        assert_eq!(
            (aligned.security_level, aligned.channel, aligned.pan_id),
            (5, 15, 0x1a62)
        );
        assert_eq!(aligned.channel_list, 1 << 15);
        assert_eq!(aligned.extended_pan_id, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(aligned.update_id, 3);
        let mut packed = vec![0; 110];
        packed[12] = 5;
        packed[20..22].copy_from_slice(&0x0001u16.to_le_bytes());
        packed[22] = 20;
        packed[33..35].copy_from_slice(&0xbeefu16.to_le_bytes());
        packed[36..40].copy_from_slice(&(1u32 << 20).to_le_bytes());
        packed[53..61].copy_from_slice(&[8; 8]);
        packed[109] = 9;
        let packed = nib(&packed).unwrap();
        assert_eq!(packed.layout, Layout::Packed);
        assert_eq!(
            (
                packed.device_address,
                packed.channel,
                packed.pan_id,
                packed.update_id
            ),
            (1, 20, 0xbeef, 9)
        );
        assert!(nib(&[0; 112]).is_err());
    }

    #[test]
    fn a_restored_identity_replaces_only_the_identity_fields_in_both_layouts() {
        let identity = Identity {
            channel: 25,
            pan_id: 0x2b1d,
            extended_pan_id: [9, 8, 7, 6, 5, 4, 3, 2],
            channel_list: 1 << 25 | 1 << 15,
            update_id: 4,
            security_level: 5,
        };
        // Device address, then the security level, channel, PAN ID, channel list, extended PAN
        // ID and update ID byte ranges of each layout.
        let layouts = [
            (
                116,
                Layout::Aligned,
                22..24,
                [12..13, 24..25, 36..38, 40..44, 57..65, 114..115],
            ),
            (
                110,
                Layout::Packed,
                20..22,
                [12..13, 22..23, 33..35, 36..40, 53..61, 109..110],
            ),
        ];
        for (length, layout, address, fields) in layouts {
            let mut raw: Vec<u8> = (0..length).map(|i| i as u8 ^ 0xa5).collect();
            raw[address.clone()].fill(0);
            let before = raw.clone();
            patch_nib(&mut raw, &identity).unwrap();
            assert_eq!(
                nib(&raw).unwrap(),
                Nib {
                    layout,
                    security_level: 5,
                    device_address: 0,
                    channel: 25,
                    pan_id: 0x2b1d,
                    channel_list: 1 << 25 | 1 << 15,
                    extended_pan_id: [9, 8, 7, 6, 5, 4, 3, 2],
                    update_id: 4,
                }
            );
            for (i, (after, before)) in raw.iter().zip(&before).enumerate() {
                if !fields.iter().any(|field| field.contains(&i)) {
                    assert_eq!(after, before, "byte {i} of the {layout:?} layout changed");
                }
            }
            // A router's or end device's information base is refused.
            raw[address.start] = 0x34;
            assert!(patch_nib(&mut raw, &identity).is_err());
        }
    }

    #[test]
    fn table_entries_are_read_in_both_layouts_and_empty_entries_are_skipped() {
        let mut packed = vec![0x03, 0x34, 0x12];
        packed.extend([1, 0, 0, 0, 0, 0x4b, 0x12, 0]);
        assert_eq!(
            address(&packed, Layout::Packed).unwrap().unwrap(),
            Address {
                user: 3,
                nwk: 0x1234,
                ieee: [1, 0, 0, 0, 0, 0x4b, 0x12, 0]
            }
        );
        let mut aligned = vec![0x02, 0xff, 0x78, 0x56];
        aligned.extend([2; 8]);
        assert_eq!(
            address(&aligned, Layout::Aligned).unwrap().unwrap().nwk,
            0x5678
        );
        let mut empty = vec![0, 0xff, 0xff, 0xff];
        empty.extend([0xff; 8]);
        assert!(address(&empty, Layout::Aligned).unwrap().is_none());
        assert!(address(&empty, Layout::Packed).is_err());

        let mut table = vec![1, 0];
        table.extend([1, 0, 0, 0, 1, 0]);
        table.extend([0xfe, 0xff, 0, 0, 0, 0]);
        table.extend([0, 0, 0, 0, 0, 0]);
        assert_eq!(
            secured(&table, Layout::Aligned).unwrap(),
            [Secured { ami: 1, key: 0 }]
        );
        assert!(secured(&table, Layout::Packed).is_err());

        let mut entry = 100u32.to_le_bytes().to_vec();
        entry.extend(50u32.to_le_bytes());
        entry.extend([7; 8]);
        entry.extend([2, 0, 3, 0]);
        let parsed = tclk(&entry).unwrap().unwrap();
        assert_eq!(
            (parsed.tx, parsed.rx, parsed.state, parsed.shift),
            (100, 50, 2, 3)
        );
        assert!(tclk(&[0; 20]).unwrap().is_none());
        assert!(key_data(&[0; 24]).unwrap().is_none());
        let mut row = 9u32.to_le_bytes().to_vec();
        row.extend([0xff; 8]);
        assert_eq!(material(&row).unwrap(), Some((9, [0xff; 8])));
    }

    #[test]
    fn seed_derived_keys_rotate_the_seed_and_mix_in_the_address_twice() {
        let seed: [u8; 16] = std::array::from_fn(|i| i as u8);
        let ieee = [0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80];
        let key = derive(&seed, 3, &ieee);
        for i in 0..16 {
            assert_eq!(key[i], seed[(i + 3) % 16] ^ ieee[i % 8]);
        }
        assert_eq!(derive(&seed, 0, &[0; 8]), seed);
    }
}
