//! A Zigbee2MQTT data directory, read as untrusted input from a folder on the gateway host or
//! from an uploaded ZIP archive of it (as Zigbee2MQTT's own `backup` request writes one):
//! `configuration.yaml` (network settings and key, device and group names, also from the
//! files it names and from `secret.yaml`), `database.db` (devices with their interview data
//! and reporting configuration, groups with their members) and `coordinator_backup.json`.
//! Only the members zeesm uses are read, strictly; everything else is skipped without being
//! kept. Keys go into cleared storage, and errors name the file and line, never content.
//!
//! Layouts are facts, no code copied: zigbee-herdsman 4320ae9 (MIT) writes `database.db` one
//! JSON object per line (`src/controller/database.ts`, `model/device.ts`, `model/endpoint.ts`,
//! `model/group.ts`); Zigbee2MQTT 06a17a6 (GPL-3.0) reads `configuration.yaml` with its
//! defaults, separate device and group files and `!secret` values
//! (`lib/util/settings.ts`, `settings.schema.json`) and zips the data directory without its
//! `log` and `ota` folders (`lib/extension/bridge.ts`).
use crate::{
    coordinator_backup::{Backup, Device, Hex, Key, Metadata, NetworkKey},
    coordinator_import::{Family, Format, Imported},
    radio::{Description, Endpoint, InterviewAttribute},
    reporting::Configured,
    yaml_input::Node,
    zip_input::Archive,
};
use age::secrecy::{ExposeSecret, ExposeSecretMut, SecretBox};
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{Read, Seek},
    path::{Path, PathBuf},
};

/// An uploaded archive of a data directory is at most this large.
pub const ARCHIVE_LIMIT: u64 = 32 * 1024 * 1024;
const DATABASE_LIMIT: usize = 16 * 1024 * 1024;
const LINE_LIMIT: usize = 1024 * 1024;
/// Database entries (devices and groups) read at most.
const ENTRIES: usize = 4_096;
const GROUPS: usize = 1_024;
const GROUP_MEMBERS: usize = 256;
/// Device and group files `configuration.yaml` may name.
const SETTING_FILES: usize = 8;
/// Device names of at most this many bytes, as zeesm's own names.
const NAME_BYTES: usize = 128;
/// Listed devices per report entry; the counts cover the rest.
const LISTED: usize = 32;
/// Zigbee2MQTT's documented defaults for network values its configuration leaves out.
const DEFAULT_PAN_ID: u16 = 0x1a62;
const DEFAULT_EXTENDED_PAN_ID: [u8; 8] = [0xdd; 8];
const DEFAULT_CHANNEL: u8 = 11;
/// The network key Zigbee2MQTT used when its configuration named none; it is published.
const DEFAULT_NETWORK_KEY: [u8; 16] = [1, 3, 5, 7, 9, 11, 13, 15, 0, 2, 4, 6, 8, 10, 12, 13];
/// zigbee-herdsman's group for binding remotes without another target.
const DEFAULT_BIND_GROUP: u16 = 901;
/// Zigbee2MQTT's MQTT base topic when its configuration names none.
const DEFAULT_BASE_TOPIC: &str = "zigbee2mqtt";

/// A directory zeesm can read but cannot take over as it is: its files contradict each
/// other, or it lacks what a takeover needs. `code` is the API error code.
#[derive(Debug)]
pub struct Refusal {
    pub code: &'static str,
    message: String,
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Refusal {}
fn refusal(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    Refusal {
        code,
        message: message.into(),
    }
    .into()
}

/// One device of the directory, as the gateway will record it.
pub struct DeviceRecord {
    /// `0x` and 16 lowercase hexadecimal digits.
    pub ieee: String,
    pub nwk: Option<u16>,
    /// The name Zigbee2MQTT showed, when it is not the IEEE address and zeesm accepts it.
    pub name: Option<String>,
    /// The interview Zigbee2MQTT completed, when it describes the device validly.
    pub descriptor: Option<Description>,
    pub reportings: Vec<Configured>,
}
pub struct GroupRecord {
    pub id: u16,
    pub name: String,
    /// Device IEEE address and endpoint of each member.
    pub members: Vec<(String, u8)>,
}
/// Zigbee2MQTT's Home Assistant discovery, when its configuration had it on: every entity it
/// published has the unique ID `<ieee>_<object>_<base topic>`, and its devices the identifier
/// `zigbee2mqtt_<ieee>` (Zigbee2MQTT 06a17a6, `lib/extension/homeassistant.ts`).
pub struct Discovery {
    pub base_topic: String,
    /// `folder` or `archive`, and the files read: the identities' provenance.
    pub input: &'static str,
    pub files: Vec<String>,
}
#[derive(Default)]
pub struct Records {
    pub devices: Vec<DeviceRecord>,
    pub groups: Vec<GroupRecord>,
    pub discovery: Option<Discovery>,
}
impl Records {
    /// A bounded estimate of the records' allocation, charged while they travel to the
    /// application task.
    pub fn cost(&self) -> usize {
        let description = |d: &Description| {
            256 + d.ieee.capacity()
                + d.manufacturer.capacity()
                + d.model.capacity()
                + d.firmware.as_ref().map_or(0, String::capacity)
                + 2 * (d.clusters.capacity() + d.output_clusters.capacity())
                + d.interview_attributes.capacity() * std::mem::size_of::<InterviewAttribute>()
                + d.additional_endpoints
                    .iter()
                    .map(|e| {
                        std::mem::size_of::<Endpoint>()
                            + 2 * (e.input_clusters.capacity() + e.output_clusters.capacity())
                    })
                    .sum::<usize>()
                + d.identity_bytes
                    .values()
                    .map(|v| 64 + v.capacity())
                    .sum::<usize>()
        };
        self.devices
            .iter()
            .map(|d| {
                std::mem::size_of::<DeviceRecord>()
                    + d.ieee.capacity()
                    + d.name.as_ref().map_or(0, String::capacity)
                    + d.reportings.capacity() * std::mem::size_of::<Configured>()
                    + d.descriptor.as_ref().map_or(0, description)
            })
            .sum::<usize>()
            + self
                .groups
                .iter()
                .map(|g| {
                    std::mem::size_of::<GroupRecord>()
                        + g.name.capacity()
                        + g.members
                            .iter()
                            .map(|(i, _)| 32 + i.capacity())
                            .sum::<usize>()
                })
                .sum::<usize>()
            + self.discovery.as_ref().map_or(0, |d| {
                std::mem::size_of::<Discovery>()
                    + d.base_topic.capacity()
                    + d.files.iter().map(|f| 24 + f.capacity()).sum::<usize>()
            })
    }
}
pub struct Directory {
    pub imported: Imported,
    pub records: Records,
    /// The `zigbee2mqtt` part of the import report.
    pub summary: Value,
}

/// Where the directory's files come from.
enum Source<R> {
    Folder(PathBuf),
    Archive(Archive<R>, String),
}
impl<R: Read + Seek> Source<R> {
    /// The file named `name` (a plain file name), at most `limit` bytes; `None` when absent.
    fn read(&mut self, name: &str, limit: usize) -> Result<Option<SecretBox<Vec<u8>>>> {
        ensure!(
            !name.is_empty()
                && name.len() <= 128
                && !name.contains(['/', '\\', '\0'])
                && name != "."
                && name != "..",
            "configuration.yaml names a file outside the data directory"
        );
        let bytes = match self {
            Self::Folder(path) => {
                let file = path.join(name);
                match std::fs::symlink_metadata(&file) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(_) => bail!("{name} cannot be read"),
                    // Only the directory's own regular files are read, never a link elsewhere.
                    Ok(m) if m.file_type().is_symlink() => {
                        bail!("{name} is a link; only regular files of the data directory are read")
                    }
                    Ok(_) => crate::file_input::read(&file, limit, false).map_err(|_| {
                        anyhow::anyhow!("{name} cannot be read or exceeds its byte limit")
                    })?,
                }
            }
            Self::Archive(archive, root) => {
                match archive
                    .member(&format!("{root}{name}"), limit)
                    .map_err(|e| anyhow::anyhow!("{name} in the archive: {e}"))?
                {
                    Some(bytes) => bytes,
                    None => return Ok(None),
                }
            }
        };
        Ok(Some(SecretBox::new(Box::new(bytes))))
    }
    fn kind(&self) -> &'static str {
        match self {
            Self::Folder(_) => "folder",
            Self::Archive(..) => "archive",
        }
    }
}

