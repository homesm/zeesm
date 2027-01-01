//! Local profiles: administrator-installed profile source, one row each. The source stays
//! on disk; the actor keeps the parsed profiles and their metadata, and reads one source
//! back only when it is requested. Rows change only in the transaction that commits the
//! inventory changes of the installation or removal.
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};

pub(super) const TABLE: &str = "CREATE TABLE local_profiles (id TEXT PRIMARY KEY, version TEXT NOT NULL, sha256 TEXT NOT NULL, installed_at TEXT NOT NULL, installed_by TEXT NOT NULL, source TEXT NOT NULL)";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    pub id: String,
    pub version: String,
    pub sha256: String,
    pub installed_at: String,
    pub installed_by: String,
    pub source: String,
}
impl Record {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.id.starts_with(crate::profiles::LOCAL_PREFIX)
                && self.id.len() <= 512
                && !self.version.is_empty()
                && self.version.len() <= 512
                && self.sha256.len() == 64
                && self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                && self.installed_at.len() <= 64
                && !self.installed_by.is_empty()
                && self.installed_by.len() <= 64
                && self.source.len() <= crate::local_profiles::SOURCE_BYTES,
            "stored local profile is inconsistent; preserve data for recovery"
        );
        Ok(())
    }
}
fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Record> {
    Ok(Record {
        id: r.get(0)?,
        version: r.get(1)?,
        sha256: r.get(2)?,
        installed_at: r.get(3)?,
        installed_by: r.get(4)?,
        source: r.get(5)?,
    })
}
const COLUMNS: &str = "id,version,sha256,installed_at,installed_by,source";
/// Every stored local profile, ordered by ID; more than the limit is refused.
pub(super) fn load(conn: &Connection) -> Result<Vec<Record>> {
    let limit = crate::profiles::LOCAL_LIMIT;
    let records = conn
        .prepare(&format!(
            "SELECT {COLUMNS} FROM local_profiles ORDER BY id LIMIT {}",
            limit + 1
        ))?
        .query_map([], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        records.len() <= limit,
        "stored local profiles exceed the limit"
    );
    for record in &records {
        record.validate()?;
    }
    Ok(records)
}
pub(super) fn read(conn: &Connection, id: &str) -> Result<Option<Record>> {
    let record = conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM local_profiles WHERE id=?1"),
            [id],
            row,
        )
        .optional()
        .context("read local profile")?;
    if let Some(record) = &record {
        record.validate()?;
    }
    Ok(record)
}
/// Insert or replace one profile; part of an inventory commit's transaction.
pub(crate) fn put(conn: &Connection, record: &Record) -> Result<()> {
    record.validate()?;
    conn.execute(
        "INSERT INTO local_profiles(id,version,sha256,installed_at,installed_by,source) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(id) DO UPDATE SET version=excluded.version,sha256=excluded.sha256,installed_at=excluded.installed_at,installed_by=excluded.installed_by,source=excluded.source",
        params![
            record.id,
            record.version,
            record.sha256,
            record.installed_at,
            record.installed_by,
            record.source
        ],
    )?;
    Ok(())
}
/// Delete one profile; part of an inventory commit's transaction. A missing row is an
/// error: the actor removes only profiles it holds.
pub(crate) fn delete(conn: &Connection, id: &str) -> Result<()> {
    let removed = conn.execute("DELETE FROM local_profiles WHERE id=?1", [id])?;
    ensure!(removed == 1, "local profile {id} is not stored");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, version: &str) -> Record {
        Record {
            id: id.into(),
            version: version.into(),
            sha256: "ab".repeat(32),
            installed_at: "2026-10-12T20:00:00.000Z".into(),
            installed_by: "admin".into(),
            source: "schema_version = 1".into(),
        }
    }

    #[test]
    fn rows_replace_by_id_and_removal_requires_the_row() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(TABLE).unwrap();
        put(&conn, &record("local.b", "1.0.0")).unwrap();
        put(&conn, &record("local.a", "1.0.0")).unwrap();
        put(&conn, &record("local.b", "1.1.0")).unwrap();
        let loaded = load(&conn).unwrap();
        assert_eq!(
            loaded
                .iter()
                .map(|r| (r.id.as_str(), r.version.as_str()))
                .collect::<Vec<_>>(),
            [("local.a", "1.0.0"), ("local.b", "1.1.0")]
        );
        assert_eq!(read(&conn, "local.b").unwrap().unwrap().version, "1.1.0");
        delete(&conn, "local.a").unwrap();
        assert!(delete(&conn, "local.a").is_err());
        assert!(read(&conn, "local.a").unwrap().is_none());
    }

    #[test]
    fn inconsistent_rows_are_refused() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(TABLE).unwrap();
        assert!(put(&conn, &record("vendor.not_local", "1.0.0")).is_err());
        conn.execute(
            "INSERT INTO local_profiles VALUES('local.x','1.0.0','zz','t','admin','')",
            [],
        )
        .unwrap();
        assert!(load(&conn).is_err());
        for i in 0..=crate::profiles::LOCAL_LIMIT {
            put(&conn, &record(&format!("local.n{i:03}"), "1.0.0")).unwrap();
        }
        conn.execute("DELETE FROM local_profiles WHERE id='local.x'", [])
            .unwrap();
        assert!(load(&conn).unwrap_err().to_string().contains("exceed"));
    }
}
