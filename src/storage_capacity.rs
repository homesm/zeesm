//! On-demand capacity review without loading retained bodies or changing data.
use super::*;
use crate::configuration::Issue;
use std::io::Write;

#[derive(Debug)]
pub(super) struct Exceeded;
impl std::fmt::Display for Exceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("retained storage exceeds selected configuration capacity")
    }
}
impl std::error::Error for Exceeded {}

pub(super) fn require(conn: &Connection, budget: &Budget) -> Result<()> {
    if check(conn, budget, None)?.is_empty() {
        Ok(())
    } else {
        Err(Exceeded.into())
    }
}

pub(super) fn check(
    conn: &Connection,
    budget: &Budget,
    inventory: Option<&Inventory>,
) -> Result<Vec<Issue>> {
    let mut issues = vec![];
    let mut reject = |condition, code, message| {
        if condition {
            issues.push(Issue::new(code, "", message));
        }
    };
    let pages: i64 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let page_size: i64 = conn.pragma_query_value(None, "page_size", |r| r.get(0))?;
    reject(
        pages < 0 || page_size <= 0 || pages.saturating_mul(page_size) > Budget::FILE_LIMIT,
        "database_capacity",
        "The existing database exceeds the gateway's storage limit; preserve it and use an explicit storage maintenance or migration operation.",
    );
    let operations: (i64, i64) = conn.query_row(
        "SELECT count(*),coalesce(sum(length(CAST(body AS BLOB))),0) FROM operations",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    reject(
        operations.0 > budget.operation_count || operations.1 > budget.operation_bytes,
        "operation_retention_capacity",
        "Retained operation receipts exceed the storage limit; wait for their retention period to expire.",
    );
    let stored: i64 = conn.query_row(
        "SELECT coalesce(sum(length(CAST(section AS BLOB))+length(CAST(key AS BLOB))+length(CAST(body AS BLOB))+8),0) FROM inventory_entries",
        [],
        |r| r.get(0),
    )?;
    let live_fits = inventory
        .map(|value| fits(value, budget.operation_bytes as usize))
        .transpose()?
        .unwrap_or(true);
    reject(
        stored > budget.operation_bytes || !live_fits,
        "inventory_storage_capacity",
        "Stored or current inventory cannot fit the serialized-record limit.",
    );
    let observations: (i64, i64) = conn.query_row(
        "SELECT count(*),coalesce(sum(length(body)+length(CAST(path AS BLOB))),0) FROM observation_deltas",
        [], |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    reject(
        observations.0 > budget.state_count || observations.1 > budget.operation_bytes,
        "observation_storage_capacity",
        "Retained observation rows exceed the storage limit; current values must remain recoverable.",
    );
    let artifacts: (i64, i64) = conn.query_row(
        "SELECT count(*),coalesce(sum(length),0) FROM artifacts",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (artifact_count, artifact_bytes) = (super::artifacts::COUNT, super::artifacts::BYTES);
    reject(
        artifacts.0 > artifact_count
            || artifacts
                .1
                .saturating_add(super::catalogs::charged(conn)?)
                .saturating_add(super::recovery::charged(conn)?)
                > artifact_bytes,
        "artifact_storage_capacity",
        "Staged artifacts, catalog generations or their work reservations exceed the storage limit; wait until they are reclaimed.",
    );
    reject(
        !super::recovery::fits(conn)?,
        "recovery_storage_capacity",
        "Retained coordinator checkpoints and unresolved restores exceed the storage limit.",
    );
    let wal_bytes = match std::fs::metadata(&budget.wal_path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error.into()),
    };
    reject(
        wal_bytes > budget.wal_bytes,
        "wal_capacity",
        "The current WAL exceeds the storage limit; wait for safe checkpoint recovery before applying it.",
    );
    Ok(issues)
}

/// Count encoded bytes with constant scratch space; never construct a second
/// serialized inventory simply to decide whether a smaller limit can hold it.
fn fits(value: &impl serde::Serialize, limit: usize) -> Result<bool> {
    struct Counter {
        bytes: usize,
        limit: usize,
        exceeded: bool,
    }
    impl Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.bytes) {
                self.exceeded = true;
                return Err(std::io::Error::other("encoded capacity exceeded"));
            }
            self.bytes += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter {
        bytes: 0,
        limit,
        exceeded: false,
    };
    match serde_json::to_writer(&mut counter, value) {
        Ok(()) => Ok(true),
        Err(_) if counter.exceeded => Ok(false),
        Err(error) => Err(error.into()),
    }
}