/// Reads the data directory at `path` on the gateway host.
pub fn read_folder(path: &Path) -> Result<Directory> {
    ensure!(
        path.is_absolute(),
        "the data directory must be given as an absolute path"
    );
    let metadata = std::fs::metadata(path)
        .map_err(|_| anyhow::anyhow!("the data directory does not exist or cannot be read"))?;
    ensure!(metadata.is_dir(), "the path is not a directory");
    read(Source::<std::fs::File>::Folder(path.to_owned()))
}

/// Reads an uploaded archive of a data directory: the files at its top level, or in its one
/// top-level folder when the folder itself was archived.
pub fn read_archive<R: Read + Seek>(reader: R, length: u64) -> Result<Directory> {
    ensure!(
        length <= ARCHIVE_LIMIT,
        "the archive exceeds its byte limit"
    );
    let archive = Archive::open(reader, length)?;
    let known = [
        "configuration.yaml",
        "database.db",
        "coordinator_backup.json",
    ];
    let root = if archive.names().any(|n| known.contains(&n)) {
        String::new()
    } else {
        let folders = archive
            .names()
            .filter_map(|n| n.split_once('/').map(|(folder, _)| folder))
            .collect::<std::collections::BTreeSet<_>>();
        match folders.into_iter().collect::<Vec<_>>().as_slice() {
            [folder]
                if archive
                    .names()
                    .any(|n| known.iter().any(|k| n == format!("{folder}/{k}"))) =>
            {
                format!("{folder}/")
            }
            _ => bail!("the archive holds no Zigbee2MQTT data directory"),
        }
    };
    read(Source::Archive(archive, root))
}

/// What `configuration.yaml` says.
#[derive(Default)]
struct Settings {
    pan_id: Option<u16>,
    extended_pan_id: Option<[u8; 8]>,
    channel: Option<u8>,
    network_key: Option<Key>,
    /// The configuration left a value for Zigbee2MQTT to generate on its first start.
    generate: bool,
    base_topic: Option<String>,
    adapter: Option<String>,
    home_assistant: bool,
    names: BTreeMap<String, String>,
    group_names: BTreeMap<u16, String>,
    files: Vec<String>,
}

