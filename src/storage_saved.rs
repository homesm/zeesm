//! Saved networks on disk: one row per network that is not loaded, holding its network record,
//! settings and every inventory entry it owns. Rows are written only in the transaction that
//! removes those entries from the inventory or merges them back, so a network is always in
//! exactly one place after a commit, and in an inventory commit that marks a device that
//! joined another network as left in the rows holding it. Reads serve lists and checks;
//! nothing is cached.
use crate::{
    model::{Group, Inventory, Network, Observation, Resource},
    saved_networks::Definition,
    section::{Section, Stamped},
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeSet, HashSet};
use uuid::Uuid;

pub(super) const TABLE: &str = "CREATE TABLE saved_networks (id TEXT PRIMARY KEY, record TEXT NOT NULL, definition TEXT NOT NULL, devices INTEGER NOT NULL, resources TEXT NOT NULL, part TEXT NOT NULL)";
/// A stored part holds at most the profile's device records with their state; reading one
/// beyond this is refused rather than allocated.
const PART_BYTES: i64 = 256 * 1024 * 1024;

/// Which of a saved network's records a read keeps. Everything else in its stored part
/// (descriptors, setup, map, intents, removed records) is skipped while parsing, without being
/// allocated, and parsing runs on the storage thread.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Fields {
    /// Devices, groups, bindings and scenes, as lists and snapshots show them.
    Records,
    /// Devices and their readings, for the battery planner.
    Batteries,
}
#[derive(serde::Deserialize)]
struct RecordsView {
    #[serde(default)]
    resources: Section<Stamped<Uuid, Resource>>,
    #[serde(default)]
    groups: Section<Stamped<Uuid, Group>>,
    #[serde(default)]
    bindings: Section<Stamped<Uuid, crate::bindings::Binding>>,
    #[serde(default)]
    scenes: Section<Stamped<Uuid, crate::scenes::Scene>>,
}
#[derive(serde::Deserialize)]
struct BatteriesView {
    #[serde(default)]
    resources: Section<Stamped<Uuid, Resource>>,
    #[serde(default)]
    state: Section<Stamped<String, Observation>>,
}
/// Parse the fields `fields` keeps from one stored part.
fn view(part: &str, fields: Fields) -> Result<Inventory> {
    Ok(match fields {
        Fields::Records => {
            let v: RecordsView =
                serde_json::from_str(part).context("invalid saved network records")?;
            Inventory {
                resources: v.resources,
                groups: v.groups,
                bindings: v.bindings,
                scenes: v.scenes,
                ..Default::default()
            }
        }
        Fields::Batteries => {
            let v: BatteriesView =
                serde_json::from_str(part).context("invalid saved network records")?;
            Inventory {
                resources: v.resources,
                state: v.state,
                ..Default::default()
            }
        }
    })
}
/// What a saved network row holds, encoded.
pub(crate) struct Row {
    pub id: Uuid,
    pub record: String,
    pub definition: String,
    pub devices: usize,
    pub resources: String,
    pub part: String,
}
impl Row {
    pub(crate) fn new(
        record: &Network,
        definition: &Definition,
        part: &crate::model::Inventory,
    ) -> Result<Self> {
        let devices = crate::saved_networks::devices(part);
        Ok(Self {
            id: record.id,
            record: serde_json::to_string(record)?,
            definition: serde_json::to_string(definition)?,
            devices: part.resources.len(),
            resources: serde_json::to_string(&devices)?,
            part: serde_json::to_string(part)?,
        })
    }
}
/// A whole saved network as loading needs it: its settings and its records (whose part
/// includes the network record).
pub(crate) struct Saved {
    pub definition: Definition,
    pub part: String,
}
/// Reads of saved networks. Rows change only inside inventory commits ([`save`], [`load`]).
pub(crate) enum Request {
    Get(Uuid),
    /// One network record and its device count.
    Record(Uuid),
    /// Every record with its device count, in ID order.
    Records,
    /// The `Fields` of every saved network's records, parsed, in ID order, for lists,
    /// snapshots and the battery planner.
    Parts(Fields),
    /// Every saved network's settings, for settings checks.
    Definitions,
    Count,
    /// The saved network holding this device record (current or removed), if any.
    Owner(Uuid),
    /// The records (each part) of saved networks that mention this IEEE address, in ID order,
    /// for a device that joined another network.
    Holding(String),
}
pub(crate) enum Reply {
    Saved(Option<Box<Saved>>),
    Record(Option<(Box<Network>, usize)>),
    Records(Vec<(Network, usize)>),
    Parts(Vec<(Uuid, Inventory)>),
    /// Whole stored parts, encoded, for a request that rewrites them.
    Stored(Vec<(Uuid, String)>),
    Definitions(Vec<Definition>),
    Count(usize),
    Owner(Option<Uuid>),
}
fn exists(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='saved_networks')",
        [],
        |r| r.get(0),
    )?)
}
fn record(text: &str, id: Uuid) -> Result<Network> {
    let mut record: Network = serde_json::from_str(text).context("invalid saved network record")?;
    ensure!(record.id == id, "saved network record identity mismatch");
    let firmware = record.firmware.take();
    record.set_firmware(firmware);
    Ok(record)
}
fn definition(text: &str, id: Uuid) -> Result<Definition> {
    let definition: Definition =
        serde_json::from_str(text).context("invalid saved network settings")?;
    ensure!(
        definition.network.id == id,
        "saved network settings identity mismatch"
    );
    Ok(definition)
}
fn id(text: String) -> Result<Uuid> {
    let id: Uuid = text.parse()?;
    ensure!(id.to_string() == text, "invalid saved network identity");
    Ok(id)
}
/// Saved network IDs, for startup checks of rows owned by networks.
pub(super) fn ids(conn: &Connection) -> Result<BTreeSet<Uuid>> {
    if !exists(conn)? {
        return Ok(BTreeSet::new());
    }
    let mut statement = conn.prepare("SELECT id FROM saved_networks")?;
    let rows = statement.query_map([], |r| r.get::<_, String>(0))?;
    rows.map(|row| id(row?)).collect()
}
/// Device records of saved networks, whose battery history stays while they are saved.
pub(super) fn devices(conn: &Connection) -> Result<HashSet<Uuid>> {
    let mut result = HashSet::new();
    if !exists(conn)? {
        return Ok(result);
    }
    let mut statement = conn.prepare("SELECT resources FROM saved_networks")?;
    for row in statement.query_map([], |r| r.get::<_, String>(0))? {
        let ids: Vec<Uuid> =
            serde_json::from_str(&row?).context("invalid saved network device list")?;
        result.extend(ids);
    }
    Ok(result)
}
/// Statements for the inventory commit that removes a saved network's entries: its row, and
/// the configuration record without it, so storage never holds the network twice.
pub(crate) fn save(row: Row, document: String, fingerprint: String) -> super::Extra {
    Box::new(move |txn: &Connection| {
        insert(txn, &row)?;
        super::configuration::rotate(txn, document, fingerprint, false)?;
        Ok(())
    })
}
/// Statements for the inventory commit that merges a saved network back: its row goes, and
/// (except while startup reconciles) the configuration record gains it.
pub(crate) fn load(network: Uuid, configuration: Option<(String, String)>) -> super::Extra {
    Box::new(move |txn: &Connection| {
        delete(txn, network)?;
        if let Some((document, fingerprint)) = configuration {
            super::configuration::rotate(txn, document, fingerprint, false)?;
        }
        Ok(())
    })
}
/// Store a network's row in the transaction that removes its entries from the inventory.
pub(crate) fn insert(txn: &Connection, row: &Row) -> Result<()> {
    let count: i64 = txn.query_row("SELECT count(*) FROM saved_networks", [], |r| r.get(0))?;
    ensure!(
        (count as usize) < crate::saved_networks::LIMIT,
        "saved network limit reached"
    );
    txn.execute(
        "INSERT INTO saved_networks(id,record,definition,devices,resources,part) VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            row.id.to_string(),
            row.record,
            row.definition,
            row.devices as i64,
            row.resources,
            row.part
        ],
    )?;
    Ok(())
}
/// Statements for the inventory commit that marks a device that joined another network as
/// left: each listed saved network's records are replaced by the given part.
pub(crate) fn depart(parts: Vec<(Uuid, String)>) -> super::Extra {
    Box::new(move |txn: &Connection| {
        for (network, part) in &parts {
            let updated = txn.execute(
                "UPDATE saved_networks SET part=?2 WHERE id=?1",
                params![network.to_string(), part],
            )?;
            ensure!(updated == 1, "saved network row missing");
        }
        Ok(())
    })
}
/// Whether `text` is an IEEE address as device records hold it (`0x` and 16 hex digits),
/// which is safe to search for in stored records.
fn address(text: &str) -> bool {
    text.len() == 18 && text.starts_with("0x") && text[2..].bytes().all(|b| b.is_ascii_hexdigit())
}
/// Remove a network's row in the transaction that merges its entries back.
pub(crate) fn delete(txn: &Connection, network: Uuid) -> Result<()> {
    let deleted = txn.execute(
        "DELETE FROM saved_networks WHERE id=?1",
        [network.to_string()],
    )?;
    ensure!(deleted == 1, "saved network row missing");
    Ok(())
}
pub(super) fn apply(conn: &Connection, request: Request) -> Result<Reply> {
    if !exists(conn)? {
        return Ok(match request {
            Request::Get(_) => Reply::Saved(None),
            Request::Record(_) => Reply::Record(None),
            Request::Records => Reply::Records(vec![]),
            Request::Parts(_) => Reply::Parts(vec![]),
            Request::Definitions => Reply::Definitions(vec![]),
            Request::Count => Reply::Count(0),
            Request::Owner(_) => Reply::Owner(None),
            Request::Holding(_) => Reply::Stored(vec![]),
        });
    }
    Ok(match request {
        Request::Get(network) => {
            let size: Option<i64> = conn
                .query_row(
                    "SELECT length(CAST(part AS BLOB)) FROM saved_networks WHERE id=?1",
                    [network.to_string()],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(size) = size else {
                return Ok(Reply::Saved(None));
            };
            ensure!(size <= PART_BYTES, "saved network exceeds its read budget");
            let (settings, part): (String, String) = conn.query_row(
                "SELECT definition,part FROM saved_networks WHERE id=?1",
                [network.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Reply::Saved(Some(Box::new(Saved {
                definition: definition(&settings, network)?,
                part,
            })))
        }
        Request::Record(network) => Reply::Record(
            conn.query_row(
                "SELECT record,devices FROM saved_networks WHERE id=?1",
                [network.to_string()],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?
            .map(|(text, devices)| {
                Ok::<_, anyhow::Error>((Box::new(record(&text, network)?), devices as usize))
            })
            .transpose()?,
        ),
        Request::Records => {
            let mut statement =
                conn.prepare("SELECT id,record,devices FROM saved_networks ORDER BY id LIMIT ?1")?;
            let rows = statement.query_map([crate::saved_networks::LIMIT as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            let mut records = vec![];
            for row in rows {
                let (network, text, devices) = row?;
                records.push((record(&text, id(network)?)?, devices as usize));
            }
            Reply::Records(records)
        }
        Request::Parts(fields) => {
            let oversized: i64 = conn.query_row(
                "SELECT count(*) FROM saved_networks WHERE length(CAST(part AS BLOB))>?1",
                [PART_BYTES],
                |r| r.get(0),
            )?;
            ensure!(oversized == 0, "saved network exceeds its read budget");
            let mut statement =
                conn.prepare("SELECT id,part FROM saved_networks ORDER BY id LIMIT ?1")?;
            let rows = statement.query_map([crate::saved_networks::LIMIT as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut parts = vec![];
            for row in rows {
                let (network, part) = row?;
                parts.push((id(network)?, view(&part, fields)?));
            }
            Reply::Parts(parts)
        }
        Request::Definitions => {
            let mut statement =
                conn.prepare("SELECT id,definition FROM saved_networks ORDER BY id LIMIT ?1")?;
            let rows = statement.query_map([crate::saved_networks::LIMIT as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut definitions = vec![];
            for row in rows {
                let (network, text) = row?;
                definitions.push(definition(&text, id(network)?)?);
            }
            Reply::Definitions(definitions)
        }
        Request::Count => Reply::Count(conn.query_row(
            "SELECT count(*) FROM saved_networks",
            [],
            |r| r.get::<_, i64>(0),
        )? as usize),
        // The device list holds canonical UUID text, so a substring match finds the row.
        Request::Owner(device) => Reply::Owner(
            conn.query_row(
                "SELECT id FROM saved_networks WHERE instr(resources,?1)>0 ORDER BY id LIMIT 1",
                [device.to_string()],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .map(id)
            .transpose()?,
        ),
        Request::Holding(ieee) => {
            if !address(&ieee) {
                return Ok(Reply::Stored(vec![]));
            }
            // LIKE ignores ASCII case, and an address holds no LIKE wildcard.
            let pattern = format!("%{ieee}%");
            let oversized: i64 = conn.query_row(
                "SELECT count(*) FROM saved_networks WHERE part LIKE ?1 AND length(CAST(part AS BLOB))>?2",
                params![pattern, PART_BYTES],
                |r| r.get(0),
            )?;
            ensure!(oversized == 0, "saved network exceeds its read budget");
            let mut statement = conn.prepare(
                "SELECT id,part FROM saved_networks WHERE part LIKE ?1 ORDER BY id LIMIT ?2",
            )?;
            let rows = statement
                .query_map(params![pattern, crate::saved_networks::LIMIT as i64], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?;
            let mut parts = vec![];
            for row in rows {
                let (network, part) = row?;
                parts.push((id(network)?, part));
            }
            Reply::Stored(parts)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::NetworkConfig, model::Inventory};

    fn saved(id: Uuid, name: &str) -> Row {
        let config: NetworkConfig = serde_json::from_value(serde_json::json!({
            "id": id, "name": name, "mode": "attach", "autostart": false
        }))
        .unwrap();
        let record = Network::configured(&config);
        let mut part = Inventory::default();
        part.networks.insert(id, record.clone());
        Row::new(
            &record,
            &Definition {
                network: config,
                mqtt_base_topic: Some(format!("saved/{name}")),
            },
            &part,
        )
        .unwrap()
    }

    #[test]
    fn rows_are_read_back_listed_counted_changed_and_limited() {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::schema::create(&mut conn).unwrap();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        insert(&conn, &saved(a, "a")).unwrap();
        insert(&conn, &saved(b, "b")).unwrap();
        assert!(
            insert(&conn, &saved(a, "again")).is_err(),
            "one row per network"
        );
        let Reply::Saved(Some(stored)) = apply(&conn, Request::Get(a)).unwrap() else {
            panic!("saved network missing");
        };
        assert_eq!(stored.definition.network.id, a);
        assert_eq!(
            stored.definition.mqtt_base_topic.as_deref(),
            Some("saved/a")
        );
        let part: Inventory = serde_json::from_str(&stored.part).unwrap();
        crate::saved_networks::check(&part, a).unwrap();
        let Reply::Records(records) = apply(&conn, Request::Records).unwrap() else {
            panic!("records missing");
        };
        assert_eq!(records.len(), 2);
        assert!(records.iter().all(|(_, devices)| *devices == 0));
        let Reply::Definitions(definitions) = apply(&conn, Request::Definitions).unwrap() else {
            panic!("definitions missing");
        };
        assert_eq!(definitions.len(), 2);
        let Reply::Parts(parts) = apply(&conn, Request::Parts(Fields::Records)).unwrap() else {
            panic!("parts missing");
        };
        assert_eq!(
            parts.iter().map(|(id, _)| *id).collect::<BTreeSet<_>>(),
            BTreeSet::from([a, b])
        );
        let Reply::Record(Some((record, _))) = apply(&conn, Request::Record(a)).unwrap() else {
            panic!("record missing");
        };
        assert_eq!(record.name, "a");
        assert_eq!(ids(&conn).unwrap(), BTreeSet::from([a, b]));
        delete(&conn, a).unwrap();
        assert!(delete(&conn, a).is_err(), "a missing row is an error");
        assert!(matches!(
            apply(&conn, Request::Count).unwrap(),
            Reply::Count(1)
        ));
        // A device record is found by its ID, and its part by its address in any case.
        let lamp = Uuid::new_v4();
        let mut row = saved(a, "a");
        let mut part: Inventory = serde_json::from_str(&row.part).unwrap();
        part.resources.insert(
            lamp,
            serde_json::from_value(serde_json::json!({
                "id": lamp, "network_id": a, "revision": "1", "name": "Lamp",
                "external_ids": {"ieee": "0x00124b00aabbccdd"}, "components": [],
                "availability": "unavailable", "manufacturer": "M", "model": "X",
                "profile_id": "p"
            }))
            .unwrap(),
        );
        row.part = serde_json::to_string(&part).unwrap();
        row.resources = serde_json::to_string(&[lamp]).unwrap();
        insert(&conn, &row).unwrap();
        assert!(matches!(
            apply(&conn, Request::Owner(lamp)).unwrap(),
            Reply::Owner(Some(owner)) if owner == a
        ));
        assert!(matches!(
            apply(&conn, Request::Owner(Uuid::new_v4())).unwrap(),
            Reply::Owner(None)
        ));
        for (ieee, found) in [
            ("0x00124B00AABBCCDD", true),
            ("0x00124b00aabbccde", false),
            ("%", false),
        ] {
            let Reply::Stored(parts) = apply(&conn, Request::Holding(ieee.into())).unwrap() else {
                panic!("parts missing");
            };
            assert_eq!(
                parts.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
                if found { vec![a] } else { vec![] },
                "{ieee}"
            );
        }
        crate::saved_networks::depart(&mut part, "0x00124b00aabbccdd", "2026-10-08T12:00:00Z");
        let txn = conn.transaction().unwrap();
        depart(vec![(a, serde_json::to_string(&part).unwrap())])(&txn).unwrap();
        assert!(
            depart(vec![(Uuid::new_v4(), "{}".into())])(&txn).is_err(),
            "a missing row is an error"
        );
        txn.commit().unwrap();
        let Reply::Saved(Some(stored)) = apply(&conn, Request::Get(a)).unwrap() else {
            panic!("saved network missing");
        };
        let stored: Inventory = serde_json::from_str(&stored.part).unwrap();
        assert!(stored.resources[&lamp].left_at.is_some());
        delete(&conn, a).unwrap();
        let txn = conn.transaction().unwrap();
        for _ in 1..crate::saved_networks::LIMIT {
            insert(&txn, &saved(Uuid::new_v4(), "n")).unwrap();
        }
        assert!(
            insert(&txn, &saved(Uuid::new_v4(), "over")).is_err(),
            "the saved network limit holds"
        );
    }
}
