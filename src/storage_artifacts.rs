//! Artifact metadata shares the critical-state connection and worker.
use crate::{
    artifacts::{Kind, Metadata, Request, path},
    model::*,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
use uuid::Uuid;

pub(super) const TABLE: &str = "CREATE TABLE artifacts (id TEXT PRIMARY KEY, kind TEXT NOT NULL, principal TEXT NOT NULL, length INTEGER NOT NULL, sha256 TEXT NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, ready INTEGER NOT NULL)";
fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Metadata> {
    let invalid = || rusqlite::Error::InvalidQuery;
    let id: String = row.get(0)?;
    let kind: String = row.get(1)?;
    let ready: i64 = row.get(7)?;
    let value = Metadata {
        artifact_id: id.parse().map_err(|_| invalid())?,
        kind: Kind::parse(&kind).ok_or_else(invalid)?,
        principal: row.get(2)?,
        length: u64::try_from(row.get::<_, i64>(3)?).map_err(|_| invalid())?,
        sha256: row.get(4)?,
        created_at: row.get(5)?,
        expires_at: row.get(6)?,
        ready: ready == 1,
    };
    if !(0..=1).contains(&ready) || id != value.artifact_id.to_string() {
        return Err(invalid());
    }
    value.validate().map_err(|_| invalid())?;
    Ok(value)
}
const SELECT: &str =
    "SELECT id,kind,principal,length,sha256,created_at,expires_at,ready FROM artifacts";
fn unavailable<T>(_: T) -> ApiError {
    ApiError::unavailable()
}
fn get(conn: &Connection, id: Uuid) -> rusqlite::Result<Option<Metadata>> {
    conn.query_row(&format!("{SELECT} WHERE id=?1"), [id.to_string()], row)
        .optional()
}
/// Staged artifacts retained at once.
pub(super) const COUNT: i64 = 256;
/// Bytes of staged artifacts, catalog generations and recovery records retained at once.
pub(super) const BYTES: i64 = 512 * 1024 * 1024;
/// Network removal once expired exports by setting their expiry to 0, which [`validate`]
/// refuses, so the gateway could not start again before cleanup deleted them. Give such rows
/// the already-past expiry removal now writes; cleanup then deletes them as usual.
pub(super) fn repair_removed_exports(conn: &Connection) -> anyhow::Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='artifacts')",
        [],
        |r| r.get(0),
    )?;
    if exists {
        conn.execute(
            "UPDATE artifacts SET expires_at=created_at+1 WHERE kind='backup_export' AND expires_at=0 AND created_at>0",
            [],
        )?;
    }
    Ok(())
}
pub(super) fn validate(conn: &Connection) -> anyhow::Result<()> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='artifacts')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(());
    }
    let oversized:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM artifacts WHERE length(CAST(id AS BLOB))!=36 OR length(CAST(kind AS BLOB))>16 OR length(CAST(principal AS BLOB))>64 OR length(CAST(sha256 AS BLOB))!=64)",[],|r|r.get(0))?;
    anyhow::ensure!(!oversized, "oversized artifact metadata");
    let (count, bytes): (i64, i64) = conn.query_row(
        "SELECT count(*),coalesce(sum(length),0) FROM artifacts",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    anyhow::ensure!(
        count >= 0 && bytes >= 0 && count <= COUNT && bytes <= BYTES,
        "artifact quota exceeded"
    );
    let mut statement = conn.prepare(SELECT)?;
    for value in statement.query_map([], row)? {
        value?;
    }
    Ok(())
}
fn remove(directory: &Path, id: Uuid) -> std::io::Result<()> {
    // The private directory and canonical UUID are the only path inputs. Never
    // recurse or follow an unexpected link into another directory.
    match std::fs::symlink_metadata(directory) {
        Ok(metadata) if !metadata.is_dir() || metadata.file_type().is_symlink() => {
            return Err(std::io::Error::other("unsafe artifact directory"));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        _ => {}
    }
    match std::fs::remove_file(path(directory, id)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(()) => {
            // Persist the unlink before retiring its database reservation. A crash
            // must not restore an uncharged file through directory journal replay.
            #[cfg(unix)]
            std::fs::File::open(directory)?.sync_all()?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}
pub(super) fn apply(
    conn: &mut Connection,
    directory: &Path,
    request: Request,
) -> ApiResult<Option<Metadata>> {
    match request {
        Request::PublishBackup { .. } => Err(ApiError::unavailable()),
        Request::Get(id) => get(conn, id).map_err(unavailable),
        Request::Reserve(value) => {
            value.validate().map_err(unavailable)?;
            if value.ready {
                return Err(ApiError::unavailable());
            }
            let transaction = conn.transaction().map_err(unavailable)?;
            let (count, bytes): (i64, i64) = transaction
                .query_row(
                    "SELECT count(*),coalesce(sum(length),0) FROM artifacts",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(unavailable)?;
            if count < 0 || bytes < 0 {
                return Err(ApiError::unavailable());
            }
            let (count_limit, byte_limit) = (COUNT, BYTES);
            let catalog_bytes = super::catalogs::charged(&transaction).map_err(unavailable)?;
            if count >= count_limit
                || bytes
                    .saturating_add(catalog_bytes)
                    .saturating_add(super::recovery::charged(&transaction).map_err(unavailable)?)
                    .saturating_add(value.length as i64)
                    > byte_limit
            {
                return Err(ApiError::new(
                    429,
                    "resource_limit",
                    "artifact storage quota exhausted",
                ));
            }
            transaction
                .execute(
                    "INSERT INTO artifacts VALUES (?1,?2,?3,?4,?5,?6,?7,0)",
                    params![
                        value.artifact_id.to_string(),
                        value.kind.name(),
                        value.principal,
                        value.length as i64,
                        value.sha256,
                        value.created_at,
                        value.expires_at
                    ],
                )
                .map_err(unavailable)?;
            transaction.commit().map_err(unavailable)?;
            Ok(Some(value))
        }
        Request::Complete(id) => {
            let mut value = get(conn, id)
                .map_err(unavailable)?
                .ok_or_else(ApiError::unavailable)?;
            if value.ready || value.expires_at <= chrono::Utc::now().timestamp() {
                return Err(ApiError::new(
                    410,
                    "artifact_expired",
                    "upload reservation expired",
                ));
            }
            conn.execute(
                "UPDATE artifacts SET ready=1,expires_at=created_at+86400 WHERE id=?1 AND ready=0",
                [id.to_string()],
            )
            .map_err(unavailable)?;
            value.ready = true;
            value.expires_at = value.created_at + crate::artifacts::RETENTION_SECONDS;
            Ok(Some(value))
        }
        Request::Finish { id, length, sha256 } => {
            let reserved = get(conn, id)
                .map_err(unavailable)?
                .ok_or_else(ApiError::unavailable)?;
            if reserved.ready || reserved.expires_at <= chrono::Utc::now().timestamp() {
                return Err(ApiError::new(
                    410,
                    "artifact_expired",
                    "download reservation expired",
                ));
            }
            let value = Metadata {
                length,
                sha256,
                ready: true,
                expires_at: reserved.created_at + crate::artifacts::RETENTION_SECONDS,
                ..reserved.clone()
            };
            if length > reserved.length {
                return Err(ApiError::unavailable());
            }
            value.validate().map_err(unavailable)?;
            conn.execute(
                "UPDATE artifacts SET length=?1,sha256=?2,ready=1,expires_at=created_at+86400 WHERE id=?3 AND ready=0",
                params![value.length as i64, value.sha256, id.to_string()],
            )
            .map_err(unavailable)?;
            Ok(Some(value))
        }
        Request::Abandon(id) => {
            if get(conn, id)
                .map_err(unavailable)?
                .is_some_and(|v| !v.ready)
            {
                remove(directory, id).map_err(|_| ApiError::unavailable())?;
                conn.execute(
                    "DELETE FROM artifacts WHERE id=?1 AND ready=0",
                    [id.to_string()],
                )
                .map_err(unavailable)?;
            }
            Ok(None)
        }
        Request::Consume(id) => {
            if get(conn, id)
                .map_err(unavailable)?
                .is_some_and(|v| v.ready && v.kind == crate::artifacts::Kind::BackupImport)
            {
                remove(directory, id).map_err(|_| ApiError::unavailable())?;
                conn.execute("DELETE FROM artifacts WHERE id=?1", [id.to_string()])
                    .map_err(unavailable)?;
            }
            Ok(None)
        }
        Request::Cleanup { held, recovery } => {
            if held.len() > 4 {
                return Err(ApiError::unavailable());
            }
            let now = chrono::Utc::now().timestamp();
            let values = {
                let mut statement = conn
                    .prepare(&format!("{SELECT} LIMIT 257"))
                    .map_err(unavailable)?;
                statement
                    .query_map([], row)
                    .map_err(unavailable)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(unavailable)?
            };
            if values.len() > COUNT as usize {
                return Err(ApiError::unavailable());
            }
            let transaction = conn.transaction().map_err(unavailable)?;
            for value in values
                .into_iter()
                .filter(|v| {
                    (v.expires_at <= now || (recovery && !v.ready))
                        && !held.contains(&v.artifact_id)
                })
                .take(if recovery { 256 } else { 8 })
            {
                remove(directory, value.artifact_id).map_err(|_| ApiError::unavailable())?;
                transaction
                    .execute(
                        "DELETE FROM artifacts WHERE id=?1",
                        [value.artifact_id.to_string()],
                    )
                    .map_err(unavailable)?;
            }
            transaction.commit().map_err(unavailable)?;
            Ok(None)
        }
    }
}

/// Only this transaction may make a daemon-generated backup downloadable.
/// Its operation UUID is also the artifact UUID, binding later scope checks.
pub(super) fn publish_backup(
    conn: &mut Connection,
    directory: &Path,
    budget: &super::Budget,
    stats: &mut (i64, i64),
    metadata: Metadata,
    operation: Operation,
) -> ApiResult<Option<Metadata>> {
    metadata.validate().map_err(unavailable)?;
    if !metadata.ready
        || metadata.kind != Kind::BackupExport
        || metadata.artifact_id != operation.operation_id
        || metadata.principal != operation.principal_id
        || operation.action != "network.backup.export"
        || operation.status != "succeeded"
        || operation.target.kind != "network"
        || operation.target.id.parse::<Uuid>().is_err()
        || operation
            .result
            .as_ref()
            .is_none_or(|r| r["artifact"] != metadata.public())
    {
        return Err(ApiError::unavailable());
    }
    let file = crate::file_input::open(
        &path(directory, metadata.artifact_id),
        metadata.length,
        true,
    )
    .map_err(unavailable)?;
    if file.metadata().map_err(unavailable)?.len() != metadata.length {
        return Err(ApiError::unavailable());
    }
    let transaction = conn.transaction().map_err(unavailable)?;
    let previous = get(&transaction, metadata.artifact_id)
        .map_err(unavailable)?
        .ok_or_else(ApiError::unavailable)?;
    if previous.ready
        || previous.kind != Kind::BackupExport
        || previous.principal != metadata.principal
        || previous.created_at != metadata.created_at
        || metadata.length > previous.length
        || previous.expires_at <= chrono::Utc::now().timestamp()
    {
        return Err(ApiError::unavailable());
    }
    let body:String=transaction.query_row("SELECT body FROM operations WHERE id=?1 AND principal=?2 AND request_id=?3 AND hash=?4",
        params![operation.operation_id.to_string(),operation.principal_id,operation.request_id.to_string(),operation.request_hash],|r|r.get(0)).map_err(unavailable)?;
    let admitted: Operation = serde_json::from_str(&body).map_err(unavailable)?;
    if !admitted.active()
        || admitted.action != operation.action
        || admitted.target != operation.target
    {
        return Err(ApiError::unavailable());
    }
    transaction.execute("UPDATE artifacts SET length=?1,sha256=?2,expires_at=?3,ready=1 WHERE id=?4 AND ready=0",
        params![metadata.length as i64,metadata.sha256,metadata.expires_at,metadata.artifact_id.to_string()]).map_err(unavailable)?;
    let next = super::write_rows(&transaction, budget, *stats, vec![operation], None)
        .map_err(unavailable)?;
    transaction.commit().map_err(unavailable)?;
    *stats = next;
    Ok(Some(metadata))
}
