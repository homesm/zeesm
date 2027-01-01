//! Coordinator backups written by other Zigbee applications, read as untrusted input: Open
//! Coordinator Backup v1 files as zigpy (ZHA) and zigbee-herdsman (Zigbee2MQTT) write them,
//! and zigpy's own network backup format, which ZHA's backup download produces. The result is
//! the portable record zeesm restores from, with the facts its outgoing-counter bound needs.
//!
//! Field layouts are protocol facts, no code copied: zigpy fb63170 (`zigpy/backups.py`,
//! `zigpy/state.py`, GPL-3.0) writes addresses and keys of its own format as colon-separated
//! bytes, most significant first for addresses, and its Open Coordinator Backup files carry the
//! backup time in `metadata.internal.creation_time`; zigbee-herdsman 4320ae9
//! (`src/utils/backup.ts`, MIT) writes the PAN identifier and device network addresses without
//! leading zeros, the backup time in `metadata.internal.date` and the adapter family in
//! `metadata.internal.znpVersion`, `ezspVersion` or `espzbVersion`.
use crate::backup_native_ember::CounterBound;
use crate::coordinator_backup::{
    Backup, Device, Hex, Key, LIMIT, LinkKey, Metadata, NetworkKey, StackSpecific,
};
use age::secrecy::{ExposeSecret, ExposeSecretMut, SecretBox};
use anyhow::{Result, bail, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, de};
use std::{collections::BTreeMap, fmt, io::Read};

/// Z-Stack saves its frame counters to NV memory periodically, so a counter read from NV can
/// lag the last one the radio used; zigbee-herdsman restores Z-Stack backups 2,500 higher.
pub const ZSTACK_COUNTER_MARGIN: u32 = 2_500;
/// The ESPZB NCP protocol restores its frame counter 2,500 above a backup's
/// (espzb-ncp `docs/PROTOCOL.md`), because the ESP Zigbee SDK saves it periodically.
pub const ESPZB_COUNTER_MARGIN: u32 = 2_500;
/// Counters are read shortly before an application stamps its backup; the bound allows a
/// minute between the reading and the time written into the file.
const READING_WINDOW_MS: u64 = 60_000;
/// Frames already queued in the source radio when it stopped (more than any NCP's buffers).
const QUEUED_FRAMES: u64 = 1_024;

/// Which of the two file layouts the backup used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    OpenCoordinatorBackup,
    ZigpyNetworkBackup,
    /// A Zigbee2MQTT data directory without a coordinator backup: the network as its
    /// `configuration.yaml` and database name it, without frame counters.
    Zigbee2mqttConfiguration,
}
impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Self::OpenCoordinatorBackup => "open_coordinator_backup",
            Self::ZigpyNetworkBackup => "zigpy_network_backup",
            Self::Zigbee2mqttConfiguration => "zigbee2mqtt_configuration",
        }
    }
}
/// The radio family whose firmware kept the backup's counters, as far as the file says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Family {
    ZStack,
    Ember,
    Deconz,
    Xbee,
    Espzb,
    HostStack,
    /// A zeesm export, whose counters are already at their established bound.
    Bounded,
    Unknown,
}
impl Family {
    pub fn name(self) -> &'static str {
        match self {
            Self::ZStack => "znp",
            Self::Ember => "ezsp",
            Self::Deconz => "deconz",
            Self::Xbee => "xbee",
            Self::Espzb => "espzb",
            Self::HostStack => "zhs",
            Self::Bounded => "zeesm",
            Self::Unknown => "unknown",
        }
    }
    /// How far the file's counters can lag the last counter the source radio used.
    pub fn margin(self) -> Option<u32> {
        match self {
            Self::ZStack => Some(ZSTACK_COUNTER_MARGIN),
            Self::Espzb => Some(ESPZB_COUNTER_MARGIN),
            // bellows, zigpy-deconz and the EmberZNet adapter read the live counters; the host
            // stack's counter is a durable reservation.
            Self::Ember | Self::Deconz | Self::HostStack | Self::Bounded => Some(0),
            // XBee firmware reports no counter, and an unknown source's counters cannot be
            // bounded.
            Self::Xbee | Self::Unknown => None,
        }
    }
}
/// Why an imported backup's outgoing counters cannot be bounded; nothing may then be
/// written from it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unbounded {
    /// The file does not say when it was written.
    TimeUnknown,
    /// The file claims to be written in the future.
    TimeInFuture,
    /// The source radio's counters are not reported or not known to be current.
    SourceCounters,
    /// The bound passes the end of the frame counter range.
    Exhausted,
    /// A Zigbee2MQTT data directory without its coordinator backup records no counters.
    NoCoordinatorBackup,
}
impl Unbounded {
    pub fn code(self) -> &'static str {
        match self {
            Self::TimeUnknown => "backup_time_unknown",
            Self::TimeInFuture => "backup_time_in_future",
            Self::SourceCounters => "backup_counters_unknown",
            Self::Exhausted => "counter_range_exhausted",
            Self::NoCoordinatorBackup => "coordinator_backup_missing",
        }
    }
}

