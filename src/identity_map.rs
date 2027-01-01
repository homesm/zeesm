//! External identity mapping: what Zigbee2MQTT and Home Assistant's ZHA integration called a
//! network's devices and their Home Assistant entities, so that MQTT discovery keeps those
//! entities after a move to zeesm.
//!
//! Home Assistant's registries (`.storage/core.entity_registry`, `core.device_registry` and
//! `core.area_registry`) are read as untrusted JSON within byte and entry bounds: only the
//! members used here are read and only ZHA's entries are kept. The file layouts and ZHA's unique
//! IDs are facts from Home Assistant core 4d4dc48 (`homeassistant/helpers/entity_registry.py`,
//! `device_registry.py`, `area_registry.py`, `storage.py`) and zigpy/zha fc5b094
//! (`zha/application/platforms/__init__.py`: `<ieee>-<endpoint>[-<cluster>][-<suffix>]`); no
//! code was copied.
use crate::storage::identities::{ENTITIES, Row};
#[cfg(feature = "mqtt")]
use crate::storage::identities::{Source, Stored};
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// The operation that imports Home Assistant's registries for a network.
pub const ACTION: &str = "backup.import_identities";
/// Key of the Zigbee2MQTT base topic a device's entities were published under.
pub const BASE_TOPIC: &str = "base_topic";
/// Key of the name of the Home Assistant area a ZHA device was in.
pub const AREA: &str = "area";
/// Prefix of a ZHA entity's key: `entity:<domain>:<unique-ID tail>`.
const ENTITY: &str = "entity:";
/// Bytes of the entity registry, the device registry and the area registry read at most.
pub const ENTITY_REGISTRY_LIMIT: usize = 16 * 1024 * 1024;
pub const DEVICE_REGISTRY_LIMIT: usize = 4 * 1024 * 1024;
pub const AREA_REGISTRY_LIMIT: usize = 1024 * 1024;
/// Registry entries read at most.
const DEVICES: usize = 16_384;
const REGISTRY_ENTITIES: usize = 131_072;
const AREAS: usize = 4_096;
/// Names and area names of at most this many bytes, as zeesm's own names.
const NAME_BYTES: usize = 128;
/// Devices listed per report entry; the counts cover the rest.
const LISTED: usize = 32;
/// Home Assistant entity domains MQTT discovery publishes, so an entity ID of another domain
/// can never name a discovered entity.
const DOMAINS: [&str; 16] = [
    "binary_sensor",
    "button",
    "climate",
    "cover",
    "event",
    "fan",
    "light",
    "lock",
    "number",
    "scene",
    "select",
    "sensor",
    "siren",
    "switch",
    "text",
    "update",
];
const FILES: [&str; 3] = [
    "core.entity_registry",
    "core.device_registry",
    "core.area_registry",
];

