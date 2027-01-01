//! Moving a network's coordinator state onto a radio of another type. The source record (a
//! stopped checkpoint of this gateway, or a backup imported from another application) is
//! rewritten into the form the destination's own restore writer takes, with every outgoing
//! counter at the source's established bound, and the destination writer then restores it
//! like one of its own checkpoints: Z-Stack 3.x.0, EmberZNet or the host stack.
//!
//! What the destination cannot take is reported before anything is written: EmberZNet keeps
//! no child records from another stack (children rejoin their parent, as zigbee-herdsman's
//! EmberZNet adapter at 4320ae9 restores no children either), the host stack addresses every
//! device by its network address, and per-device keys an EmberZNet coordinator derives from its
//! hashed trust-center key are not in its key table. The host stack, which talks only to
//! devices it holds a record of, also takes the network's recorded devices that the source
//! does not name. Original implementation.
use crate::{
    backup_native_ember::{CounterBound, Extra, LinkMetadata},
    coordinator_backup::{
        Backup, Device, Ezsp, Hex, Key, LinkKey, Metadata, NetworkKey, StackSpecific, Zhs,
        ZhsDevice, Zstack,
    },
    recovery::Checkpoint,
};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// The Zigbee Alliance's well-known trust-center link key, `ZigBeeAlliance09`, which devices
/// join with unless an install code gives them their own.
pub const WELL_KNOWN_LINK_KEY: [u8; 16] = *b"ZigBeeAlliance09";
/// Joiners use the well-known key (JOINER_GLOBAL_LINK_KEY), as on networks zeesm forms on
/// EmberZNet. Refusing leave requests (0x0100, which zigbee-herdsman's EmberZNet adapter
/// 4320ae9 sets at formation) is not written: EmberZNet 8.0.2 drops it at the next reset, so
/// the restore could never read it back (SLZB-Ultima3, 2026-10-17).
const EMBER_EXTENDED_SECURITY: u16 = 0x0010;
/// Trust center holding its own link key, used globally (EmberZNet current security state).
const EMBER_GLOBAL_KEY: u16 = 0x0014;
/// The same with the trust center hashing its key per device.
const EMBER_HASHED_KEY: u16 = 0x0094;
/// Host-stack capability of a router (full-function device, mains, receiver on, allocate
/// address) and of a sleeping end device (allocate address only).
const ROUTER_CAPABILITY: u8 = 0x8e;
const END_DEVICE_CAPABILITY: u8 = 0x80;

/// Radio types a network can move to: the ones with a restore writer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Destination {
    ZStack,
    Ember,
    HostStack,
    Deconz,
    Espzb,
}
impl Destination {
    pub fn of(backend: &str) -> Option<Self> {
        match backend {
            "znp" if cfg!(feature = "radio-znp") => Some(Self::ZStack),
            "ezsp" | "ember" if cfg!(feature = "radio-ezsp") => Some(Self::Ember),
            "zhs" if cfg!(feature = "radio-zhs") => Some(Self::HostStack),
            "deconz" if cfg!(feature = "radio-deconz") => Some(Self::Deconz),
            "espzb" if cfg!(feature = "radio-espzb") => Some(Self::Espzb),
            _ => None,
        }
    }
}
/// The radio family a checkpoint's backend name belongs to.
pub fn family(backend: &str) -> &str {
    crate::backup_restore::family(backend)
}
/// Whether a checkpoint of the source family can be rewritten for `destination`. deCONZ and
/// ESPZB records hold no devices, so they cannot become a host-stack record, which holds only
/// the devices it names.
pub fn movable(source_family: &str, destination: Destination) -> bool {
    match source_family {
        "znp" | "ezsp" | "zhs" => true,
        "deconz" | "espzb" => destination != Destination::HostStack,
        _ => false,
    }
}

/// What a restore onto another radio type does not carry; reported before anything is
/// written and with the result.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LeftOut {
    /// Devices the source holds no network address for (EmberZNet records one for its children
    /// only), and the network's recorded devices the source does not name at all (a device
    /// that joined an EmberZNet network using the hashed trust-center key has no key-table
    /// entry): the host stack keeps them, with their link keys where the source holds one, and
    /// gives each the address it is next heard from, so they need no pairing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub addresses_learned: Vec<String>,
    /// Host-stack device records whose router or end-device role came from the source's child
    /// flag, or for a device the source does not name was taken to be a router, because no
    /// interview recorded it; the engine learns it again from the device.
    #[serde(skip_serializing_if = "is_zero")]
    pub roles_assumed: usize,
    /// Zigbee 4.0 devices whose negotiated key details or authentication token the destination
    /// cannot take; they may need pairing again.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub zigbee4_devices: Vec<String>,
    /// The source derived devices' own link keys from an EmberZNet hashed trust-center key,
    /// which other radio types do not use; those devices keep the network key, and a later
    /// trust-center rejoin may need pairing again.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hashed_trust_center_key: bool,
    /// Children of the coordinator that the destination does not take from another stack's
    /// record (EmberZNet, deCONZ, ESPZB): they rejoin it with the network key when they next
    /// poll.
    #[serde(skip_serializing_if = "is_zero")]
    pub children_rejoin: usize,
    /// Devices with their own link key that the destination cannot keep: a destination without
    /// a key table (deCONZ, ESPZB), or one whose key tables hold fewer keys than the network
    /// has (Z-Stack, keys chosen by [`key_priority`]). They keep the network key, and a later
    /// trust-center rejoin may need pairing again.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub link_keys_dropped: Vec<String>,
    /// The source (deCONZ, ESPZB) reports no device tables, so the record names no devices:
    /// the destination learns routers as it hears them, and children rejoin.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub source_without_device_tables: bool,
}
fn is_zero(value: &usize) -> bool {
    *value == 0
}
impl LeftOut {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// A destination-form record and what it leaves behind.
pub struct Converted {
    pub backup: Backup,
    pub native: Option<Extra>,
    pub left_out: LeftOut,
}

/// The tables a Z-Stack coordinator's restore writes into, as the radio reports their sizes:
/// address manager entries, trust-center link key entries (which hold only keys the
/// coordinator derives from its seed) and APS link keys (the smaller of the APS key data
/// table and the link key table).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct TableCapacity {
    pub devices: u16,
    pub derived_keys: u16,
    pub stored_keys: u16,
}
/// Z-Stack derives a device's unique trust-center link key from its seed rotated by a shift and
/// the device's address (NV byte order) repeated twice, as zigbee-herdsman reads it (MIT,
/// 4320ae9, `adapter-backup.ts`).
pub fn zstack_derive(seed: &[u8; 16], shift: u8, ieee: &[u8; 8]) -> [u8; 16] {
    let mut key = [0; 16];
    let shift = usize::from(shift);
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = seed[(i + shift) % 16] ^ ieee[i % 8];
    }
    key
}
/// The seed rotation that derives `key` for `ieee` (NV byte order), if the key is seed-derived.
pub fn zstack_seed_shift(seed: &[u8; 16], key: &[u8; 16], ieee: &[u8; 8]) -> Option<u8> {
    (0..16u8).find(|s| zstack_derive(seed, *s, ieee) == *key)
}
/// Whether the Z-Stack writer puts `device`'s key in the trust-center table: it derives from
/// the record's seed.
fn seed_derived(backup: &Backup, device: &Device) -> bool {
    let seed = backup
        .stack_specific
        .zstack
        .as_ref()
        .and_then(|z| z.tclk_seed.as_ref());
    match (seed, &device.link_key) {
        (Some(seed), Some(link)) => {
            let mut ieee = device.ieee_address.0;
            ieee.reverse();
            zstack_seed_shift(seed.bytes(), link.key.bytes(), &ieee).is_some()
        }
        _ => false,
    }
}
/// Devices with their own key in the order they keep it when the destination holds fewer keys:
/// routers by their interview (`roles`, 1) first, which relay for other devices and stay on the
/// network, then the other devices, each in address order. The order comes from the network's
/// stored records only, so a review and the request that accepts it plan the same keys.
pub fn key_priority(devices: &[Device], roles: &BTreeMap<Hex<8>, u8>) -> Vec<Hex<8>> {
    let mut keyed: Vec<Hex<8>> = devices
        .iter()
        .filter(|d| d.link_key.is_some())
        .map(|d| d.ieee_address)
        .collect();
    keyed.sort_by_key(|ieee| (roles.get(ieee) != Some(&1), ieee.0));
    keyed
}
/// Whether a Z-Stack record fits the coordinator's tables as it is: every device in the address
/// manager, seed-derived keys in the trust-center table, other keys in the APS key tables.
pub fn zstack_fits(backup: &Backup, capacity: &TableCapacity) -> Result<()> {
    let derived = backup
        .devices
        .iter()
        .filter(|d| seed_derived(backup, d))
        .count();
    let stored = backup
        .devices
        .iter()
        .filter(|d| d.link_key.is_some())
        .count()
        - derived;
    ensure!(
        backup.devices.len() <= usize::from(capacity.devices),
        "the radio's address table holds {} devices and the network has {}",
        capacity.devices,
        backup.devices.len()
    );
    ensure!(
        derived <= usize::from(capacity.derived_keys)
            && stored <= usize::from(capacity.stored_keys),
        "the radio's key tables hold {} derived and {} other link keys, and the network has {derived} and {stored}",
        capacity.derived_keys,
        capacity.stored_keys
    );
    Ok(())
}
/// Fits a Z-Stack record to the coordinator's tables: where a table holds fewer keys than the
/// record has, the devices last in `priority` keep the network key without their own key.
/// Every device must fit the address manager. Returns the devices whose key was left out, in
/// address order.
pub fn fit_zstack(
    backup: &mut Backup,
    capacity: &TableCapacity,
    priority: &[Hex<8>],
) -> Result<Vec<String>> {
    ensure!(
        backup.devices.len() <= usize::from(capacity.devices),
        "the radio's address table holds {} devices and the network has {}",
        capacity.devices,
        backup.devices.len()
    );
    let rank = |ieee: &Hex<8>| {
        priority
            .iter()
            .position(|p| p == ieee)
            .unwrap_or(priority.len())
    };
    let mut dropped = vec![];
    for (derived, room) in [(true, capacity.derived_keys), (false, capacity.stored_keys)] {
        let mut group: Vec<Hex<8>> = backup
            .devices
            .iter()
            .filter(|d| d.link_key.is_some() && seed_derived(backup, d) == derived)
            .map(|d| d.ieee_address)
            .collect();
        group.sort_by_key(|ieee| (rank(ieee), ieee.0));
        dropped.extend(group.into_iter().skip(usize::from(room)));
    }
    for device in &mut backup.devices {
        if dropped.contains(&device.ieee_address) {
            device.link_key = None;
        }
    }
    dropped.sort_by_key(|d| d.0);
    zstack_fits(backup, capacity)?;
    Ok(dropped.iter().map(text).collect())
}

