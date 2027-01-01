//! Z-Stack (ZNP) coordinator restore onto a blank radio. A temporary network, whose PAN ID,
//! extended PAN ID, channel and key all differ from the backup's, is formed through the ordinary
//! creation session, which creates the network's NV items at the firmware's own sizes. Z-Stack
//! never starts a coordinator formed with the identity a router of the backup's own network
//! beacons on the channel (CC2674P10, Z-Stack 3.x.0, 2026-10-13), and those routers stay on the
//! air while their coordinator is replaced. After a reset, which leaves Z-Stack waiting for the
//! host, the backup's identity is written into the network information base and the identity NV
//! items, followed by key information, the trust-center link key seed, the device tables and the
//! network and link key frame counters advanced by a margin. A restart loads the written state,
//! and the caller accepts the restore only after an independent capture matches the backup.
//!
//! The approach (form, then overwrite NV tables; seed-derived keys go to the trust-center table
//! with their recovered shift, others to the APS key table) and the 2,500 counter margin follow
//! zigbee-herdsman (MIT, commit 4320ae9, src/adapter/z-stack/adapter/adapter-backup.ts); forming
//! with a throwaway identity first is also what zigpy-znp (GPL-3.0, commit 34098a5) does; the
//! implementation here is original. Z-Stack 3.x.0 keeps its tables as sub-items of the Z-Stack NV
//! system; Z-Stack 3.0.x keeps the address manager as one item and the other tables as one item
//! per entry from fixed starts, which zigbee-herdsman writes the same way.
use super::{
    znp_backup::{
        self, EX_ADDRMGR, EX_APS_KEY_DATA, EX_SEC_MATERIAL, EX_TCLK, LEGACY_APS_KEY_DATA,
        LEGACY_SEC_MATERIAL, LEGACY_TCLK, Layout, NV_ACTIVE_KEY_INFO, NV_ADDRMGR,
        NV_APS_KEY_DATA_START, NV_APS_LINK_KEY_TABLE, NV_NIB, NV_SEC_MATERIAL_START, NV_TCLK_SEED,
        NV_TCLK_START, Reader, USER_ASSOC, USER_SECURITY,
    },
    znp_formation::{
        NV_APS_USE_EXT_PANID, NV_CHANLIST, NV_EXTENDED_PAN_ID, NV_PANID, NV_PRECFGKEY,
        NV_STARTUP_OPTION, Session,
    },
};
use crate::{
    config::NetworkConfig,
    coordinator_backup::{Backup, Hex, Key},
    coordinator_migration::{TableCapacity, zstack_fits},
    formation::Plan,
    model::CoordinatorIdentity,
};
use anyhow::{Context, Result, ensure};
use tokio::time::Instant;

/// Z-Stack persists frame counters periodically, so a captured counter can lag the last one the
/// radio used; restored outgoing counters start this far above the captured values.
pub const COUNTER_MARGIN: u32 = crate::coordinator_import::ZSTACK_COUNTER_MARGIN;
const NV_ALTERNATE_KEY_INFO: u16 = 0x003b;
/// The coordinator's own IEEE address, which Z-Stack reads from NV memory when it starts.
const NV_EXTADDR: u16 = 0x0001;
/// Z-Stack 3.x.0 reports product 1 and keeps its tables in the Z-Stack NV system.
const EXTENDED_TABLES: u8 = 1;
/// Z-Stack 3.0.x reports product 2 and keeps its tables as legacy NV items.
const LEGACY_TABLES: u8 = 2;
/// The firmware products a restore writes.
fn writable(product: u8) -> bool {
    matches!(product, EXTENDED_TABLES | LEGACY_TABLES)
}
/// Link key table authentication option for an APS key.
const AUTHENTICATED: u8 = 0x01;
/// Trust-center link key state of a verified unique key.
const VERIFIED: u8 = 2;

/// State of a radio as recovery admission needs it.
pub struct Inspection {
    pub coordinator_ieee: String,
    pub firmware: String,
    pub identity: Option<CoordinatorIdentity>,
    /// Restore is written to Z-Stack 3.x.0 and 3.0.x.
    pub restorable: bool,
}

