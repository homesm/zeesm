//! Catalog storage shares artifact quota and the critical-state transaction.
use super::*;
use crate::{
    catalog_install::{Installed, RECORD_BYTES, Request, WORK_BYTES},
    model::*,
};
use serde_json::{Value, json};
use uuid::Uuid;

/// Holds nothing. It stays in the version 16 layout, which other versions of zeesm open too.
pub(super) const REPOSITORY: &str =
    "CREATE TABLE catalog_repository (id INTEGER PRIMARY KEY CHECK(id=1), body TEXT NOT NULL)";
pub(super) const TABLE: &str = "CREATE TABLE catalog_installations (id TEXT PRIMARY KEY, reserved_bytes INTEGER NOT NULL, body TEXT)";
fn exists(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='catalog_installations')",
        [],
        |r| r.get(0),
    )?)
}
pub(super) fn charged(conn: &Connection) -> Result<i64> {
    if !exists(conn)? {
        return Ok(0);
    }
    let installed: i64 = conn.query_row(
        "SELECT coalesce(sum(reserved_bytes),0) FROM catalog_installations",
        [],
        |r| r.get(0),
    )?;
    Ok(installed.saturating_add(super::catalog_selection::load(conn)?.charge()))
}
pub(super) fn get(conn: &Connection, id: Uuid) -> Result<Option<Installed>> {
    Ok(records(conn)?
        .into_iter()
        .find(|(key, _, _)| *key == id)
        .and_then(|(_, _, value)| value))
}
fn records(conn: &Connection) -> Result<Vec<(Uuid, i64, Option<Installed>)>> {
    let mut query =
        conn.prepare("SELECT id,reserved_bytes,body FROM catalog_installations LIMIT 4")?;
    let mut records = vec![];
    for row in query.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })? {
        let (name, bytes, body) = row?;
        let id: Uuid = name.parse()?;
        anyhow::ensure!(
            id.get_version_num() == 4 && id.to_string() == name,
            "invalid catalog generation identity"
        );
        let installed = body
            .map(|body| -> Result<Installed> {
                anyhow::ensure!(
                    body.len() <= RECORD_BYTES && crate::json_input::allowed(body.as_bytes()),
                    "oversized catalog record"
                );
                let value: Installed = serde_json::from_str(&body)?;
                anyhow::ensure!(
                    value.generation_id == id && value.charge()? == bytes,
                    "invalid catalog charge"
                );
                Ok(value)
            })
            .transpose()?;
        anyhow::ensure!(
            installed.is_some() || bytes == WORK_BYTES,
            "invalid catalog work reservation"
        );
        records.push((id, bytes, installed));
    }
    anyhow::ensure!(
        records.len() <= 3 && records.iter().filter(|(_, _, v)| v.is_none()).count() <= 1,
        "catalog generation limit exceeded"
    );
    Ok(records)
}
pub(super) fn validate(conn: &Connection) -> Result<()> {
    if !exists(conn)? {
        return Ok(());
    }
    let invalid:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM catalog_installations WHERE length(CAST(id AS BLOB))!=36 OR length(CAST(body AS BLOB))>131072)",[],|r|r.get(0))?;
    anyhow::ensure!(!invalid, "oversized catalog metadata");
    records(conn)?;
    let artifacts: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='artifacts')",
        [],
        |r| r.get(0),
    )?;
    let artifact_bytes: i64 = if artifacts {
        conn.query_row("SELECT coalesce(sum(length),0) FROM artifacts", [], |r| {
            r.get(0)
        })?
    } else {
        0
    };
    anyhow::ensure!(
        artifact_bytes
            .saturating_add(charged(conn)?)
            .saturating_add(super::recovery::charged(conn)?)
            <= super::artifacts::BYTES,
        "combined artifact/catalog storage quota exceeded"
    );
    Ok(())
}
// Fixed private paths only. Bound traversal and reject links/special files;
// never follow a path supplied by an archive or API caller during recovery.
pub(super) fn remove(path: &Path, remaining: &mut usize, depth: usize) -> Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(value) => value,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(
        *remaining > 0 && depth <= 6,
        "catalog recovery traversal bound exceeded"
    );
    *remaining -= 1;
    if metadata.is_dir() {
        crate::catalog_package::private_directory(path)?;
        for entry in std::fs::read_dir(path)? {
            remove(&entry?.path(), remaining, depth + 1)?;
        }
        std::fs::remove_dir(path)?;
    } else {
        anyhow::ensure!(metadata.is_file(), "unexpected catalog recovery member");
        std::fs::remove_file(path)?;
    }
    #[cfg(unix)]
    std::fs::File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}