/// `0x` and 16 lowercase hexadecimal digits from ZHA's `00:15:8d:00:01:02:03:04`.
fn zha_ieee(text: &str) -> Option<String> {
    let parts = text.split(':').collect::<Vec<_>>();
    (parts.len() == 8
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit())))
    .then(|| format!("0x{}", parts.concat().to_ascii_lowercase()))
    .filter(|v| v != "0x0000000000000000" && v != "0xffffffffffffffff")
}
/// The tail of a ZHA unique ID after its device's address: an endpoint, optionally a cluster
/// and a suffix of lowercase letters, digits and underscores.
fn zha_tail(unique_id: &str, colon_ieee: &str) -> Option<String> {
    let tail = unique_id.strip_prefix(colon_ieee)?.strip_prefix('-')?;
    let mut parts = tail.splitn(3, '-');
    let number = |p: &str, max: u32| {
        !p.is_empty()
            && p.len() <= 5
            && p.bytes().all(|b| b.is_ascii_digit())
            && !(p.len() > 1 && p.starts_with('0'))
            && p.parse::<u32>().is_ok_and(|v| v <= max)
    };
    let endpoint = parts.next()?;
    if !number(endpoint, 255) {
        return None;
    }
    if let Some(cluster) = parts.next()
        && !number(cluster, 0xffff)
    {
        return None;
    }
    if let Some(suffix) = parts.next()
        && (suffix.is_empty()
            || suffix.len() > 64
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
    {
        return None;
    }
    Some(tail.to_owned())
}
/// A Home Assistant entity ID `<domain>.<object>` of a domain discovery publishes.
fn entity_id(text: &str) -> Option<&str> {
    let (domain, object) = text.split_once('.')?;
    (DOMAINS.contains(&domain)
        && !object.is_empty()
        && text.len() <= 255
        && object
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
    .then_some(domain)
}
fn name(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty() && trimmed.len() <= NAME_BYTES && !trimmed.chars().any(char::is_control))
        .then(|| trimmed.to_owned())
}

#[derive(Deserialize)]
struct File<T> {
    key: String,
    data: T,
}
#[derive(Deserialize)]
struct DeviceData {
    devices: Vec<RawDevice>,
}
#[derive(Deserialize)]
struct RawDevice {
    id: String,
    identifiers: Vec<Vec<Value>>,
    name_by_user: Option<String>,
    area_id: Option<String>,
}
#[derive(Deserialize)]
struct EntityData {
    entities: Vec<RawEntity>,
}
#[derive(Deserialize)]
struct RawEntity {
    entity_id: String,
    platform: String,
    unique_id: Value,
    device_id: Option<String>,
    #[serde(default)]
    aliases: Vec<Value>,
    #[serde(default)]
    aliases_v2: Vec<Value>,
}
#[derive(Deserialize)]
struct AreaData {
    areas: Vec<RawArea>,
}
#[derive(Deserialize)]
struct RawArea {
    id: String,
    name: String,
}
fn file<T: for<'a> Deserialize<'a>>(bytes: &[u8], key: &str) -> Result<T> {
    let file: File<T> = serde_json::from_slice(bytes)
        .map_err(|_| anyhow::anyhow!("{key} is not a Home Assistant registry file zeesm reads"))?;
    ensure!(file.key == key, "{key} holds another registry");
    Ok(file.data)
}

/// A ZHA device of Home Assistant's device registry.
pub struct Device {
    pub ieee: String,
    /// The name a person gave it in Home Assistant, when zeesm accepts it as a name.
    pub name: Option<String>,
    /// Its name was refused (empty, too long or with control characters).
    pub name_refused: bool,
    pub area: Option<String>,
    /// It is in an area the area registry does not name (or no area registry was read).
    pub area_unknown: bool,
}
/// A ZHA entity of Home Assistant's entity registry.
pub struct Entity {
    pub ieee: String,
    pub domain: String,
    /// Its unique ID's tail after the device address; `None` when unrecognized.
    pub tail: Option<String>,
    pub entity_id: String,
    pub aliases: bool,
}
/// What the registries say about ZHA devices.
pub struct Registry {
    /// `folder` or `archive`, and the files read.
    pub input: &'static str,
    pub files: Vec<String>,
    pub devices: Vec<Device>,
    pub entities: Vec<Entity>,
    /// ZHA entities of a domain discovery never publishes.
    pub other_domains: usize,
}

/// Reads the registries from their bytes (`entity`, `device` and, when present, `area`).
pub fn parse(
    input: &'static str,
    entity: &[u8],
    device: &[u8],
    area: Option<&[u8]>,
) -> Result<Registry> {
    let mut files = vec![FILES[0].to_owned(), FILES[1].to_owned()];
    let areas = match area {
        Some(bytes) => {
            files.push(FILES[2].to_owned());
            let data: AreaData = file(bytes, FILES[2])?;
            ensure!(
                data.areas.len() <= AREAS,
                "core.area_registry holds too many areas"
            );
            Some(
                data.areas
                    .into_iter()
                    .filter_map(|a| name(&a.name).map(|n| (a.id, n)))
                    .collect::<BTreeMap<_, _>>(),
            )
        }
        None => None,
    };
    let data: DeviceData = file(device, FILES[1])?;
    ensure!(
        data.devices.len() <= DEVICES,
        "core.device_registry holds too many devices"
    );
    let mut devices = vec![];
    let mut by_id = BTreeMap::new();
    for raw in data.devices {
        let zha = raw
            .identifiers
            .iter()
            .filter(|i| i.len() == 2 && i[0] == "zha")
            .map(|i| i[1].as_str())
            .collect::<Vec<_>>();
        let [Some(address)] = zha.as_slice() else {
            ensure!(
                zha.is_empty(),
                "core.device_registry has a ZHA device without one valid identifier"
            );
            continue;
        };
        let ieee = zha_ieee(address).ok_or_else(|| {
            anyhow::anyhow!("core.device_registry has a ZHA device with an invalid IEEE address")
        })?;
        let given = raw.name_by_user.as_deref().map(name);
        let (area, area_unknown) = match (&raw.area_id, &areas) {
            (None, _) => (None, false),
            (Some(id), Some(areas)) => match areas.get(id) {
                Some(n) => (Some(n.clone()), false),
                None => (None, true),
            },
            (Some(_), None) => (None, true),
        };
        by_id.insert(raw.id, (ieee.clone(), (*address).to_owned()));
        devices.push(Device {
            ieee,
            name: given.clone().flatten(),
            name_refused: given.is_some_and(|n| n.is_none()),
            area,
            area_unknown,
        });
    }
    let data: EntityData = file(entity, FILES[0])?;
    ensure!(
        data.entities.len() <= REGISTRY_ENTITIES,
        "core.entity_registry holds too many entities"
    );
    let mut entities = vec![];
    let mut other_domains = 0;
    for raw in data.entities.into_iter().filter(|e| e.platform == "zha") {
        // ZHA's group entities and coordinator entities name no device of the network.
        let Some((ieee, address)) = raw.device_id.as_ref().and_then(|d| by_id.get(d)) else {
            continue;
        };
        let Some(unique_id) = raw.unique_id.as_str() else {
            bail!("core.entity_registry has a ZHA entity without a text unique ID");
        };
        let Some(domain) = entity_id(&raw.entity_id) else {
            other_domains += 1;
            continue;
        };
        entities.push(Entity {
            ieee: ieee.clone(),
            domain: domain.to_owned(),
            tail: zha_tail(unique_id, address),
            aliases: !raw.aliases.is_empty() || !raw.aliases_v2.is_empty(),
            entity_id: raw.entity_id,
        });
    }
    Ok(Registry {
        input,
        files,
        devices,
        entities,
        other_domains,
    })
}

/// Reads the registries from Home Assistant's `.storage` folder, or the configuration folder
/// holding it, on the gateway host. Only regular files are read, never a link elsewhere.
pub fn read_folder(path: &std::path::Path) -> Result<Registry> {
    ensure!(
        path.is_absolute(),
        "the Home Assistant folder must be given as an absolute path"
    );
    let metadata = std::fs::metadata(path)
        .map_err(|_| anyhow::anyhow!("the folder does not exist or cannot be read"))?;
    ensure!(metadata.is_dir(), "the path is not a folder");
    let storage = path.join(".storage");
    let folder = if storage.is_dir() {
        storage
    } else {
        path.to_owned()
    };
    let read = |name: &str, limit: usize| -> Result<Option<Vec<u8>>> {
        let file = folder.join(name);
        match std::fs::symlink_metadata(&file) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => bail!("{name} cannot be read"),
            Ok(m) if m.file_type().is_symlink() => {
                bail!("{name} is a link; only regular files of the folder are read")
            }
            Ok(_) => crate::file_input::read(&file, limit, false)
                .map(Some)
                .map_err(|_| anyhow::anyhow!("{name} cannot be read or exceeds its byte limit")),
        }
    };
    let entity = read(FILES[0], ENTITY_REGISTRY_LIMIT)?
        .ok_or_else(|| anyhow::anyhow!("the folder holds no core.entity_registry"))?;
    let device = read(FILES[1], DEVICE_REGISTRY_LIMIT)?
        .ok_or_else(|| anyhow::anyhow!("the folder holds no core.device_registry"))?;
    let area = read(FILES[2], AREA_REGISTRY_LIMIT)?;
    parse("folder", &entity, &device, area.as_deref())
}