fn copy(key: &Key) -> Result<Key> {
    Key::from_bytes(key.bytes())
}
fn text(ieee: &Hex<8>) -> String {
    crate::backup_native_ember::ieee_text(ieee)
}

/// Exclusive bound on the outgoing counters of a stopped, restorable checkpoint, by the
/// source's own counter rule: EmberZNet's measured bound, Z-Stack's saved counters plus its
/// saving margin, the host stack's durable reservation.
pub fn checkpoint_bound(checkpoint: &Checkpoint) -> Result<CounterBound, &'static str> {
    let b = &checkpoint.security;
    let highest = b
        .devices
        .iter()
        .filter_map(|d| d.link_key.as_ref().map(|k| k.tx_counter))
        .fold(b.network_key.frame_counter, u32::max);
    let margin = match family(&checkpoint.metadata.backend) {
        "ezsp" => {
            return checkpoint
                .native
                .as_ref()
                .and_then(|n| n.counter_bound)
                .ok_or("checkpoint_unbounded");
        }
        "znp" => crate::coordinator_import::ZSTACK_COUNTER_MARGIN,
        // Every counter used is below the reservation; one above it keeps writers that need
        // a bound above every recorded counter satisfied. deCONZ and ESPZB captures record
        // their measured bound as the network frame counter.
        "zhs" | "deconz" | "espzb" => 1,
        _ => return Err("migration_unsupported"),
    };
    let value = highest
        .checked_add(margin)
        .ok_or("counter_range_exhausted")?;
    if value == u32::MAX {
        return Err("counter_range_exhausted");
    }
    Ok(CounterBound {
        network: value,
        aps: value,
    })
}
/// What a checkpoint's own counter rule adds to its highest recorded counter for a value above
/// every counter its source used: Z-Stack's saving margin, and one where the recorded counter
/// is that bound already (the host stack's reservation, the measured counter of a deCONZ or
/// ESPZB capture) or where no rule is established (an EmberZNet capture without its measured
/// bound, the emulator).
fn recorded_margin(checkpoint: &Checkpoint) -> u64 {
    match family(&checkpoint.metadata.backend) {
        "znp" => u64::from(crate::coordinator_import::ZSTACK_COUNTER_MARGIN),
        _ => 1,
    }
}
/// The highest outgoing counter the record holds: its network frame counter, each device link
/// key's transmit counter and an EmberZNet capture's trust-center APS counter.
fn recorded_highest(checkpoint: &Checkpoint) -> u32 {
    let b = &checkpoint.security;
    b.devices
        .iter()
        .filter_map(|d| d.link_key.as_ref().map(|k| k.tx_counter))
        .chain(checkpoint.native.as_ref().map(|n| n.aps_frame_counter))
        .fold(b.network_key.frame_counter, u32::max)
}
/// A value above every outgoing counter `checkpoint` shows its network used under its network
/// key: an EmberZNet capture's measured bound, otherwise its highest recorded counter plus its
/// rule's margin. Wider than a frame counter, so values at the end of the range still compare.
pub fn counter_floor(checkpoint: &Checkpoint) -> u64 {
    if let Some(bound) = checkpoint.native.as_ref().and_then(|n| n.counter_bound) {
        return u64::from(bound.network.max(bound.aps));
    }
    u64::from(recorded_highest(checkpoint)) + recorded_margin(checkpoint)
}
/// Keeps the higher bound when `next` replaces `earlier` as a checkpoint of the same network
/// under the same network key: raises `next`'s outgoing counters until its own counter rule
/// covers every counter `earlier` shows, so that a restore from it never continues below a
/// counter the network already used, also when `next` was captured from a copy that ran behind
/// (an older copy started on the radio a network had moved away from). Counters only have to
/// grow under one key, so skipping ahead costs counter space and nothing else. A record whose
/// counters would pass the end of the range is raised to that end, which every restore refuses.
/// Returns whether a counter was raised.
pub fn keep_bound(next: &mut Checkpoint, earlier: &Checkpoint) -> bool {
    let (a, b) = (&next.security, &earlier.security);
    if a.identity() != b.identity()
        || a.network_key.sequence_number != b.network_key.sequence_number
        || !a.network_key.key.same(&b.network_key.key)
    {
        return false;
    }
    let floor = counter_floor(earlier);
    if counter_floor(next) >= floor {
        return false;
    }
    let clamp = |value: u64| value.min(u64::from(u32::MAX)) as u32;
    // A measured bound is what an EmberZNet restore writes; it stays above the readings.
    if let Some(bound) = next.native.as_mut().and_then(|n| n.counter_bound.as_mut()) {
        bound.network = bound.network.max(clamp(floor));
        bound.aps = bound.aps.max(clamp(floor));
        return true;
    }
    let value = clamp(floor.saturating_sub(recorded_margin(next)));
    let b = &mut next.security;
    b.network_key.frame_counter = b.network_key.frame_counter.max(value);
    for key in b.devices.iter_mut().filter_map(|d| d.link_key.as_mut()) {
        key.tx_counter = key.tx_counter.max(value);
    }
    if let Some(native) = next.native.as_mut() {
        native.aps_frame_counter = native.aps_frame_counter.max(value);
    }
    true
}