pub(super) fn recover(conn: &mut Connection, directory: &Path, only: Option<Uuid>) -> Result<()> {
    let pending: Vec<_> = records(conn)?
        .into_iter()
        .filter(|(id, _, body)| body.is_none() && only.is_none_or(|expected| expected == *id))
        .collect();
    if pending.is_empty() {
        return Ok(());
    }
    let _lock = crate::catalog_install::lock(directory)?;
    let generations = directory.join("generations");
    if generations.symlink_metadata().is_ok() {
        crate::catalog_package::private_directory(&generations)?;
    }
    for (id, _, _) in pending {
        remove(&generations.join(id.to_string()), &mut 1100, 0)?;
        conn.execute(
            "DELETE FROM catalog_installations WHERE id=?1 AND body IS NULL",
            [id.to_string()],
        )?;
    }
    Ok(())
}
pub(super) fn apply(
    conn: &mut Connection,
    directory: &Path,
    budget: &Budget,
    stats: &mut (i64, i64),
    request: Request,
) -> ApiResult<Value> {
    let internal = |_: anyhow::Error| ApiError::unavailable();
    match request {
        Request::Get(id) => Ok(json!(get(conn, id).map_err(internal)?)),
        Request::List => {
            let items: Vec<_> = records(conn)
                .map_err(internal)?
                .into_iter()
                .filter_map(|(_, _, v)| v)
                .map(|v| v.public())
                .collect();
            let mut view = super::catalog_selection::load(conn)
                .map_err(internal)?
                .public();
            view["items"] = json!(items);
            view["next_cursor"] = Value::Null;
            Ok(view)
        }
        Request::Abandon(id) => {
            recover(conn, directory, Some(id)).map_err(internal)?;
            Ok(Value::Null)
        }
        Request::Reserve(id) => {
            if id.get_version_num() != 4 {
                return Err(ApiError::unavailable());
            }
            recover(conn, directory, None).map_err(internal)?;
            if super::catalog_selection::load(conn)
                .map_err(internal)?
                .active
                .is_some()
            {
                super::catalog_selection::free_slot(conn, directory, None).map_err(internal)?;
            }
            let transaction = conn.transaction().map_err(|_| ApiError::unavailable())?;
            let count: i64 = transaction
                .query_row("SELECT count(*) FROM catalog_installations", [], |r| {
                    r.get(0)
                })
                .map_err(|_| ApiError::unavailable())?;
            let artifacts: i64 = transaction
                .query_row("SELECT coalesce(sum(length),0) FROM artifacts", [], |r| {
                    r.get(0)
                })
                .map_err(|_| ApiError::unavailable())?;
            let bytes = artifacts
                .saturating_add(charged(&transaction).map_err(internal)?)
                .saturating_add(super::recovery::charged(&transaction).map_err(internal)?)
                .saturating_add(WORK_BYTES);
            let baseline = super::catalog_selection::load(&transaction)
                .map_err(internal)?
                .baseline
                .is_some();
            if count + i64::from(baseline) >= 3 || bytes > super::artifacts::BYTES {
                return Err(ApiError::new(
                    429,
                    "resource_limit",
                    "Catalog generation or shared artifact/catalog storage quota exhausted.",
                ));
            }
            transaction
                .execute(
                    "INSERT INTO catalog_installations VALUES(?1,?2,NULL)",
                    params![id.to_string(), WORK_BYTES],
                )
                .map_err(|_| ApiError::unavailable())?;
            transaction.commit().map_err(|_| ApiError::unavailable())?;
            Ok(Value::Null)
        }
        Request::Finish {
            installed,
            operation,
        } => {
            let bytes = installed.charge().map_err(internal)?;
            let body = super::encode(&*installed, RECORD_BYTES).map_err(internal)?;
            if installed.generation_id != operation.operation_id
                || operation.action != "catalog.install"
                || operation.status != "succeeded"
                || bytes > WORK_BYTES
            {
                return Err(ApiError::unavailable());
            }
            let transaction = conn.transaction().map_err(|_| ApiError::unavailable())?;
            let updated=transaction.execute("UPDATE catalog_installations SET reserved_bytes=?1,body=?2 WHERE id=?3 AND body IS NULL",params![bytes,body,installed.generation_id.to_string()]).map_err(|_|ApiError::unavailable())?;
            if updated != 1 {
                return Err(ApiError::unavailable());
            }
            let next = super::write_rows(&transaction, budget, *stats, vec![*operation], None)
                .map_err(internal)?;
            transaction.commit().map_err(|_| ApiError::unavailable())?;
            *stats = next;
            Ok(Value::Null)
        }
    }
}