fn read<R: Read + Seek>(mut source: Source<R>) -> Result<Directory> {
    let kind = source.kind();
    // A directory without its database and coordinator backup describes no network to take
    // over, whatever its configuration says.
    let database_bytes = source.read("database.db", DATABASE_LIMIT)?;
    let backup_bytes = source.read("coordinator_backup.json", crate::coordinator_backup::LIMIT)?;
    ensure!(
        database_bytes.is_some() || backup_bytes.is_some(),
        "the directory holds neither database.db nor coordinator_backup.json"
    );
    let mut files = vec![];
    let settings = match source.read("configuration.yaml", crate::yaml_input::LIMIT)? {
        Some(bytes) => {
            files.push("configuration.yaml".to_owned());
            settings(&mut source, bytes.expose_secret())?
        }
        None => Settings::default(),
    };
    files.extend(settings.files.iter().cloned());
    let database = match database_bytes {
        Some(bytes) => {
            files.push("database.db".to_owned());
            database(bytes.expose_secret())?
        }
        None => Database::default(),
    };
    let backup = match backup_bytes {
        Some(bytes) => {
            files.push("coordinator_backup.json".to_owned());
            Some(
                Imported::from_bytes(bytes.expose_secret())
                    .map_err(|e| anyhow::anyhow!("coordinator_backup.json: {e}"))?,
            )
        }
        None => None,
    };
    let imported = match backup {
        Some(imported) => {
            consistent(&settings, &database, &imported)?;
            imported
        }
        None => from_configuration(&settings, &database)?,
    };
    let coordinator = imported.backup.coordinator_ieee.external();
    let mut records = Records::default();
    let mut not_described = vec![];
    let mut names_refused = vec![];
    for entry in database.devices {
        if entry.ieee == coordinator {
            continue;
        }
        let name = settings.names.get(&entry.ieee).and_then(|name| {
            let trimmed = name.trim();
            if trimmed.eq_ignore_ascii_case(&entry.ieee) {
                None
            } else if trimmed.is_empty()
                || trimmed.len() > NAME_BYTES
                || trimmed.chars().any(char::is_control)
            {
                names_refused.push(entry.ieee.clone());
                None
            } else {
                Some(trimmed.to_owned())
            }
        });
        if entry.descriptor.is_none() {
            not_described.push(entry.ieee.clone());
        }
        records.devices.push(DeviceRecord {
            ieee: entry.ieee,
            nwk: entry.nwk,
            name,
            descriptor: entry.descriptor,
            reportings: entry.reportings,
        });
    }
    // Devices the coordinator backup names that the database does not know wait for their
    // interview.
    for d in &imported.backup.devices {
        let ieee = d.ieee_address.external();
        if !records.devices.iter().any(|r| r.ieee == ieee) {
            not_described.push(ieee.clone());
            records.devices.push(DeviceRecord {
                ieee,
                nwk: d.nwk_address.map(|n| u16::from_be_bytes(n.0)),
                name: None,
                descriptor: None,
                reportings: vec![],
            });
        }
    }
    let described = records
        .devices
        .iter()
        .filter(|d| d.descriptor.is_some())
        .map(|d| d.ieee.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let mut members_waiting = 0;
    for group in database.groups {
        members_waiting += group
            .members
            .iter()
            .filter(|(ieee, _)| !described.contains(ieee.as_str()))
            .count();
        let name = settings
            .group_names
            .get(&group.id)
            .cloned()
            .unwrap_or_else(|| {
                if group.id == DEFAULT_BIND_GROUP {
                    "default_bind_group".to_owned()
                } else {
                    group.id.to_string()
                }
            });
        records.groups.push(GroupRecord {
            id: group.id,
            name,
            members: group.members,
        });
    }
    // Identities are kept for a base topic the identity store can hold; the check reports how
    // many devices keep their Home Assistant entities.
    records.discovery = settings
        .home_assistant
        .then(|| {
            settings
                .base_topic
                .clone()
                .unwrap_or_else(|| DEFAULT_BASE_TOPIC.to_owned())
        })
        .filter(|topic| !topic.is_empty() && topic.len() <= 256)
        .map(|base_topic| Discovery {
            base_topic,
            input: kind,
            files: files.clone(),
        });
    let listed = |list: &[String]| json!(list.iter().take(LISTED).collect::<Vec<_>>());
    let summary = json!({
        "source": kind,
        "files": files,
        "base_topic": settings.base_topic,
        "adapter": settings.adapter,
        "home_assistant": settings.home_assistant,
        "home_assistant_identities": if records.discovery.is_some() { records.devices.len() } else { 0 },
        "default_network_key": imported.backup.network_key.key.bytes() == &DEFAULT_NETWORK_KEY,
        "devices": records.devices.len(),
        "described": records.devices.iter().filter(|d| d.descriptor.is_some()).count(),
        "named": records.devices.iter().filter(|d| d.name.is_some()).count(),
        "configured_reportings": records.devices.iter().map(|d| d.reportings.len()).sum::<usize>(),
        "groups": records.groups.len(),
        "group_members": records.groups.iter().map(|g| g.members.len()).sum::<usize>(),
        "left_out": {
            "not_described": not_described.len(),
            "not_described_devices": listed(&not_described),
            "green_power": database.green_power.len(),
            "green_power_devices": listed(&database.green_power),
            "names_refused": names_refused.len(),
            "names_refused_devices": listed(&names_refused),
            "group_members_waiting": members_waiting,
        },
    });
    Ok(Directory {
        imported,
        records,
        summary,
    })
}

/// A plain IEEE address `0x` and 16 hexadecimal digits, lowercase.
fn ieee(text: &str) -> Option<String> {
    let digits = text.strip_prefix("0x")?;
    (digits.len() == 16 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("0x{}", digits.to_ascii_lowercase()))
        .filter(|v| v != "0x0000000000000000" && v != "0xffffffffffffffff")
}

fn settings<R: Read + Seek>(source: &mut Source<R>, bytes: &[u8]) -> Result<Settings> {
    let document =
        crate::yaml_input::parse(bytes).map_err(|e| anyhow::anyhow!("configuration.yaml {e}"))?;
    ensure!(
        document.is_null() || matches!(document, Node::Mapping(_)),
        "configuration.yaml is not a mapping"
    );
    let mut s = Settings::default();
    let text = |node: Option<&Node>, what: &str| -> Result<Option<String>> {
        match node {
            None => Ok(None),
            Some(n) if n.is_null() => Ok(None),
            Some(n) => n
                .text()
                .filter(|t| t.len() <= 256 && !t.chars().any(char::is_control))
                .map(|t| Some(t.to_owned()))
                .ok_or_else(|| anyhow::anyhow!("configuration.yaml: {what} is invalid")),
        }
    };
    if let Some(mqtt) = document.get("mqtt") {
        s.base_topic = text(mqtt.get("base_topic"), "mqtt.base_topic")?;
    }
    if let Some(serial) = document.get("serial") {
        s.adapter = text(serial.get("adapter"), "serial.adapter")?;
    }
    s.home_assistant = match document.get("homeassistant") {
        None => false,
        Some(n) if n.is_null() => false,
        Some(n) => match n.boolean() {
            Some(value) => value,
            None => n.get("enabled").and_then(Node::boolean).unwrap_or(true),
        },
    };
    if let Some(advanced) = document.get("advanced").filter(|n| !n.is_null()) {
        match advanced.get("pan_id").filter(|n| !n.is_null()) {
            None => {}
            Some(n) if n.text() == Some("GENERATE") => s.generate = true,
            Some(n) => {
                let value = n
                    .integer()
                    .filter(|v| (1..=0xfffe).contains(v))
                    .ok_or_else(|| {
                        anyhow::anyhow!("configuration.yaml: advanced.pan_id is invalid")
                    })?;
                s.pan_id = Some(value as u16);
            }
        }
        match advanced.get("ext_pan_id").filter(|n| !n.is_null()) {
            None => {}
            Some(n) if n.text() == Some("GENERATE") => s.generate = true,
            Some(n) => {
                let mut value = [0; 8];
                bytes_of(n, &mut value).ok_or_else(|| {
                    anyhow::anyhow!("configuration.yaml: advanced.ext_pan_id is invalid")
                })?;
                s.extended_pan_id = Some(value);
            }
        }
        if let Some(n) = advanced.get("channel").filter(|n| !n.is_null()) {
            let value = n
                .integer()
                .filter(|v| (11..=26).contains(v))
                .ok_or_else(|| {
                    anyhow::anyhow!("configuration.yaml: advanced.channel is invalid")
                })?;
            s.channel = Some(value as u8);
        }
        match advanced.get("network_key").filter(|n| !n.is_null()) {
            None => {}
            Some(n) if n.text() == Some("GENERATE") => s.generate = true,
            Some(n) => {
                let secret;
                let node = match n.text().and_then(|t| t.strip_prefix('!')) {
                    Some(reference) => {
                        let (file, key) = secret_reference(reference)?;
                        let bytes =
                            source
                                .read(&file, crate::yaml_input::LIMIT)?
                                .ok_or_else(|| {
                                    anyhow::anyhow!(
                                        "configuration.yaml names a secret file that is missing"
                                    )
                                })?;
                        s.files.push(file);
                        secret = crate::yaml_input::parse(bytes.expose_secret())
                            .map_err(|e| anyhow::anyhow!("the secret file {e}"))?;
                        secret.get(&key).ok_or_else(|| {
                            anyhow::anyhow!("the secret file has no value for advanced.network_key")
                        })?
                    }
                    None => n,
                };
                let mut key = SecretBox::new(Box::new([0u8; 16]));
                bytes_of(node, key.expose_secret_mut()).ok_or_else(|| {
                    anyhow::anyhow!("configuration.yaml: advanced.network_key is invalid")
                })?;
                s.network_key = Some(Key::from_bytes(key.expose_secret())?);
            }
        }
    }
    // Device and group settings are inline or in the files the configuration names.
    for (section, devices) in [("devices", true), ("groups", false)] {
        let mut maps = vec![];
        match document.get(section).filter(|n| !n.is_null()) {
            None => {}
            Some(map @ Node::Mapping(_)) => maps.push(map),
            Some(n) => {
                let names = match n {
                    Node::Sequence(items) => {
                        items.iter().map(|i| i.text()).collect::<Option<Vec<_>>>()
                    }
                    single => single.text().map(|t| vec![t]),
                }
                .ok_or_else(|| anyhow::anyhow!("configuration.yaml: {section} is invalid"))?;
                ensure!(
                    names.len() + s.files.len() <= SETTING_FILES,
                    "configuration.yaml names too many files"
                );
                for name in names {
                    let bytes = source
                        .read(name, crate::yaml_input::LIMIT)?
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "configuration.yaml names a {section} file that is missing"
                            )
                        })?;
                    s.files.push(name.to_owned());
                    let document = crate::yaml_input::parse(bytes.expose_secret())
                        .map_err(|e| anyhow::anyhow!("the {section} file {e}"))?;
                    // Files are merged in order; a later one changes an earlier one's entries.
                    if devices {
                        device_names(&document, &mut s.names)?;
                    } else {
                        group_names(&document, &mut s.group_names)?;
                    }
                }
            }
        }
        for map in maps {
            if devices {
                device_names(map, &mut s.names)?;
            } else {
                group_names(map, &mut s.group_names)?;
            }
        }
    }
    Ok(s)
}