pub async fn inspect(config: &NetworkConfig, expires: Instant) -> Result<Inspection> {
    let session = Session::open(config, expires).await?;
    let identity = if session.blank {
        None
    } else {
        let raw = session
            .nv_read(NV_NIB)
            .await?
            .context("occupied coordinator has no network information")?;
        let nib = znp_backup::nib(&raw)?;
        let mut extended = nib.extended_pan_id;
        extended.reverse();
        Some(CoordinatorIdentity {
            coordinator_ieee: session.ieee.external(),
            extended_pan_id: format!("0x{}", hex::encode(extended)),
            pan_id: nib.pan_id,
        })
    };
    Ok(Inspection {
        coordinator_ieee: session.ieee.external(),
        firmware: session.firmware.clone(),
        identity,
        restorable: writable(session.product),
    })
}

/// Gives a blank Z-Stack 3.x.0 coordinator the network's coordinator address through its
/// EXTADDR NV item, which Z-Stack reads when it starts; zigbee-herdsman writes the same item when
/// it restores a backup (4320ae9, MIT, `adapter-backup.ts`). Another write changes it again.
/// Returns whether the address had to be written.
///
/// An erased Z-Stack keeps its clear-state startup option pending until a formation, and every
/// reset with it pending returns EXTADDR to the factory address: on a CC2674P10 (Z-Stack 3.x.0
/// build 20260310, SLZB-Ultima3, 2026-10-15) the written address held until the reset and was
/// gone after it. A blank radio's network state is already cleared, so the option is set to 0
/// before the address is written, as the erase that preceded a complete move on the same radio
/// did (2026-10-14); a radio erased by zeesm, an older build or another tool arrives so.
pub async fn adopt_address(
    config: &NetworkConfig,
    ieee: crate::coordinator_backup::Hex<8>,
    expires: Instant,
) -> Result<bool> {
    let mut session = Session::open(config, expires).await?;
    if session.ieee == ieee {
        return Ok(false);
    }
    ensure!(session.blank, "coordinator is not blank");
    ensure!(
        writable(session.product),
        "Z-Stack restore supports Z-Stack 3.x.0 and 3.0.x only"
    );
    session.nv_write(NV_STARTUP_OPTION, &[0]).await?;
    let mut little = ieee.0;
    little.reverse();
    session.nv_write(NV_EXTADDR, &little).await?;
    session.reset().await?;
    drop(session);
    let session = Session::open(config, expires).await?;
    ensure!(
        session.ieee == ieee,
        "the coordinator did not take the network's address"
    );
    Ok(true)
}

