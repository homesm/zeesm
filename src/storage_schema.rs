//! Fail closed before opening a coordinator or changing an existing database.
use anyhow::{Result, bail};
use rusqlite::Connection;

const APPLICATION_ID: i64 = 0x5a49_4744; // ZEESM
pub(super) const VERSION: i64 = 16;
const OBSERVATIONS: &str =
    "CREATE TABLE observation_deltas (path TEXT PRIMARY KEY, body BLOB NOT NULL) WITHOUT ROWID";
const OPERATIONS: &str = "CREATE TABLE operations (id TEXT PRIMARY KEY, principal TEXT NOT NULL, request_id TEXT NOT NULL, hash TEXT NOT NULL, body TEXT NOT NULL, UNIQUE(principal, request_id))";
const DISCOVERY: &str = "CREATE TABLE mqtt_discovery (network TEXT NOT NULL, topic TEXT NOT NULL, generation TEXT NOT NULL, stale INTEGER NOT NULL, PRIMARY KEY(network,topic))";
const DISCOVERY_OWNED: &str = "CREATE TABLE mqtt_discovery (network TEXT NOT NULL, topic TEXT NOT NULL, generation TEXT NOT NULL, stale INTEGER NOT NULL, resource_id TEXT, PRIMARY KEY(network,topic))";
const AVAILABILITY: &str = "CREATE TABLE mqtt_availability (network TEXT NOT NULL, topic TEXT NOT NULL, generation TEXT NOT NULL, stale INTEGER NOT NULL, PRIMARY KEY(network,topic))";

fn sql(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && *c != ';')
        .flat_map(char::to_uppercase)
        .collect()
}

/// Returns true only for a new, empty database. Legacy adoption is additive.
pub(super) fn inspect(conn: &Connection, file_limit: u64, allow_empty: bool) -> Result<bool> {
    conn.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA busy_timeout=50; PRAGMA cell_size_check=ON;",
    )?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let application: i64 = conn.pragma_query_value(None, "application_id", |r| r.get(0))?;
    if !matches!(
        (application, version),
        (0, 0)
            | (
                APPLICATION_ID,
                1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 12 | 13 | 14 | 15 | VERSION
            )
    ) {
        bail!(
            "incompatible database identity or schema version; preserve data and use a compatible executable"
        );
    }
    let pages: i64 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let page_size: i64 = conn.pragma_query_value(None, "page_size", |r| r.get(0))?;
    if pages < 0 || page_size <= 0 || pages.saturating_mul(page_size) > file_limit as i64 {
        bail!("database exceeds selected storage profile");
    }
    let integrity: String = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    if integrity != "ok" {
        bail!("database integrity check failed; preserve the database and WAL for recovery");
    }
    let mut query = conn.prepare("SELECT type,name,sql FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*' ORDER BY name LIMIT 24")?;
    let rows = query.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut count = 0;
    let mut inventory = false;
    let mut entries = false;
    let mut operations = false;
    let mut observations = false;
    let mut artifacts = false;
    let mut configuration = false;
    let mut activation = false;
    let mut catalogs = false;
    let mut repository = false;
    let mut selection = false;
    let mut checkpoints = false;
    let mut restores = false;
    let mut creations = false;
    let mut battery = false;
    let mut saved = false;
    let mut local_profiles = false;
    let mut identities = false;
    let mut identity_imports = false;
    let mut ui_settings = false;
    for row in rows {
        let (kind, name, definition) = row?;
        count += 1;
        if kind != "table" || definition.len() > 2048 {
            bail!("unrecognized database schema");
        }
        let definition = sql(&definition);
        let valid = match name.as_str() {
            "battery_samples" => {
                battery = true;
                definition == sql(super::battery_history::TABLE)
            }
            "coordinator_creations" => {
                creations = true;
                definition == sql(super::formation::TABLE)
            }
            "coordinator_checkpoints" => {
                checkpoints = true;
                definition == sql(super::recovery::CHECKPOINTS)
            }
            "coordinator_restores" => {
                restores = true;
                definition == sql(super::recovery::RESTORES)
            }
            "catalog_selection" => {
                selection = true;
                definition == sql(super::catalog_selection::TABLE)
            }
            "catalog_installations" => {
                catalogs = true;
                definition == sql(super::catalogs::TABLE)
            }
            "catalog_repository" => {
                repository = true;
                definition == sql(super::catalogs::REPOSITORY)
            }
            "configuration_activation" => {
                activation = true;
                definition == sql(super::activation::TABLE)
            }
            "configuration" => {
                configuration = true;
                definition == sql(super::configuration::TABLE)
            }
            "artifacts" => {
                artifacts = true;
                definition == sql(super::artifacts::TABLE)
            }
            "saved_networks" => {
                saved = true;
                definition == sql(super::saved::TABLE)
            }
            "local_profiles" => {
                local_profiles = true;
                definition == sql(super::local_profiles::TABLE)
            }
            "external_identities" => {
                identities = true;
                definition == sql(super::identities::TABLE)
            }
            "external_identity_imports" => {
                identity_imports = true;
                definition == sql(super::identities::IMPORTS)
            }
            "ui_settings" => {
                ui_settings = true;
                definition == sql(super::ui_settings::TABLE)
            }
            "inventory" => {
                inventory = true;
                definition == sql(super::entries::LEGACY)
            }
            "inventory_entries" => {
                entries = true;
                definition == sql(super::entries::TABLE)
            }
            "operations" => {
                operations = true;
                definition == sql(OPERATIONS)
            }
            "observation_deltas" => {
                observations = true;
                definition == sql(OBSERVATIONS)
            }
            "mqtt_availability" => definition == sql(AVAILABILITY),
            "mqtt_discovery" => [DISCOVERY, DISCOVERY_OWNED]
                .iter()
                .any(|expected| definition == sql(expected)),
            _ => false,
        };
        if !valid {
            bail!("unrecognized database table definition");
        }
    }
    if count == 0 && version == 0 && allow_empty {
        return Ok(true);
    }
    // Exactly one inventory layout: the legacy single row is migrated by `mark`.
    if inventory == entries
        || (version >= 10 && !entries)
        || !operations
        || (version >= 2 && !observations)
        || (version >= 3 && !artifacts)
        || (version >= 4 && !configuration)
        || (version >= 5 && !activation)
        || (version >= 6 && (!catalogs || !repository))
        || (version >= 7 && !selection)
        || (version >= 8 && (!checkpoints || !restores))
        || (version >= 9 && !creations)
        || (version >= 11 && !battery)
        || (version >= 12 && !saved)
        || (version >= 14 && !local_profiles)
        || (version >= 15 && (!identities || !identity_imports))
        || (version >= 16 && !ui_settings)
        || (identities != identity_imports)
        || (checkpoints != restores)
        || (catalogs != repository)
    {
        bail!("database is missing required tables");
    }
    Ok(false)
}

