//! Database steps of an explicit storage migration, run while no store is open.
use super::*;
use anyhow::{Context, ensure};
use uuid::Uuid;

/// Fold the write-ahead log into the database file so the file alone holds every commit.
pub(crate) fn checkpoint(dir: &Path) -> Result<()> {
    let conn = Connection::open(dir.join("zeesm.sqlite"))?;
    schema::inspect(&conn, Budget::FILE_LIMIT as u64, false)?;
    let (busy, _, _): (i64, i64, i64) =
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    ensure!(busy == 0, "the database is still in use");
    Ok(())
}
/// Check a copied database: zeesm identity, known schema and SQLite's quick check.
pub(crate) fn verify(dir: &Path) -> Result<()> {
    let path = dir.join("zeesm.sqlite");
    ensure!(path.try_exists()?, "the copy holds no database");
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let empty = schema::inspect(&conn, Budget::FILE_LIMIT as u64, false)?;
    ensure!(!empty, "the copied database is empty");
    Ok(())
}
/// A storage migration this directory's database admitted and did not finish: its
/// operation, destination and deadline.
pub(crate) fn pending(dir: &Path) -> Result<Option<(Uuid, std::path::PathBuf, String)>> {
    let path = dir.join("zeesm.sqlite");
    if !path.try_exists()? {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if schema::inspect(&conn, Budget::FILE_LIMIT as u64, false)? {
        return Ok(None);
    }
    let rows = conn
        .prepare(
            "SELECT body FROM operations WHERE json_extract(body,'$.action')=?1 \
             AND json_extract(body,'$.status') IN ('queued','running') LIMIT 2",
        )?
        .query_map([crate::storage_migration::ACTION], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        rows.len() <= 1,
        "more than one storage migration is pending"
    );
    let Some(body) = rows.first() else {
        return Ok(None);
    };
    let operation: Operation =
        serde_json::from_str(body).context("invalid storage migration operation")?;
    // A migration that had not reached its copy names no destination yet.
    let Some(target) = operation
        .result
        .as_ref()
        .and_then(|r| r["data_dir"].as_str())
    else {
        return Ok(None);
    };
    Ok(Some((
        operation.operation_id,
        target.into(),
        operation.deadline,
    )))
}
