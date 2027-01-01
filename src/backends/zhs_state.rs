//! Durable ZigbeeHostStack network state: one private file per logical network.
//!
//! The file holds the network key, the Trust Center link keys, the outgoing-counter
//! reservation, the last frame counter accepted from each device and the radio co-processor
//! the network was moved to. It is written atomically with owner-only permissions in an
//! owner-only directory and is never part of public views or diagnostics.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::OnceLock,
};
use uuid::Uuid;
use zigbee_host_stack::{
    ChannelChange, Device, KeyUpdate, Network, PanChange, PreviousKey, State, Unaddressed,
};

static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
const BYTES: u64 = 256 * 1024;
/// The version this build writes. Version 1 files (before end-device timeouts, PAN identifier
/// changes, network key updates and the running mark) are read as version 2 without them,
/// version 2 files (before Zigbee Direct Virtual Devices) as version 3 without any, version 3
/// files (before APS frame counters) as version 4 without any, and version 4 files (before
/// devices held without their network address) as version 5 without any.
const VERSION: u32 = 5;

/// Set once at startup to `<data_dir>/zhs`.
pub fn set_directory(path: PathBuf) {
    let _ = DIRECTORY.set(path);
}
pub fn path(network: Uuid) -> Result<PathBuf> {
    Ok(DIRECTORY
        .get()
        .context("host stack state directory is not configured")?
        .join(format!("{network}.json")))
}