/// Raises the outgoing counters a record without a native companion starts from (its network
/// frame counter and every link key's transmit counter) to at least the higher limit of
/// `floor`, so that a restore attempt written after failed ones uses none of their counters.
/// One value serves both limits: deCONZ and ESPZB write the NWK counter only, and the host
/// stack shares one counter between NWK and APS. Writers add their own margin on top, as
/// Z-Stack's does.
pub fn raise_record(record: &mut Backup, floor: CounterBound) {
    let value = floor.network.max(floor.aps);
    record.network_key.frame_counter = record.network_key.frame_counter.max(value);
    for key in record
        .devices
        .iter_mut()
        .filter_map(|d| d.link_key.as_mut())
    {
        key.tx_counter = key.tx_counter.max(value);
    }
}

/// Zigbee 4.0 devices a record from another radio type cannot bring back completely.
pub fn zigbee4_devices(source: &Backup, extra: Option<&Extra>) -> Vec<String> {
    let mut devices: Vec<Hex<8>> = extra.map(|e| e.incomplete()).unwrap_or_default();
    if let Some(zhs) = &source.stack_specific.zhs {
        devices.extend(
            zhs.devices
                .iter()
                .filter(|d| d.negotiated || d.authentication_token.is_some())
                .map(|d| d.ieee_address),
        );
    }
    devices.sort_by_key(|d| d.0);
    devices.dedup();
    devices.iter().map(text).collect()
}

