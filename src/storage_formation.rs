//! Bounded formation journal and retained original key, separate from verified backups.
use super::*;
use crate::{
    formation::{Change, Intent, LIMIT, Outcome, Record},
    model::{ApiError, ApiResult, Network},
};
use anyhow::{Context, ensure};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;
pub(super) const TABLE: &str = "CREATE TABLE coordinator_creations (network TEXT PRIMARY KEY, metadata TEXT NOT NULL, body BLOB NOT NULL) WITHOUT ROWID";
fn exists(c: &Connection) -> Result<bool> {
    // Asked on every operation write: cached, so it is parsed once per connection.
    Ok(c.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='coordinator_creations')",
    )?
    .query_row([], |r| r.get(0))?)
}
pub(super) fn charged(c: &Connection) -> Result<i64> {
    if !exists(c)? {
        return Ok(0);
    }
    Ok(c.query_row("SELECT coalesce(sum(length(body)+length(CAST(metadata AS BLOB))),0) FROM coordinator_creations",[],|r|r.get(0))?)
}
fn internal(_: impl std::fmt::Display) -> ApiError {
    ApiError::unavailable()
}
fn read(c: &Connection, id: Uuid) -> Result<Option<Box<Record>>> {
    let mut q = c.prepare("SELECT metadata,body FROM coordinator_creations WHERE network=?1")?;
    let mut rows = q.query([id.to_string()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let metadata = row.get_ref(0)?.as_str()?;
    let body = row.get_ref(1)?.as_blob()?;
    ensure!(
        metadata.len() <= LIMIT
            && body.len() <= LIMIT
            && crate::json_input::allowed(metadata.as_bytes())
            && crate::json_input::allowed(body),
        "invalid formation record bounds"
    );
    let intent: Intent = serde_json::from_str(metadata)
        .map_err(|_| anyhow::anyhow!("invalid formation metadata"))?;
    intent.validate()?;
    ensure!(
        intent.network_id == id && hex::encode(Sha256::digest(body)) == intent.sha256,
        "formation record identity or digest mismatch"
    );
    let plan: crate::formation::Plan = serde_json::from_slice(body)
        .map_err(|_| anyhow::anyhow!("invalid private formation plan"))?;
    plan.validate()?;
    Ok(Some(Box::new(Record { intent, plan })))
}
fn bound(i: &Intent, o: &Operation) -> Result<()> {
    ensure!(
        o.operation_id == i.operation_id
            && o.target.kind == "network"
            && o.target.id == i.network_id.to_string()
            && crate::formation::ACTIONS.contains(&o.action.as_str()),
        "formation operation binding mismatch"
    );
    Ok(())
}
fn operation(c: &Connection, id: Uuid) -> Result<Operation> {
    let body: String = c.query_row(
        "SELECT body FROM operations WHERE id=?1 AND length(CAST(body AS BLOB))<=262144",
        [id.to_string()],
        |r| r.get(0),
    )?;
    serde_json::from_str(&body).map_err(|_| anyhow::anyhow!("invalid formation receipt"))
}
fn sizes(c: &Connection) -> Result<()> {
    let(count,bad):(i64,bool)=c.query_row("SELECT count(*),coalesce(max(typeof(network)!='text' OR length(CAST(network AS BLOB))!=36 OR typeof(metadata)!='text' OR length(CAST(metadata AS BLOB)) NOT BETWEEN 1 AND 4096 OR typeof(body)!='blob' OR length(body) NOT BETWEEN 1 AND 4096),0) FROM coordinator_creations",[],|r|Ok((r.get(0)?,r.get(1)?)))?;
    ensure!(
        !bad && count <= super::recovery::NETWORKS,
        "formation storage bounds exceeded"
    );
    Ok(())
}
pub(super) fn load(
    c: &Connection,
    inventory: &Inventory,
    saved: &std::collections::BTreeSet<Uuid>,
) -> Result<BTreeMap<Uuid, Intent>> {
    let mut result = BTreeMap::new();
    if !exists(c)? {
        return Ok(result);
    }
    sizes(c)?;
    let mut q = c.prepare("SELECT network FROM coordinator_creations")?;
    for text in q.query_map([], |r| r.get::<_, String>(0))? {
        let text = text?;
        let id: Uuid = text.parse()?;
        ensure!(
            id.to_string() == text && (inventory.networks.contains_key(&id) || saved.contains(&id)),
            "formation owner missing"
        );
        let r = read(c, id)?.context("formation record missing")?;
        if !r.intent.completed {
            let op = operation(c, r.intent.operation_id)?;
            bound(&r.intent, &op)?;
            ensure!(
                matches!(op.status.as_str(), "running" | "unknown"),
                "unresolved formation receipt is terminal"
            );
            // A network is never saved while its creation is unfinished.
            ensure!(
                inventory
                    .networks
                    .get(&id)
                    .is_some_and(|n| n.coordinator_identity.is_none()),
                "unfinished formation is already owned or saved"
            );
            result.insert(id, r.intent);
        }
    }
    Ok(result)
}
pub(super) fn protects(c: &Connection, id: Uuid) -> Result<bool> {
    if !exists(c)? {
        return Ok(false);
    }
    Ok(c.prepare_cached("SELECT EXISTS(SELECT 1 FROM coordinator_creations WHERE json_extract(metadata,'$.completed')=0 AND json_extract(metadata,'$.operation_id')=?1)")?.query_row([id.to_string()],|r|r.get(0))?)
}
pub(super) fn guard_commit(
    c: &Connection,
    operations: &[Operation],
    inventory: Option<&Inventory>,
) -> Result<()> {
    if !exists(c)? {
        return Ok(());
    }
    let mut q = c.prepare_cached(
        "SELECT metadata FROM coordinator_creations WHERE json_extract(metadata,'$.completed')=0",
    )?;
    for row in q.query_map([], |r| r.get::<_, String>(0))? {
        let i: Intent =
            serde_json::from_str(&row?).map_err(|_| anyhow::anyhow!("invalid formation intent"))?;
        for op in operations
            .iter()
            .filter(|o| o.operation_id == i.operation_id)
        {
            bound(&i, op)?;
            ensure!(
                matches!(op.status.as_str(), "running" | "unknown"),
                "unresolved creation cannot receive terminal outcome"
            );
        }
        if let Some(inv) = inventory {
            let n = inv
                .networks
                .get(&i.network_id)
                .context("unresolved creation owner removed")?;
            ensure!(
                matches!(n.state.as_str(), "stopped" | "failed")
                    && n.coordinator_identity.is_none(),
                "unresolved creation cannot start or change identity"
            );
        }
    }
    Ok(())
}
pub(super) fn fits(c: &Connection) -> Result<bool> {
    if !exists(c)? {
        return Ok(true);
    }
    let count: i64 = c.query_row("SELECT count(*) FROM coordinator_creations", [], |r| {
        r.get(0)
    })?;
    Ok(count <= super::recovery::NETWORKS)
}
pub(super) fn apply(
    c: &mut Connection,
    budget: &Budget,
    stats: &mut (i64, i64),
    state_stats: &mut (i64, i64),
    change: Change,
) -> ApiResult<Outcome> {
    sizes(c).map_err(internal)?;
    match change {
        Change::Read(id) => Ok(Outcome::Record(read(c, id).map_err(internal)?)),
        Change::Begin {
            expected,
            mut record,
            operation,
            ends_restore,
        } => {
            record.intent.validate().map_err(internal)?;
            bound(&record.intent, &operation).map_err(internal)?;
            if record.intent.completed || operation.status != "running" {
                return Err(ApiError::invalid(
                    "Creation intent requires active authority.",
                ));
            }
            let digest = record.intent.sha256.clone();
            let body = record.encode().map_err(internal)?;
            if record.intent.sha256 != digest {
                return Err(ApiError::invalid("Formation plan changed."));
            }
            let metadata = serde_json::to_string(&record.intent).map_err(internal)?;
            let tx = c.transaction().map_err(internal)?;
            if configuration::load(&tx)
                .map_err(internal)?
                .is_none_or(|v| v.revision != expected)
            {
                return Err(ApiError::new(
                    409,
                    "revision_conflict",
                    "Configuration changed before creation.",
                ));
            }
            let saved =
                super::entries::entry(&tx, "networks", &record.intent.network_id.to_string())
                    .map_err(internal)?
                    .ok_or_else(|| internal(anyhow::anyhow!("creation network is missing")))?;
            let saved: Network = serde_json::from_str(&saved).map_err(internal)?;
            // A network that gave up its old coordinator network for this one keeps its device
            // records only as left devices and its groups without members.
            let retained: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM inventory_entries WHERE (section='resources' AND json_extract(body,'$.network_id')=?1 AND json_extract(body,'$.left_at') IS NULL) OR (section='groups' AND json_extract(body,'$.network_id')=?1 AND json_array_length(json_extract(body,'$.members'))>0))",
                    [record.intent.network_id.to_string()],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if saved.state != "stopped"
                || saved.coordinator_identity.is_some()
                || saved.coordinator_id != Some(record.intent.coordinator_id)
                || retained
            {
                return Err(ApiError::new(
                    409,
                    "creation_target_changed",
                    "Creation requires an unowned stopped network.",
                ));
            }
            match read(&tx, record.intent.network_id).map_err(internal)? {
                Some(r) if !r.intent.completed => {
                    return Err(ApiError::new(
                        409,
                        "creation_exists",
                        "A retained creation plan already exists.",
                    ));
                }
                // The plan of a network this one replaces is history only.
                Some(_) => {
                    tx.execute(
                        "DELETE FROM coordinator_creations WHERE network=?1",
                        [record.intent.network_id.to_string()],
                    )
                    .map_err(internal)?;
                }
                None => {}
            }
            tx.execute(
                "INSERT INTO coordinator_creations VALUES(?1,?2,?3)",
                params![record.intent.network_id.to_string(), metadata, body.bytes()],
            )
            .map_err(internal)?;
            // A reset gives the old network up for good: its private snapshots, the only
            // copies of its keys besides encrypted exports, go when the new plan is pinned.
            if operation.action == crate::formation::RESET {
                tx.execute(
                    "DELETE FROM coordinator_checkpoints WHERE network=?1",
                    [record.intent.network_id.to_string()],
                )
                .map_err(internal)?;
            }
            // A fresh network ends the unresolved restore of the network it replaces.
            let mut receipts = vec![*operation];
            if let Some(ended) = ends_restore {
                if ended.status != "failed"
                    || ended.target.id != record.intent.network_id.to_string()
                {
                    return Err(ApiError::invalid("Ended restore receipt mismatch."));
                }
                tx.execute(
                    "DELETE FROM coordinator_restores WHERE network=?1",
                    [record.intent.network_id.to_string()],
                )
                .map_err(internal)?;
                receipts.push(*ended);
            }
            sizes(&tx).map_err(internal)?;
            super::recovery::quota(&tx)?;
            let next = write_rows(&tx, budget, *stats, receipts, None).map_err(internal)?;
            tx.commit().map_err(internal)?;
            *stats = next;
            Ok(Outcome::Record(Some(record)))
        }
        Change::Finish {
            network,
            operation,
            reconciliation,
            inventory,
        } => {
            let tx = c.transaction().map_err(internal)?;
            let mut r = read(&tx, network)
                .map_err(internal)?
                .ok_or_else(ApiError::unavailable)?;
            bound(&r.intent, &operation).map_err(internal)?;
            if r.intent.completed
                || operation.status != "succeeded"
                || inventory.networks.get(&network).is_none_or(|n| {
                    n.state != "stopped"
                        || n.coordinator_identity.as_ref() != Some(&r.identity())
                        || n.channel != r.plan.channel
                        || n.coordinator_id != Some(r.intent.coordinator_id)
                })
            {
                return Err(ApiError::invalid(
                    "Verified formation result does not match retained plan.",
                ));
            }
            r.intent.completed = true;
            tx.execute(
                "UPDATE coordinator_creations SET metadata=?2 WHERE network=?1",
                params![
                    network.to_string(),
                    serde_json::to_string(&r.intent).map_err(internal)?
                ],
            )
            .map_err(internal)?;
            let mut operations = vec![*operation];
            if let Some(op) = reconciliation {
                if op.action != "network.create"
                    || op.status != "succeeded"
                    || op.target.kind != "network"
                    || op.target.id != network.to_string()
                    || op.operation_id == r.intent.operation_id
                {
                    return Err(ApiError::invalid("Invalid creation reconciliation."));
                }
                operations.push(*op);
            }
            let next =
                write_rows(&tx, budget, *stats, operations, Some(&inventory)).map_err(internal)?;
            tx.commit().map_err(internal)?;
            *stats = next;
            *state_stats = (0, 0);
            Ok(Outcome::Finished(inventory))
        }
    }
}
