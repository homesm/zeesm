//! External identities: what an earlier installation (Zigbee2MQTT, or Home Assistant's ZHA
//! integration) called a network's devices and their Home Assistant entities, imported with
//! their provenance so MQTT discovery can keep those entities. They are migration records kept
//! apart from the inventory, its hot path and the archives: rows are keyed by network, device
//! IEEE address, source and key, written only in the transaction of the import that brings
//! them (a source's earlier rows for the network are replaced), read by the MQTT connector
//! when it plans discovery, and deleted with their network.
use super::*;
use anyhow::ensure;
use serde_json::Value;
use uuid::Uuid;

pub(super) const TABLE: &str = "CREATE TABLE external_identities (network BLOB NOT NULL, ieee TEXT NOT NULL, source TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY(network, ieee, source, key)) WITHOUT ROWID";
pub(super) const IMPORTS: &str = "CREATE TABLE external_identity_imports (network BLOB NOT NULL, source TEXT NOT NULL, body TEXT NOT NULL, PRIMARY KEY(network, source)) WITHOUT ROWID";
/// Rows the gateway keeps in total: every device of the gateway's capacity with all the
/// entities an import keeps for it.
pub(crate) const ROWS: i64 = crate::config::DEVICE_LIMIT as i64 * (ENTITIES as i64 + 2);
/// Home Assistant entities kept per device.
pub(crate) const ENTITIES: usize = 128;
/// Bytes of a key or value.
const TEXT: usize = 256;
/// Provenance text of one import.
const PROVENANCE: usize = 16 * 1024;