/// Reads the registries from an uploaded ZIP archive: at its top level, in its `.storage`
/// folder, or in those of its one top-level folder.
pub fn read_archive<R: std::io::Read + std::io::Seek>(reader: R, length: u64) -> Result<Registry> {
    let mut archive = crate::zip_input::Archive::open(reader, length)?;
    let roots = archive
        .names()
        .filter_map(|n| n.strip_suffix(FILES[1]))
        .filter(|root| {
            root.is_empty()
                || *root == ".storage/"
                || root.strip_suffix('/').is_some_and(|f| !f.contains('/'))
                || root
                    .strip_suffix("/.storage/")
                    .is_some_and(|f| !f.contains('/'))
        })
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    let root = match roots.into_iter().collect::<Vec<_>>().as_slice() {
        [root] => root.clone(),
        [] => bail!("the archive holds no Home Assistant core.device_registry"),
        _ => bail!("the archive holds more than one Home Assistant registry"),
    };
    let mut member = |name: &str, limit: usize| {
        archive
            .member(&format!("{root}{name}"), limit)
            .map_err(|e| anyhow::anyhow!("{name} in the archive: {e}"))
    };
    let entity = member(FILES[0], ENTITY_REGISTRY_LIMIT)?.ok_or_else(|| {
        anyhow::anyhow!("the archive holds no core.entity_registry beside core.device_registry")
    })?;
    let device = member(FILES[1], DEVICE_REGISTRY_LIMIT)?
        .ok_or_else(|| anyhow::anyhow!("core.device_registry cannot be read"))?;
    let area = member(FILES[2], AREA_REGISTRY_LIMIT)?;
    parse("archive", &entity, &device, area.as_deref())
}