/// The seed rotation that derives `key` for `ieee` (NV byte order), if the key is seed-derived.
fn shift(seed: &[u8; 16], key: &[u8; 16], ieee: &[u8; 8]) -> Option<u8> {
    crate::coordinator_migration::zstack_seed_shift(seed, key, ieee)
}
/// The sizes of the tables a restore writes into, read without writing anything: address
/// manager, trust-center link key and APS link key entries (the smaller of the APS key data
/// table and the link key table). `None` when the firmware reports no such tables yet.
pub async fn capacity(config: &NetworkConfig, expires: Instant) -> Result<Option<TableCapacity>> {
    let session = Session::open(config, expires).await?;
    ensure!(
        writable(session.product),
        "Z-Stack restore supports Z-Stack 3.x.0 and 3.0.x only"
    );
    read_tables(&session, expires)
        .await?
        .map(|t| t.capacity())
        .transpose()
}
/// The address manager: entries and entry length of the Z-Stack 3.x.0 table, or the whole
/// Z-Stack 3.0.x item.
enum Addresses {
    Extended { entries: u16, size: usize },
    Legacy(Vec<u8>),
}
/// The tables a restore writes into, read once: the address manager, the trust-center link key
/// and APS key data tables (entries and entry length) and the link key table item.
struct Tables {
    addresses: Addresses,
    trust_center: (u16, usize),
    key_data: (u16, usize),
    links: Vec<u8>,
}
impl Tables {
    fn layout(&self) -> Result<Layout> {
        layout(self.trust_center.1)
    }
    fn link_slots(&self) -> Result<usize> {
        let size = link_size(self.layout()?);
        ensure!(
            self.links.len() >= 2 && (self.links.len() - 2).is_multiple_of(size),
            "invalid Z-Stack link key table"
        );
        Ok((self.links.len() - 2) / size)
    }
    fn capacity(&self) -> Result<TableCapacity> {
        let devices = match &self.addresses {
            Addresses::Extended { entries, .. } => *entries,
            Addresses::Legacy(raw) => {
                let size = znp_backup::address_length(self.layout()?);
                ensure!(
                    raw.len().is_multiple_of(size),
                    "invalid Z-Stack address manager table"
                );
                u16::try_from(raw.len() / size)?
            }
        };
        Ok(TableCapacity {
            devices,
            derived_keys: self.trust_center.0,
            stored_keys: self.key_data.0.min(u16::try_from(self.link_slots()?)?),
        })
    }
}
/// The coordinator's tables, or `None` when the firmware reports no such tables.
async fn read_tables(session: &Session, expires: Instant) -> Result<Option<Tables>> {
    let mut r = Reader::new(session.link(), expires);
    let (addresses, trust_center, key_data) = if session.product == LEGACY_TABLES {
        let trust = r.legacy_count(NV_TCLK_START, LEGACY_TCLK).await?;
        let key_data = r
            .legacy_count(NV_APS_KEY_DATA_START, LEGACY_APS_KEY_DATA)
            .await?;
        let (Some(addresses), true) = (r.item(NV_ADDRMGR).await?, trust.0 > 0) else {
            return Ok(None);
        };
        (Addresses::Legacy(addresses), trust, key_data)
    } else {
        let (Some((entries, size)), Some(trust), Some(key_data)) = (
            r.extended_size(EX_ADDRMGR).await?,
            r.extended_size(EX_TCLK).await?,
            r.extended_size(EX_APS_KEY_DATA).await?,
        ) else {
            return Ok(None);
        };
        (Addresses::Extended { entries, size }, trust, key_data)
    };
    let Some(links) = r.item(NV_APS_LINK_KEY_TABLE).await? else {
        return Ok(None);
    };
    Ok(Some(Tables {
        addresses,
        trust_center,
        key_data,
        links,
    }))
}
/// The structure layout a trust-center link key entry's length shows: 19 bytes packed (8051),
/// 20 aligned (ARM).
fn layout(trust_size: usize) -> Result<Layout> {
    match trust_size {
        19 => Ok(Layout::Packed),
        20 => Ok(Layout::Aligned),
        n => anyhow::bail!("unsupported Z-Stack trust-center link key entry length {n}"),
    }
}
fn link_size(layout: Layout) -> usize {
    match layout {
        Layout::Packed => 5,
        Layout::Aligned => 6,
    }
}
fn advanced(counter: u32) -> u32 {
    counter.saturating_add(COUNTER_MARGIN)
}
/// The highest PAN ID a temporary network takes; Zigbee PAN IDs run from 0x0000 to 0x3fff.
const TEMPORARY_PAN_LIMIT: u16 = 0x3ffe;
/// The PAN ID (1 to [`TEMPORARY_PAN_LIMIT`]) and extended PAN ID (neither 0 nor all ones) of the
/// temporary network a restore under `operation` forms, taken from the operation's ID: a resumed
/// restore, which keeps its operation, recognizes the temporary network an interrupted attempt
/// left on the radio.
fn draws(operation: uuid::Uuid) -> (u16, u64) {
    let bits = operation.as_u128();
    let extended = (bits >> 64) as u64;
    (
        (bits as u16) % TEMPORARY_PAN_LIMIT + 1,
        if extended == 0 || extended == u64::MAX {
            1
        } else {
            extended
        },
    )
}
/// The temporary network's PAN ID and extended PAN ID from the draws: a draw equal to the
/// backup's value is moved off it.
fn temporary_identity_values(backup: &Backup, pan_id: u16, extended: u64) -> (u16, u64) {
    let pan_id = if pan_id == u16::from_be_bytes(backup.pan_id.0) {
        pan_id % TEMPORARY_PAN_LIMIT + 1
    } else {
        pan_id
    };
    let extended = if extended == u64::from_be_bytes(backup.extended_pan_id.0) {
        !extended
    } else {
        extended
    };
    (pan_id, extended)
}
/// The network a restore forms before it writes `backup`'s identity, from the draws `pan_id`
/// and `extended`, moved off the backup's values; the channel is 15, or 20 for a backup on 15;
/// the key is fresh, so the temporary network never sends a frame under the backup's key.
fn temporary(backup: &Backup, pan_id: u16, extended: u64) -> Plan {
    let (pan_id, extended) = temporary_identity_values(backup, pan_id, extended);
    Plan {
        channel: if backup.channel == 15 { 20 } else { 15 },
        pan_id,
        extended_pan_id: Hex(extended.to_be_bytes()),
        network_key: Key::generate(),
    }
}
/// The identity of the temporary network a restore of `backup` under `operation` forms on its
/// coordinator, as an inspection reports it.
pub fn temporary_identity(backup: &Backup, operation: uuid::Uuid) -> CoordinatorIdentity {
    let (pan, extended) = draws(operation);
    let (pan_id, extended) = temporary_identity_values(backup, pan, extended);
    CoordinatorIdentity {
        coordinator_ieee: backup.coordinator_ieee.external(),
        extended_pan_id: format!("0x{}", hex::encode(extended.to_be_bytes())),
        pan_id,
    }
}