/// `!<file> <key>` as Zigbee2MQTT reads it: the file with `.yaml` added unless it ends in
/// `.yaml` or `.yml`, and the key in it.
fn secret_reference(reference: &str) -> Result<(String, String)> {
    let (file, key) = reference
        .rsplit_once(' ')
        .filter(|(f, k)| !f.is_empty() && !k.is_empty())
        .ok_or_else(|| anyhow::anyhow!("configuration.yaml: advanced.network_key is invalid"))?;
    let file = if file.ends_with(".yaml") || file.ends_with(".yml") {
        file.to_owned()
    } else {
        format!("{file}.yaml")
    };
    Ok((file, key.to_owned()))
}

/// A sequence of integers 0-255 filling `out` exactly.
fn bytes_of(node: &Node, out: &mut [u8]) -> Option<()> {
    let Node::Sequence(items) = node else {
        return None;
    };
    if items.len() != out.len() {
        return None;
    }
    for (slot, item) in out.iter_mut().zip(items) {
        *slot = u8::try_from(item.integer()?).ok()?;
    }
    Some(())
}

fn device_names(document: &Node, names: &mut BTreeMap<String, String>) -> Result<()> {
    let Node::Mapping(entries) = document else {
        ensure!(document.is_null(), "the device settings are not a mapping");
        return Ok(());
    };
    for (key, value) in entries {
        let address = ieee(key)
            .ok_or_else(|| anyhow::anyhow!("a device setting names an invalid IEEE address"))?;
        if let Some(name) = value.get("friendly_name").and_then(Node::text) {
            names.insert(address, name.to_owned());
        }
    }
    Ok(())
}

fn group_names(document: &Node, names: &mut BTreeMap<u16, String>) -> Result<()> {
    let Node::Mapping(entries) = document else {
        ensure!(document.is_null(), "the group settings are not a mapping");
        return Ok(());
    };
    for (key, value) in entries {
        let id = key
            .parse::<u16>()
            .ok()
            .filter(|id| (1..=0xfff7).contains(id))
            .ok_or_else(|| anyhow::anyhow!("a group setting names an invalid group ID"))?;
        if let Some(name) = value.get("friendly_name").and_then(Node::text) {
            let name = name.trim();
            if !name.is_empty() && name.len() <= NAME_BYTES && !name.chars().any(char::is_control) {
                names.insert(id, name.to_owned());
            }
        }
    }
    Ok(())
}

struct DatabaseDevice {
    ieee: String,
    nwk: Option<u16>,
    descriptor: Option<Description>,
    reportings: Vec<Configured>,
}
struct DatabaseGroup {
    id: u16,
    members: Vec<(String, u8)>,
}
#[derive(Default)]
struct Database {
    coordinator: Option<String>,
    devices: Vec<DatabaseDevice>,
    groups: Vec<DatabaseGroup>,
    green_power: Vec<String>,
}

#[derive(Deserialize)]
struct Entry {
    id: u64,
    #[serde(rename = "type")]
    kind: String,
}
#[derive(Deserialize)]
struct EntryDevice {
    #[serde(rename = "ieeeAddr")]
    ieee: String,
    #[serde(default, rename = "nwkAddr")]
    nwk: Option<u32>,
    #[serde(default, rename = "manufName")]
    manufacturer: Option<String>,
    #[serde(default, rename = "modelId")]
    model: Option<String>,
    #[serde(default)]
    endpoints: BTreeMap<String, EntryEndpoint>,
    #[serde(default, rename = "appVersion")]
    app_version: Option<u64>,
    #[serde(default, rename = "hwVersion")]
    hardware_version: Option<u64>,
    #[serde(default, rename = "dateCode")]
    date_code: Option<String>,
    #[serde(default, rename = "swBuildId")]
    software_build: Option<String>,
    #[serde(default, rename = "interviewCompleted")]
    interview_completed: Option<bool>,
    #[serde(default, rename = "interviewState")]
    interview_state: Option<String>,
}
#[derive(Deserialize)]
struct EntryEndpoint {
    #[serde(default, rename = "profId")]
    profile: Option<u16>,
    #[serde(default, rename = "epId")]
    id: Option<u8>,
    #[serde(default, rename = "devId")]
    device: Option<u16>,
    #[serde(default, rename = "inClusterList")]
    input: Vec<u16>,
    #[serde(default, rename = "outClusterList")]
    output: Vec<u16>,
    /// zigbee-herdsman's attribute cache; only the colour capability facts are read.
    #[serde(default)]
    clusters: Option<Value>,
    #[serde(default, rename = "configuredReportings")]
    reportings: Vec<EntryReporting>,
}
#[derive(Deserialize)]
struct EntryReporting {
    cluster: u16,
    #[serde(rename = "attrId")]
    attribute: u16,
    #[serde(rename = "minRepIntval")]
    minimum: u16,
    #[serde(rename = "maxRepIntval")]
    maximum: u16,
    #[serde(default, rename = "repChange")]
    change: Option<u64>,
    #[serde(default, rename = "manufacturerCode")]
    manufacturer: Option<u16>,
}
#[derive(Deserialize)]
struct EntryGroup {
    #[serde(rename = "groupID")]
    group: u16,
    #[serde(default)]
    members: Vec<EntryMember>,
}
#[derive(Deserialize)]
struct EntryMember {
    #[serde(rename = "deviceIeeeAddr")]
    ieee: String,
    #[serde(rename = "endpointID")]
    endpoint: u8,
}