pub struct Imported {
    pub backup: Backup,
    pub format: Format,
    pub family: Family,
    /// When the source application wrote the backup.
    pub created_at: Option<DateTime<Utc>>,
}
impl Imported {
    /// The input buffer is cleared on return, including failed parse paths. Errors name the
    /// failing boundary only, never input excerpts or key material.
    pub fn read(input: &mut dyn Read) -> Result<Self> {
        let mut bytes = SecretBox::new(Box::new(Vec::new()));
        input
            .take(LIMIT as u64 + 1)
            .read_to_end(bytes.expose_secret_mut())
            .map_err(|_| anyhow::anyhow!("coordinator backup input failed"))?;
        Self::from_bytes(bytes.expose_secret())
    }
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= LIMIT && crate::json_input::allowed(bytes),
            "coordinator backup size/nesting exceeds bound"
        );
        // One shape is read at a time; the shapes share no required top-level member.
        #[derive(Deserialize)]
        struct Shape {
            #[serde(default)]
            metadata: Option<de::IgnoredAny>,
            #[serde(default)]
            network_info: Option<de::IgnoredAny>,
        }
        let shape: Shape = serde_json::from_slice(bytes)
            .map_err(|_| anyhow::anyhow!("the file is not a coordinator backup"))?;
        let imported = match (shape.metadata.is_some(), shape.network_info.is_some()) {
            (true, false) => {
                let file: Ocb = serde_json::from_slice(bytes).map_err(|_| {
                    anyhow::anyhow!("invalid or unsupported Open Coordinator Backup records")
                })?;
                file.into_imported()?
            }
            (false, true) => {
                let file: ZigpyBackup = serde_json::from_slice(bytes).map_err(|_| {
                    anyhow::anyhow!("invalid or unsupported zigpy network backup records")
                })?;
                file.into_imported()?
            }
            _ => bail!("the file is not a coordinator backup"),
        };
        imported.validate()?;
        Ok(imported)
    }
    fn validate(&self) -> Result<()> {
        self.backup.validate()?;
        let key = self.backup.network_key.key.bytes();
        // zigpy writes an unknown key as all 0xff; a network has a real key.
        ensure!(
            key != &[0xff; 16] && key != &[0; 16],
            "the backup holds no network key"
        );
        Ok(())
    }
    /// Exclusive upper bound on every outgoing counter the source could have used, provided it
    /// stopped before `now`: the file's highest counter, the family's saving margin, one counter
    /// per started millisecond since the file was written (a secured 2.4 GHz frame takes more
    /// than 2 ms of airtime), a minute between reading and stamping and the frames still queued.
    pub fn bound(&self, now: DateTime<Utc>) -> std::result::Result<CounterBound, Unbounded> {
        if self.format == Format::Zigbee2mqttConfiguration {
            return Err(Unbounded::NoCoordinatorBackup);
        }
        let created = self.created_at.ok_or(Unbounded::TimeUnknown)?;
        let elapsed = now.signed_duration_since(created).num_milliseconds();
        if elapsed < 0 {
            return Err(Unbounded::TimeInFuture);
        }
        let margin = self.family.margin().ok_or(Unbounded::SourceCounters)?;
        let base = self
            .backup
            .devices
            .iter()
            .filter_map(|d| d.link_key.as_ref().map(|k| k.tx_counter))
            .fold(self.backup.network_key.frame_counter, u32::max);
        let value = u64::from(base)
            + u64::from(margin)
            + elapsed as u64
            + READING_WINDOW_MS
            + QUEUED_FRAMES
            + 1;
        if value >= u64::from(u32::MAX) {
            return Err(Unbounded::Exhausted);
        }
        // APS and NWK counters share the bound, the ZHA convention for stacks whose APS
        // counter is not reported.
        Ok(CounterBound {
            network: value as u32,
            aps: value as u32,
        })
    }
}