/// Rewrites `source` for `destination`. `firmware` is the destination radio's firmware
/// identity; `roles` holds the router (1) or end-device (2) role interviews recorded;
/// `recorded` holds the network's devices that have not left, which a host-stack destination
/// takes also where `source` does not name them; `tables` holds a Z-Stack destination's table
/// sizes, when the radio reported them, with the order in which devices keep their own key.
#[allow(clippy::too_many_arguments)]
pub fn convert(
    source: &Backup,
    extra: Option<&Extra>,
    bound: CounterBound,
    destination: Destination,
    firmware: &str,
    roles: &BTreeMap<Hex<8>, u8>,
    recorded: &BTreeSet<Hex<8>>,
    tables: Option<(&TableCapacity, &[Hex<8>])>,
) -> Result<Converted> {
    source.validate()?;
    ensure!(
        bound.network > source.network_key.frame_counter
            && bound.network < u32::MAX
            && bound.aps < u32::MAX
            && source
                .devices
                .iter()
                .filter_map(|d| d.link_key.as_ref())
                .all(|k| bound.aps > k.tx_counter),
        "the counter bound does not cover the source's counters"
    );
    // An EmberZNet alternate key is a next key never switched to and is left out (see
    // `Extra::alternate_dropped`); a host-stack update may already have reached devices.
    ensure!(
        source
            .stack_specific
            .zhs
            .as_ref()
            .is_none_or(|z| z.key_update.is_none() && z.previous_key.is_none()),
        "the source holds a network key update in progress"
    );
    let hashed = source
        .stack_specific
        .ezsp
        .as_ref()
        .and_then(|e| e.hashed_tclk.as_ref());
    let mut left_out = LeftOut {
        zigbee4_devices: zigbee4_devices(source, extra),
        hashed_trust_center_key: hashed.is_some() && destination != Destination::Ember,
        ..LeftOut::default()
    };
    let metadata = Metadata {
        format: source.metadata.format.clone(),
        version: source.metadata.version,
        source: source.metadata.source.clone(),
        internal: None,
    };
    let network_key = |frame_counter| -> Result<NetworkKey> {
        Ok(NetworkKey {
            key: copy(&source.network_key.key)?,
            sequence_number: source.network_key.sequence_number,
            frame_counter,
        })
    };
    let converted = match destination {
        Destination::ZStack => {
            // A Z-Stack source keeps its seed so that seed-derived keys stay in the trust-center
            // table; any other source gets a fresh seed and its keys go to the APS key table.
            let seed = match source
                .stack_specific
                .zstack
                .as_ref()
                .and_then(|z| z.tclk_seed.as_ref())
            {
                Some(seed) => copy(seed)?,
                None => Key::generate(),
            };
            let devices = source
                .devices
                .iter()
                .map(|d| {
                    Ok(Device {
                        ieee_address: d.ieee_address,
                        nwk_address: d.nwk_address,
                        is_child: d.is_child,
                        link_key: d
                            .link_key
                            .as_ref()
                            .map(|k| -> Result<LinkKey> {
                                Ok(LinkKey {
                                    key: copy(&k.key)?,
                                    rx_counter: k.rx_counter,
                                    tx_counter: bound.aps,
                                })
                            })
                            .transpose()?,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            let mut backup = Backup {
                metadata,
                stack_specific: StackSpecific {
                    zstack: Some(Zstack {
                        tclk_seed: Some(seed),
                    }),
                    ezsp: None,
                    zhs: None,
                },
                coordinator_ieee: source.coordinator_ieee,
                pan_id: source.pan_id,
                extended_pan_id: source.extended_pan_id,
                channel: source.channel,
                channel_mask: source.channel_mask.clone(),
                security_level: source.security_level,
                nwk_update_id: source.nwk_update_id,
                network_key: network_key(bound.network)?,
                devices,
            };
            // The radio's tables decide which keys it keeps; the writer writes exactly this.
            if let Some((capacity, priority)) = tables {
                left_out.link_keys_dropped = fit_zstack(&mut backup, capacity, priority)?;
            }
            Converted {
                backup,
                native: None,
                left_out,
            }
        }
        Destination::Ember => {
            let (protocol, stack_version) = ember_firmware(firmware)?;
            let keyed: Vec<&Device> = source
                .devices
                .iter()
                .filter(|d| d.link_key.is_some())
                .collect();
            ensure!(
                keyed.len() <= 256,
                "more devices have their own link key than an EmberZNet key table holds"
            );
            left_out.children_rejoin = source.devices.iter().filter(|d| d.is_child).count();
            let mut devices = Vec::with_capacity(keyed.len());
            let mut link_metadata = Vec::with_capacity(keyed.len());
            for (index, d) in keyed.into_iter().enumerate() {
                let k = d.link_key.as_ref().expect("filtered on a link key");
                devices.push(Device {
                    ieee_address: d.ieee_address,
                    nwk_address: None,
                    is_child: false,
                    link_key: Some(LinkKey {
                        key: copy(&k.key)?,
                        rx_counter: k.rx_counter,
                        tx_counter: k.tx_counter,
                    }),
                });
                // The EZSP security manager context of an application link key at its slot.
                let mut context = [0u8; 18];
                context[0] = 4;
                context[1] = index as u8;
                for (at, byte) in d.ieee_address.0.iter().rev().enumerate() {
                    context[4 + at] = *byte;
                }
                link_metadata.push(LinkMetadata {
                    index: index as u8,
                    ieee: d.ieee_address,
                    context: Hex(context),
                    flags: 0x000e,
                });
            }
            let trust_center_key = match hashed {
                Some(key) => copy(key)?,
                None => Key::from_bytes(&WELL_KNOWN_LINK_KEY)?,
            };
            let native = Extra {
                protocol,
                stack_version,
                security_flags: if hashed.is_some() {
                    EMBER_HASHED_KEY
                } else {
                    EMBER_GLOBAL_KEY
                },
                extended_security_flags: EMBER_EXTENDED_SECURITY,
                trust_center_key,
                aps_frame_counter: 0,
                alternate_network_key: None,
                key_table_capacity: link_metadata.len().max(1) as u16,
                child_table_capacity: 0,
                link_metadata,
                children: vec![],
                counter_bound: Some(bound),
                authentication_tokens: vec![],
                converted: true,
            };
            let backup = Backup {
                metadata,
                stack_specific: StackSpecific {
                    zstack: None,
                    ezsp: Some(Ezsp {
                        hashed_tclk: hashed.map(copy).transpose()?,
                    }),
                    zhs: None,
                },
                coordinator_ieee: source.coordinator_ieee,
                pan_id: source.pan_id,
                extended_pan_id: source.extended_pan_id,
                channel: source.channel,
                channel_mask: source.channel_mask.clone(),
                security_level: source.security_level,
                nwk_update_id: source.nwk_update_id,
                network_key: network_key(source.network_key.frame_counter)?,
                devices,
            };
            native.validate(&backup)?;
            Converted {
                backup,
                native: Some(native),
                left_out,
            }
        }
        Destination::HostStack => {
            ensure!(
                source.security_level == 5,
                "the host stack runs security level 5 only"
            );
            // NWK and APS security share one counter on the host stack.
            let counter = bound.network.max(bound.aps);
            let mut devices = vec![];
            let mut details = vec![];
            for d in &source.devices {
                // A device without its address is held with its link key until it is heard;
                // the host stack cannot be the parent of a child it holds that way.
                let held = d.nwk_address.is_none();
                if held {
                    left_out.addresses_learned.push(text(&d.ieee_address));
                }
                let capability = match roles.get(&d.ieee_address) {
                    Some(1) => ROUTER_CAPABILITY,
                    Some(2) => END_DEVICE_CAPABILITY,
                    _ => {
                        left_out.roles_assumed += 1;
                        if d.is_child {
                            END_DEVICE_CAPABILITY
                        } else {
                            ROUTER_CAPABILITY
                        }
                    }
                };
                devices.push(Device {
                    ieee_address: d.ieee_address,
                    nwk_address: d.nwk_address,
                    is_child: d.is_child && !held,
                    link_key: d
                        .link_key
                        .as_ref()
                        .map(|k| -> Result<LinkKey> {
                            Ok(LinkKey {
                                key: copy(&k.key)?,
                                rx_counter: 0,
                                tx_counter: counter,
                            })
                        })
                        .transpose()?,
                });
                details.push(ZhsDevice {
                    ieee_address: d.ieee_address,
                    capability,
                    negotiated: false,
                    authentication_token: None,
                    incoming_counter: None,
                    next_key_counter: None,
                    previous_key_counter: None,
                    timeout: None,
                    virtual_device: false,
                });
            }
            // A recorded device the source does not name still holds the network key; it is
            // held without a link key of its own and takes the address it is next heard from.
            for ieee in recorded {
                if *ieee == source.coordinator_ieee
                    || source.devices.iter().any(|d| d.ieee_address == *ieee)
                {
                    continue;
                }
                left_out.addresses_learned.push(text(ieee));
                let capability = match roles.get(ieee) {
                    Some(2) => END_DEVICE_CAPABILITY,
                    Some(1) => ROUTER_CAPABILITY,
                    _ => {
                        left_out.roles_assumed += 1;
                        ROUTER_CAPABILITY
                    }
                };
                devices.push(Device {
                    ieee_address: *ieee,
                    nwk_address: None,
                    is_child: false,
                    link_key: None,
                });
                details.push(ZhsDevice {
                    ieee_address: *ieee,
                    capability,
                    negotiated: false,
                    authentication_token: None,
                    incoming_counter: None,
                    next_key_counter: None,
                    previous_key_counter: None,
                    timeout: None,
                    virtual_device: false,
                });
            }
            Converted {
                backup: Backup {
                    metadata,
                    stack_specific: StackSpecific {
                        zstack: None,
                        ezsp: None,
                        zhs: Some(Box::new(Zhs {
                            tc_link_key: Key::from_bytes(&WELL_KNOWN_LINK_KEY)?,
                            aps_next: 0,
                            radio: None,
                            channel_change: None,
                            pan_change: None,
                            key_update: None,
                            previous_key: None,
                            devices: details,
                        })),
                    },
                    coordinator_ieee: source.coordinator_ieee,
                    pan_id: source.pan_id,
                    extended_pan_id: source.extended_pan_id,
                    channel: source.channel,
                    channel_mask: vec![source.channel],
                    security_level: source.security_level,
                    nwk_update_id: source.nwk_update_id,
                    network_key: network_key(counter)?,
                    devices,
                },
                native: None,
                left_out,
            }
        }
        Destination::Deconz | Destination::Espzb => {
            // Both write the network's parameters only: no device or key tables, the
            // well-known trust-center link key, security level 5 and the channel alone.
            ensure!(
                source.security_level == 5,
                "the destination runs security level 5 only"
            );
            ensure!(
                destination != Destination::Deconz || source.network_key.sequence_number == 0,
                "deCONZ firmware holds the network key at sequence 0 only, and this network's key has sequence {}",
                source.network_key.sequence_number
            );
            left_out.children_rejoin = source.devices.iter().filter(|d| d.is_child).count();
            left_out.link_keys_dropped = source
                .devices
                .iter()
                .filter(|d| d.link_key.is_some())
                .map(|d| text(&d.ieee_address))
                .collect();
            left_out.link_keys_dropped.sort();
            // Their protocols set the NWK frame counter only; the APS counter of the trust-center
            // link key is the firmware's own.
            let counter = bound.network;
            Converted {
                backup: Backup {
                    metadata,
                    stack_specific: StackSpecific::default(),
                    coordinator_ieee: source.coordinator_ieee,
                    pan_id: source.pan_id,
                    extended_pan_id: source.extended_pan_id,
                    channel: source.channel,
                    channel_mask: vec![source.channel],
                    security_level: source.security_level,
                    nwk_update_id: source.nwk_update_id,
                    network_key: network_key(counter)?,
                    devices: vec![],
                },
                native: None,
                left_out,
            }
        }
    };
    converted.backup.validate()?;
    Ok(converted)
}

/// The adapter family zigbee-herdsman reads from `metadata.internal` of a backup: the Z-Stack
/// product (`znpVersion`: 0 Z-Stack 1.2, 1 Z-Stack 3.x.0, 2 Z-Stack 3.0.x), the EZSP protocol
/// version (`ezspVersion`) and the ESPZB protocol major version (`espzbVersion`). Its EmberZNet
/// adapter refuses a backup without `ezspVersion` (4320ae9, MIT, `emberAdapter.ts`
/// `getStoredBackup`), and its ESPZB adapter takes the family from these members.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Origin {
    #[serde(rename = "znpVersion", skip_serializing_if = "Option::is_none")]
    pub znp_version: Option<u8>,
    #[serde(rename = "ezspVersion", skip_serializing_if = "Option::is_none")]
    pub ezsp_version: Option<u8>,
    #[serde(rename = "espzbVersion", skip_serializing_if = "Option::is_none")]
    pub espzb_version: Option<u8>,
}
impl Origin {
    /// From a checkpoint's driver and firmware identity (`ZNP/<transport>.<product>/…`,
    /// `EZSP/<protocol>/<stack>`, `espzb/<major>.<minor>/…`); other radio types name none.
    pub fn of(backend: &str, firmware: &str) -> Self {
        let mut parts = firmware.split('/');
        let (kind, version) = (parts.next(), parts.next());
        let number = |text: Option<&str>| text.and_then(|t| t.parse::<u8>().ok());
        match (family(backend), kind) {
            ("znp", Some("ZNP")) => Self {
                znp_version: number(version.and_then(|v| v.split('.').nth(1))),
                ..Self::default()
            },
            ("ezsp", Some("EZSP")) => Self {
                ezsp_version: number(version),
                ..Self::default()
            },
            ("espzb", Some("espzb")) => Self {
                espzb_version: number(version.and_then(|v| v.split('.').next())),
                ..Self::default()
            },
            _ => Self::default(),
        }
    }
}

/// Writes `source` as the Open Coordinator Backup v1 file another application imports, with
/// every outgoing counter at `bound`, so whichever coordinator continues the network starts above
/// every counter used. The host stack's own extension is left out (only zeesm reads it); the
/// backup time is `metadata.internal.creation_time`, as zigpy writes it,
/// `counters_bounded` tells a zeesm import that the counters need no saving margin, and
/// `origin` names the source's adapter family as zigbee-herdsman reads it.
pub fn write_open(
    source: &Backup,
    bound: CounterBound,
    created_at: &str,
    origin: Origin,
    output: &mut dyn std::io::Write,
) -> Result<()> {
    #[derive(Serialize)]
    struct Internal<'a> {
        creation_time: &'a str,
        counters_bounded: bool,
        #[serde(flatten)]
        origin: Origin,
    }
    #[derive(Serialize)]
    struct Head<'a> {
        format: &'a str,
        version: u8,
        source: &'a str,
        internal: Internal<'a>,
    }
    #[derive(Serialize)]
    struct View<'a> {
        metadata: Head<'a>,
        stack_specific: &'a StackSpecific,
        coordinator_ieee: Hex<8>,
        pan_id: Hex<2>,
        extended_pan_id: Hex<8>,
        nwk_update_id: u8,
        security_level: u8,
        channel: u8,
        channel_mask: &'a [u8],
        network_key: &'a NetworkKey,
        devices: &'a [Device],
    }
    source.validate()?;
    ensure!(
        bound.network > source.network_key.frame_counter && bound.network < u32::MAX,
        "the counter bound does not cover the network frame counter"
    );
    let stack_specific = StackSpecific {
        zstack: source
            .stack_specific
            .zstack
            .as_ref()
            .map(|z| -> Result<Zstack> {
                Ok(Zstack {
                    tclk_seed: z.tclk_seed.as_ref().map(copy).transpose()?,
                })
            })
            .transpose()?,
        ezsp: source
            .stack_specific
            .ezsp
            .as_ref()
            .map(|e| -> Result<Ezsp> {
                Ok(Ezsp {
                    hashed_tclk: e.hashed_tclk.as_ref().map(copy).transpose()?,
                })
            })
            .transpose()?,
        zhs: None,
    };
    let network_key = NetworkKey {
        key: copy(&source.network_key.key)?,
        sequence_number: source.network_key.sequence_number,
        frame_counter: bound.network,
    };
    let devices = source
        .devices
        .iter()
        .map(|d| {
            Ok(Device {
                ieee_address: d.ieee_address,
                nwk_address: d.nwk_address,
                is_child: d.is_child,
                link_key: d
                    .link_key
                    .as_ref()
                    .map(|k| -> Result<LinkKey> {
                        Ok(LinkKey {
                            key: copy(&k.key)?,
                            rx_counter: k.rx_counter,
                            tx_counter: k.tx_counter.max(bound.aps),
                        })
                    })
                    .transpose()?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let source_name = format!("zeesm@{}", env!("CARGO_PKG_VERSION"));
    serde_json::to_writer(
        output,
        &View {
            metadata: Head {
                format: "zigpy/open-coordinator-backup",
                version: 1,
                source: &source_name,
                internal: Internal {
                    creation_time: created_at,
                    counters_bounded: true,
                    origin,
                },
            },
            stack_specific: &stack_specific,
            coordinator_ieee: source.coordinator_ieee,
            pan_id: source.pan_id,
            extended_pan_id: source.extended_pan_id,
            nwk_update_id: source.nwk_update_id,
            security_level: source.security_level,
            channel: source.channel,
            channel_mask: &source.channel_mask,
            network_key: &network_key,
            devices: &devices,
        },
    )?;
    Ok(())
}

/// Protocol and stack version from an EmberZNet firmware identity `EZSP/<protocol>/<stack>`.
fn ember_firmware(firmware: &str) -> Result<(u8, u16)> {
    let mut parts = firmware.split('/');
    let parsed = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("EZSP"), Some(protocol), Some(stack), None) => protocol
            .parse::<u8>()
            .ok()
            .zip(u16::from_str_radix(stack, 16).ok()),
        _ => None,
    };
    parsed.ok_or_else(|| anyhow::anyhow!("the destination does not report EmberZNet firmware"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(seed: u8) -> Key {
        Key::from_bytes(&[seed; 16]).unwrap()
    }
    fn device(last: u8, nwk: Option<u16>, child: bool, keyed: bool) -> Device {
        Device {
            ieee_address: Hex([0x00, 0x15, 0x8d, 0, 0, 0, 0, last]),
            nwk_address: nwk.map(|n| Hex(n.to_be_bytes())),
            is_child: child,
            link_key: keyed.then(|| LinkKey {
                key: key(last),
                rx_counter: 7,
                tx_counter: 900,
            }),
        }
    }
    /// A Z-Stack record: a child with a key, a router with a key, a keyless device without an
    /// address.
    fn zstack() -> Backup {
        Backup {
            metadata: Metadata {
                format: "zigpy/open-coordinator-backup".into(),
                version: 1,
                source: "zeesm@test".into(),
                internal: None,
            },
            stack_specific: StackSpecific {
                zstack: Some(Zstack {
                    tclk_seed: Some(key(0x31)),
                }),
                ezsp: None,
                zhs: None,
            },
            coordinator_ieee: Hex([0x00, 0x12, 0x4b, 0, 0, 0, 0, 1]),
            pan_id: Hex([0x1a, 0x62]),
            extended_pan_id: Hex([0xdd; 8]),
            channel: 15,
            channel_mask: vec![15],
            security_level: 5,
            nwk_update_id: 1,
            network_key: NetworkKey {
                key: key(0x11),
                sequence_number: 0,
                frame_counter: 4_000,
            },
            devices: vec![
                device(1, Some(0x1f), true, true),
                device(2, Some(0x8a2b), false, true),
                device(3, None, false, false),
            ],
        }
    }
    const BOUND: CounterBound = CounterBound {
        network: 6_500,
        aps: 6_500,
    };

    #[test]
    fn zstack_records_move_to_emberznet_with_their_keys_at_the_bound() {
        let c = convert(
            &zstack(),
            None,
            BOUND,
            Destination::Ember,
            "EZSP/13/7440",
            &BTreeMap::new(),
            &BTreeSet::new(),
            None,
        )
        .unwrap();
        let native = c.native.unwrap();
        assert_eq!((native.protocol, native.stack_version), (13, 0x7440));
        assert_eq!(native.counter_bound, Some(BOUND));
        assert!(native.converted);
        // A Z-Stack network uses the well-known key globally, not a hashed one.
        assert_eq!(native.security_flags, EMBER_GLOBAL_KEY);
        assert_eq!(native.trust_center_key.bytes(), &WELL_KNOWN_LINK_KEY);
        assert!(c.backup.stack_specific.ezsp.unwrap().hashed_tclk.is_none());
        // The key table holds the two keyed devices at consecutive slots; the child rejoins.
        assert_eq!(c.backup.devices.len(), 2);
        assert!(
            c.backup
                .devices
                .iter()
                .all(|d| !d.is_child && d.nwk_address.is_none())
        );
        assert_eq!(native.link_metadata.len(), 2);
        assert_eq!(native.link_metadata[1].index, 1);
        assert_eq!(c.left_out.children_rejoin, 1);
        assert!(!c.left_out.hashed_trust_center_key);
        assert!(
            convert(
                &zstack(),
                None,
                BOUND,
                Destination::Ember,
                "ZNP/1/2/7/1",
                &BTreeMap::new(),
                &BTreeSet::new(),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn zstack_destinations_keep_the_seed_and_write_counters_at_the_bound() {
        let c = convert(
            &zstack(),
            None,
            BOUND,
            Destination::ZStack,
            "",
            &BTreeMap::new(),
            &BTreeSet::new(),
            None,
        )
        .unwrap();
        assert_eq!(c.backup.network_key.frame_counter, BOUND.network);
        assert!(
            c.backup
                .devices
                .iter()
                .filter_map(|d| d.link_key.as_ref())
                .all(|k| k.tx_counter == BOUND.aps && k.rx_counter == 7)
        );
        let seed = c
            .backup
            .stack_specific
            .zstack
            .as_ref()
            .unwrap()
            .tclk_seed
            .as_ref()
            .unwrap();
        assert_eq!(seed.bytes(), &[0x31; 16]);
        assert_eq!(c.backup.devices.len(), 3);
        assert!(c.left_out.is_empty());
    }

    #[test]
    fn host_stack_destinations_take_every_device_with_its_role_and_key() {
        let mut roles = BTreeMap::new();
        roles.insert(Hex([0x00, 0x15, 0x8d, 0, 0, 0, 0, 1]), 2u8);
        // The third device has no address in the source (as EmberZNet records routers) but
        // has its own link key.
        let mut source = zstack();
        source.devices[2] = device(3, None, false, true);
        let c = convert(
            &source,
            None,
            BOUND,
            Destination::HostStack,
            "zhs/1",
            &roles,
            &BTreeSet::new(),
            None,
        )
        .unwrap();
        let zhs = c.backup.stack_specific.zhs.as_ref().unwrap();
        assert_eq!(c.backup.devices.len(), 3);
        assert_eq!(zhs.devices[0].capability, END_DEVICE_CAPABILITY);
        // The other two devices' roles came from their child flags.
        assert_eq!(zhs.devices[1].capability, ROUTER_CAPABILITY);
        assert_eq!(zhs.devices[2].capability, ROUTER_CAPABILITY);
        assert_eq!(c.left_out.roles_assumed, 2);
        // The device without an address is kept, with its link key, to be addressed when heard.
        let held = &c.backup.devices[2];
        assert_eq!((held.nwk_address, held.is_child), (None, false));
        assert!(
            held.link_key
                .as_ref()
                .unwrap()
                .key
                .same(source.devices[2].link_key.as_ref().map(|k| &k.key).unwrap())
        );
        assert_eq!(
            c.left_out.addresses_learned,
            vec!["0x00158d0000000003".to_string()]
        );
        // The host stack takes the converted record as it is.
        #[cfg(feature = "radio-zhs")]
        assert_eq!(
            crate::backends::zhs_backup::record(&c.backup, 0x00124b0000000001)
                .unwrap()
                .state
                .unaddressed
                .len(),
            1
        );
        assert_eq!(c.backup.network_key.frame_counter, BOUND.network);
        assert!(
            c.backup
                .devices
                .iter()
                .filter_map(|d| d.link_key.as_ref())
                .all(|k| k.rx_counter == 0)
        );
    }

    /// A router that joined an EmberZNet network using the hashed trust-center key is in
    /// neither its key table nor its child table, so the record does not name it (SLZB-Ultima3,
    /// 2026-10-20). The host stack holds it from the network's records, without a link key and
    /// with its interviewed role; a device the record names, the coordinator's own address and
    /// the other destinations stay as they were.
    #[test]
    fn host_stack_destinations_hold_recorded_devices_the_source_does_not_name() {
        let mut source = zstack();
        source.stack_specific.zstack = None;
        source.stack_specific.ezsp = Some(Ezsp {
            hashed_tclk: Some(key(0x41)),
        });
        let router = Hex([0x00, 0x12, 0x4b, 0, 0x12, 0x34, 0x56, 0x78]);
        let sensor = Hex([0x00, 0x15, 0x8d, 0, 0, 0, 0, 9]);
        let unknown = Hex([0x00, 0x15, 0x8d, 0, 0, 0, 0, 10]);
        let named = source.devices[1].ieee_address;
        let roles = BTreeMap::from([(router, 1u8), (sensor, 2u8), (named, 1u8)]);
        let recorded = BTreeSet::from([router, sensor, unknown, named, source.coordinator_ieee]);
        let c = convert(
            &source,
            None,
            BOUND,
            Destination::HostStack,
            "zhs/1",
            &roles,
            &recorded,
            None,
        )
        .unwrap();
        // The source's three devices and the three it does not name, each once.
        assert_eq!(c.backup.devices.len(), 6);
        for ieee in [router, sensor, unknown] {
            let held = c
                .backup
                .devices
                .iter()
                .find(|d| d.ieee_address == ieee)
                .unwrap();
            assert_eq!(
                (held.nwk_address, held.is_child, held.link_key.is_none()),
                (None, false, true)
            );
        }
        assert_eq!(
            c.left_out.addresses_learned,
            vec![
                "0x00158d0000000003".to_string(),
                "0x00124b0012345678".to_string(),
                "0x00158d0000000009".to_string(),
                "0x00158d000000000a".to_string(),
            ]
        );
        let zhs = c.backup.stack_specific.zhs.as_ref().unwrap();
        let capability = |ieee| {
            zhs.devices
                .iter()
                .find(|d| d.ieee_address == ieee)
                .unwrap()
                .capability
        };
        assert_eq!(capability(router), ROUTER_CAPABILITY);
        assert_eq!(capability(sensor), END_DEVICE_CAPABILITY);
        // No interview recorded a role: taken as a router, and counted.
        assert_eq!(capability(unknown), ROUTER_CAPABILITY);
        assert_eq!(c.left_out.roles_assumed, 3);
        assert!(c.left_out.hashed_trust_center_key);
        #[cfg(feature = "radio-zhs")]
        {
            let state = crate::backends::zhs_backup::record(&c.backup, 0x00124b0000000001)
                .unwrap()
                .state;
            // The source's own device without an address has no key in this record either.
            let held: Vec<(u64, bool)> = state
                .unaddressed
                .iter()
                .map(|u| (u.ieee, u.link_key.is_none()))
                .collect();
            assert_eq!(
                held,
                vec![
                    (0x00158d0000000003, true),
                    (0x00124b0012345678, true),
                    (0x00158d0000000009, true),
                    (0x00158d000000000a, true),
                ]
            );
        }
        // EmberZNet and Z-Stack radios find routers by themselves: their records are unchanged.
        for (destination, firmware) in [
            (Destination::Ember, "EZSP/19/0901"),
            (Destination::ZStack, ""),
        ] {
            let with = convert(
                &source,
                None,
                BOUND,
                destination,
                firmware,
                &roles,
                &recorded,
                None,
            )
            .unwrap();
            let without = convert(
                &source,
                None,
                BOUND,
                destination,
                firmware,
                &roles,
                &BTreeSet::new(),
                None,
            )
            .unwrap();
            let fields = |b: &Backup| {
                b.devices
                    .iter()
                    .map(|d| {
                        (
                            d.ieee_address,
                            d.nwk_address,
                            d.is_child,
                            d.link_key.is_some(),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(fields(&with.backup), fields(&without.backup));
            assert_eq!(with.left_out, without.left_out);
        }
    }

    #[test]
    fn bounds_must_cover_every_source_counter_and_hashed_keys_are_reported() {
        let low = CounterBound {
            network: 4_000,
            aps: 6_500,
        };
        assert!(
            convert(
                &zstack(),
                None,
                low,
                Destination::ZStack,
                "",
                &BTreeMap::new(),
                &BTreeSet::new(),
                None
            )
            .is_err()
        );
        let mut hashed = zstack();
        hashed.stack_specific.zstack = None;
        hashed.stack_specific.ezsp = Some(Ezsp {
            hashed_tclk: Some(key(0x41)),
        });
        let c = convert(
            &hashed,
            None,
            BOUND,
            Destination::ZStack,
            "",
            &BTreeMap::new(),
            &BTreeSet::new(),
            None,
        )
        .unwrap();
        assert!(c.left_out.hashed_trust_center_key);
        // A fresh seed: the source had none.
        assert_ne!(
            c.backup
                .stack_specific
                .zstack
                .unwrap()
                .tclk_seed
                .unwrap()
                .bytes(),
            &[0x31; 16]
        );
        let e = convert(
            &hashed,
            None,
            BOUND,
            Destination::Ember,
            "EZSP/19/0901",
            &BTreeMap::new(),
            &BTreeSet::new(),
            None,
        )
        .unwrap();
        assert_eq!(e.native.unwrap().security_flags, EMBER_HASHED_KEY);
        assert!(!e.left_out.hashed_trust_center_key);
    }

    #[test]
    fn parameter_radios_take_the_network_without_devices_and_report_what_is_left() {
        for destination in [Destination::Deconz, Destination::Espzb] {
            let c = convert(
                &zstack(),
                None,
                BOUND,
                destination,
                "",
                &BTreeMap::new(),
                &BTreeSet::new(),
                None,
            )
            .unwrap();
            assert!(c.backup.devices.is_empty());
            assert_eq!(c.backup.channel_mask, vec![15]);
            assert_eq!(c.backup.network_key.frame_counter, BOUND.network);
            assert!(c.backup.stack_specific.zstack.is_none());
            assert_eq!(c.left_out.children_rejoin, 1);
            assert_eq!(
                c.left_out.link_keys_dropped,
                vec![
                    "0x00158d0000000001".to_string(),
                    "0x00158d0000000002".to_string()
                ]
            );
        }
        // deCONZ firmware holds the key at sequence 0 only; ESPZB sets any sequence.
        let mut rotated = zstack();
        rotated.network_key.sequence_number = 2;
        let error = convert(
            &rotated,
            None,
            BOUND,
            Destination::Deconz,
            "",
            &BTreeMap::new(),
            &BTreeSet::new(),
            None,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("sequence 0"), "{error}");
        let espzb = convert(
            &rotated,
            None,
            BOUND,
            Destination::Espzb,
            "",
            &BTreeMap::new(),
            &BTreeSet::new(),
            None,
        )
        .unwrap();
        assert_eq!(espzb.backup.network_key.sequence_number, 2);
        // A deCONZ or ESPZB record holds no devices, so it does not become a host-stack record.
        assert!(movable("deconz", Destination::ZStack));
        assert!(movable("espzb", Destination::Deconz));
        assert!(!movable("deconz", Destination::HostStack));
        assert!(movable("zhs", Destination::Espzb));
        assert!(!movable("xbee", Destination::ZStack));
    }

    #[test]
    fn open_files_name_the_source_family_as_zigbee_herdsman_reads_it() {
        assert_eq!(
            Origin::of("znp", "ZNP/2.1/2.7.1/20240710").znp_version,
            Some(1)
        );
        assert_eq!(Origin::of("ember", "EZSP/13/7440").ezsp_version, Some(13));
        assert_eq!(
            Origin::of("espzb", "espzb/1.2/1.0.4").espzb_version,
            Some(1)
        );
        assert_eq!(
            Origin::of("deconz", "deconz/0x26780700/0x010b"),
            Origin::default()
        );
        let mut file = vec![];
        write_open(
            &zstack(),
            BOUND,
            "2026-10-14T00:00:00Z",
            Origin::of("ezsp", "EZSP/18/0811"),
            &mut file,
        )
        .unwrap();
        let file: serde_json::Value = serde_json::from_slice(&file).unwrap();
        assert_eq!(
            file["metadata"]["internal"],
            serde_json::json!({"creation_time":"2026-10-14T00:00:00Z","counters_bounded":true,"ezspVersion":18})
        );
        assert_eq!(file["network_key"]["frame_counter"], BOUND.network);
    }

    /// A host-stack record: four devices with their own keys and a keyless one, no seed.
    fn host_stack() -> Backup {
        let mut b = zstack();
        b.stack_specific.zstack = None;
        b.devices = vec![
            device(1, Some(0x11), false, true),
            device(2, Some(0x12), false, true),
            device(3, Some(0x13), true, true),
            device(4, Some(0x14), false, true),
            device(5, Some(0x15), true, false),
        ];
        b
    }
    fn ieee(last: u8) -> Hex<8> {
        Hex([0x00, 0x15, 0x8d, 0, 0, 0, 0, last])
    }
    /// SLZB-Ultima3's CC2674P10 with Z-Stack 3.x.0 build 20260310: three APS link keys.
    const SMALL: TableCapacity = TableCapacity {
        devices: 300,
        derived_keys: 300,
        stored_keys: 3,
    };

    #[test]
    fn zstack_destinations_keep_the_keys_their_tables_hold_by_priority() {
        let source = host_stack();
        let mut roles = BTreeMap::new();
        roles.insert(ieee(4), 1u8);
        roles.insert(ieee(2), 1u8);
        roles.insert(ieee(3), 2u8);
        // The routers first, then the end device and the device without an interview, each
        // in address order.
        let priority = key_priority(&source.devices, &roles);
        assert_eq!(priority, vec![ieee(2), ieee(4), ieee(1), ieee(3)]);
        let c = convert(
            &source,
            None,
            BOUND,
            Destination::ZStack,
            "ZNP/2.1/2.7.1/20260310",
            &roles,
            &BTreeSet::new(),
            Some((&SMALL, &priority)),
        )
        .unwrap();
        assert_eq!(c.left_out.link_keys_dropped, vec!["0x00158d0000000003"]);
        // Every device stays; the one left out keeps the network key without its own.
        assert_eq!(c.backup.devices.len(), 5);
        let keyed: Vec<Hex<8>> = c
            .backup
            .devices
            .iter()
            .filter(|d| d.link_key.is_some())
            .map(|d| d.ieee_address)
            .collect();
        assert_eq!(keyed, vec![ieee(1), ieee(2), ieee(4)]);
        zstack_fits(&c.backup, &SMALL).unwrap();
        // Without reported tables every key is written, and these tables refuse that record.
        let all = convert(
            &source,
            None,
            BOUND,
            Destination::ZStack,
            "ZNP/2.1/2.7.1/20260310",
            &roles,
            &BTreeSet::new(),
            None,
        )
        .unwrap();
        assert!(all.left_out.link_keys_dropped.is_empty());
        let error = zstack_fits(&all.backup, &SMALL).unwrap_err();
        assert!(error.to_string().contains("3 other link keys"), "{error}");
        // Another order leaves another device out.
        let reversed: Vec<Hex<8>> = priority.iter().rev().copied().collect();
        let other = convert(
            &source,
            None,
            BOUND,
            Destination::ZStack,
            "",
            &roles,
            &BTreeSet::new(),
            Some((&SMALL, &reversed)),
        )
        .unwrap();
        assert_eq!(other.left_out.link_keys_dropped, vec!["0x00158d0000000002"]);
    }

    #[test]
    fn seed_derived_keys_fill_the_trust_center_table_and_other_keys_the_aps_tables() {
        let mut source = zstack();
        // A seed whose rotations all differ, as a coordinator's random seed does.
        let seed: [u8; 16] = std::array::from_fn(|i| (i * 7 + 1) as u8);
        source.stack_specific.zstack = Some(Zstack {
            tclk_seed: Some(Key::from_bytes(&seed).unwrap()),
        });
        let mut nv = ieee(1).0;
        nv.reverse();
        // Device 1's key derives from the seed; device 2's does not.
        source.devices[0].link_key.as_mut().unwrap().key =
            Key::from_bytes(&zstack_derive(&seed, 5, &nv)).unwrap();
        assert_eq!(
            zstack_seed_shift(&seed, &zstack_derive(&seed, 5, &nv), &nv),
            Some(5)
        );
        assert_eq!(zstack_seed_shift(&seed, &[0x5a; 16], &nv), None);
        let priority = vec![ieee(1), ieee(2)];
        let fit = |derived_keys, stored_keys| {
            let mut b = Backup::from_bytes(&serde_json::to_vec(&source).unwrap()).unwrap();
            let capacity = TableCapacity {
                devices: 3,
                derived_keys,
                stored_keys,
            };
            fit_zstack(&mut b, &capacity, &priority).map(|dropped| (dropped, b))
        };
        let (dropped, b) = fit(1, 0).unwrap();
        assert_eq!(dropped, vec!["0x00158d0000000002"]);
        assert!(b.devices[0].link_key.is_some());
        let (dropped, _) = fit(0, 1).unwrap();
        assert_eq!(dropped, vec!["0x00158d0000000001"]);
        assert!(fit(1, 1).unwrap().0.is_empty());
        // Every device needs an address manager entry; that is never dropped.
        let mut b = zstack();
        let full = TableCapacity {
            devices: 2,
            derived_keys: 8,
            stored_keys: 8,
        };
        let error = fit_zstack(&mut b, &full, &priority).unwrap_err();
        assert!(error.to_string().contains("holds 2 devices"), "{error}");
    }

    fn copied(record: &Backup) -> Backup {
        Backup::from_bytes(&serde_json::to_vec(record).unwrap()).unwrap()
    }
    /// The record as `backend` captured it, as a checkpoint of one network.
    fn captured(backend: &str, record: Backup, native: Option<Extra>) -> Checkpoint {
        Checkpoint {
            metadata: crate::recovery::Metadata {
                network_id: uuid::Uuid::from_u128(1),
                coordinator_id: uuid::Uuid::from_u128(2),
                backend: backend.into(),
                firmware: "test@1".into(),
                captured_at: crate::model::now(),
                sha256: String::new(),
                restorable: true,
            },
            security: record,
            native: native.map(Box::new),
        }
    }

    #[test]
    fn a_checkpoint_keeps_the_higher_bound_of_the_one_it_replaces() {
        // Z-Stack may have used its saved counters plus its saving margin.
        let mut saved = zstack();
        saved.network_key.frame_counter = 500_000;
        let earlier = captured("znp", saved, None);
        assert_eq!(counter_floor(&earlier), 502_500);
        // A host-stack copy of the network from before it moved to Z-Stack ran behind.
        let mut behind = copied(&earlier.security);
        behind.network_key.frame_counter = 188_947;
        for link in behind
            .devices
            .iter_mut()
            .filter_map(|d| d.link_key.as_mut())
        {
            link.tx_counter = 188_947;
        }
        let mut next = captured("zhs", behind, None);
        assert!(keep_bound(&mut next, &earlier));
        // Its reservation now bounds every counter the Z-Stack radio may have used.
        assert_eq!(next.security.network_key.frame_counter, 502_499);
        assert!(
            next.security
                .devices
                .iter()
                .filter_map(|d| d.link_key.as_ref())
                .all(|k| k.tx_counter == 502_499)
        );
        assert_eq!(checkpoint_bound(&next).unwrap().network, 502_500);
        assert!(!keep_bound(&mut next, &earlier), "raised once is enough");
        // A capture of its own type at the earlier counters keeps them: the saving margin is
        // not added again on every Stop.
        let mut same = captured("znp", copied(&earlier.security), None);
        assert!(!keep_bound(&mut same, &earlier));
        assert_eq!(same.security.network_key.frame_counter, 500_000);
        // Another network key starts its counters again.
        let mut rotated = copied(&earlier.security);
        rotated.network_key.key = key(0x22);
        rotated.network_key.sequence_number = 1;
        rotated.network_key.frame_counter = 10;
        let mut rotated = captured("znp", rotated, None);
        assert!(!keep_bound(&mut rotated, &earlier));
        assert_eq!(rotated.security.network_key.frame_counter, 10);
        // An EmberZNet capture keeps its readings and raises the measured bound its restore
        // writes, which stays a valid bound above them.
        let low = CounterBound {
            network: 200_000,
            aps: 200_000,
        };
        let mut reading = copied(&earlier.security);
        reading.network_key.frame_counter = 150_000;
        let ember = convert(
            &reading,
            None,
            low,
            Destination::Ember,
            "EZSP/13/7440",
            &BTreeMap::new(),
            &BTreeSet::new(),
            None,
        )
        .unwrap();
        let mut ember = captured("ezsp", ember.backup, ember.native);
        assert_eq!(counter_floor(&ember), 200_000);
        assert!(keep_bound(&mut ember, &earlier));
        let native = ember.native.as_ref().unwrap();
        assert_eq!(
            native.counter_bound,
            Some(CounterBound {
                network: 502_500,
                aps: 502_500
            })
        );
        assert_eq!(ember.security.network_key.frame_counter, 150_000);
        native.validate(&ember.security).unwrap();
    }
}