/// A device of the network the registry may describe.
pub struct Known {
    pub id: Uuid,
    pub ieee: String,
    /// A person named it in zeesm (or another import did); its name stays.
    pub custom_name: bool,
}
/// What an import of the registries does to a network.
pub struct Planned {
    pub rows: Vec<Row>,
    /// Devices that take the name a person gave them in Home Assistant.
    pub names: Vec<(Uuid, String)>,
    pub report: Value,
}
/// Matches the registry's ZHA devices with the network's devices by IEEE address: each keeps
/// its area and its entities' IDs, and a device without a name of its own takes the name a
/// person gave it in Home Assistant.
pub fn plan(registry: &Registry, known: &[Known]) -> Planned {
    let by_ieee = known
        .iter()
        .map(|k| (k.ieee.as_str(), k))
        .collect::<BTreeMap<_, _>>();
    let mut rows = vec![];
    let mut names = vec![];
    let (mut matched, mut kept_names, mut areas, mut refused, mut areas_unknown) = (0, 0, 0, 0, 0);
    let mut elsewhere = vec![];
    for device in &registry.devices {
        let Some(k) = by_ieee.get(device.ieee.as_str()) else {
            elsewhere.push(device.ieee.clone());
            continue;
        };
        matched += 1;
        refused += usize::from(device.name_refused);
        areas_unknown += usize::from(device.area_unknown);
        if let Some(n) = &device.name {
            if k.custom_name {
                kept_names += 1;
            } else {
                names.push((k.id, n.clone()));
            }
        }
        if let Some(area) = &device.area {
            areas += 1;
            rows.push(Row {
                ieee: device.ieee.clone(),
                key: AREA.into(),
                value: area.clone(),
            });
        }
    }
    let mut per_device = BTreeMap::<&str, usize>::new();
    let mut keys = BTreeSet::new();
    let (mut entities, mut unrecognized, mut over, mut aliases) = (0, 0, 0, 0);
    for e in &registry.entities {
        if !by_ieee.contains_key(e.ieee.as_str()) {
            continue;
        }
        let Some(tail) = &e.tail else {
            unrecognized += 1;
            continue;
        };
        let key = format!("{ENTITY}{}:{tail}", e.domain);
        if !keys.insert((e.ieee.clone(), key.clone())) {
            unrecognized += 1;
            continue;
        }
        let count = per_device.entry(&e.ieee).or_default();
        if *count >= ENTITIES {
            over += 1;
            continue;
        }
        *count += 1;
        entities += 1;
        aliases += usize::from(e.aliases);
        rows.push(Row {
            ieee: e.ieee.clone(),
            key,
            value: e.entity_id.clone(),
        });
    }
    let report = json!({
        "input": registry.input,
        "files": registry.files,
        "devices": registry.devices.len(),
        "matched": matched,
        "names": names.len(),
        "names_kept": kept_names,
        "areas": areas,
        "entities": entities,
        "aliases_not_carried": aliases,
        "left_out": {
            "devices_elsewhere": elsewhere.len(),
            "devices_elsewhere_list": elsewhere.iter().take(LISTED).collect::<Vec<_>>(),
            "entities_unrecognized": unrecognized,
            "entities_other_domains": registry.other_domains,
            "entities_over_limit": over,
            "names_refused": refused,
            "areas_unknown": areas_unknown,
        },
    });
    Planned {
        rows,
        names,
        report,
    }
}