fn database(bytes: &[u8]) -> Result<Database> {
    // zigbee-herdsman keeps the last line of an ID.
    let mut entries: BTreeMap<u64, (usize, &[u8], String)> = BTreeMap::new();
    for (index, line) in bytes.split(|b| *b == b'\n').enumerate() {
        let number = index + 1;
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        ensure!(
            line.len() <= LINE_LIMIT && crate::json_input::allowed(line),
            "database.db line {number} exceeds its bounds"
        );
        // Lines without a numeric ID (an old index line) are skipped, as zigbee-herdsman
        // skips them.
        let Ok(entry) = serde_json::from_slice::<Entry>(line) else {
            ensure!(
                serde_json::from_slice::<Value>(line).is_ok(),
                "database.db line {number} is not JSON"
            );
            continue;
        };
        entries.insert(entry.id, (number, line, entry.kind));
        ensure!(entries.len() <= ENTRIES, "database.db has too many entries");
    }
    let mut database = Database::default();
    for (number, line, kind) in entries.into_values() {
        let malformed =
            || anyhow::anyhow!("database.db line {number}: a {kind} record is malformed");
        match kind.as_str() {
            "Coordinator" => {
                let device: EntryDevice = serde_json::from_slice(line).map_err(|_| malformed())?;
                database.coordinator = Some(ieee(&device.ieee).ok_or_else(malformed)?);
            }
            "Router" | "EndDevice" | "Unknown" => {
                let device: EntryDevice = serde_json::from_slice(line).map_err(|_| malformed())?;
                let address = ieee(&device.ieee).ok_or_else(malformed)?;
                ensure!(
                    !database.devices.iter().any(|d| d.ieee == address),
                    "database.db line {number}: a device is listed twice"
                );
                let nwk = device
                    .nwk
                    .map(|n| u16::try_from(n).ok().filter(|n| (1..=0xfff7).contains(n)))
                    .map(|n| n.ok_or_else(malformed))
                    .transpose()?;
                let reportings = reportings(&device);
                let descriptor = describe(&address, device);
                database.devices.push(DatabaseDevice {
                    ieee: address,
                    nwk,
                    descriptor,
                    reportings,
                });
            }
            "GreenPower" => {
                let device: EntryDevice = serde_json::from_slice(line).map_err(|_| malformed())?;
                database
                    .green_power
                    .push(ieee(&device.ieee).ok_or_else(malformed)?);
            }
            "Group" => {
                let group: EntryGroup = serde_json::from_slice(line).map_err(|_| malformed())?;
                ensure!(
                    (1..=0xfff7).contains(&group.group)
                        && group.members.len() <= GROUP_MEMBERS
                        && !database.groups.iter().any(|g| g.id == group.group),
                    "database.db line {number}: a group record is malformed"
                );
                let mut members = vec![];
                for member in group.members {
                    let address = ieee(&member.ieee).ok_or_else(malformed)?;
                    if !(1..=240).contains(&member.endpoint) {
                        return Err(malformed());
                    }
                    if !members.contains(&(address.clone(), member.endpoint)) {
                        members.push((address, member.endpoint));
                    }
                }
                database.groups.push(DatabaseGroup {
                    id: group.group,
                    members,
                });
                ensure!(
                    database.groups.len() <= GROUPS,
                    "database.db has too many groups"
                );
            }
            _ => bail!("database.db line {number}: an unknown record type"),
        }
    }
    Ok(database)
}

/// The reporting zigbee-herdsman recorded for the device's endpoints, without disabled
/// entries; a discrete attribute's change is not kept.
fn reportings(device: &EntryDevice) -> Vec<Configured> {
    let mut out: Vec<Configured> = vec![];
    for (key, endpoint) in &device.endpoints {
        let Some(id) = key.parse::<u8>().ok().filter(|id| (1..=240).contains(id)) else {
            continue;
        };
        for r in &endpoint.reportings {
            if r.maximum == 0xffff || (r.maximum != 0 && r.minimum > r.maximum) {
                continue;
            }
            let discrete = crate::zcl_types::cluster(r.cluster)
                .and_then(|c| c.attribute(r.attribute))
                .and_then(|a| crate::reporting::shape(a.kind))
                .is_some_and(|(_, bytes, _, _)| bytes == 0);
            let entry = Configured {
                endpoint: id,
                cluster: r.cluster,
                attribute: r.attribute,
                minimum_interval_s: r.minimum,
                maximum_interval_s: r.maximum,
                change_raw: if discrete { None } else { r.change },
                manufacturer: r.manufacturer,
            };
            let key = (entry.endpoint, entry.cluster, entry.attribute);
            match out.binary_search_by_key(&key, |c| (c.endpoint, c.cluster, c.attribute)) {
                Ok(at) => out[at] = entry,
                Err(_) if out.len() >= crate::reporting::CONFIGURED_LIMIT => {}
                Err(at) => out.insert(at, entry),
            }
        }
    }
    out
}

/// The interview zigbee-herdsman recorded, as zeesm's own interview would have read it, when
/// the interview succeeded and the result is a valid description.
fn describe(ieee: &str, device: EntryDevice) -> Option<Description> {
    let succeeded = match device.interview_state.as_deref() {
        Some(state) => state == "SUCCESSFUL",
        None => device.interview_completed == Some(true),
    };
    if !succeeded {
        return None;
    }
    let mut endpoints = vec![];
    let mut colour = vec![];
    for (key, e) in &device.endpoints {
        // Application endpoints only, as zeesm's interview keeps them (no Green Power proxy).
        let Some(id) = key.parse::<u8>().ok().filter(|id| (1..=240).contains(id)) else {
            continue;
        };
        if e.id.is_some_and(|epid| epid != id) {
            return None;
        }
        let unique = |list: &[u16]| {
            let mut seen = vec![];
            for c in list {
                if !seen.contains(c) {
                    seen.push(*c);
                }
            }
            seen
        };
        let input = unique(&e.input);
        if matches!(e.profile, Some(0x0104 | 0xc05e)) && input.contains(&0x0300) {
            let cache = e
                .clusters
                .as_ref()
                .and_then(|c| c.get("lightingColorCtrl"))
                .and_then(|c| c.get("attributes"));
            for (attribute, name, data_type) in [
                (0x400a, "colorCapabilities", 0x19),
                (0x400b, "colorTempPhysicalMin", 0x21),
                (0x400c, "colorTempPhysicalMax", 0x21),
            ] {
                if let Some(value) = cache
                    .and_then(|c| c.get(name))
                    .and_then(Value::as_u64)
                    .filter(|v| *v <= 0xffff)
                {
                    colour.push(InterviewAttribute {
                        endpoint: id,
                        cluster: 0x0300,
                        attribute,
                        data_type,
                        value: value as u32,
                    });
                }
            }
        }
        endpoints.push(Endpoint {
            id,
            profile_id: e.profile,
            device_id: e.device,
            device_version: None,
            input_clusters: input,
            output_clusters: unique(&e.output),
        });
    }
    if endpoints.is_empty() {
        return None;
    }
    endpoints.sort_by_key(|e| e.id);
    let primary = endpoints.remove(0);
    fn text(value: &Option<String>) -> Option<&str> {
        value
            .as_deref()
            .map(|v| v.trim_end_matches('\0'))
            .filter(|v| !v.is_empty())
    }
    let mut identity_bytes = BTreeMap::new();
    for (attribute, value) in [
        (4, &device.manufacturer),
        (5, &device.model),
        (6, &device.date_code),
        (0x4000, &device.software_build),
    ] {
        if let Some(v) = value.as_deref().filter(|v| !v.is_empty() && v.len() <= 254) {
            identity_bytes.insert(attribute, v.as_bytes().to_vec());
        }
    }
    let manufacturer = text(&device.manufacturer).unwrap_or(crate::radio::UNKNOWN_MANUFACTURER);
    let model = text(&device.model).unwrap_or(crate::radio::UNIDENTIFIED_MODEL);
    let mut description = Description {
        ieee: ieee.to_owned(),
        manufacturer: manufacturer.to_owned(),
        model: model.to_owned(),
        endpoint: primary.id,
        clusters: primary.input_clusters,
        profile_id: primary.profile_id,
        device_id: primary.device_id,
        device_version: None,
        output_clusters: primary.output_clusters,
        firmware: text(&device.software_build).map(str::to_owned),
        identity_bytes,
        interview_attributes: vec![],
        additional_endpoints: endpoints,
        // zigbee-herdsman keeps no node descriptor; the device's next interview reads it.
        node: None,
    };
    let basic = description
        .endpoints()
        .iter()
        .find(|e| e.input_clusters.contains(&0))
        .map(|e| e.id);
    if let Some(endpoint) = basic {
        for (attribute, value) in [(1, device.app_version), (3, device.hardware_version)] {
            if let Some(value) = value.filter(|v| *v <= 0xff) {
                description.interview_attributes.push(InterviewAttribute {
                    endpoint,
                    cluster: 0,
                    attribute,
                    data_type: 0x20,
                    value: value as u32,
                });
            }
        }
    }
    description.interview_attributes.extend(colour);
    description.validate().then_some(description)
}