/// A network's durable record: the engine state and the radio co-processor that serves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub state: State,
    /// The hardware address of the radio co-processor the network was explicitly moved to;
    /// none while it runs on the radio whose address it took as its own. The network keeps
    /// its coordinator address on any radio: the host writes it as the radio's MAC address.
    pub radio: Option<u64>,
}
impl Record {
    /// The hardware address of the radio co-processor this network accepts.
    pub fn radio(&self) -> u64 {
        self.radio.unwrap_or(self.state.network.ieee)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    ieee: String,
    channel: u8,
    pan_id: u16,
    extended_pan_id: String,
    network_key: String,
    key_sequence: u8,
    tc_link_key: String,
    update_id: u8,
    counter_reserved: u32,
    /// The APS counter a restart starts from.
    #[serde(default)]
    aps_next: u8,
    devices: Vec<StoredDevice>,
    /// The last NWK frame counter accepted from each listed device, by IEEE address.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    incoming: BTreeMap<String, u32>,
    /// A channel change whose announcements may have started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel_change: Option<StoredChannelChange>,
    /// The radio co-processor the network was moved to, when it is not the original one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    radio: Option<String>,
    /// Version 2: a PAN identifier change whose announcements may have started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pan_change: Option<StoredPanChange>,
    /// Version 2: a network key update recorded before the new key left the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key_update: Option<StoredKeyUpdate>,
    /// Version 2: the network key the active one replaced, still accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_key: Option<StoredPreviousKey>,
    /// Version 2: written by a running engine; an orderly stop writes false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    running: Option<bool>,
    /// Version 4: the last APS frame counter accepted from each listed device under its link
    /// key, by IEEE address.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    aps_incoming: BTreeMap<String, u32>,
    /// Version 5: devices moved here from a radio that did not record their network address;
    /// each takes the address it is next heard from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unaddressed: Vec<StoredUnaddressed>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredUnaddressed {
    ieee: String,
    capability: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    link_key: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    negotiated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredChannelChange {
    channel: u8,
    update_id: u8,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredPanChange {
    pan_id: u16,
    update_id: u8,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredKeyUpdate {
    key: String,
    sequence: u8,
    switching: bool,
    /// NWK frame counters accepted under the new key, by IEEE address.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    incoming: BTreeMap<String, u32>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredPreviousKey {
    key: String,
    sequence: u8,
    /// NWK frame counters accepted under the previous key, by IEEE address.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    incoming: BTreeMap<String, u32>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredDevice {
    ieee: String,
    short: u16,
    capability: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    link_key: Option<String>,
    /// The link key came from Zigbee 4.0 key negotiation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    negotiated: bool,
    /// The device's Zigbee 4.0 authentication token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    /// The coordinator is the device's parent. Older files did not record it; their devices
    /// count as children, as the engine then treated every device.
    #[serde(default = "child")]
    child: bool,
    /// Version 2: the End Device Timeout Request value of an end-device child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout: Option<u8>,
    /// Version 3: a Zigbee Direct Virtual Device, which never receives the network key.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    virtual_device: bool,
}
fn child() -> bool {
    true
}
fn text(value: u64) -> String {
    format!("0x{value:016x}")
}
fn ieee(text: &str) -> Result<u64> {
    ensure!(
        text.len() == 18 && text.starts_with("0x"),
        "invalid IEEE address"
    );
    Ok(u64::from_str_radix(&text[2..], 16)?)
}
fn key(text: &str) -> Result<[u8; 16]> {
    let bytes = hex::decode(text)?;
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid key length"))
}

/// Frame counters by IEEE address, as text.
fn counters(map: &BTreeMap<u64, u32>) -> BTreeMap<String, u32> {
    map.iter()
        .map(|(device, counter)| (text(*device), *counter))
        .collect()
}
/// Frame counters read back; only devices the network lists may have one.
fn known_counters(
    stored: &BTreeMap<String, u32>,
    devices: &[Device],
) -> Result<BTreeMap<u64, u32>> {
    let mut counters = BTreeMap::new();
    for (device, counter) in stored {
        let address = ieee(device)?;
        // Freshness is kept for joined devices only.
        ensure!(
            devices.iter().any(|d| d.ieee == address),
            "host stack frame counter for an unknown device"
        );
        counters.insert(address, *counter);
    }
    Ok(counters)
}

pub fn encode(record: &Record) -> Result<Vec<u8>> {
    let state = &record.state;
    let n = &state.network;
    Ok(serde_json::to_vec(&Stored {
        version: VERSION,
        ieee: text(n.ieee),
        channel: n.channel,
        pan_id: n.pan_id,
        extended_pan_id: text(n.extended_pan_id),
        network_key: hex::encode(n.network_key),
        key_sequence: n.key_sequence,
        tc_link_key: hex::encode(n.tc_link_key),
        update_id: n.update_id,
        counter_reserved: state.counter_reserved,
        aps_next: state.aps_next,
        devices: state
            .devices
            .iter()
            .map(|d| StoredDevice {
                ieee: text(d.ieee),
                short: d.short,
                capability: d.capability,
                link_key: d.link_key.map(hex::encode),
                negotiated: d.negotiated,
                token: d.token.map(hex::encode),
                child: d.child,
                timeout: d.timeout,
                virtual_device: d.virtual_device,
            })
            .collect(),
        incoming: counters(&state.incoming),
        channel_change: state.channel_change.map(|c| StoredChannelChange {
            channel: c.channel,
            update_id: c.update_id,
        }),
        radio: record.radio.map(text),
        pan_change: state.pan_change.map(|c| StoredPanChange {
            pan_id: c.pan_id,
            update_id: c.update_id,
        }),
        key_update: state.key_update.as_ref().map(|u| StoredKeyUpdate {
            key: hex::encode(u.key),
            sequence: u.sequence,
            switching: u.switching,
            incoming: counters(&u.incoming),
        }),
        previous_key: state.previous_key.as_ref().map(|p| StoredPreviousKey {
            key: hex::encode(p.key),
            sequence: p.sequence,
            incoming: counters(&p.incoming),
        }),
        running: Some(state.running),
        aps_incoming: counters(&state.aps_incoming),
        unaddressed: state
            .unaddressed
            .iter()
            .map(|u| StoredUnaddressed {
                ieee: text(u.ieee),
                capability: u.capability,
                link_key: u.link_key.map(hex::encode),
                negotiated: u.negotiated,
                token: u.token.map(hex::encode),
            })
            .collect(),
    })?)
}
pub fn decode(bytes: &[u8], limit: usize) -> Result<Record> {
    let stored: Stored = serde_json::from_slice(bytes).context("host stack state is not valid")?;
    // Versions before 5 held no device without its address.
    ensure!(
        stored.version >= VERSION || stored.unaddressed.is_empty(),
        "host stack state version {} with devices held without their address",
        stored.version
    );
    match stored.version {
        // Version 1 had none of the version 2 fields; a file that names one is inconsistent.
        1 => ensure!(
            stored.pan_change.is_none()
                && stored.key_update.is_none()
                && stored.previous_key.is_none()
                && stored.running.is_none()
                && stored.aps_incoming.is_empty()
                && stored
                    .devices
                    .iter()
                    .all(|d| d.timeout.is_none() && !d.virtual_device),
            "host stack state version 1 with version 2 fields"
        ),
        // Version 2 had no virtual devices.
        2 => ensure!(
            stored.running.is_some()
                && stored.aps_incoming.is_empty()
                && stored.devices.iter().all(|d| !d.virtual_device),
            "host stack state version 2 without its running mark or with a virtual device"
        ),
        // Version 3 had no APS frame counters.
        3 => ensure!(
            stored.running.is_some() && stored.aps_incoming.is_empty(),
            "host stack state version 3 without its running mark or with APS frame counters"
        ),
        4 | VERSION => ensure!(
            stored.running.is_some(),
            "host stack state without its running mark"
        ),
        _ => bail!("unsupported host stack state version"),
    }
    ensure!(
        (11..=26).contains(&stored.channel) && stored.pan_id != 0xffff,
        "invalid host stack network parameters"
    );
    // A device held without its address counts against the limit like any other.
    ensure!(
        stored.devices.len() + stored.unaddressed.len() <= limit,
        "host stack state exceeds the device limit"
    );
    let mut devices = Vec::with_capacity(stored.devices.len());
    for d in &stored.devices {
        ensure!((1..0xfff8).contains(&d.short), "invalid device address");
        let address = ieee(&d.ieee)?;
        ensure!(
            devices.iter().all(|known: &Device| known.ieee != address),
            "duplicate host stack device"
        );
        let device = Device {
            ieee: address,
            short: d.short,
            capability: d.capability,
            link_key: d.link_key.as_deref().map(key).transpose()?,
            negotiated: d.negotiated,
            token: d.token.as_deref().map(key).transpose()?,
            child: d.child,
            timeout: d.timeout,
            virtual_device: d.virtual_device,
        };
        // Only end-device children of the coordinator negotiate a timeout.
        ensure!(
            device
                .timeout
                .is_none_or(|t| t <= 14 && device.child && !device.router()),
            "invalid host stack end-device timeout"
        );
        devices.push(device);
    }
    let mut unaddressed = Vec::with_capacity(stored.unaddressed.len());
    for u in &stored.unaddressed {
        let address = ieee(&u.ieee)?;
        // One record per device, in either list.
        ensure!(
            devices.iter().all(|d| d.ieee != address)
                && unaddressed
                    .iter()
                    .all(|held: &Unaddressed| held.ieee != address),
            "duplicate host stack device"
        );
        unaddressed.push(Unaddressed {
            ieee: address,
            capability: u.capability,
            link_key: u.link_key.as_deref().map(key).transpose()?,
            negotiated: u.negotiated,
            token: u.token.as_deref().map(key).transpose()?,
        });
    }
    // Frame counters belong to devices with an address: a held device has sent nothing yet.
    let incoming = known_counters(&stored.incoming, &devices)?;
    let aps_incoming = known_counters(&stored.aps_incoming, &devices)?;
    let network = Network {
        ieee: ieee(&stored.ieee)?,
        channel: stored.channel,
        pan_id: stored.pan_id,
        extended_pan_id: ieee(&stored.extended_pan_id)?,
        network_key: key(&stored.network_key)?,
        key_sequence: stored.key_sequence,
        tc_link_key: key(&stored.tc_link_key)?,
        update_id: stored.update_id,
    };
    ensure!(
        ![0, u64::MAX].contains(&network.ieee) && ![0, u64::MAX].contains(&network.extended_pan_id),
        "invalid host stack identity"
    );
    let channel_change = match stored.channel_change {
        Some(c) => {
            ensure!(
                (11..=26).contains(&c.channel) && c.channel != network.channel,
                "invalid host stack channel change"
            );
            Some(ChannelChange {
                channel: c.channel,
                update_id: c.update_id,
            })
        }
        None => None,
    };
    let radio = stored.radio.as_deref().map(ieee).transpose()?;
    ensure!(
        radio.is_none_or(|r| ![0, u64::MAX, network.ieee].contains(&r)),
        "invalid host stack radio"
    );
    let pan_change = stored.pan_change.map(|c| PanChange {
        pan_id: c.pan_id,
        update_id: c.update_id,
    });
    ensure!(
        pan_change.is_none_or(|c| c.pan_id != network.pan_id && c.pan_id != 0xffff),
        "invalid host stack PAN identifier change"
    );
    let key_update = match &stored.key_update {
        Some(u) => {
            let update = KeyUpdate {
                key: key(&u.key)?,
                sequence: u.sequence,
                switching: u.switching,
                incoming: known_counters(&u.incoming, &devices)?,
            };
            // The next key follows the active one.
            ensure!(
                update.key != network.network_key
                    && update.sequence == network.key_sequence.wrapping_add(1),
                "invalid host stack network key update"
            );
            Some(update)
        }
        None => None,
    };
    let previous_key = match &stored.previous_key {
        Some(p) => {
            let previous = PreviousKey {
                key: key(&p.key)?,
                sequence: p.sequence,
                incoming: known_counters(&p.incoming, &devices)?,
            };
            // The previous key preceded the active one.
            ensure!(
                previous.key != network.network_key
                    && previous.sequence == network.key_sequence.wrapping_sub(1),
                "invalid host stack previous network key"
            );
            Some(previous)
        }
        None => None,
    };
    // The engine runs one change of the network at a time, and starts no key update while
    // the previous key is still accepted.
    ensure!(
        [
            channel_change.is_some(),
            pan_change.is_some(),
            key_update.is_some()
        ]
        .into_iter()
        .filter(|c| *c)
        .count()
            <= 1
            && !(key_update.is_some() && previous_key.is_some()),
        "host stack state records more than one network change"
    );
    Ok(Record {
        state: State {
            network,
            counter_reserved: stored.counter_reserved,
            aps_next: stored.aps_next,
            devices,
            unaddressed,
            incoming,
            aps_incoming,
            channel_change,
            pan_change,
            key_update,
            previous_key,
            // Version 1 files predate the mark; they count as written by a stopped engine.
            running: stored.running.unwrap_or(false),
        },
        radio,
    })
}

/// Read the record; `None` means the network has not been created on this host. A file that
/// cannot be read or decoded is an error, never an absent network.
pub fn read(path: &Path, limit: usize) -> Result<Option<Record>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    let file = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file(),
        "host stack state must be a regular file"
    );
    if metadata.len() > BYTES {
        bail!("host stack state exceeds 256 KiB");
    }
    // The file holds the network and link keys: keep it owner-only.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(file, BYTES), &mut bytes)?;
    decode(&bytes, limit).map(Some)
}
/// Remove a network's state (after the user confirmed erasing it, with the network, or once the
/// network moved to a radio that holds it itself); absence is success. The keys are overwritten
/// with zeros and synced before the file is unlinked, so they do not stay in its blocks.
pub fn remove(path: &Path) -> Result<()> {
    for file in [path.with_extension("json.tmp"), path.to_owned()] {
        overwrite(&file)?;
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    // Only Unix opens a directory as a file to sync the removal (see `write`).
    #[cfg(unix)]
    if let Some(directory) = path.parent()
        && directory.exists()
    {
        std::fs::File::open(directory)?.sync_all()?;
    }
    Ok(())
}
/// Overwrites a state file's bytes (at most the largest record the writer writes) with zeros
/// and syncs them; absence is success.
fn overwrite(file: &Path) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        libc::O_NOFOLLOW | libc::O_NONBLOCK,
    );
    let mut handle = match options.open(file) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let metadata = handle.metadata()?;
    ensure!(
        metadata.is_file(),
        "host stack state must be a regular file"
    );
    let zeros = [0u8; 4096];
    let mut left = metadata.len().min(BYTES);
    while left > 0 {
        let chunk = left.min(zeros.len() as u64);
        handle.write_all(&zeros[..chunk as usize])?;
        left -= chunk;
    }
    handle.sync_all()?;
    Ok(())
}
/// Remove a temporary file an interrupted write left behind. The rename is the commit point,
/// so the stored file is authoritative and the leftover holds keys that must not linger.
pub fn discard_incomplete(path: &Path) -> Result<()> {
    match std::fs::remove_file(path.with_extension("json.tmp")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}
/// The owner-only state directory; a looser existing one is made owner-only.
fn directory(path: &Path) -> Result<&Path> {
    let directory = path.parent().context("state path has no directory")?;
    if !directory.exists() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(directory)?;
    }
    let metadata = std::fs::symlink_metadata(directory)?;
    ensure!(
        metadata.is_dir(),
        "host stack state directory must be a directory"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(directory)
}
/// Write through a synced owner-only temporary file renamed into place.
pub fn write(path: &Path, record: &Record) -> Result<()> {
    use std::io::Write;
    let bytes = encode(record)?;
    ensure!(
        bytes.len() as u64 <= BYTES,
        "host stack state exceeds 256 KiB"
    );
    let directory = directory(path)?;
    let temporary = path.with_extension("json.tmp");
    // A new owner-only file each time: a leftover (or a planted link) never lends its mode.
    discard_incomplete(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(&temporary)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary, path)?;
    // Only Unix opens a directory as a file to sync the rename; Windows refuses that open
    // (access denied) and needs no directory sync.
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        Record {
            state: State {
                network: Network {
                    ieee: 0x00124b0000000001,
                    channel: 15,
                    // Network creation may choose any PAN ID but the broadcast one.
                    pan_id: 0xfffe,
                    extended_pan_id: 0xdddddddddddddddd,
                    network_key: [9; 16],
                    key_sequence: 0,
                    tc_link_key: *b"ZigBeeAlliance09",
                    update_id: 0,
                },
                counter_reserved: 8192,
                aps_next: 200,
                devices: vec![Device {
                    ieee: 0x00124b00aabbccdd,
                    short: 0x4f21,
                    capability: 0x8e,
                    link_key: Some([3; 16]),
                    negotiated: true,
                    token: Some([4; 16]),
                    child: false,
                    timeout: None,
                    virtual_device: false,
                }],
                incoming: BTreeMap::from([(0x00124b00aabbccdd, 77)]),
                unaddressed: vec![],
                aps_incoming: BTreeMap::from([(0x00124b00aabbccdd, 31)]),
                channel_change: Some(ChannelChange {
                    channel: 20,
                    update_id: 1,
                }),
                pan_change: None,
                key_update: None,
                previous_key: None,
                running: true,
            },
            radio: Some(0x00124b00000000ff),
        }
    }
    /// A record with a sleeping child that negotiated its timeout, a PAN identifier change
    /// and the previous network key still accepted.
    fn changing() -> Record {
        let mut record = record();
        let state = &mut record.state;
        state.channel_change = None;
        state.devices.push(Device {
            ieee: 0x00124b0011223344,
            short: 0x1234,
            capability: 0x80,
            link_key: None,
            negotiated: false,
            token: None,
            child: true,
            timeout: Some(3),
            virtual_device: false,
        });
        state.pan_change = Some(PanChange {
            pan_id: 0x0123,
            update_id: 1,
        });
        state.network.key_sequence = 1;
        state.previous_key = Some(PreviousKey {
            key: [8; 16],
            sequence: 0,
            incoming: BTreeMap::from([(0x00124b0011223344, 12)]),
        });
        record
    }
    fn edited_from(record: &Record, change: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
        let mut value: serde_json::Value =
            serde_json::from_slice(&encode(record).unwrap()).unwrap();
        change(&mut value);
        serde_json::to_vec(&value).unwrap()
    }

    #[test]
    fn version_4_records_round_trip_and_older_files_are_migrated() {
        let with_aps = changing();
        let bytes = encode(&with_aps).unwrap();
        assert_eq!(decode(&bytes, 10).unwrap(), with_aps);
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["version"], 5);
        assert_eq!(value["aps_incoming"]["0x00124b00aabbccdd"], 31);
        // A version 3 file reads without APS frame counters; one that names one is
        // inconsistent, and an APS counter of a device that is not listed is refused.
        let mut changed = with_aps.clone();
        changed.state.aps_incoming.clear();
        let version_3 = edited_from(&changed, |v| v["version"] = 3.into());
        assert_eq!(decode(&version_3, 10).unwrap(), changed);
        assert!(decode(&edited_from(&with_aps, |v| v["version"] = 3.into()), 10).is_err());
        assert!(
            decode(
                &edited_from(&with_aps, |v| v["aps_incoming"]["0x00124b0000000bad"] =
                    1.into()),
                10
            )
            .is_err()
        );
        let bytes = encode(&changed).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(value.get("aps_incoming").is_none());
        assert_eq!(value["running"], true);
        // Only a virtual device names the mark.
        assert!(value["devices"][0].get("virtual_device").is_none());
        let mut with_virtual = changed.clone();
        with_virtual.state.devices[0].virtual_device = true;
        let bytes = encode(&with_virtual).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["devices"][0]["virtual_device"], true);
        assert_eq!(decode(&bytes, 10).unwrap(), with_virtual);
        // A version 2 file reads without virtual devices; one that names one is inconsistent.
        let version_2 = edited_from(&changed, |v| v["version"] = 2.into());
        assert_eq!(decode(&version_2, 10).unwrap(), changed);
        assert!(decode(&edited_from(&with_virtual, |v| v["version"] = 2.into()), 10).is_err());
        assert_eq!(value["devices"][1]["timeout"], 3);
        assert_eq!(value["pan_change"]["pan_id"], 0x0123);
        assert_eq!(value["previous_key"]["sequence"], 0);
        // A key update in progress, with a counter heard under the new key.
        let mut update = changed.clone();
        update.state.pan_change = None;
        update.state.previous_key = None;
        update.state.key_update = Some(KeyUpdate {
            key: [5; 16],
            sequence: 2,
            switching: true,
            incoming: BTreeMap::from([(0x00124b0011223344, 4)]),
        });
        assert_eq!(decode(&encode(&update).unwrap(), 10).unwrap(), update);
        // A version 1 file as earlier builds wrote it reads with none of the new fields, as
        // written by a stopped engine, and is written back as version 5.
        let mut older = record();
        older.state.running = false;
        older.state.aps_incoming.clear();
        let version_1 = edited_from(&older, |v| {
            v["version"] = 1.into();
            v.as_object_mut().unwrap().remove("running");
        });
        let migrated = decode(&version_1, 10).unwrap();
        assert_eq!(migrated, older);
        let rewritten: serde_json::Value =
            serde_json::from_slice(&encode(&migrated).unwrap()).unwrap();
        assert_eq!(rewritten["version"], 5);
        assert_eq!(rewritten["running"], false);
        // A version 1 file naming a version 2 field, a version 2 file without its running
        // mark and an unknown version are refused.
        let mut quiet = older.clone();
        quiet.state.channel_change = None;
        let version_1_with = |field: &str, value: serde_json::Value| {
            edited_from(&quiet, |v| {
                v["version"] = 1.into();
                v.as_object_mut().unwrap().remove("running");
                v[field] = value;
            })
        };
        // The same file without the version 2 field is a valid version 1 file.
        assert!(
            decode(
                &edited_from(&quiet, |v| {
                    v["version"] = 1.into();
                    v.as_object_mut().unwrap().remove("running");
                }),
                10
            )
            .is_ok()
        );
        assert!(decode(&version_1_with("running", false.into()), 10).is_err());
        assert!(
            decode(
                &version_1_with(
                    "pan_change",
                    serde_json::json!({"pan_id":0x0123,"update_id":1})
                ),
                10
            )
            .is_err()
        );
        assert!(
            decode(
                &edited_from(&older, |v| {
                    v["version"] = 1.into();
                    v.as_object_mut().unwrap().remove("running");
                    v["devices"][0]["timeout"] = 1.into();
                }),
                10
            )
            .is_err()
        );
        assert!(
            decode(
                &edited_from(&older, |v| {
                    v.as_object_mut().unwrap().remove("running");
                }),
                10
            )
            .is_err()
        );
        assert!(decode(&edited_from(&older, |v| v["version"] = 6.into()), 10).is_err());
    }

    /// The record with a router held without its address: moved here from a radio that did
    /// not record it, with its own link key.
    fn holding() -> Record {
        let mut record = record();
        record.state.unaddressed = vec![Unaddressed {
            ieee: 0x00124b00eeff0011,
            capability: 0x8e,
            link_key: Some([6; 16]),
            negotiated: false,
            token: None,
        }];
        record
    }

    #[test]
    fn devices_held_without_their_address_are_kept_counted_and_checked() {
        let held = holding();
        let bytes = encode(&held).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["version"], 5);
        assert_eq!(value["unaddressed"][0]["ieee"], "0x00124b00eeff0011");
        assert_eq!(value["unaddressed"][0]["link_key"], hex::encode([6u8; 16]));
        assert_eq!(decode(&bytes, 10).unwrap(), held);
        // A held device counts against the device limit like a device with its address.
        assert_eq!(decode(&bytes, 2).unwrap(), held);
        assert!(decode(&bytes, 1).is_err());
        // Earlier versions held none; a version 4 file without them still reads.
        assert!(decode(&edited_from(&held, |v| v["version"] = 4.into()), 10).is_err());
        assert_eq!(
            decode(&edited_from(&record(), |v| v["version"] = 4.into()), 10).unwrap(),
            record()
        );
        let refused = |change: &dyn Fn(&mut serde_json::Value)| {
            decode(&edited_from(&held, change), 10).is_err()
        };
        // One record per device across both lists.
        assert!(refused(&|v| {
            v["unaddressed"][0]["ieee"] = "0x00124b00aabbccdd".into();
        }));
        assert!(refused(&|v| {
            let entry = v["unaddressed"][0].clone();
            v["unaddressed"].as_array_mut().unwrap().push(entry);
        }));
        // A held device has sent nothing yet, so it has no frame counter.
        assert!(refused(&|v| v["incoming"]["0x00124b00eeff0011"] = 3.into()));
        assert!(refused(
            &|v| v["aps_incoming"]["0x00124b00eeff0011"] = 3.into()
        ));
        // Its record has exactly its fields.
        assert!(refused(&|v| v["unaddressed"][0]["short"] = 0x1234.into()));
        assert!(refused(&|v| v["unaddressed"][0]["link_key"] = "0011".into()));
    }

    #[test]
    fn contradictory_timeouts_key_updates_and_changes_are_refused() {
        let record = changing();
        assert!(decode(&edited_from(&record, |_| {}), 10).is_ok());
        let refused = |change: &dyn Fn(&mut serde_json::Value)| {
            decode(&edited_from(&record, change), 10).is_err()
        };
        // Timeouts belong to end-device children and go up to 14.
        assert!(refused(&|v| v["devices"][1]["timeout"] = 15.into()));
        assert!(refused(&|v| v["devices"][0]["timeout"] = 3.into()));
        assert!(refused(&|v| v["devices"][1]["child"] = false.into()));
        // The previous key preceded the active one and differs from it.
        assert!(refused(&|v| v["previous_key"]["sequence"] = 1.into()));
        assert!(refused(
            &|v| v["previous_key"]["key"] = hex::encode([9u8; 16]).into()
        ));
        assert!(refused(&|v| {
            v["previous_key"]["incoming"]["0x00124b0000000bad"] = 1.into();
        }));
        // A PAN identifier change moves somewhere else.
        assert!(refused(&|v| v["pan_change"]["pan_id"] = 0xfffe.into()));
        assert!(refused(&|v| v["pan_change"]["pan_id"] = 0xffff.into()));
        // One change of the network at a time; no key update while the previous key is kept.
        assert!(refused(&|v| {
            v["channel_change"] = serde_json::json!({"channel":20,"update_id":1});
        }));
        let update =
            serde_json::json!({"key":hex::encode([5u8; 16]),"sequence":2,"switching":false});
        let with_update = |v: &mut serde_json::Value| {
            v.as_object_mut().unwrap().remove("pan_change");
            v["key_update"] = update.clone();
        };
        assert!(refused(&with_update));
        let without_previous = |v: &mut serde_json::Value| {
            with_update(v);
            v.as_object_mut().unwrap().remove("previous_key");
        };
        assert!(!refused(&without_previous));
        // The next key follows the active one, differs from it, and counts known devices.
        assert!(refused(&|v| {
            without_previous(v);
            v["key_update"]["sequence"] = 3.into();
        }));
        assert!(refused(&|v| {
            without_previous(v);
            v["key_update"]["key"] = hex::encode([9u8; 16]).into();
        }));
        assert!(refused(&|v| {
            without_previous(v);
            v["key_update"]["incoming"] = serde_json::json!({"0x00124b0000000bad":1});
        }));
        assert!(refused(&|v| {
            without_previous(v);
            v["key_update"]["spare"] = 1.into();
        }));
    }
    fn edited(change: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
        let mut value: serde_json::Value =
            serde_json::from_slice(&encode(&record()).unwrap()).unwrap();
        change(&mut value);
        serde_json::to_vec(&value).unwrap()
    }

    #[test]
    fn state_round_trips_and_rejects_invalid_records() {
        let record = record();
        assert_eq!(decode(&encode(&record).unwrap(), 10).unwrap(), record);
        assert_eq!(record.radio(), 0x00124b00000000ff);
        assert!(decode(&encode(&record).unwrap(), 0).is_err());
        let mut broken = record.clone();
        broken.state.network.channel = 30;
        assert!(decode(&encode(&broken).unwrap(), 10).is_err());
        let mut broken = record.clone();
        broken.state.network.pan_id = 0xffff;
        assert!(decode(&encode(&broken).unwrap(), 10).is_err());
        // A file written before child records existed counts its devices as children.
        let older = String::from_utf8(encode(&record).unwrap())
            .unwrap()
            .replace(",\"child\":false", "");
        assert!(!older.contains("child"));
        assert!(decode(older.as_bytes(), 10).unwrap().state.devices[0].child);
        // A file written before freshness, channel changes and radio moves existed.
        let mut plain = record.clone();
        plain.state.incoming.clear();
        plain.state.aps_incoming.clear();
        plain.state.channel_change = None;
        plain.radio = None;
        let bytes = encode(&plain).unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(!text.contains("incoming") && !text.contains("channel_change"));
        assert!(!text.contains("radio"));
        let decoded = decode(&bytes, 10).unwrap();
        assert_eq!(decoded.radio(), plain.state.network.ieee);
        let directory = std::env::temp_dir().join(format!("zhs-state-{}", Uuid::new_v4()));
        let path = directory.join("zhs").join("n.json");
        assert!(read(&path, 10).unwrap().is_none());
        write(&path, &record).unwrap();
        assert_eq!(read(&path, 10).unwrap(), Some(record.clone()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
            // Looser modes an earlier start or another tool left are made owner-only, and a
            // leftover temporary file never lends its mode to the next write.
            let set = |p: &Path, m: u32| {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap()
            };
            set(&path, 0o644);
            set(path.parent().unwrap(), 0o755);
            assert_eq!(read(&path, 10).unwrap(), Some(record.clone()));
            assert_eq!(mode(&path), 0o600);
            std::fs::write(path.with_extension("json.tmp"), b"left over").unwrap();
            set(&path.with_extension("json.tmp"), 0o644);
            write(&path, &record).unwrap();
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
            // A link in place of the state file is refused, never followed.
            let elsewhere = directory.join("elsewhere.json");
            std::fs::rename(&path, &elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
            assert!(read(&path, 10).is_err());
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn contradictory_freshness_moves_and_radios_are_refused() {
        assert!(decode(&edited(|_| {}), 10).is_ok());
        // A counter for a device the network does not list.
        assert!(
            decode(
                &edited(|v| v["incoming"]["0x00124b0000000bad"] = 3.into()),
                10
            )
            .is_err()
        );
        assert!(decode(&edited(|v| v["incoming"]["bad"] = 3.into()), 10).is_err());
        // A change to the channel the network already uses, or outside 11-26.
        assert!(decode(&edited(|v| v["channel_change"]["channel"] = 15.into()), 10).is_err());
        assert!(decode(&edited(|v| v["channel_change"]["channel"] = 27.into()), 10).is_err());
        // The radio can be neither the coordinator address itself nor a reserved one.
        assert!(decode(&edited(|v| v["radio"] = "0x00124b0000000001".into()), 10).is_err());
        assert!(decode(&edited(|v| v["radio"] = "0xffffffffffffffff".into()), 10).is_err());
        // Unknown fields and devices listed twice are refused rather than dropped.
        assert!(decode(&edited(|v| v["spare"] = 1.into()), 10).is_err());
        assert!(
            decode(
                &edited(|v| {
                    let device = v["devices"][0].clone();
                    v["devices"].as_array_mut().unwrap().push(device);
                }),
                10
            )
            .is_err()
        );
        // A version this build does not know.
        assert!(decode(&edited(|v| v["version"] = 6.into()), 10).is_err());
    }

    #[test]
    fn unreadable_state_is_an_error_and_interrupted_writes_are_discarded() {
        let directory = std::env::temp_dir().join(format!("zhs-state-{}", Uuid::new_v4()));
        let path = directory.join("n.json");
        std::fs::create_dir_all(&directory).unwrap();
        // Truncated or oversized files never read as "no network".
        std::fs::write(&path, &encode(&record()).unwrap()[..40]).unwrap();
        assert!(read(&path, 10).is_err());
        std::fs::write(&path, vec![b' '; BYTES as usize + 1]).unwrap();
        assert!(read(&path, 10).is_err());
        // A temporary file left by an interrupted write is removed; the stored file stays.
        write(&path, &record()).unwrap();
        std::fs::write(path.with_extension("json.tmp"), b"partial").unwrap();
        discard_incomplete(&path).unwrap();
        assert!(!path.with_extension("json.tmp").exists());
        assert_eq!(read(&path, 10).unwrap(), Some(record()));
        discard_incomplete(&path).unwrap();
        remove(&path).unwrap();
        assert!(read(&path, 10).unwrap().is_none());
        remove(&path).unwrap();
        // A state path whose directory is a file cannot be written; nothing is half-written.
        let blocked = directory.join("file");
        std::fs::write(&blocked, b"x").unwrap();
        assert!(write(&blocked.join("n.json"), &record()).is_err());
        assert_eq!(std::fs::read(&blocked).unwrap(), b"x");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn removed_state_leaves_no_key_bytes_in_the_file() {
        let directory = std::env::temp_dir().join(format!("zhs-state-{}", Uuid::new_v4()));
        let path = directory.join("n.json");
        write(&path, &record()).unwrap();
        // A second name for the same file shows what its blocks hold after the removal.
        let witness = directory.join("witness");
        std::fs::hard_link(&path, &witness).unwrap();
        let length = std::fs::metadata(&witness).unwrap().len();
        assert!(length > 0);
        remove(&path).unwrap();
        assert!(read(&path, 10).unwrap().is_none());
        let left = std::fs::read(&witness).unwrap();
        assert_eq!(left.len() as u64, length);
        assert!(
            left.iter().all(|b| *b == 0),
            "the removed record kept its bytes"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }
}