/// Brings the records of an older schema up to date before anything is loaded. Version 13
/// removed the confirmation workflow: stored operations lose their `confirmation` audit and
/// stored credentials the `confirm` scope; a credential that held only that scope grants nothing
/// and is removed. Rewrites only rows that still hold them, so a repeated open changes nothing;
/// `mark` records the version.
pub(super) fn upgrade(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version >= 13 {
        return Ok(());
    }
    let transaction = conn.transaction()?;
    transaction.execute(
        "UPDATE operations SET body=json_remove(body,'$.confirmation') WHERE json_type(body,'$.confirmation') IS NOT NULL",
        [],
    )?;
    let table = |name: &str| -> Result<bool> {
        Ok(transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
            [name],
            |r| r.get(0),
        )?)
    };
    if table("inventory_entries")? {
        let rows = transaction
            .prepare("SELECT key,body FROM inventory_entries WHERE section='managed_credentials'")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (key, body) in rows {
            let mut record: serde_json::Value = serde_json::from_str(&body)?;
            match retire_scope(&mut record)? {
                Retired::Unchanged => {}
                Retired::Changed => {
                    transaction.execute(
                        "UPDATE inventory_entries SET body=?2 WHERE section='managed_credentials' AND key=?1",
                        rusqlite::params![key, serde_json::to_string(&record)?],
                    )?;
                }
                Retired::Empty => {
                    transaction.execute(
                        "DELETE FROM inventory_entries WHERE section='managed_credentials' AND key=?1",
                        [key],
                    )?;
                }
            }
        }
    }
    if table("inventory")? {
        let body: Option<String> = rusqlite::OptionalExtension::optional(transaction.query_row(
            "SELECT body FROM inventory WHERE id=1",
            [],
            |r| r.get(0),
        ))?;
        if let Some(body) = body {
            let mut inventory: serde_json::Value = serde_json::from_str(&body)?;
            let mut changed = false;
            if let Some(credentials) = inventory
                .get_mut("managed_credentials")
                .and_then(serde_json::Value::as_object_mut)
            {
                let mut empty = vec![];
                for (key, record) in credentials.iter_mut() {
                    match retire_scope(record)? {
                        Retired::Unchanged => {}
                        Retired::Changed => changed = true,
                        Retired::Empty => empty.push(key.clone()),
                    }
                }
                for key in empty {
                    credentials.remove(&key);
                    changed = true;
                }
            }
            if changed {
                transaction.execute(
                    "UPDATE inventory SET body=?1 WHERE id=1",
                    [serde_json::to_string(&inventory)?],
                )?;
            }
        }
    }
    transaction.commit()?;
    Ok(())
}
enum Retired {
    Unchanged,
    Changed,
    /// Nothing but the retired scope was granted.
    Empty,
}
fn retire_scope(record: &mut serde_json::Value) -> Result<Retired> {
    let Some(scopes) = record
        .get_mut("scopes")
        .and_then(serde_json::Value::as_array_mut)
    else {
        bail!("stored credential has no scope list; preserve data for recovery");
    };
    let before = scopes.len();
    scopes.retain(|scope| scope != crate::permissions::RETIRED_SCOPE);
    Ok(if scopes.len() == before {
        Retired::Unchanged
    } else if scopes.is_empty() {
        Retired::Empty
    } else {
        Retired::Changed
    })
}
pub(super) fn create(conn: &mut Connection) -> Result<()> {
    let transaction = conn.transaction()?;
    transaction.execute_batch(super::entries::TABLE)?;
    transaction.execute_batch(OPERATIONS)?;
    transaction.execute_batch(OBSERVATIONS)?;
    transaction.execute_batch(super::artifacts::TABLE)?;
    transaction.execute_batch(super::configuration::TABLE)?;
    transaction.execute_batch(super::activation::TABLE)?;
    transaction.execute_batch(super::catalogs::TABLE)?;
    transaction.execute_batch(super::catalogs::REPOSITORY)?;
    transaction.execute_batch(super::catalog_selection::TABLE)?;
    transaction.execute_batch(super::recovery::CHECKPOINTS)?;
    transaction.execute_batch(super::recovery::RESTORES)?;
    transaction.execute_batch(super::formation::TABLE)?;
    transaction.execute_batch(super::battery_history::TABLE)?;
    transaction.execute_batch(super::saved::TABLE)?;
    transaction.execute_batch(super::local_profiles::TABLE)?;
    transaction.execute_batch(super::identities::TABLE)?;
    transaction.execute_batch(super::identities::IMPORTS)?;
    transaction.execute_batch(super::ui_settings::TABLE)?;
    transaction.commit()?;
    Ok(())
}
pub(super) fn mark(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version == VERSION {
        return Ok(());
    }
    let transaction = conn.transaction()?;
    let exists: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='observation_deltas')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        transaction.execute_batch(OBSERVATIONS)?;
    }
    let artifacts: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='artifacts')",
        [],
        |row| row.get(0),
    )?;
    if !artifacts {
        transaction.execute_batch(super::artifacts::TABLE)?;
    }
    let configuration: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='configuration')",
        [],
        |row| row.get(0),
    )?;
    if !configuration {
        transaction.execute_batch(super::configuration::TABLE)?;
    }
    let activation: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='configuration_activation')",
        [],
        |r| r.get(0),
    )?;
    if !activation {
        transaction.execute_batch(super::activation::TABLE)?;
    }
    transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
    let catalogs: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='catalog_installations')",
        [],
        |r| r.get(0),
    )?;
    if !catalogs {
        transaction.execute_batch(super::catalogs::TABLE)?;
        transaction.execute_batch(super::catalogs::REPOSITORY)?;
    }
    let selection: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='catalog_selection')",
        [],
        |r| r.get(0),
    )?;
    if !selection {
        transaction.execute_batch(super::catalog_selection::TABLE)?;
    }
    let checkpoints: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='coordinator_checkpoints')",
        [],
        |r| r.get(0),
    )?;
    if !checkpoints {
        transaction.execute_batch(super::recovery::CHECKPOINTS)?;
        transaction.execute_batch(super::recovery::RESTORES)?;
    }
    let creations: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='coordinator_creations')",
        [],
        |r| r.get(0),
    )?;
    if !creations {
        transaction.execute_batch(super::formation::TABLE)?;
    }
    let battery: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='battery_samples')",
        [],
        |r| r.get(0),
    )?;
    if !battery {
        transaction.execute_batch(super::battery_history::TABLE)?;
    }
    let saved: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='saved_networks')",
        [],
        |r| r.get(0),
    )?;
    if !saved {
        transaction.execute_batch(super::saved::TABLE)?;
    }
    let local_profiles: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='local_profiles')",
        [],
        |r| r.get(0),
    )?;
    if !local_profiles {
        transaction.execute_batch(super::local_profiles::TABLE)?;
    }
    let identities: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='external_identities')",
        [],
        |r| r.get(0),
    )?;
    if !identities {
        transaction.execute_batch(super::identities::TABLE)?;
        transaction.execute_batch(super::identities::IMPORTS)?;
    }
    let ui_settings: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='ui_settings')",
        [],
        |r| r.get(0),
    )?;
    if !ui_settings {
        transaction.execute_batch(super::ui_settings::TABLE)?;
    }
    let legacy: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='inventory')",
        [],
        |r| r.get(0),
    )?;
    if legacy {
        super::entries::migrate(&transaction)?;
    }
    transaction.pragma_update(None, "user_version", VERSION)?;
    transaction.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn credential(principal: &str, scopes: &[&str]) -> Value {
        json!({"principal":principal,"generation":1,"token_hash":vec![0u8; 32],"scopes":scopes,
            "networks":[],"resources":[],"expires_at":null,"created_at":"2026-10-01T00:00:00Z"})
    }
    fn stored(conn: &Connection, key: &str) -> Option<Value> {
        rusqlite::OptionalExtension::optional(conn.query_row(
            "SELECT body FROM inventory_entries WHERE section='managed_credentials' AND key=?1",
            [key],
            |r| r.get::<_, String>(0),
        ))
        .unwrap()
        .map(|body| serde_json::from_str(&body).unwrap())
    }

    #[test]
    fn schema_twelve_records_lose_the_confirmation_workflow_once() {
        let mut conn = Connection::open_in_memory().unwrap();
        create(&mut conn).unwrap();
        let operation = json!({"operation_id":"6f4c2b0e-7f43-4a51-9a4e-5b2d1c0e9a11",
            "status":"succeeded","evidence":[{"kind":"observed_state","confirmation":"matched"}],
            "confirmation":{"approved_by":"admin","basis":"[mqtt].destructive_requests"}});
        conn.execute(
            "INSERT INTO operations VALUES('6f4c2b0e-7f43-4a51-9a4e-5b2d1c0e9a11','admin','7a1e0f3c-1d2b-4c5d-8e9f-0a1b2c3d4e5f',?1,?2)",
            ["0".repeat(64), operation.to_string()],
        )
        .unwrap();
        for (key, scopes) in [
            ("operator", &["read", "confirm", "network.manage"][..]),
            ("approver", &["confirm"][..]),
            ("viewer", &["read"][..]),
        ] {
            conn.execute(
                "INSERT INTO inventory_entries(section,key,body) VALUES('managed_credentials',?1,?2)",
                [key.to_string(), credential(key, scopes).to_string()],
            )
            .unwrap();
        }
        let viewer = |conn: &Connection| -> String {
            conn.query_row(
                "SELECT body FROM inventory_entries WHERE key='viewer'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let before = viewer(&conn);
        conn.execute_batch("PRAGMA user_version=12").unwrap();
        upgrade(&mut conn).unwrap();
        let body: String = conn
            .query_row("SELECT body FROM operations", [], |r| r.get(0))
            .unwrap();
        let body: Value = serde_json::from_str(&body).unwrap();
        assert!(body.get("confirmation").is_none(), "{body}");
        // Observation evidence keeps its own `confirmation` member.
        assert_eq!(body["evidence"][0]["confirmation"], "matched");
        assert_eq!(body["status"], "succeeded");
        assert_eq!(
            stored(&conn, "operator").unwrap()["scopes"],
            json!(["read", "network.manage"])
        );
        assert!(stored(&conn, "approver").is_none());
        assert_eq!(viewer(&conn), before);
        // A repeated open of the same version finds nothing left to change.
        let changes = conn.total_changes();
        upgrade(&mut conn).unwrap();
        assert_eq!(conn.total_changes(), changes);
        // A database already at the current version is not rewritten.
        conn.execute(
            "UPDATE inventory_entries SET body=?1 WHERE key='viewer'",
            [credential("viewer", &["read", "confirm"]).to_string()],
        )
        .unwrap();
        conn.execute_batch("PRAGMA user_version=13").unwrap();
        upgrade(&mut conn).unwrap();
        assert_eq!(
            stored(&conn, "viewer").unwrap()["scopes"],
            json!(["read", "confirm"])
        );
    }

    #[test]
    fn the_single_row_inventory_of_older_schemas_loses_the_confirm_scope() {
        let mut conn = Connection::open_in_memory().unwrap();
        create(&mut conn).unwrap();
        conn.execute_batch(&format!(
            "DROP TABLE inventory_entries; {}; PRAGMA user_version=9",
            super::super::entries::LEGACY
        ))
        .unwrap();
        let previous = [
            "read",
            "control",
            "network.manage",
            "profiles.manage",
            "configuration.manage",
            "backup.manage",
            "diagnostics",
            "confirm",
        ];
        let inventory = json!({"catalog_revision":"4","managed_credentials":{
            "admin":credential("admin",&previous),"approver":credential("approver",&["confirm"])}});
        conn.execute(
            "INSERT INTO inventory VALUES(1,?1)",
            [inventory.to_string()],
        )
        .unwrap();
        upgrade(&mut conn).unwrap();
        let body: String = conn
            .query_row("SELECT body FROM inventory WHERE id=1", [], |r| r.get(0))
            .unwrap();
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body["managed_credentials"]["admin"]["scopes"],
            json!(crate::permissions::SCOPES)
        );
        assert!(
            body["managed_credentials"].get("approver").is_none(),
            "{body}"
        );
        assert_eq!(body["catalog_revision"], "4");
    }

    #[test]
    fn a_version_13_database_gains_the_local_profile_table_and_14_requires_it() {
        let mut conn = Connection::open_in_memory().unwrap();
        create(&mut conn).unwrap();
        conn.execute_batch(&format!(
            "DROP TABLE local_profiles; PRAGMA application_id={APPLICATION_ID}; PRAGMA user_version=13"
        ))
        .unwrap();
        assert!(!inspect(&conn, 1 << 30, false).unwrap());
        mark(&mut conn).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, VERSION);
        assert!(!inspect(&conn, 1 << 30, false).unwrap());
        conn.execute_batch("DROP TABLE local_profiles").unwrap();
        assert!(
            inspect(&conn, 1 << 30, false)
                .unwrap_err()
                .to_string()
                .contains("missing required tables")
        );
    }

    #[test]
    fn a_version_14_database_gains_the_identity_tables_and_15_requires_both() {
        let mut conn = Connection::open_in_memory().unwrap();
        create(&mut conn).unwrap();
        conn.execute_batch(&format!(
            "DROP TABLE external_identities; DROP TABLE external_identity_imports; PRAGMA application_id={APPLICATION_ID}; PRAGMA user_version=14"
        ))
        .unwrap();
        assert!(!inspect(&conn, 1 << 30, false).unwrap());
        mark(&mut conn).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, VERSION);
        assert!(!inspect(&conn, 1 << 30, false).unwrap());
        conn.execute_batch("DROP TABLE external_identity_imports")
            .unwrap();
        assert!(
            inspect(&conn, 1 << 30, false)
                .unwrap_err()
                .to_string()
                .contains("missing required tables")
        );
    }

    #[test]
    fn a_version_15_database_gains_the_ui_settings_table_and_16_requires_it() {
        let mut conn = Connection::open_in_memory().unwrap();
        create(&mut conn).unwrap();
        conn.execute_batch(&format!(
            "DROP TABLE ui_settings; PRAGMA application_id={APPLICATION_ID}; PRAGMA user_version=15"
        ))
        .unwrap();
        assert!(!inspect(&conn, 1 << 30, false).unwrap());
        mark(&mut conn).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, VERSION);
        assert!(!inspect(&conn, 1 << 30, false).unwrap());
        conn.execute_batch("DROP TABLE ui_settings").unwrap();
        assert!(
            inspect(&conn, 1 << 30, false)
                .unwrap_err()
                .to_string()
                .contains("missing required tables")
        );
    }

    #[test]
    fn a_stored_credential_without_a_scope_list_fails_closed() {
        let mut conn = Connection::open_in_memory().unwrap();
        create(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO inventory_entries(section,key,body) VALUES('managed_credentials','broken','{\"principal\":\"broken\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO inventory_entries(section,key,body) VALUES('managed_credentials','approver',?1)",
            [credential("approver", &["confirm"]).to_string()],
        )
        .unwrap();
        conn.execute_batch("PRAGMA user_version=12").unwrap();
        assert!(upgrade(&mut conn).is_err());
        // Nothing of the failed upgrade was committed.
        assert!(stored(&conn, "broken").is_some());
        assert!(stored(&conn, "approver").is_some());
    }
}