/// A 16-bit address written as one to four hexadecimal digits, most significant first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Short(u16);
impl<'de> Deserialize<'de> for Short {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl de::Visitor<'_> for Visitor {
            type Value = Short;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("one to four hexadecimal digits")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Short, E> {
                if v.is_empty() || v.len() > 4 || !v.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(E::custom("invalid 16-bit address"));
                }
                u16::from_str_radix(v, 16)
                    .map(Short)
                    .map_err(|_| E::custom("invalid 16-bit address"))
            }
        }
        d.deserialize_str(Visitor)
    }
}
impl Short {
    fn hex(self) -> Hex<2> {
        Hex(self.0.to_be_bytes())
    }
}
/// Bytes written as two hexadecimal digits each, separated by colons (zigpy's own format).
fn colon_bytes<E: de::Error>(v: &str, out: &mut [u8]) -> Result<(), E> {
    let n = out.len();
    let text = v.as_bytes();
    if text.len() != n * 3 - 1 {
        return Err(E::custom("invalid colon-separated bytes"));
    }
    for (i, byte) in out.iter_mut().enumerate() {
        let at = i * 3;
        if i + 1 < n && text[at + 2] != b':' {
            return Err(E::custom("invalid colon-separated bytes"));
        }
        let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
        match (digit(text[at]), digit(text[at + 1])) {
            (Some(h), Some(l)) => *byte = h << 4 | l,
            _ => return Err(E::custom("invalid colon-separated bytes")),
        }
    }
    Ok(())
}
/// An address in zigpy's own format, most significant byte first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Colon(Hex<8>);
impl<'de> Deserialize<'de> for Colon {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl de::Visitor<'_> for Visitor {
            type Value = Colon;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an address as eight colon-separated bytes")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Colon, E> {
                let mut bytes = [0; 8];
                colon_bytes(v, &mut bytes)?;
                Ok(Colon(Hex(bytes)))
            }
        }
        d.deserialize_str(Visitor)
    }
}
/// A key in zigpy's own format, decoded straight into owned secret storage.
struct ColonKey(Key);
impl<'de> Deserialize<'de> for ColonKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl de::Visitor<'_> for Visitor {
            type Value = ColonKey;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a key as sixteen colon-separated bytes")
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<ColonKey, E> {
                let mut bytes = SecretBox::new(Box::new([0u8; 16]));
                colon_bytes(v, bytes.expose_secret_mut())?;
                Key::from_bytes(bytes.expose_secret())
                    .map(ColonKey)
                    .map_err(|_| E::custom("invalid key"))
            }
        }
        d.deserialize_str(Visitor)
    }
}