/// Where identities come from: a Zigbee2MQTT data directory, or the Home Assistant registry
/// entries of ZHA devices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Zigbee2mqtt,
    Zha,
}
impl Source {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Zigbee2mqtt => "zigbee2mqtt",
            Self::Zha => "zha",
        }
    }
    #[cfg(feature = "mqtt")]
    fn parse(text: &str) -> Option<Self> {
        match text {
            "zigbee2mqtt" => Some(Self::Zigbee2mqtt),
            "zha" => Some(Self::Zha),
            _ => None,
        }
    }
}
/// One identity of a device: `key` names what it identifies (`base_topic`, `area`, or
/// `entity:<domain>:<ZHA unique-ID tail>`), `value` the identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub ieee: String,
    pub key: String,
    pub value: String,
}
/// One import's identities for one network and source.
pub(crate) struct Import {
    pub network: Uuid,
    pub source: Source,
    /// What was imported, from where, when and by which operation.
    pub provenance: Value,
    pub rows: Vec<Row>,
}
/// A stored identity of one network, as MQTT discovery reads it.
#[cfg(feature = "mqtt")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stored {
    pub source: Source,
    pub row: Row,
}
pub(crate) enum Request {
    /// Every identity of a network.
    #[cfg(feature = "mqtt")]
    Read(Uuid),
    /// Rows stored in total.
    Count,
    /// Delete a removed network's identities.
    Remove(Uuid),
}
pub(crate) enum Reply {
    #[cfg(feature = "mqtt")]
    Rows(Vec<Stored>),
    Count(i64),
    Removed,
}
impl Request {
    pub(super) fn read_only(&self) -> bool {
        !matches!(self, Self::Remove(_))
    }
}
fn ieee(text: &str) -> bool {
    text.len() == 18
        && text.starts_with("0x")
        && text[2..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn valid(row: &Row) -> bool {
    ieee(&row.ieee)
        && !row.key.is_empty()
        && row.key.len() <= TEXT
        && !row.value.is_empty()
        && row.value.len() <= TEXT
        && !row
            .key
            .chars()
            .chain(row.value.chars())
            .any(char::is_control)
}
/// Replace a network's identities of one source with `import`, in the caller's transaction.
pub(crate) fn replace(conn: &Connection, import: &Import) -> Result<()> {
    let provenance = serde_json::to_string(&import.provenance)?;
    ensure!(
        provenance.len() <= PROVENANCE,
        "identity provenance exceeds its byte limit"
    );
    ensure!(
        import.rows.iter().all(valid),
        "an imported identity is invalid"
    );
    let network = import.network.as_bytes().as_slice();
    let source = import.source.name();
    conn.execute(
        "DELETE FROM external_identities WHERE network=?1 AND source=?2",
        rusqlite::params![network, source],
    )?;
    {
        let mut insert = conn.prepare_cached(
            "INSERT INTO external_identities(network,ieee,source,key,value) VALUES(?1,?2,?3,?4,?5)",
        )?;
        for row in &import.rows {
            insert.execute(rusqlite::params![
                network, row.ieee, source, row.key, row.value
            ])?;
        }
    }
    conn.execute(
        "INSERT INTO external_identity_imports(network,source,body) VALUES(?1,?2,?3) ON CONFLICT(network,source) DO UPDATE SET body=excluded.body",
        rusqlite::params![network, source, provenance],
    )?;
    let total: i64 =
        conn.query_row("SELECT count(*) FROM external_identities", [], |r| r.get(0))?;
    ensure!(
        total <= ROWS,
        "external identity records exceed their quota"
    );
    Ok(())
}
#[cfg(feature = "mqtt")]
fn read(conn: &Connection, network: Uuid) -> Result<Vec<Stored>> {
    let mut statement = conn.prepare_cached(
        "SELECT ieee,source,key,value FROM external_identities WHERE network=?1 ORDER BY ieee,source,key",
    )?;
    let rows = statement.query_map([network.as_bytes().as_slice()], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut out = vec![];
    for row in rows {
        let (ieee, source, key, value) = row?;
        let Some(source) = Source::parse(&source) else {
            anyhow::bail!(
                "a stored external identity names an unknown source; preserve data for recovery"
            );
        };
        let row = Row { ieee, key, value };
        ensure!(
            valid(&row),
            "a stored external identity is invalid; preserve data for recovery"
        );
        out.push(Stored { source, row });
    }
    Ok(out)
}
fn remove(conn: &mut Connection, network: Uuid) -> Result<()> {
    let tx = conn.transaction()?;
    let id = network.as_bytes().as_slice();
    tx.execute("DELETE FROM external_identities WHERE network=?1", [id])?;
    tx.execute(
        "DELETE FROM external_identity_imports WHERE network=?1",
        [id],
    )?;
    tx.commit()?;
    Ok(())
}
/// Delete the identities of networks the gateway no longer holds, loaded or saved (a removal
/// interrupted before they were deleted).
pub(super) fn load(
    conn: &Connection,
    inventory: &Inventory,
    saved: &std::collections::BTreeSet<Uuid>,
) -> Result<()> {
    let mut networks = vec![];
    for table in ["external_identities", "external_identity_imports"] {
        let mut statement = conn.prepare(&format!("SELECT DISTINCT network FROM {table}"))?;
        for id in statement.query_map([], |r| r.get::<_, Vec<u8>>(0))? {
            let id = Uuid::from_slice(&id?)
                .map_err(|_| anyhow::anyhow!("a stored external identity names an invalid network; preserve data for recovery"))?;
            if !inventory.networks.contains_key(&id) && !saved.contains(&id) {
                networks.push(id);
            }
        }
    }
    for network in networks {
        let id = network.as_bytes().as_slice();
        conn.execute("DELETE FROM external_identities WHERE network=?1", [id])?;
        conn.execute(
            "DELETE FROM external_identity_imports WHERE network=?1",
            [id],
        )?;
    }
    Ok(())
}
pub(super) fn apply(conn: &mut Connection, request: Request) -> Result<Reply> {
    match request {
        #[cfg(feature = "mqtt")]
        Request::Read(network) => read(conn, network).map(Reply::Rows),
        Request::Count => conn
            .query_row("SELECT count(*) FROM external_identities", [], |r| r.get(0))
            .map(Reply::Count)
            .map_err(Into::into),
        Request::Remove(network) => remove(conn, network).map(|()| Reply::Removed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn connection() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(TABLE).unwrap();
        conn.execute_batch(IMPORTS).unwrap();
        conn
    }
    fn row(ieee: &str, key: &str, value: &str) -> Row {
        Row {
            ieee: ieee.into(),
            key: key.into(),
            value: value.into(),
        }
    }
    #[cfg(feature = "mqtt")]
    #[test]
    fn an_import_replaces_only_its_own_source_of_its_own_network() {
        let mut conn = connection();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let import = |network, source, rows| Import {
            network,
            source,
            provenance: json!({"input":"archive"}),
            rows,
        };
        for i in [
            import(
                a,
                Source::Zigbee2mqtt,
                vec![row("0x00158d0001020304", "base_topic", "zigbee2mqtt")],
            ),
            import(
                a,
                Source::Zha,
                vec![
                    row("0x00158d0001020304", "entity:light:1", "light.kitchen"),
                    row("0x00158d0001020304", "area", "Kitchen"),
                ],
            ),
            import(
                b,
                Source::Zha,
                vec![row("0x00158d0001020305", "area", "Hall")],
            ),
            import(
                a,
                Source::Zha,
                vec![row("0x00158d0001020304", "entity:light:1", "light.lamp")],
            ),
        ] {
            replace(&conn, &i).unwrap();
        }
        let Reply::Rows(rows) = apply(&mut conn, Request::Read(a)).unwrap() else {
            panic!("rows expected");
        };
        assert_eq!(
            rows,
            vec![
                Stored {
                    source: Source::Zha,
                    row: row("0x00158d0001020304", "entity:light:1", "light.lamp")
                },
                Stored {
                    source: Source::Zigbee2mqtt,
                    row: row("0x00158d0001020304", "base_topic", "zigbee2mqtt")
                },
            ]
        );
        assert!(matches!(
            apply(&mut conn, Request::Count).unwrap(),
            Reply::Count(3)
        ));
        apply(&mut conn, Request::Remove(a)).unwrap();
        assert!(matches!(
            apply(&mut conn, Request::Count).unwrap(),
            Reply::Count(1)
        ));
        let imports: i64 = conn
            .query_row("SELECT count(*) FROM external_identity_imports", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(imports, 1);
    }
    #[test]
    fn invalid_identities_are_refused_before_anything_is_written() {
        let conn = connection();
        let network = Uuid::new_v4();
        for bad in [
            row("0x00158D0001020304", "area", "Kitchen"),
            row("00:15:8d:00:01:02:03:04", "area", "Kitchen"),
            row("0x00158d0001020304", "", "Kitchen"),
            row("0x00158d0001020304", "area", "Kit\nchen"),
            row("0x00158d0001020304", "area", &"x".repeat(TEXT + 1)),
        ] {
            let import = Import {
                network,
                source: Source::Zha,
                provenance: json!({}),
                rows: vec![bad],
            };
            assert!(replace(&conn, &import).is_err());
        }
        let stored: i64 = conn
            .query_row("SELECT count(*) FROM external_identities", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, 0);
    }
    #[test]
    fn startup_deletes_identities_of_networks_the_gateway_no_longer_holds() {
        let conn = connection();
        let (kept, saved, gone) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        for network in [kept, saved, gone] {
            replace(
                &conn,
                &Import {
                    network,
                    source: Source::Zha,
                    provenance: json!({}),
                    rows: vec![row("0x00158d0001020304", "area", "Kitchen")],
                },
            )
            .unwrap();
        }
        let mut inventory = Inventory::default();
        let n: crate::model::Network =
            serde_json::from_value(json!({"id":kept,"name":"Kept","backend":"emulator",
            "state":"stopped","revision":"1","channel":15,"coordinator_id":kept}))
            .unwrap();
        inventory.networks.insert(kept, n);
        load(&conn, &inventory, &[saved].into_iter().collect()).unwrap();
        let mut left = conn
            .prepare("SELECT network FROM external_identities ORDER BY network")
            .unwrap()
            .query_map([], |r| r.get::<_, Vec<u8>>(0))
            .unwrap()
            .map(|r| Uuid::from_slice(&r.unwrap()).unwrap())
            .collect::<Vec<_>>();
        left.sort();
        let mut expected = vec![kept, saved];
        expected.sort();
        assert_eq!(left, expected);
    }
}