/// Writes `backup` to the blank coordinator `config` names and returns its independent readback.
/// `authorize` is checked before the first write.
/// `operation`: the restore's own operation, from which its temporary network's identity
/// follows ([`temporary_identity`]).
pub async fn write<F, Fut>(
    config: &NetworkConfig,
    backup: &Backup,
    expires: Instant,
    operation: uuid::Uuid,
    authorize: F,
) -> Result<Backup>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    backup.validate()?;
    let mut session = Session::open(config, expires).await?;
    ensure!(session.blank, "coordinator is not blank");
    ensure!(
        writable(session.product),
        "Z-Stack restore supports Z-Stack 3.x.0 and 3.0.x only"
    );
    ensure!(
        session.ieee == backup.coordinator_ieee,
        "coordinator IEEE address differs from the backup"
    );
    authorize().await?;
    let (pan, extended) = draws(operation);
    let formation = temporary(backup, pan, extended);
    session
        .create_or_verify(&formation, || async { Ok(()) })
        .await
        .context("forming the temporary network")?;
    // Z-Stack waits for the host after a reset, so the temporary network no longer runs and
    // cannot save its own information base or key over the items written below.
    session.reset().await?;
    // The record was fitted to these tables when it was reviewed. One they cannot hold (the
    // radio changed since, or its firmware reported no tables before forming) is refused before
    // anything of the network is written, never written in part: the temporary network goes
    // again, so the radio is blank for another review.
    let tables = read_tables(&session, expires)
        .await?
        .context("the formed coordinator reports no device tables")?;
    if let Err(error) = tables.capacity().and_then(|c| zstack_fits(backup, &c)) {
        session
            .erase()
            .await
            .context("erasing the temporary network")?;
        return Err(error.context("the coordinator's tables cannot hold the record"));
    }

    let mut raw = session
        .nv_read(NV_NIB)
        .await?
        .context("formed coordinator has no network information")?;
    let layout = znp_backup::nib(&raw)?.layout;
    let pan_id = u16::from_be_bytes(backup.pan_id.0);
    let mut extended = backup.extended_pan_id.0;
    extended.reverse();
    znp_backup::patch_nib(
        &mut raw,
        &znp_backup::Identity {
            channel: backup.channel,
            pan_id,
            extended_pan_id: extended,
            channel_list: backup
                .channel_mask
                .iter()
                .fold(0u32, |mask, channel| mask | 1 << channel),
            update_id: backup.nwk_update_id,
            security_level: backup.security_level,
        },
    )?;
    session.nv_write(NV_NIB, &raw).await?;
    // The formation's start restored the configuration items to their defaults, EXTADDR among
    // them: Z-Stack 3.x.0 on a CC2674P10 answered with its factory address after it (SLZB-Ultima3,
    // 2026-10-14), so the coordinator address is written again, as zigbee-herdsman's restore
    // writes it after forming (4320ae9, MIT, `adapter-backup.ts`).
    let mut address = backup.coordinator_ieee.0;
    address.reverse();
    session.nv_write(NV_EXTADDR, &address).await?;
    // The configuration items keep the identity a formation would use, as after a creation.
    for (id, value) in [
        (NV_PANID, pan_id.to_le_bytes().to_vec()),
        (NV_EXTENDED_PAN_ID, extended.to_vec()),
        (NV_APS_USE_EXT_PANID, extended.to_vec()),
        (NV_CHANLIST, (1u32 << backup.channel).to_le_bytes().to_vec()),
    ] {
        session.nv_write(id, &value).await?;
    }
    session
        .nv_write(NV_PRECFGKEY, backup.network_key.key.bytes())
        .await?;
    let mut key = vec![backup.network_key.sequence_number];
    key.extend(backup.network_key.key.bytes());
    for id in [NV_ACTIVE_KEY_INFO, NV_ALTERNATE_KEY_INFO] {
        session.nv_write(id, &key).await?;
    }
    age::secrecy::zeroize::Zeroize::zeroize(&mut key);
    let seed = backup
        .stack_specific
        .zstack
        .as_ref()
        .and_then(|z| z.tclk_seed.as_ref());
    if let Some(seed) = seed {
        session.nv_write(NV_TCLK_SEED, seed.bytes()).await?;
    }
    // Security material entries of the temporary network become the backup's.
    let mut formed = formation.extended_pan_id.0;
    formed.reverse();
    let networks = [extended, formed];
    let seed = seed.map(Key::bytes);
    if session.product == LEGACY_TABLES {
        write_legacy_tables(&session, backup, (layout, tables), networks, seed, expires).await?;
    } else {
        write_tables(&session, backup, (layout, tables), networks, seed, expires).await?;
    }

    // Z-Stack reads its tables from NV when it starts.
    session.reset().await?;
    drop(session);
    let (actual, _) = znp_backup::capture_stopped(config, &backup.identity(), expires).await?;
    ensure!(
        crate::backup_radio::restored_matches(backup, &actual),
        "restored coordinator readback differs from the backup"
    );
    Ok(actual)
}