/// Open Coordinator Backup v1 as zigpy and zigbee-herdsman write it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ocb {
    metadata: OcbMetadata,
    #[serde(default)]
    stack_specific: StackSpecific,
    coordinator_ieee: Hex<8>,
    pan_id: Short,
    extended_pan_id: Hex<8>,
    channel: u8,
    #[serde(default)]
    channel_mask: Vec<u8>,
    security_level: u8,
    nwk_update_id: u8,
    network_key: NetworkKey,
    devices: Vec<OcbDevice>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OcbMetadata {
    format: String,
    version: u8,
    source: String,
    #[serde(default)]
    internal: Option<Internal>,
}
/// Originating-application metadata; only the backup time and the adapter family are read,
/// everything else is skipped without being kept.
#[derive(Deserialize)]
struct Internal {
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    creation_time: Option<String>,
    #[serde(default, rename = "znpVersion")]
    znp: Option<de::IgnoredAny>,
    #[serde(default, rename = "ezspVersion")]
    ezsp: Option<de::IgnoredAny>,
    #[serde(default, rename = "espzbVersion")]
    espzb: Option<de::IgnoredAny>,
    /// A zeesm export writes every counter at its established bound.
    #[serde(default)]
    counters_bounded: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OcbDevice {
    ieee_address: Hex<8>,
    #[serde(default)]
    nwk_address: Option<Short>,
    #[serde(default)]
    is_child: Option<bool>,
    #[serde(default)]
    link_key: Option<LinkKey>,
}
fn timestamp(value: Option<&str>) -> Result<Option<DateTime<Utc>>> {
    value
        .map(|v| {
            ensure!(v.len() <= 64, "invalid backup time");
            DateTime::parse_from_rfc3339(v)
                .map(|t| t.with_timezone(&Utc))
                .map_err(|_| anyhow::anyhow!("invalid backup time"))
        })
        .transpose()
}
fn family(source: &str, stack: &StackSpecific, internal: Option<&Internal>) -> Family {
    if stack.zhs.is_some() {
        return Family::HostStack;
    }
    if stack.zstack.is_some() {
        return Family::ZStack;
    }
    if stack.ezsp.is_some() {
        return Family::Ember;
    }
    let name = source.split_once('@').map_or(source, |(name, _)| name);
    match name {
        "zeesm" if internal.is_some_and(|i| i.counters_bounded == Some(true)) => Family::Bounded,
        "zigpy-znp" => Family::ZStack,
        "bellows" => Family::Ember,
        "zigpy-deconz" => Family::Deconz,
        "zigpy-xbee" => Family::Xbee,
        "zigbee-herdsman" => match internal {
            Some(i) if i.znp.is_some() => Family::ZStack,
            Some(i) if i.ezsp.is_some() => Family::Ember,
            Some(i) if i.espzb.is_some() => Family::Espzb,
            _ => Family::Unknown,
        },
        _ => Family::Unknown,
    }
}
/// No mask means the network's own channel.
fn mask(channel: u8, mask: Vec<u8>) -> Vec<u8> {
    if mask.is_empty() { vec![channel] } else { mask }
}
impl Ocb {
    fn into_imported(self) -> Result<Imported> {
        let internal = self.metadata.internal.as_ref();
        let created_at =
            timestamp(internal.and_then(|i| i.date.as_deref().or(i.creation_time.as_deref())))?;
        let family = family(&self.metadata.source, &self.stack_specific, internal);
        let backup = Backup {
            metadata: Metadata {
                format: self.metadata.format,
                version: self.metadata.version,
                source: self.metadata.source,
                internal: None,
            },
            stack_specific: self.stack_specific,
            coordinator_ieee: self.coordinator_ieee,
            pan_id: self.pan_id.hex(),
            extended_pan_id: self.extended_pan_id,
            channel: self.channel,
            channel_mask: mask(self.channel, self.channel_mask),
            security_level: self.security_level,
            nwk_update_id: self.nwk_update_id,
            network_key: self.network_key,
            devices: self
                .devices
                .into_iter()
                .map(|d| Device {
                    ieee_address: d.ieee_address,
                    nwk_address: d.nwk_address.map(Short::hex),
                    // The format makes the member optional and true when absent.
                    is_child: d.is_child.unwrap_or(true),
                    link_key: d.link_key,
                })
                .collect(),
        };
        Ok(Imported {
            backup,
            format: Format::OpenCoordinatorBackup,
            family,
            created_at,
        })
    }
}

/// zigpy's own network backup (`NetworkBackup.as_dict`), which ZHA downloads.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ZigpyBackup {
    version: u8,
    backup_time: String,
    network_info: ZigpyNetwork,
    node_info: ZigpyNode,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ZigpyNode {
    nwk: Short,
    ieee: Colon,
    logical_type: String,
    #[serde(default, rename = "model")]
    _model: Option<de::IgnoredAny>,
    #[serde(default, rename = "manufacturer")]
    _manufacturer: Option<de::IgnoredAny>,
    #[serde(default, rename = "version")]
    _version: Option<de::IgnoredAny>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ZigpyKey {
    key: ColonKey,
    tx_counter: u32,
    rx_counter: u32,
    seq: u8,
    partner_ieee: Colon,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ZigpyNetwork {
    extended_pan_id: Colon,
    pan_id: Short,
    nwk_update_id: u8,
    #[serde(default)]
    nwk_manager_id: Option<Short>,
    channel: u8,
    #[serde(default)]
    channel_mask: Vec<u8>,
    security_level: u8,
    network_key: ZigpyKey,
    /// Read so that its key is held in cleared storage; the trust-center key devices join with
    /// is not a restore input.
    #[serde(default)]
    tc_link_key: Option<ZigpyKey>,
    #[serde(default)]
    key_table: Vec<ZigpyKey>,
    #[serde(default)]
    children: Vec<Colon>,
    #[serde(default, rename = "route_table")]
    _route_table: Option<de::IgnoredAny>,
    #[serde(default, rename = "tx_power")]
    _tx_power: Option<de::IgnoredAny>,
    #[serde(default)]
    nwk_addresses: BTreeMap<Colon, Short>,
    #[serde(default)]
    stack_specific: StackSpecific,
    #[serde(default, rename = "metadata")]
    _metadata: Option<de::IgnoredAny>,
    source: String,
}
impl ZigpyBackup {
    fn into_imported(self) -> Result<Imported> {
        ensure!(
            self.version <= 1 && self.node_info.logical_type == "coordinator",
            "the backup is not of a coordinator"
        );
        ensure!(
            self.node_info.nwk.0 == 0,
            "the backup is not of a coordinator"
        );
        let created_at = timestamp(Some(&self.backup_time))?;
        let n = self.network_info;
        let _ = (n.nwk_manager_id, n.tc_link_key);
        let family = family(&n.source, &n.stack_specific, None);
        // The device list zigpy itself derives for Open Coordinator Backup files: every
        // device with a known network address, every child and every key-table partner.
        let mut devices: BTreeMap<Hex<8>, Device> = BTreeMap::new();
        for (ieee, nwk) in n.nwk_addresses {
            devices.insert(
                ieee.0,
                Device {
                    ieee_address: ieee.0,
                    nwk_address: Some(nwk.hex()),
                    is_child: false,
                    link_key: None,
                },
            );
        }
        for ieee in n.children {
            devices
                .entry(ieee.0)
                .or_insert_with(|| Device {
                    ieee_address: ieee.0,
                    nwk_address: None,
                    is_child: true,
                    link_key: None,
                })
                .is_child = true;
        }
        for entry in n.key_table {
            let device = devices
                .entry(entry.partner_ieee.0)
                .or_insert_with(|| Device {
                    ieee_address: entry.partner_ieee.0,
                    nwk_address: None,
                    is_child: false,
                    link_key: None,
                });
            ensure!(device.link_key.is_none(), "duplicate link key");
            device.link_key = Some(LinkKey {
                key: entry.key.0,
                rx_counter: entry.rx_counter,
                tx_counter: entry.tx_counter,
            });
        }
        let backup = Backup {
            metadata: Metadata {
                format: "zigpy/open-coordinator-backup".into(),
                version: 1,
                source: n.source,
                internal: None,
            },
            stack_specific: n.stack_specific,
            coordinator_ieee: self.node_info.ieee.0,
            pan_id: n.pan_id.hex(),
            extended_pan_id: n.extended_pan_id.0,
            channel: n.channel,
            channel_mask: mask(n.channel, n.channel_mask),
            security_level: n.security_level,
            nwk_update_id: n.nwk_update_id,
            network_key: NetworkKey {
                key: n.network_key.key.0,
                sequence_number: n.network_key.seq,
                frame_counter: n.network_key.tx_counter,
            },
            devices: devices.into_values().collect(),
        };
        Ok(Imported {
            backup,
            format: Format::ZigpyNetworkBackup,
            family,
            created_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn key(seed: u8) -> String {
        hex::encode([seed; 16])
    }
    fn colon(bytes: &[u8]) -> String {
        bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":")
    }
    /// Zigbee2MQTT's coordinator_backup.json: unpadded PAN identifier and network addresses,
    /// a device without a link key and the backup time in `internal.date`.
    fn z2m() -> serde_json::Value {
        serde_json::json!({
            "metadata": {"format": "zigpy/open-coordinator-backup", "version": 1,
                "source": "zigbee-herdsman@6.1.0",
                "internal": {"date": "2026-10-12T08:00:00.000Z", "znpVersion": 2}},
            "stack_specific": {"zstack": {"tclk_seed": key(0x31)}},
            "coordinator_ieee": "00124b0012345678", "pan_id": "a62",
            "extended_pan_id": "dddddddddddddddd", "nwk_update_id": 0, "security_level": 5,
            "channel": 15, "channel_mask": [15],
            "network_key": {"key": key(0x11), "sequence_number": 0, "frame_counter": 4000},
            "devices": [
                {"nwk_address": "1f", "ieee_address": "00158d0001020304", "is_child": true,
                 "link_key": {"key": key(0x21), "rx_counter": 3, "tx_counter": 9000}},
                {"nwk_address": "8a2b", "ieee_address": "00158d0001020305", "is_child": false}
            ]
        })
    }
    fn parse(value: serde_json::Value) -> Result<Imported> {
        Imported::from_bytes(&serde_json::to_vec(&value).unwrap())
    }

    #[test]
    fn zigbee2mqtt_backups_keep_unpadded_addresses_and_their_time() {
        let imported = parse(z2m()).unwrap();
        assert_eq!(imported.format, Format::OpenCoordinatorBackup);
        assert_eq!(imported.family, Family::ZStack);
        let b = &imported.backup;
        assert_eq!(b.pan_id.0, [0x0a, 0x62]);
        assert_eq!(b.devices[0].nwk_address, Some(Hex([0x00, 0x1f])));
        assert!(b.devices[0].is_child && !b.devices[1].is_child);
        assert!(b.devices[1].link_key.is_none());
        assert_eq!(
            imported.created_at,
            Some(Utc.with_ymd_and_hms(2026, 10, 12, 8, 0, 0).unwrap())
        );
        // Originating-application metadata is not kept as restore input.
        assert!(b.metadata.internal.is_none());
    }

    #[test]
    fn the_bound_covers_the_saving_margin_airtime_since_the_backup_and_the_queue() {
        let imported = parse(z2m()).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 10, 12, 9, 0, 0).unwrap();
        // The highest counter is a link key's 9,000; one hour is 3,600,000 ms.
        let expected = 9_000 + 2_500 + 3_600_000 + 60_000 + 1_024 + 1;
        assert_eq!(
            imported.bound(now),
            Ok(CounterBound {
                network: expected,
                aps: expected
            })
        );
        let early = Utc.with_ymd_and_hms(2026, 10, 12, 7, 59, 59).unwrap();
        assert_eq!(imported.bound(early), Err(Unbounded::TimeInFuture));
        let late = Utc.with_ymd_and_hms(2026, 12, 31, 0, 0, 0).unwrap();
        assert_eq!(imported.bound(late), Err(Unbounded::Exhausted));
        // The EmberZNet adapter reads live counters: no saving margin.
        let mut ember = z2m();
        ember["metadata"]["internal"] =
            serde_json::json!({"date": "2026-10-12T08:00:00Z", "ezspVersion": 13});
        ember["stack_specific"] = serde_json::json!({"ezsp": {"hashed_tclk": key(0x41)}});
        let ember = parse(ember).unwrap();
        assert_eq!(ember.family, Family::Ember);
        assert_eq!(
            ember.bound(now).unwrap().network,
            9_000 + 3_600_000 + 60_000 + 1_024 + 1
        );
    }

    #[test]
    fn backups_without_time_or_known_counters_are_never_bounded() {
        let mut undated = z2m();
        undated["metadata"]["internal"] = serde_json::json!({"znpVersion": 2});
        let now = Utc.with_ymd_and_hms(2026, 10, 12, 9, 0, 0).unwrap();
        assert_eq!(
            parse(undated).unwrap().bound(now),
            Err(Unbounded::TimeUnknown)
        );
        let mut xbee = z2m();
        xbee["metadata"]["source"] = "zigpy-xbee@0.21.0".into();
        xbee["metadata"]["internal"] =
            serde_json::json!({"creation_time": "2026-10-12T08:00:00+00:00"});
        xbee["stack_specific"] = serde_json::json!({});
        assert_eq!(
            parse(xbee).unwrap().bound(now),
            Err(Unbounded::SourceCounters)
        );
    }

    #[test]
    fn untrusted_backups_with_unknown_or_malformed_members_are_refused() {
        let mut extra = z2m();
        extra["stack_specific"]["zboss"] = serde_json::json!({"secret": key(1)});
        assert!(parse(extra).is_err());
        let mut device = z2m();
        device["devices"][0]["install_code"] = key(2).into();
        assert!(parse(device).is_err());
        let mut wide = z2m();
        wide["pan_id"] = "1a2b3".into();
        assert!(parse(wide).is_err());
        let mut unknown_key = z2m();
        unknown_key["network_key"]["key"] = "ff".repeat(16).into();
        assert!(parse(unknown_key).is_err());
        let mut coordinator = z2m();
        coordinator["devices"][0]["ieee_address"] = "00124b0012345678".into();
        assert!(parse(coordinator).is_err());
        assert!(Imported::from_bytes(b"{\"metadata\":1,\"network_info\":2}").is_err());
        assert!(Imported::from_bytes(b"[]").is_err());
        // Errors carry no key material.
        let mut bad = z2m();
        bad["network_key"]["key"] = "zz".repeat(16).into();
        let message = format!("{:#}", parse(bad).err().unwrap());
        assert!(
            !message.contains("zz") && !message.contains(&key(0x11)),
            "{message}"
        );
    }

    /// ZHA's download: zigpy's own format with colon-separated addresses and keys, children
    /// listed separately and key-table partners carrying the link keys.
    #[test]
    fn zigpy_network_backups_become_portable_records() {
        let coordinator = [0x00, 0x12, 0x4b, 0x00, 0x12, 0x34, 0x56, 0x78];
        let child = [0x00, 0x15, 0x8d, 0x00, 0x01, 0x02, 0x03, 0x04];
        let router = [0x00, 0x15, 0x8d, 0x00, 0x01, 0x02, 0x03, 0x05];
        let value = serde_json::json!({
            "version": 1, "backup_time": "2026-10-12T08:00:00.123456+00:00",
            "network_info": {
                "extended_pan_id": colon(&[0xdd; 8]), "pan_id": "1A62", "nwk_update_id": 2,
                "nwk_manager_id": "0000", "channel": 20, "channel_mask": [20],
                "security_level": 5,
                "network_key": {"key": colon(&[0x11; 16]), "tx_counter": 77, "rx_counter": 0,
                    "seq": 1, "partner_ieee": colon(&[0xff; 8])},
                "tc_link_key": {"key": colon(b"ZigBeeAlliance09"), "tx_counter": 5,
                    "rx_counter": 0, "seq": 0, "partner_ieee": colon(&coordinator)},
                "key_table": [{"key": colon(&[0x21; 16]), "tx_counter": 10, "rx_counter": 4,
                    "seq": 0, "partner_ieee": colon(&child)}],
                "children": [colon(&child)],
                "route_table": {}, "tx_power": null,
                "nwk_addresses": {colon(&child): "001F", colon(&router): "8A2B"},
                "stack_specific": {"ezsp": {"hashed_tclk": key(0x41)}},
                "metadata": {"ezsp": {"stack_version": 13}}, "source": "bellows@0.45.0"
            },
            "node_info": {"nwk": "0000", "ieee": colon(&coordinator),
                "logical_type": "coordinator", "model": "SkyConnect",
                "manufacturer": "Nabu Casa", "version": "7.4.4.0"}
        });
        let imported = parse(value.clone()).unwrap();
        assert_eq!(imported.format, Format::ZigpyNetworkBackup);
        assert_eq!(imported.family, Family::Ember);
        let b = &imported.backup;
        assert_eq!(b.coordinator_ieee.0, coordinator);
        assert_eq!(b.pan_id.0, [0x1a, 0x62]);
        assert_eq!(b.network_key.sequence_number, 1);
        assert_eq!(b.network_key.frame_counter, 77);
        assert_eq!(b.devices.len(), 2);
        let c = b
            .devices
            .iter()
            .find(|d| d.ieee_address.0 == child)
            .unwrap();
        assert!(c.is_child && c.nwk_address == Some(Hex([0x00, 0x1f])));
        assert_eq!(c.link_key.as_ref().unwrap().key.bytes(), &[0x21; 16]);
        let r = b
            .devices
            .iter()
            .find(|d| d.ieee_address.0 == router)
            .unwrap();
        assert!(!r.is_child && r.link_key.is_none());
        let mut router_backup = value.clone();
        router_backup["node_info"]["logical_type"] = "router".into();
        assert!(parse(router_backup).is_err());
        let mut malformed = value;
        malformed["network_info"]["network_key"]["key"] = "11-11".into();
        assert!(parse(malformed).is_err());
    }
}
