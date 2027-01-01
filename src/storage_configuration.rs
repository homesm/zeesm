//! Two bounded configuration snapshots on the existing critical-state worker.
use crate::configuration::{Record, SOURCE_BYTES};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};

pub(super) const TABLE: &str = "CREATE TABLE configuration (slot INTEGER PRIMARY KEY CHECK(slot IN (0,1)), revision INTEGER NOT NULL, fingerprint TEXT NOT NULL, document TEXT NOT NULL)";

fn get(conn: &Connection, slot: i64) -> Result<Option<Record>> {
    let record = conn
        .query_row(
            "SELECT revision,fingerprint,document FROM configuration WHERE slot=?1",
            [slot],
            |r| {
                Ok(Record {
                    revision: r.get(0)?,
                    fingerprint: r.get(1)?,
                    document: r.get(2)?,
                })
            },
        )
        .optional()?;
    if let Some(record) = &record {
        record.decode()?;
    }
    Ok(record)
}

pub(super) fn load(conn: &Connection) -> Result<Option<Record>> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='configuration')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    // Check types and byte lengths in SQLite before allocating stored strings.
    let invalid: bool = conn.query_row(
        "SELECT count(*)>2 OR coalesce(max(slot NOT IN (0,1) OR typeof(revision)!='integer' OR revision<1 OR typeof(fingerprint)!='text' OR length(CAST(fingerprint AS BLOB))!=64 OR typeof(document)!='text' OR length(CAST(document AS BLOB))>?1),0) FROM configuration",
        [SOURCE_BYTES as i64], |r|r.get(0),
    )?;
    ensure!(
        !invalid,
        "invalid stored configuration metadata; preserve data for recovery"
    );
    let current = get(conn, 0)?;
    let previous = get(conn, 1)?;
    ensure!(
        match (&current, &previous) {
            (Some(current), Some(previous)) =>
                current.revision > 1 && previous.revision == current.revision - 1,
            (Some(current), None) => current.revision == 1,
            (None, None) => true,
            _ => false,
        },
        "inconsistent configuration revisions; preserve data for recovery"
    );
    Ok(current)
}

pub(super) fn previous(conn: &Connection) -> Result<Option<Record>> {
    // A read after startup must also fail closed if an external writer corrupts
    // the bounded history. No fallback selects a different revision silently.
    load(conn)?;
    get(conn, 1)
}

pub(super) fn commit(conn: &mut Connection, document: String, fingerprint: String) -> Result<i64> {
    let transaction = conn.transaction()?;
    let revision = rotate(&transaction, document, fingerprint, false)?;
    transaction.commit()?;
    Ok(revision)
}
pub(super) fn rotate(
    conn: &Connection,
    document: String,
    fingerprint: String,
    force: bool,
) -> Result<i64> {
    let mut next = Record {
        revision: 1,
        document,
        fingerprint,
    };
    next.decode()?;
    let current = load(conn)?;
    let changed = force
        || current
            .as_ref()
            .is_none_or(|old| old.fingerprint != next.fingerprint);
    if let Some(old) = &current {
        next.revision = if changed {
            old.revision
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("configuration revision exhausted"))?
        } else {
            old.revision
        };
    }
    if changed {
        // Rotate only the two configuration snapshots. Device inventory,
        // observations and operation evidence are never modified here.
        conn.execute("DELETE FROM configuration WHERE slot=1", [])?;
        conn.execute("UPDATE configuration SET slot=1 WHERE slot=0", [])?;
        conn.execute(
            "INSERT INTO configuration VALUES(0,?1,?2,?3)",
            params![next.revision, next.fingerprint, next.document],
        )?;
    }
    Ok(next.revision)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn save(conn: &mut Connection, config: &crate::config::Config) -> Result<i64> {
        commit(
            conn,
            toml::to_string(config)?,
            crate::configuration::fingerprint(config),
        )
    }
    fn rows(conn: &Connection) -> Vec<(i64, i64, String, String)> {
        conn.prepare("SELECT slot,revision,fingerprint,document FROM configuration ORDER BY slot")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }
    #[test]
    fn full_database_rolls_back_both_history_slots_and_never_changes_device_data() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(TABLE).unwrap();
        conn.execute_batch("CREATE TABLE observation_deltas(body TEXT); INSERT INTO observation_deltas VALUES('retained evidence')").unwrap();
        let mut config: crate::config::Config = toml::from_str("data_dir='/tmp/zeesm'").unwrap();
        assert_eq!(save(&mut conn, &config).unwrap(), 1);
        config.ui.assets_dir = "/tmp/new-assets".into();
        assert_eq!(save(&mut conn, &config).unwrap(), 2);
        let before = rows(&conn);
        let pages: i64 = conn
            .pragma_query_value(None, "page_count", |r| r.get(0))
            .unwrap();
        conn.pragma_update(None, "max_page_count", pages).unwrap();
        config.ui.assets_dir = "x".repeat(50_000).into();
        let error = save(&mut conn, &config).unwrap_err();
        assert!(
            matches!(error.downcast_ref::<rusqlite::Error>(),Some(rusqlite::Error::SqliteFailure(e,_)) if e.code==rusqlite::ErrorCode::DiskFull),
            "{error}"
        );
        assert_eq!(rows(&conn), before);
        assert_eq!(
            conn.query_row("SELECT body FROM observation_deltas", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "retained evidence"
        );
        conn.pragma_update(None, "max_page_count", 100).unwrap();
        assert_eq!(save(&mut conn, &config).unwrap(), 3);
        assert_eq!(previous(&conn).unwrap().unwrap().revision, 2);
    }
    #[test]
    fn exhausted_revision_preserves_both_snapshots_and_allows_unchanged_restart() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(TABLE).unwrap();
        let mut config: crate::config::Config = toml::from_str("data_dir='/tmp/zeesm'").unwrap();
        save(&mut conn, &config).unwrap();
        config.ui.assets_dir = "/tmp/other".into();
        save(&mut conn, &config).unwrap();
        conn.execute("UPDATE configuration SET revision=?1-slot", [i64::MAX])
            .unwrap();
        let before = rows(&conn);
        assert_eq!(save(&mut conn, &config).unwrap(), i64::MAX);
        config.ui.assets_dir = "/tmp/third".into();
        assert!(
            save(&mut conn, &config)
                .unwrap_err()
                .to_string()
                .contains("exhausted")
        );
        assert_eq!(rows(&conn), before);
    }
}