/// A network's identities as MQTT discovery reads them, by device IEEE address:
/// `zigbee2mqtt` (the base topic), `area`, and `zha` (`<domain>:<tail>` to entity ID).
#[cfg(feature = "mqtt")]
pub fn connector_view(rows: &[Stored]) -> Value {
    let mut out = serde_json::Map::new();
    for stored in rows {
        let device = out
            .entry(stored.row.ieee.clone())
            .or_insert_with(|| json!({}));
        let row = &stored.row;
        match (stored.source, row.key.as_str()) {
            (Source::Zigbee2mqtt, BASE_TOPIC) => device["zigbee2mqtt"] = json!(row.value),
            (Source::Zha, AREA) => device["area"] = json!(row.value),
            (Source::Zha, key) => {
                if let Some(entity) = key.strip_prefix(ENTITY) {
                    if !device["zha"].is_object() {
                        device["zha"] = json!({});
                    }
                    device["zha"][entity] = json!(row.value);
                }
            }
            (Source::Zigbee2mqtt, _) => {}
        }
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAMP: &str = "00:17:88:01:12:34:56:7c";
    fn registries() -> (Value, Value, Value) {
        let devices = json!({"version":1,"minor_version":10,"key":"core.device_registry","data":{"devices":[
            {"id":"lamp","identifiers":[["zha",LAMP]],"connections":[["zigbee",LAMP]],"name":"Signify LCT001","name_by_user":"Kitchen lamp","area_id":"kitchen","config_entries":["z"]},
            {"id":"sensor","identifiers":[["zha","00:15:8d:00:12:34:56:4d"]],"name":"LUMI weather","name_by_user":null,"area_id":"attic"},
            {"id":"far","identifiers":[["zha","00:15:8d:00:12:34:56:4e"]],"name":"Elsewhere","name_by_user":"\u{7}bell","area_id":null},
            {"id":"hue","identifiers":[["hue","bridge"]],"name":"Hue","name_by_user":null,"area_id":null}],"deleted_devices":[]}});
        let entities = json!({"version":1,"minor_version":23,"key":"core.entity_registry","data":{"entities":[
            {"entity_id":"light.kitchen","platform":"zha","unique_id":format!("{LAMP}-11"),"device_id":"lamp","aliases":["counter light"],"name":null},
            {"entity_id":"sensor.attic_temperature","platform":"zha","unique_id":"00:15:8d:00:12:34:56:4d-1-1026","device_id":"sensor","aliases":[]},
            {"entity_id":"sensor.attic_battery","platform":"zha","unique_id":"00:15:8d:00:12:34:56:4d-1-1-battery_voltage","device_id":"sensor","aliases":[]},
            {"entity_id":"sensor.odd","platform":"zha","unique_id":"00:15:8d:00:12:34:56:4d-01-1026","device_id":"sensor","aliases":[]},
            {"entity_id":"device_tracker.attic","platform":"zha","unique_id":"00:15:8d:00:12:34:56:4d-1","device_id":"sensor","aliases":[]},
            {"entity_id":"light.group","platform":"zha","unique_id":"light_zha_group_0x0002","device_id":null,"aliases":[]},
            {"entity_id":"light.hue","platform":"hue","unique_id":42,"device_id":"hue","aliases":[]}],"deleted_entities":[]}});
        let areas = json!({"version":1,"minor_version":9,"key":"core.area_registry","data":{"areas":[
            {"id":"kitchen","name":"Kitchen","aliases":[]}]}});
        (entities, devices, areas)
    }
    fn bytes(v: &Value) -> Vec<u8> {
        serde_json::to_vec(v).unwrap()
    }
    #[test]
    fn zha_devices_keep_their_names_areas_and_entity_ids() {
        let (entities, devices, areas) = registries();
        let registry = parse(
            "archive",
            &bytes(&entities),
            &bytes(&devices),
            Some(&bytes(&areas)),
        )
        .unwrap();
        assert_eq!(registry.devices.len(), 3);
        assert_eq!(registry.other_domains, 1);
        let (lamp, sensor) = (Uuid::new_v4(), Uuid::new_v4());
        let planned = plan(
            &registry,
            &[
                Known {
                    id: lamp,
                    ieee: "0x001788011234567c".into(),
                    custom_name: false,
                },
                Known {
                    id: sensor,
                    ieee: "0x00158d001234564d".into(),
                    custom_name: true,
                },
            ],
        );
        assert_eq!(planned.names, vec![(lamp, "Kitchen lamp".to_owned())]);
        let rows = planned
            .rows
            .iter()
            .map(|r| (r.ieee.as_str(), r.key.as_str(), r.value.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            vec![
                ("0x001788011234567c", "area", "Kitchen"),
                ("0x001788011234567c", "entity:light:11", "light.kitchen"),
                (
                    "0x00158d001234564d",
                    "entity:sensor:1-1026",
                    "sensor.attic_temperature"
                ),
                (
                    "0x00158d001234564d",
                    "entity:sensor:1-1-battery_voltage",
                    "sensor.attic_battery"
                ),
            ]
        );
        let r = &planned.report;
        assert_eq!(
            (r["devices"].as_u64(), r["matched"].as_u64()),
            (Some(3), Some(2))
        );
        assert_eq!(
            (r["names"].as_u64(), r["names_kept"].as_u64()),
            (Some(1), Some(0))
        );
        assert_eq!(
            (r["areas"].as_u64(), r["entities"].as_u64()),
            (Some(1), Some(3))
        );
        assert_eq!(r["aliases_not_carried"], 1);
        assert_eq!(
            r["left_out"]["devices_elsewhere_list"],
            json!(["0x00158d001234564e"])
        );
        assert_eq!(r["left_out"]["entities_unrecognized"], 1);
        assert_eq!(r["left_out"]["entities_other_domains"], 1);
        // The attic is not in the area registry.
        assert_eq!(r["left_out"]["areas_unknown"], 1);
        // Only the device outside the network had a refused name.
        assert_eq!(r["left_out"]["names_refused"], 0);
    }
    #[test]
    fn import_results_match_the_published_schema() {
        let (entities, devices, areas) = registries();
        let registry = parse(
            "folder",
            &bytes(&entities),
            &bytes(&devices),
            Some(&bytes(&areas)),
        )
        .unwrap();
        let planned = plan(
            &registry,
            &[Known {
                id: Uuid::new_v4(),
                ieee: "0x001788011234567c".into(),
                custom_name: false,
            }],
        );
        let document = crate::schema::openapi();
        let root = json!({"$ref":"#/components/schemas/IdentityImportResult","components":document["components"]});
        let validator = jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(&root)
            .unwrap();
        let result =
            json!({"network_id":Uuid::new_v4(),"applied":true,"home_assistant":planned.report});
        let errors = validator
            .iter_errors(&result)
            .map(|e| e.to_string())
            .collect::<Vec<_>>();
        assert!(errors.is_empty(), "{errors:?}");
        // The contract is closed: an undocumented member is refused.
        let mut extra = result.clone();
        extra["home_assistant"]["unexpected"] = json!(1);
        assert!(!validator.is_valid(&extra));
    }
    #[test]
    fn a_registry_without_its_key_or_with_an_invalid_zha_device_is_refused() {
        let (entities, mut devices, areas) = registries();
        assert!(
            parse(
                "folder",
                &bytes(&entities),
                &bytes(&entities),
                Some(&bytes(&areas))
            )
            .is_err()
        );
        assert!(
            parse(
                "folder",
                b"{\"key\":\"core.device_registry\"",
                &bytes(&devices),
                None
            )
            .is_err()
        );
        devices["data"]["devices"][1]["identifiers"] = json!([["zha", "00:15:8d:00:12:34:56"]]);
        let error = parse("folder", &bytes(&entities), &bytes(&devices), None)
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("invalid IEEE address"),
            "{error}"
        );
        devices["data"]["devices"][1]["identifiers"] = json!([
            ["zha", "00:15:8d:00:12:34:56:4d"],
            ["zha", "00:15:8d:00:12:34:56:4f"]
        ]);
        assert!(parse("folder", &bytes(&entities), &bytes(&devices), None).is_err());
    }
    #[test]
    fn unique_id_tails_follow_zha_forms_only() {
        for (unique, tail) in [
            (format!("{LAMP}-11"), Some("11")),
            (format!("{LAMP}-1-6"), Some("1-6")),
            (
                format!("{LAMP}-1-2820-rms_current"),
                Some("1-2820-rms_current"),
            ),
            (format!("{LAMP}-256"), None),
            (format!("{LAMP}-1-65536"), None),
            (format!("{LAMP}-1-6-Bad"), None),
            (format!("{LAMP}-"), None),
            ("00:17:88:01:12:34:56:7d-11".into(), None),
        ] {
            assert_eq!(zha_tail(&unique, LAMP).as_deref(), tail, "{unique}");
        }
    }
    #[test]
    fn archives_hold_the_registries_at_one_root() {
        let (entities, devices, areas) = registries();
        let zip = |members: &[(&str, &Value)]| {
            let data = members
                .iter()
                .map(|(n, v)| (*n, bytes(v)))
                .collect::<Vec<_>>();
            crate::zip_input::write_test_archive(
                &data
                    .iter()
                    .map(|(n, b)| (*n, b.as_slice(), true))
                    .collect::<Vec<_>>(),
            )
        };
        let nested = zip(&[
            ("config/.storage/core.entity_registry", &entities),
            ("config/.storage/core.device_registry", &devices),
            ("config/.storage/core.area_registry", &areas),
        ]);
        let registry = read_archive(std::io::Cursor::new(&nested), nested.len() as u64).unwrap();
        assert_eq!(registry.files.len(), 3);
        assert_eq!(registry.entities.len(), 4);
        let two = zip(&[
            ("a/core.entity_registry", &entities),
            ("a/core.device_registry", &devices),
            ("b/core.device_registry", &devices),
        ]);
        assert!(read_archive(std::io::Cursor::new(&two), two.len() as u64).is_err());
        let alone = zip(&[("core.device_registry", &devices)]);
        assert!(read_archive(std::io::Cursor::new(&alone), alone.len() as u64).is_err());
    }
    #[cfg(feature = "mqtt")]
    #[test]
    fn the_connector_reads_identities_by_device() {
        let row = |source, key: &str, value: &str| Stored {
            source,
            row: Row {
                ieee: "0x001788011234567c".into(),
                key: key.into(),
                value: value.into(),
            },
        };
        let view = connector_view(&[
            row(Source::Zha, "area", "Kitchen"),
            row(Source::Zha, "entity:light:11", "light.kitchen"),
            row(Source::Zigbee2mqtt, "base_topic", "zigbee2mqtt"),
        ]);
        assert_eq!(
            view,
            json!({"0x001788011234567c":{"area":"Kitchen","zha":{"light:11":"light.kitchen"},"zigbee2mqtt":"zigbee2mqtt"}})
        );
    }
}