/// Z-Stack 3.0.x: the address manager is one item of entries; trust-center, APS key data and
/// security material entries are one item each from fixed starts, filled from the first.
async fn write_legacy_tables(
    session: &Session,
    backup: &Backup,
    (layout, tables): (Layout, Tables),
    networks: [[u8; 8]; 2],
    seed: Option<&[u8; 16]>,
    expires: Instant,
) -> Result<()> {
    let mut r = Reader::new(session.link(), expires);
    let size = znp_backup::address_length(layout);
    let Addresses::Legacy(mut addresses) = tables.addresses else {
        anyhow::bail!("coordinator has no address manager item");
    };
    ensure!(
        addresses.len().is_multiple_of(size) && backup.devices.len() <= addresses.len() / size,
        "the coordinator's address manager table cannot hold the backup's devices"
    );
    let ((trust_center, trust_size), (key_data, key_size), mut links) =
        (tables.trust_center, tables.key_data, tables.links);
    let link_size = link_size(layout);
    ensure!(
        links.len() >= 2 && (links.len() - 2).is_multiple_of(link_size),
        "invalid Z-Stack link key table"
    );
    let link_slots = (links.len() - 2) / link_size;
    let (mut derived, mut stored) = (0u16, 0u16);
    for (index, device) in backup.devices.iter().enumerate() {
        let mut ieee = device.ieee_address.0;
        ieee.reverse();
        let mut user = if device.is_child { USER_ASSOC } else { 0 };
        if let Some(link) = &device.link_key {
            user |= USER_SECURITY;
            let tx = advanced(link.tx_counter);
            if let Some(shift) = seed.and_then(|seed| shift(seed, link.key.bytes(), &ieee)) {
                ensure!(
                    derived < trust_center,
                    "the coordinator's trust-center table cannot hold the backup's keys"
                );
                let mut entry = tx.to_le_bytes().to_vec();
                entry.extend(link.rx_counter.to_le_bytes());
                entry.extend(ieee);
                entry.extend([VERIFIED, 0, shift]);
                entry.resize(trust_size, 0);
                session.nv_write(NV_TCLK_START + derived, &entry).await?;
                derived += 1;
            } else {
                ensure!(
                    stored < key_data && usize::from(stored) < link_slots,
                    "the coordinator's APS key tables cannot hold the backup's keys"
                );
                let mut entry = link.key.bytes().to_vec();
                entry.extend(tx.to_le_bytes());
                entry.extend(link.rx_counter.to_le_bytes());
                entry.resize(key_size, 0);
                session
                    .nv_write(NV_APS_KEY_DATA_START + stored, &entry)
                    .await?;
                age::secrecy::zeroize::Zeroize::zeroize(&mut entry);
                let at = 2 + usize::from(stored) * link_size;
                links[at..at + 2].copy_from_slice(&(index as u16).to_le_bytes());
                // A Z-Stack 3.0.x link key entry names its key's NV item.
                links[at + 2..at + 4]
                    .copy_from_slice(&(NV_APS_KEY_DATA_START + stored).to_le_bytes());
                links[at + 4] = AUTHENTICATED;
                stored += 1;
            }
        } else if user == 0 {
            // Keeps a routed device's entry occupied; it has no key material of its own.
            user = USER_SECURITY;
        }
        let nwk = device
            .nwk_address
            .map_or(0xfffe, |address| u16::from_be_bytes(address.0));
        let entry = &mut addresses[index * size..(index + 1) * size];
        entry[0] = user;
        let at = match layout {
            Layout::Packed => 1,
            Layout::Aligned => {
                entry[1] = 0xff;
                2
            }
        };
        entry[at..at + 2].copy_from_slice(&nwk.to_le_bytes());
        entry[at + 2..at + 10].copy_from_slice(&ieee);
    }
    session.nv_write(NV_ADDRMGR, &addresses).await?;
    if stored > 0 {
        links[..2].copy_from_slice(&stored.to_le_bytes());
        session.nv_write(NV_APS_LINK_KEY_TABLE, &links).await?;
    }

    let (materials, material_size) = r
        .legacy_count(NV_SEC_MATERIAL_START, LEGACY_SEC_MATERIAL)
        .await?;
    ensure!(
        materials >= 2 && material_size == 12,
        "invalid Z-Stack security material table"
    );
    let counter = advanced(backup.network_key.frame_counter);
    let [extended, _] = networks;
    // Every entry for the network or the temporary network, and the generic last entry, get
    // the restored counter.
    let mut targets = vec![];
    for item in 0..materials - 1 {
        let row = r
            .item(NV_SEC_MATERIAL_START + item)
            .await?
            .context("Z-Stack table changed during the restore")?;
        if row.len() == 12 && networks.iter().any(|pan| row[4..12] == *pan) {
            targets.push((item, extended));
        }
    }
    if targets.is_empty() {
        targets.push((0, extended));
    }
    targets.push((materials - 1, [0xff; 8]));
    for (item, pan) in targets {
        let mut entry = counter.to_le_bytes().to_vec();
        entry.extend(pan);
        session
            .nv_write(NV_SEC_MATERIAL_START + item, &entry)
            .await?;
    }
    Ok(())
}