/// The configuration, database and coordinator backup describe one network.
fn consistent(settings: &Settings, database: &Database, imported: &Imported) -> Result<()> {
    let backup = &imported.backup;
    let mismatch = |what: &str| {
        refusal(
            "configuration_mismatch",
            format!("configuration.yaml and coordinator_backup.json name different {what}"),
        )
    };
    if settings
        .pan_id
        .is_some_and(|pan| pan.to_be_bytes() != backup.pan_id.0)
    {
        return Err(mismatch("PAN IDs"));
    }
    if settings
        .extended_pan_id
        .is_some_and(|extended| extended != backup.extended_pan_id.0)
    {
        return Err(mismatch("extended PAN IDs"));
    }
    if settings
        .channel
        .is_some_and(|channel| channel != backup.channel)
    {
        return Err(mismatch("channels"));
    }
    if settings
        .network_key
        .as_ref()
        .is_some_and(|key| !key.same(&backup.network_key.key))
    {
        return Err(mismatch("network keys"));
    }
    if let Some(coordinator) = &database.coordinator
        && *coordinator != backup.coordinator_ieee.external()
    {
        return Err(refusal(
            "configuration_mismatch",
            "database.db and coordinator_backup.json name different coordinators",
        ));
    }
    Ok(())
}

/// Without a coordinator backup, the network as `configuration.yaml` and the database's
/// coordinator record describe it. Its frame counters are unknown, so it can only be taken
/// over from a radio that runs it already.
fn from_configuration(settings: &Settings, database: &Database) -> Result<Imported> {
    let coordinator = database
        .coordinator
        .as_deref()
        .and_then(|c| hex::decode(&c[2..]).ok())
        .and_then(|b| <[u8; 8]>::try_from(b).ok())
        .ok_or_else(|| {
            refusal(
                "coordinator_backup_missing",
                "the directory has no coordinator_backup.json, and database.db names no coordinator",
            )
        })?;
    if settings.generate {
        return Err(refusal(
            "coordinator_backup_missing",
            "configuration.yaml leaves network values to be generated and the directory has no coordinator_backup.json",
        ));
    }
    // Zigbee2MQTT's defaults stand for values its configuration leaves out.
    let key = match &settings.network_key {
        Some(key) => Key::from_bytes(key.bytes())?,
        None => Key::from_bytes(&DEFAULT_NETWORK_KEY)?,
    };
    let channel = settings.channel.unwrap_or(DEFAULT_CHANNEL);
    let backup = Backup {
        metadata: Metadata {
            format: "zigpy/open-coordinator-backup".into(),
            version: 1,
            source: "zigbee2mqtt@configuration.yaml".into(),
            internal: None,
        },
        stack_specific: Default::default(),
        coordinator_ieee: Hex(coordinator),
        pan_id: Hex(settings.pan_id.unwrap_or(DEFAULT_PAN_ID).to_be_bytes()),
        extended_pan_id: Hex(settings.extended_pan_id.unwrap_or(DEFAULT_EXTENDED_PAN_ID)),
        channel,
        channel_mask: vec![channel],
        security_level: 5,
        nwk_update_id: 0,
        network_key: NetworkKey {
            key,
            sequence_number: 0,
            frame_counter: 0,
        },
        devices: database
            .devices
            .iter()
            .map(|d| {
                Some(Device {
                    ieee_address: Hex(<[u8; 8]>::try_from(hex::decode(&d.ieee[2..]).ok()?).ok()?),
                    nwk_address: d.nwk.map(|n| Hex(n.to_be_bytes())),
                    is_child: false,
                    link_key: None,
                })
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| anyhow::anyhow!("database.db names an invalid device address"))?,
    };
    backup.validate()?;
    Ok(Imported {
        backup,
        format: Format::Zigbee2mqttConfiguration,
        family: Family::Unknown,
        created_at: None,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    pub(crate) const CONFIGURATION: &str = "homeassistant:\n  enabled: true\nmqtt:\n  base_topic: zigbee2mqtt\n  server: mqtt://localhost:1883\nserial:\n  port: /dev/ttyACM0\n  adapter: zstack\nadvanced:\n  pan_id: 6754\n  ext_pan_id:\n    - 221\n    - 221\n    - 221\n    - 221\n    - 0\n    - 0\n    - 0\n    - 1\n  channel: 15\n  network_key: '!secret network_key'\ndevices: devices.yaml\ngroups:\n  '1':\n    friendly_name: Living room\nfrontend:\n  enabled: true\nversion: 4\n";
    pub(crate) const DEVICES: &str = "'0x00158d0001020304':\n  friendly_name: Kitchen/sensor\n'0x00158d0001020305':\n  friendly_name: '0x00158d0001020305'\n'0x00158d0001020306':\n  friendly_name: \"Hall\\u0007light\"\n";
    pub(crate) fn secret(key: &[u8; 16]) -> String {
        format!(
            "network_key: [{}]\npassword: hidden\n",
            key.iter().map(u8::to_string).collect::<Vec<_>>().join(", ")
        )
    }
    pub(crate) fn database_db() -> String {
        [
            r#"{"id":1,"type":"Coordinator","ieeeAddr":"0x00124b0012345678","nwkAddr":0,"manufId":0,"epList":[1],"endpoints":{"1":{"profId":260,"epId":1,"devId":5,"inClusterList":[],"outClusterList":[],"clusters":{},"binds":[],"configuredReportings":[],"meta":{}}},"interviewCompleted":true,"interviewState":"SUCCESSFUL","meta":{}}"#,
            r#"{"$$indexCreated":{"fieldName":"id","unique":true,"sparse":false}}"#,
            r#"{"id":2,"type":"EndDevice","ieeeAddr":"0x00158d0001020304","nwkAddr":31,"manufId":4447,"manufName":"LUMI","powerSource":"Battery","modelId":"lumi.weather","epList":[1],"endpoints":{"1":{"profId":260,"epId":1,"devId":24321,"inClusterList":[0,3,65535,1026,1027,1029],"outClusterList":[0,4,65535],"clusters":{"genBasic":{"attributes":{"modelId":"lumi.weather","appVersion":3}},"msTemperatureMeasurement":{"attributes":{"measuredValue":2150}}},"binds":[{"cluster":1026,"type":"endpoint","deviceIeeeAddress":"0x00124b0012345678","endpointID":1}],"configuredReportings":[{"cluster":1026,"attrId":0,"minRepIntval":10,"maxRepIntval":3600,"repChange":100}],"meta":{}}},"appVersion":3,"stackVersion":2,"hwVersion":30,"dateCode":"20191205","swBuildId":"3000-0001","zclVersion":1,"interviewCompleted":true,"interviewState":"SUCCESSFUL","meta":{"configured":332242049},"lastSeen":1760000000000}"#,
            r#"{"id":3,"type":"Router","ieeeAddr":"0x00158d0001020305","nwkAddr":35371,"manufId":4476,"manufName":"IKEA of Sweden","powerSource":"Mains (single phase)","modelId":"TRADFRI bulb E27 CWS 806lm","epList":[1,242],"endpoints":{"1":{"profId":260,"epId":1,"devId":269,"inClusterList":[0,3,4,5,6,8,768,4096,64636],"outClusterList":[5,25,32,4096],"clusters":{"lightingColorCtrl":{"attributes":{"colorCapabilities":31,"colorTempPhysicalMin":250,"colorTempPhysicalMax":454}}},"binds":[],"configuredReportings":[{"cluster":6,"attrId":0,"minRepIntval":0,"maxRepIntval":3600,"repChange":0},{"cluster":8,"attrId":0,"minRepIntval":0,"maxRepIntval":65535,"repChange":1}],"meta":{}},"242":{"profId":41440,"epId":242,"devId":97,"inClusterList":[],"outClusterList":[33],"clusters":{},"binds":[],"configuredReportings":[],"meta":{}}},"appVersion":1,"stackVersion":0,"hwVersion":1,"dateCode":"20220620","swBuildId":"1.0.012","zclVersion":8,"interviewCompleted":true,"interviewState":"SUCCESSFUL","meta":{},"lastSeen":1760000000000}"#,
            r#"{"id":4,"type":"Router","ieeeAddr":"0x00158d0001020306","nwkAddr":4660,"manufId":4107,"interviewCompleted":false,"interviewState":"FAILED","endpoints":{},"meta":{}}"#,
            r#"{"id":5,"type":"GreenPower","ieeeAddr":"0x0000000001234567","nwkAddr":17767,"modelId":"GreenPower_2","endpoints":{"242":{"profId":41440,"epId":242,"devId":2,"inClusterList":[],"outClusterList":[33],"clusters":{},"binds":[],"configuredReportings":[],"meta":{}}},"interviewCompleted":true,"interviewState":"SUCCESSFUL","meta":{}}"#,
            r#"{"id":6,"type":"Group","groupID":1,"members":[{"deviceIeeeAddr":"0x00158d0001020305","endpointID":1},{"deviceIeeeAddr":"0x00158d0001020306","endpointID":1}],"meta":{}}"#,
            r#"{"id":7,"type":"Group","groupID":2,"members":[],"meta":{}}"#,
        ]
        .join("\n")
    }
    pub(crate) fn coordinator_backup(key: &[u8; 16], date: &str) -> String {
        json!({
            "metadata": {"format": "zigpy/open-coordinator-backup", "version": 1,
                "source": "zigbee-herdsman@6.1.0", "internal": {"date": date, "znpVersion": 2}},
            "stack_specific": {"zstack": {"tclk_seed": hex::encode([0x31; 16])}},
            "coordinator_ieee": "00124b0012345678", "pan_id": "1a62",
            "extended_pan_id": "dddddddd00000001", "nwk_update_id": 0, "security_level": 5,
            "channel": 15, "channel_mask": [15],
            "network_key": {"key": hex::encode(key), "sequence_number": 0, "frame_counter": 10000},
            "devices": [
                {"nwk_address": "1f", "ieee_address": "00158d0001020304", "is_child": true,
                 "link_key": {"key": hex::encode([0x21; 16]), "rx_counter": 3, "tx_counter": 12000}},
                {"nwk_address": "8a2b", "ieee_address": "00158d0001020305", "is_child": false}
            ]
        })
        .to_string()
    }
    fn directory(key: &[u8; 16]) -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("configuration.yaml", CONFIGURATION.as_bytes().to_vec()),
            ("devices.yaml", DEVICES.as_bytes().to_vec()),
            ("secret.yaml", secret(key).into_bytes()),
            ("database.db", database_db().into_bytes()),
            (
                "coordinator_backup.json",
                coordinator_backup(key, "2026-10-12T08:00:00.000Z").into_bytes(),
            ),
            ("state.json", b"{}".to_vec()),
        ]
    }
    fn archive(files: &[(&str, Vec<u8>)], prefix: &str) -> Directory {
        let named = files
            .iter()
            .map(|(n, b)| (format!("{prefix}{n}"), b.clone()))
            .collect::<Vec<_>>();
        let members = named
            .iter()
            .map(|(n, b)| (n.as_str(), b.as_slice(), true))
            .collect::<Vec<_>>();
        let bytes = crate::zip_input::write_test_archive(&members);
        let length = bytes.len() as u64;
        read_archive(Cursor::new(bytes), length).unwrap()
    }

    #[test]
    fn a_data_directory_becomes_described_named_devices_groups_and_reporting() {
        let key = [0x11; 16];
        let d = archive(&directory(&key), "");
        assert_eq!(d.imported.format, Format::OpenCoordinatorBackup);
        assert_eq!(d.imported.backup.network_key.frame_counter, 10_000);
        let sensor = d
            .records
            .devices
            .iter()
            .find(|r| r.ieee == "0x00158d0001020304")
            .unwrap();
        assert_eq!(sensor.nwk, Some(31));
        assert_eq!(sensor.name.as_deref(), Some("Kitchen/sensor"));
        let desc = sensor.descriptor.as_ref().unwrap();
        assert_eq!(
            (desc.manufacturer.as_str(), desc.model.as_str()),
            ("LUMI", "lumi.weather")
        );
        assert_eq!(desc.clusters, vec![0, 3, 65535, 1026, 1027, 1029]);
        assert_eq!(desc.firmware.as_deref(), Some("3000-0001"));
        assert_eq!(desc.date_code(), Some("20191205"));
        assert_eq!(desc.node, None);
        assert_eq!(
            desc.interview_attributes
                .iter()
                .map(|a| (a.attribute, a.value))
                .collect::<Vec<_>>(),
            vec![(1, 3), (3, 30)]
        );
        assert_eq!(
            sensor.reportings,
            vec![Configured {
                endpoint: 1,
                cluster: 1026,
                attribute: 0,
                minimum_interval_s: 10,
                maximum_interval_s: 3600,
                change_raw: Some(100),
                manufacturer: None
            }]
        );
        // The bulb keeps its application endpoint without the Green Power proxy endpoint,
        // its colour range and only its enabled, discrete reporting without a change.
        let bulb = d
            .records
            .devices
            .iter()
            .find(|r| r.ieee == "0x00158d0001020305")
            .unwrap();
        assert_eq!(bulb.name, None, "an IEEE address is no custom name");
        let desc = bulb.descriptor.as_ref().unwrap();
        assert!(desc.additional_endpoints.is_empty());
        assert_eq!(
            desc.interview_attributes
                .iter()
                .filter(|a| a.cluster == 0x0300)
                .map(|a| (a.attribute, a.value))
                .collect::<Vec<_>>(),
            vec![(0x400a, 31), (0x400b, 250), (0x400c, 454)]
        );
        assert_eq!(bulb.reportings.len(), 1);
        assert_eq!(
            (bulb.reportings[0].cluster, bulb.reportings[0].change_raw),
            (6, None)
        );
        // A failed interview waits for zeesm's own; a name with a control character is refused.
        let failed = d
            .records
            .devices
            .iter()
            .find(|r| r.ieee == "0x00158d0001020306")
            .unwrap();
        assert!(failed.descriptor.is_none() && failed.name.is_none());
        assert_eq!(d.records.devices.len(), 3);
        assert_eq!(
            d.records
                .groups
                .iter()
                .map(|g| (g.id, g.name.as_str(), g.members.len()))
                .collect::<Vec<_>>(),
            vec![(1, "Living room", 2), (2, "2", 0)]
        );
        let s = &d.summary;
        assert_eq!(s["source"], "archive");
        assert_eq!(
            s["files"],
            json!([
                "configuration.yaml",
                "secret.yaml",
                "devices.yaml",
                "database.db",
                "coordinator_backup.json"
            ])
        );
        assert_eq!(
            (s["base_topic"].clone(), s["adapter"].clone()),
            (json!("zigbee2mqtt"), json!("zstack"))
        );
        assert_eq!(s["home_assistant"], true);
        // Discovery was on: every device keeps its identity under the base topic.
        assert_eq!(s["home_assistant_identities"], 3);
        let discovery = d.records.discovery.as_ref().unwrap();
        assert_eq!(
            (discovery.base_topic.as_str(), discovery.input),
            ("zigbee2mqtt", "archive")
        );
        let document = crate::schema::openapi();
        let root = json!({"$ref":"#/components/schemas/Zigbee2mqttImport","components":document["components"]});
        let validator = jsonschema::draft202012::new(&root).unwrap();
        assert!(validator.is_valid(s), "{s}");
        assert_eq!(
            (
                s["devices"].clone(),
                s["described"].clone(),
                s["named"].clone()
            ),
            (json!(3), json!(2), json!(1))
        );
        assert_eq!(s["configured_reportings"], 2);
        assert_eq!(
            s["left_out"]["green_power_devices"],
            json!(["0x0000000001234567"])
        );
        assert_eq!(
            s["left_out"]["names_refused_devices"],
            json!(["0x00158d0001020306"])
        );
        assert_eq!(s["left_out"]["group_members_waiting"], 1);
        assert_eq!(s["default_network_key"], false);
        // Nothing of the files' content is in the summary.
        assert!(!s.to_string().contains("hidden") && !s.to_string().contains(&hex::encode(key)));
        // The same directory archived as a folder reads the same.
        let nested = archive(&directory(&key), "data/");
        assert_eq!(nested.summary["devices"], 3);
    }

    #[test]
    fn a_folder_reads_like_its_archive() {
        let key = [0x11; 16];
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in directory(&key) {
            std::fs::write(dir.path().join(name), bytes).unwrap();
        }
        let d = read_folder(dir.path()).unwrap();
        assert_eq!(d.summary["source"], "folder");
        assert_eq!(d.summary["named"], 1);
        assert!(read_folder(Path::new("relative/data")).is_err());
        assert!(read_folder(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn without_a_coordinator_backup_the_configuration_names_the_network() {
        let key = [0x11; 16];
        let mut files = directory(&key);
        files.retain(|(n, _)| *n != "coordinator_backup.json");
        let d = archive(&files, "");
        assert_eq!(d.imported.format, Format::Zigbee2mqttConfiguration);
        let b = &d.imported.backup;
        assert_eq!(b.coordinator_ieee.external(), "0x00124b0012345678");
        assert_eq!(
            (b.pan_id.0, b.extended_pan_id.0, b.channel),
            ([0x1a, 0x62], [0xdd, 0xdd, 0xdd, 0xdd, 0, 0, 0, 1], 15)
        );
        assert_eq!(b.network_key.key.bytes(), &key);
        // Its counters are unknown: it can only be taken over from a radio running it.
        assert_eq!(
            d.imported.bound(chrono::Utc::now()),
            Err(crate::coordinator_import::Unbounded::NoCoordinatorBackup)
        );
        // Zigbee2MQTT's defaults stand for values the configuration leaves out.
        let mut defaults = files.clone();
        defaults[0].1 = b"mqtt:\n  base_topic: z2m\n".to_vec();
        let d = archive(&defaults, "");
        assert_eq!(
            d.imported.backup.network_key.key.bytes(),
            &DEFAULT_NETWORK_KEY
        );
        assert_eq!(d.summary["default_network_key"], true);
        assert_eq!(d.imported.backup.channel, 11);
    }

    #[test]
    fn contradictory_or_malformed_directories_are_refused_without_their_content() {
        let key = [0x11; 16];
        let error = |files: Vec<(&'static str, Vec<u8>)>| -> anyhow::Error {
            let members = files
                .iter()
                .map(|(n, b)| (*n, b.as_slice(), false))
                .collect::<Vec<_>>();
            let bytes = crate::zip_input::write_test_archive(&members);
            let length = bytes.len() as u64;
            match read_archive(Cursor::new(bytes), length) {
                Ok(_) => panic!("accepted"),
                Err(e) => e,
            }
        };
        let refused = |files| format!("{:#}", error(files));
        let code = |files| error(files).downcast_ref::<Refusal>().map(|r| r.code);
        // Another network key in the configuration than in the backup.
        let mut other = directory(&key);
        other[2].1 = secret(&[0x22; 16]).into_bytes();
        assert_eq!(code(other.clone()), Some("configuration_mismatch"));
        let message = refused(other);
        assert!(message.contains("network keys"), "{message}");
        assert!(!message.contains(&hex::encode([0x22u8; 16])), "{message}");
        // Another coordinator in the database.
        let mut coordinator = directory(&key);
        coordinator[3].1 = database_db()
            .replace("0x00124b0012345678", "0x00124b0087654321")
            .into_bytes();
        assert_eq!(code(coordinator.clone()), Some("configuration_mismatch"));
        assert!(refused(coordinator).contains("different coordinators"));
        // A missing secret file, a malformed device record, a file outside the directory.
        let mut secretless = directory(&key);
        secretless.remove(2);
        assert!(refused(secretless).contains("secret file that is missing"));
        let mut malformed = directory(&key);
        malformed[3].1 = database_db()
            .replace(r#""nwkAddr":31"#, r#""nwkAddr":"x""#)
            .into_bytes();
        let message = refused(malformed);
        assert!(message.contains("database.db line 3"), "{message}");
        let mut escape = directory(&key);
        escape[0].1 = CONFIGURATION
            .replace("devices: devices.yaml", "devices: ../devices.yaml")
            .into_bytes();
        assert!(refused(escape).contains("outside the data directory"));
        // Neither database nor backup; no data directory at all.
        assert!(
            refused(vec![(
                "configuration.yaml",
                CONFIGURATION.as_bytes().to_vec()
            )])
            .contains("neither")
        );
        assert!(
            refused(vec![("photo.jpg", vec![0xff, 0xd8])])
                .contains("no Zigbee2MQTT data directory")
        );
        // A configuration still waiting to generate its network, without a backup.
        let mut generate = directory(&key);
        generate.retain(|(n, _)| *n != "coordinator_backup.json");
        generate[0].1 = b"advanced:\n  network_key: GENERATE\n".to_vec();
        assert_eq!(code(generate.clone()), Some("coordinator_backup_missing"));
        assert!(refused(generate).contains("generated"));
        // A malformed file is invalid input, not a refused takeover.
        let mut broken = directory(&key);
        broken[0].1 = b"a: &x 1\n".to_vec();
        assert_eq!(code(broken), None);
    }
}