async fn write_tables(
    session: &Session,
    backup: &Backup,
    (layout, tables): (Layout, Tables),
    networks: [[u8; 8]; 2],
    seed: Option<&[u8; 16]>,
    expires: Instant,
) -> Result<()> {
    let mut r = Reader::new(session.link(), expires);
    let Addresses::Extended {
        entries: addresses,
        size: address_size,
    } = tables.addresses
    else {
        anyhow::bail!("coordinator has no address manager table");
    };
    ensure!(
        address_size == znp_backup::address_length(layout)
            && backup.devices.len() <= usize::from(addresses),
        "the coordinator's address manager table cannot hold the backup's devices"
    );
    let ((trust_center, trust_size), (key_data, key_size), mut links) =
        (tables.trust_center, tables.key_data, tables.links);
    let link_size = link_size(layout);
    ensure!(
        links.len() >= 2 && (links.len() - 2).is_multiple_of(link_size),
        "invalid Z-Stack link key table"
    );
    let link_slots = (links.len() - 2) / link_size;

    let (mut derived, mut stored) = (0u16, 0u16);
    for (index, device) in backup.devices.iter().enumerate() {
        let mut ieee = device.ieee_address.0;
        ieee.reverse();
        let mut user = if device.is_child { USER_ASSOC } else { 0 };
        if let Some(link) = &device.link_key {
            user |= USER_SECURITY;
            let tx = advanced(link.tx_counter);
            if let Some(shift) = seed.and_then(|seed| shift(seed, link.key.bytes(), &ieee)) {
                ensure!(
                    derived < trust_center,
                    "the coordinator's trust-center table cannot hold the backup's keys"
                );
                // Z-Stack fills this table from its end.
                let mut entry = tx.to_le_bytes().to_vec();
                entry.extend(link.rx_counter.to_le_bytes());
                entry.extend(ieee);
                entry.extend([VERIFIED, 0, shift]);
                entry.resize(trust_size, 0);
                r.sub_write(EX_TCLK, trust_center - 1 - derived, &entry)
                    .await?;
                derived += 1;
            } else {
                ensure!(
                    stored < key_data && usize::from(stored) < link_slots,
                    "the coordinator's APS key tables cannot hold the backup's keys"
                );
                let mut entry = link.key.bytes().to_vec();
                entry.extend(tx.to_le_bytes());
                entry.extend(link.rx_counter.to_le_bytes());
                entry.resize(key_size, 0);
                r.sub_write(EX_APS_KEY_DATA, stored, &entry).await?;
                age::secrecy::zeroize::Zeroize::zeroize(&mut entry);
                let at = 2 + usize::from(stored) * link_size;
                links[at..at + 2].copy_from_slice(&(index as u16).to_le_bytes());
                links[at + 2..at + 4].copy_from_slice(&stored.to_le_bytes());
                links[at + 4] = AUTHENTICATED;
                stored += 1;
            }
        } else if user == 0 {
            // Keeps a routed device's entry occupied; it has no key material of its own.
            user = USER_SECURITY;
        }
        let nwk = device
            .nwk_address
            .map_or(0xfffe, |address| u16::from_be_bytes(address.0));
        let mut entry = vec![user];
        if layout == Layout::Aligned {
            entry.push(0xff);
        }
        entry.extend(nwk.to_le_bytes());
        entry.extend(ieee);
        r.sub_write(EX_ADDRMGR, index as u16, &entry).await?;
    }
    if stored > 0 {
        links[..2].copy_from_slice(&stored.to_le_bytes());
        session.nv_write(NV_APS_LINK_KEY_TABLE, &links).await?;
    }

    let (materials, material_size) = r
        .extended_size(EX_SEC_MATERIAL)
        .await?
        .context("coordinator has no security material table")?;
    ensure!(
        materials >= 2 && material_size == 12,
        "invalid Z-Stack security material table"
    );
    let counter = advanced(backup.network_key.frame_counter);
    let [extended, _] = networks;
    // Formation leaves its own entry for the temporary network, possibly beside an older one
    // for the network; each of them becomes the network's entry with the restored counter, so
    // none can send lower counters.
    let mut targets = vec![];
    for sub in 0..materials - 1 {
        let row = r
            .sub_read(EX_SEC_MATERIAL, sub, material_size)
            .await?
            .context("Z-Stack table changed during the restore")?;
        if networks.iter().any(|pan| row[4..12] == *pan) {
            targets.push(sub);
        }
    }
    if targets.is_empty() {
        targets.push(0);
    }
    for (sub, pan) in targets
        .into_iter()
        .map(|sub| (sub, extended))
        .chain([(materials - 1, [0xff; 8])])
    {
        let mut entry = counter.to_le_bytes().to_vec();
        entry.extend(pan);
        r.sub_write(EX_SEC_MATERIAL, sub, &entry).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_shifts_are_recovered_only_for_seed_derived_keys() {
        let seed: [u8; 16] = std::array::from_fn(|i| (i * 7) as u8);
        let ieee = [1, 2, 3, 4, 5, 6, 7, 8];
        let key = znp_backup::derive(&seed, 9, &ieee);
        assert_eq!(shift(&seed, &key, &ieee), Some(9));
        assert_eq!(shift(&seed, &[0x5a; 16], &ieee), None);
        assert_eq!(advanced(u32::MAX - 1), u32::MAX);
        assert_eq!(advanced(10), 2_510);
    }

    fn backup(channel: u8, pan_id: &str, extended_pan_id: &str) -> Backup {
        let value = serde_json::json!({
            "metadata": {"format": "zigpy/open-coordinator-backup", "version": 1,
                "source": "zeesm@test"},
            "coordinator_ieee": "00124b0012345678", "pan_id": pan_id,
            "extended_pan_id": extended_pan_id, "nwk_update_id": 0, "security_level": 5,
            "channel": channel, "channel_mask": [channel],
            "network_key": {"key": "11111111111111111111111111111111", "sequence_number": 0,
                "frame_counter": 4000},
            "devices": []
        });
        Backup::from_bytes(&serde_json::to_vec(&value).unwrap()).unwrap()
    }

    /// A resumed restore recognizes the temporary network an interrupted attempt formed: its
    /// identity follows from the restore's operation, is the one the writer forms, and differs
    /// between operations; one whose draws are the backup's values is moved off them.
    #[test]
    fn the_temporary_network_follows_from_the_restore_operation() {
        let b = backup(20, "0bcd", "00124b00c0ffee01");
        let operation = uuid::Uuid::from_u128(0x5a5a_5a5a_5a5a_5a5a_0000_0000_0000_1234);
        let identity = temporary_identity(&b, operation);
        let (pan, extended) = draws(operation);
        let plan = temporary(&b, pan, extended);
        assert_eq!(identity.pan_id, plan.pan_id);
        assert_eq!(identity.pan_id, 0x1234 % TEMPORARY_PAN_LIMIT + 1);
        assert_eq!(identity.extended_pan_id, "0x5a5a5a5a5a5a5a5a");
        assert_eq!(identity.coordinator_ieee, b.coordinator_ieee.external());
        assert_eq!(identity, temporary_identity(&b, operation));
        assert_ne!(
            identity,
            temporary_identity(&b, uuid::Uuid::from_u128(operation.as_u128() + 1))
        );
        // Draws equal to the backup's own PAN ID and extended PAN ID are moved off them.
        let own = uuid::Uuid::from_u128(0x0012_4b00_c0ff_ee01_0000_0000_0000_0bcc);
        assert_eq!(draws(own), (0x0bcd, 0x0012_4b00_c0ff_ee01));
        let moved = temporary_identity(&b, own);
        assert_ne!(moved.pan_id, 0x0bcd);
        assert_ne!(moved.extended_pan_id, "0x00124b00c0ffee01");
        // An all-zero or all-ones extended PAN ID is never formed.
        assert_eq!(draws(uuid::Uuid::from_u128(5)).1, 1);
        assert_eq!(draws(uuid::Uuid::from_u128(u128::MAX)).1, 1);
    }
    #[test]
    fn the_temporary_network_never_takes_the_backups_channel_pan_or_key() {
        for channel in [11, 15, 20, 25, 26] {
            let b = backup(channel, "2b1d", "00124b00c0ffee01");
            // Draws equal to the backup's identifiers are moved off them.
            let plan = temporary(&b, 0x2b1d, 0x0012_4b00_c0ff_ee01);
            assert_ne!(plan.channel, channel);
            assert_ne!(plan.pan_id, 0x2b1d);
            assert_ne!(plan.extended_pan_id, b.extended_pan_id);
            assert!(!plan.network_key.same(&b.network_key.key));
            plan.validate().unwrap();
        }
        let b = backup(15, "3ffe", "0000000000000001");
        let plan = temporary(&b, 0x3ffe, 1);
        assert_eq!(plan.channel, 20);
        assert_eq!(plan.pan_id, 1, "the highest draw wraps to the lowest");
        assert_eq!(plan.extended_pan_id, Hex((!1u64).to_be_bytes()));
        plan.validate().unwrap();
        // Other draws are kept.
        let plan = temporary(&b, 0x0bcd, 7);
        assert_eq!(
            (plan.channel, plan.pan_id, plan.extended_pan_id),
            (20, 0x0bcd, Hex(7u64.to_be_bytes()))
        );
        let plan = temporary(&backup(20, "0bcd", "0000000000000007"), 0x0bcd, 7);
        assert_eq!(
            (plan.channel, plan.pan_id, plan.extended_pan_id),
            (15, 0x0bce, Hex((!7u64).to_be_bytes()))
        );
    }
}
