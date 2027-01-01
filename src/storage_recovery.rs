//! Private, bounded security records on the existing critical-state connection.
use super::*;
use crate::{
    model::{ApiError, ApiResult, Network},
    recovery::{Change, Checkpoint, Intent, METADATA_LIMIT, Metadata, Outcome, Pending},
};
use anyhow::{Context, ensure};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;
pub(super) const CHECKPOINTS: &str = "CREATE TABLE coordinator_checkpoints (network TEXT NOT NULL, slot INTEGER NOT NULL CHECK(slot IN (0,1)), metadata TEXT NOT NULL, body BLOB NOT NULL, PRIMARY KEY(network,slot)) WITHOUT ROWID";
pub(super) const RESTORES: &str = "CREATE TABLE coordinator_restores (network TEXT PRIMARY KEY, metadata TEXT NOT NULL, body BLOB NOT NULL) WITHOUT ROWID";
fn exists(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='coordinator_checkpoints')",
        [],
        |r| r.get(0),
    )?)
}
/// Networks that may retain checkpoints, restores and creation records: every network the
/// gateway holds, loaded or saved to disk. Their bytes share the retained storage quota.
pub(super) const NETWORKS: i64 =
    (crate::saved_networks::LIMIT + crate::saved_networks::LOADED_LIMIT) as i64;
fn sizes(conn: &Connection) -> Result<()> {
    for table in ["coordinator_checkpoints", "coordinator_restores"] {
        let (count,networks,invalid):(i64,i64,bool)=conn.query_row(&format!("SELECT count(*),count(DISTINCT network),coalesce(max(typeof(network)!='text' OR length(CAST(network AS BLOB))!=36 OR typeof(metadata)!='text' OR length(CAST(metadata AS BLOB)) NOT BETWEEN 1 AND ?1 OR typeof(body)!='blob' OR length(body) NOT BETWEEN 1 AND ?2),0) FROM {table}"),params![METADATA_LIMIT as i64,crate::coordinator_backup::LIMIT as i64],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        ensure!(
            !invalid
                && networks <= NETWORKS
                && count
                    <= NETWORKS
                        * if table == "coordinator_checkpoints" {
                            2
                        } else {
                            1
                        },
            "private recovery storage exceeds bounds"
        );
    }
    let missing:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM coordinator_checkpoints p WHERE slot=1 AND NOT EXISTS(SELECT 1 FROM coordinator_checkpoints c WHERE c.network=p.network AND c.slot=0))",[],|r|r.get(0))?;
    ensure!(!missing, "previous checkpoint lacks current generation");
    Ok(())
}
pub(super) fn charged(conn: &Connection) -> Result<i64> {
    if !exists(conn)? {
        return Ok(0);
    }
    Ok(conn.query_row::<i64,_,_>("SELECT (SELECT coalesce(sum(length(body)+length(CAST(metadata AS BLOB))),0) FROM coordinator_checkpoints)+(SELECT coalesce(sum(length(body)+length(CAST(metadata AS BLOB))),0) FROM coordinator_restores)",[],|r|r.get(0))?+super::formation::charged(conn)?)
}
pub(super) fn quota(conn: &Connection) -> ApiResult<()> {
    sizes(conn).map_err(internal)?;
    if !fits(conn).map_err(internal)? {
        return Err(ApiError::new(
            429,
            "resource_limit",
            "More networks retain recovery records than the gateway holds.",
        ));
    }
    // Legacy additive migrations may not have introduced artifact staging yet.
    let has_artifacts: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='artifacts')",
            [],
            |r| r.get(0),
        )
        .map_err(|_| ApiError::unavailable())?;
    let artifacts: i64 = if has_artifacts {
        conn.query_row("SELECT coalesce(sum(length),0) FROM artifacts", [], |r| {
            r.get(0)
        })
        .map_err(|_| ApiError::unavailable())?
    } else {
        0
    };
    if artifacts
        .saturating_add(super::catalogs::charged(conn).map_err(internal)?)
        .saturating_add(charged(conn).map_err(internal)?)
        > super::artifacts::BYTES
    {
        return Err(ApiError::new(
            429,
            "resource_limit",
            "Shared retained storage quota prevents recovery-state commitment.",
        ));
    }
    Ok(())
}
fn internal(_: anyhow::Error) -> ApiError {
    ApiError::unavailable()
}
fn parse_meta<T: serde::de::DeserializeOwned>(value: &str) -> Result<T> {
    ensure!(
        value.len() <= METADATA_LIMIT && crate::json_input::allowed(value.as_bytes()),
        "invalid recovery metadata bounds"
    );
    serde_json::from_str(value).map_err(|_| anyhow::anyhow!("invalid private recovery metadata"))
}
fn security(
    metadata: &Metadata,
    body: &[u8],
) -> Result<(
    crate::coordinator_backup::Backup,
    Option<Box<crate::backup_native_ember::Extra>>,
)> {
    metadata.validate()?;
    ensure!(
        body.len() <= crate::coordinator_backup::LIMIT
            && hex::encode(Sha256::digest(body)) == metadata.sha256,
        "private checkpoint digest mismatch"
    );
    if matches!(metadata.backend.as_str(), "ezsp" | "ember") {
        let native = crate::backup_native_ember::Native::read(&mut &body[..])?;
        ensure!(
            metadata.firmware
                == format!(
                    "EZSP/{}/{:04x}",
                    native.extra.protocol, native.extra.stack_version
                ),
            "native checkpoint firmware mismatch"
        );
        Ok((native.coordinator, Some(Box::new(native.extra))))
    } else {
        Ok((crate::coordinator_backup::Backup::from_bytes(body)?, None))
    }
}
fn read(conn: &Connection, network: Uuid, previous: bool) -> Result<Option<Box<Checkpoint>>> {
    let mut q = conn.prepare(
        "SELECT metadata,body FROM coordinator_checkpoints WHERE network=?1 AND slot=?2",
    )?;
    let mut rows = q.query(params![network.to_string(), i64::from(previous)])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let metadata: Metadata = parse_meta(row.get_ref(0)?.as_str()?)?;
    ensure!(
        metadata.network_id == network,
        "checkpoint network identity mismatch"
    );
    let (security, native) = security(&metadata, row.get_ref(1)?.as_blob()?)?;
    Ok(Some(Box::new(Checkpoint {
        metadata,
        security,
        native,
    })))
}
fn pending(conn: &Connection, network: Uuid) -> Result<Option<Box<Pending>>> {
    let mut q = conn.prepare("SELECT metadata,body FROM coordinator_restores WHERE network=?1")?;
    let mut rows = q.query([network.to_string()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let intent: Intent = parse_meta(row.get_ref(0)?.as_str()?)?;
    intent.validate()?;
    ensure!(
        intent.source.network_id == network,
        "restore network identity mismatch"
    );
    let (security, native) = security(&intent.source, row.get_ref(1)?.as_blob()?)?;
    Ok(Some(Box::new(Pending {
        intent,
        security,
        native,
    })))
}
fn operation(conn: &Connection, id: Uuid) -> Result<Operation> {
    let mut q=conn.prepare("SELECT principal,hash,body FROM operations WHERE id=?1 AND length(CAST(body AS BLOB))<=262144")?;
    let mut rows = q.query([id.to_string()])?;
    let row = rows.next()?.context("restore operation missing")?;
    let mut op: Operation = serde_json::from_str(row.get_ref(2)?.as_str()?)
        .map_err(|_| anyhow::anyhow!("invalid restore operation record"))?;
    op.principal_id = row.get(0)?;
    op.request_hash = row.get(1)?;
    ensure!(op.operation_id == id, "restore operation identity mismatch");
    Ok(op)
}
fn bound(intent: &Intent, op: &Operation) -> Result<()> {
    ensure!(
        intent.operation_id == op.operation_id
            && op.target.kind == "network"
            && op.target.id == intent.source.network_id.to_string()
            && matches!(
                op.action.as_str(),
                "network.restore"
                    | "network.recover"
                    | crate::coordinator_recovery::IMPORT
                    | "network.migrate"
                    | "network.failover"
                    | "network.move_back"
            ),
        "restore operation binding mismatch"
    );
    Ok(())
}
pub(super) fn load(
    conn: &Connection,
    inventory: &Inventory,
    saved: &std::collections::BTreeSet<Uuid>,
) -> Result<BTreeMap<Uuid, Intent>> {
    if !exists(conn)? {
        return Ok(BTreeMap::new());
    }
    sizes(conn)?;
    quota(conn).map_err(|_| anyhow::anyhow!("recovery storage quota exceeded"))?;
    let mut ids = conn.prepare("SELECT network,slot FROM coordinator_checkpoints")?;
    for row in ids.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let (text, slot) = row?;
        let id: Uuid = text.parse()?;
        ensure!(
            id.to_string() == text
                && (inventory.networks.contains_key(&id) || saved.contains(&id))
                && matches!(slot, 0 | 1),
            "checkpoint owner missing"
        );
        read(conn, id, slot == 1)?.context("checkpoint disappeared")?;
    }
    let mut result = BTreeMap::new();
    let mut ids = conn.prepare("SELECT network FROM coordinator_restores")?;
    for row in ids.query_map([], |r| r.get::<_, String>(0))? {
        let text = row?;
        let id: Uuid = text.parse()?;
        ensure!(
            id.to_string() == text && (inventory.networks.contains_key(&id) || saved.contains(&id)),
            "restore owner missing"
        );
        let p = pending(conn, id)?.context("restore disappeared")?;
        let op = operation(conn, p.intent.operation_id)?;
        bound(&p.intent, &op)?;
        ensure!(
            matches!(op.status.as_str(), "running" | "unknown"),
            "restore receipt disagrees with unfinished write"
        );
        result.insert(id, p.intent);
    }
    Ok(result)
}
fn revision(conn: &Connection, expected: i64) -> ApiResult<()> {
    if configuration::load(conn)
        .map_err(internal)?
        .is_none_or(|r| r.revision != expected)
    {
        return Err(ApiError::new(
            409,
            "revision_conflict",
            "Configuration changed before recovery-state commitment.",
        ));
    }
    Ok(())
}
fn network(conn: &Connection, id: Uuid) -> Result<Network> {
    let body = super::entries::entry(conn, "networks", &id.to_string())?
        .context("recovery network is missing")?;
    ensure!(body.len() <= 16384, "network record exceeds bound");
    serde_json::from_str(&body).map_err(|_| anyhow::anyhow!("invalid network record"))
}
fn metadata_json<T: serde::Serialize>(value: &T) -> Result<String> {
    let result = serde_json::to_string(value)?;
    ensure!(
        result.len() <= METADATA_LIMIT,
        "recovery metadata exceeds bound"
    );
    Ok(result)
}
fn save(conn: &Connection, value: &mut Checkpoint) -> Result<()> {
    // A checkpoint never lowers the outgoing counters the network's retained checkpoints show
    // under the same key: it keeps the higher bound (`coordinator_migration::keep_bound`).
    let network = value.metadata.network_id;
    let mut raised = false;
    for previous in [false, true] {
        if let Some(earlier) = read(conn, network, previous)? {
            raised |= crate::coordinator_migration::keep_bound(value, &earlier);
        }
    }
    if raised {
        tracing::warn!(%network, backend=%value.metadata.backend, "a checkpoint's outgoing counters were below the network's retained checkpoint under the same key; the higher bound was kept");
    }
    let bytes = value.encoded()?;
    let id = network.to_string();
    let metadata = metadata_json(&value.metadata)?;
    let previous:Option<String>=conn.query_row("SELECT json_extract(metadata,'$.sha256') FROM coordinator_checkpoints WHERE network=?1 AND slot=0",[&id],|r|r.get(0)).optional()?;
    if previous.as_ref() == Some(&value.metadata.sha256) {
        conn.execute(
            "UPDATE coordinator_checkpoints SET metadata=?2 WHERE network=?1 AND slot=0",
            params![id, metadata],
        )?;
    } else {
        conn.execute(
            "DELETE FROM coordinator_checkpoints WHERE network=?1 AND slot=1",
            [&id],
        )?;
        conn.execute(
            "UPDATE coordinator_checkpoints SET slot=1 WHERE network=?1 AND slot=0",
            [&id],
        )?;
        conn.execute(
            "INSERT INTO coordinator_checkpoints VALUES(?1,0,?2,?3)",
            params![id, metadata, bytes.bytes()],
        )?;
    }
    Ok(())
}
fn has_pending(conn: &Connection, network: Uuid) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM coordinator_restores WHERE network=?1)",
        [network.to_string()],
        |r| r.get(0),
    )?)
}
fn busy() -> ApiError {
    ApiError::new(
        409,
        "restore_unresolved",
        "The network has an unresolved coordinator restore.",
    )
}
/// Journals a restore intent with its pinned source and running receipt. With `replaces`, the
/// unfinished restore of that operation is removed in the same transaction and its ended
/// receipt saved; otherwise the network must have no unfinished restore.
fn begin(
    conn: &mut Connection,
    (budget, stats): (&Budget, &mut (i64, i64)),
    expected: i64,
    (intent, security, native): (
        Box<Intent>,
        Box<crate::coordinator_backup::Backup>,
        Option<Box<crate::backup_native_ember::Extra>>,
    ),
    operation: Operation,
    replaces: Option<(Uuid, Operation)>,
) -> ApiResult<Outcome> {
    intent.validate().map_err(internal)?;
    bound(&intent, &operation).map_err(internal)?;
    if operation.status != "running" || !intent.source.restorable {
        return Err(ApiError::invalid(
            "Restore intent requires running authority and a stopped-source checkpoint.",
        ));
    }
    let mut value = Checkpoint {
        metadata: intent.source.clone(),
        security: *security,
        native,
    };
    let bytes = value.encoded().map_err(internal)?;
    if value.metadata.sha256 != intent.source.sha256 {
        return Err(ApiError::invalid("Restore input digest changed."));
    }
    let body = metadata_json(&intent).map_err(internal)?;
    let network_id = intent.source.network_id;
    let tx = conn.transaction().map_err(|_| ApiError::unavailable())?;
    revision(&tx, expected)?;
    let mut operations = vec![operation];
    match replaces {
        Some((previous, superseded)) => {
            let current = pending(&tx, network_id)
                .map_err(internal)?
                .ok_or_else(busy)?;
            bound(&current.intent, &superseded).map_err(internal)?;
            if current.intent.operation_id != previous || superseded.status != "failed" {
                return Err(ApiError::new(
                    409,
                    "restore_target_changed",
                    "The unfinished restore changed before it was replaced.",
                ));
            }
            tx.execute(
                "DELETE FROM coordinator_restores WHERE network=?1",
                [network_id.to_string()],
            )
            .map_err(|_| ApiError::unavailable())?;
            operations.push(superseded);
        }
        None => {
            if has_pending(&tx, network_id).map_err(internal)? {
                return Err(busy());
            }
        }
    }
    let owner = network(&tx, network_id).map_err(internal)?;
    if owner.state != "stopped" || !value.matches_network(&owner) {
        return Err(ApiError::new(
            409,
            "network_stop_required",
            "Restore requires its stopped logical network and matching source identity.",
        ));
    }
    tx.execute(
        "INSERT INTO coordinator_restores VALUES(?1,?2,?3)",
        params![network_id.to_string(), body, bytes.bytes()],
    )
    .map_err(|_| ApiError::unavailable())?;
    quota(&tx)?;
    let next = write_rows(&tx, budget, *stats, operations, None).map_err(internal)?;
    tx.commit().map_err(|_| ApiError::unavailable())?;
    *stats = next;
    Ok(Outcome::None)
}
pub(super) fn apply(
    conn: &mut Connection,
    budget: &Budget,
    stats: &mut (i64, i64),
    state_stats: &mut (i64, i64),
    change: Change,
) -> ApiResult<Outcome> {
    sizes(conn).map_err(internal)?;
    match change {
        Change::Snapshot {
            expected,
            mut value,
            operation,
        } => {
            let tx = conn.transaction().map_err(|_| ApiError::unavailable())?;
            revision(&tx, expected)?;
            let id = value.metadata.network_id;
            if has_pending(&tx, id).map_err(internal)? {
                return Err(busy());
            }
            let owner = network(&tx, id).map_err(internal)?;
            if !matches!(owner.state.as_str(), "ready" | "stopped")
                || (owner.state != "stopped" && value.metadata.restorable)
                || !value.matches_network(&owner)
                || operation.status != "succeeded"
                // A snapshot, or a host-stack network's stopped record read back after it moved
                // to another radio.
                || !matches!(operation.action.as_str(), "network.backup" | "network.recover")
                || operation.target.kind != "network"
                || operation.target.id != id.to_string()
            {
                return Err(ApiError::new(
                    409,
                    "checkpoint_identity_changed",
                    "Snapshot or operation no longer matches its network.",
                ));
            }
            save(&tx, &mut value).map_err(internal)?;
            quota(&tx)?;
            let next = write_rows(&tx, budget, *stats, vec![*operation], None).map_err(internal)?;
            tx.commit().map_err(|_| ApiError::unavailable())?;
            *stats = next;
            Ok(Outcome::None)
        }
        Change::Read { network, previous } => Ok(Outcome::Checkpoint(
            read(conn, network, previous).map_err(internal)?,
        )),
        Change::Pending { network } => {
            Ok(Outcome::Pending(pending(conn, network).map_err(internal)?))
        }
        Change::Checkpoint {
            expected,
            mut value,
        } => {
            let tx = conn.transaction().map_err(|_| ApiError::unavailable())?;
            revision(&tx, expected)?;
            let id = value.metadata.network_id;
            if has_pending(&tx, id).map_err(internal)? {
                return Err(busy());
            }
            let owner = network(&tx, id).map_err(internal)?;
            let mismatch = if owner.state != "stopped" {
                Some("state")
            } else {
                value.mismatch(&owner)
            };
            if let Some(field) = mismatch {
                tracing::warn!(network=%id, field, "checkpoint does not match the stored network");
                return Err(ApiError::new(
                    409,
                    "checkpoint_identity_changed",
                    "Checkpoint no longer matches the retained logical network.",
                ));
            }
            save(&tx, &mut value).map_err(internal)?;
            quota(&tx)?;
            tx.commit().map_err(|_| ApiError::unavailable())?;
            Ok(Outcome::Checkpoint(Some(value)))
        }
        Change::Invalidate { network } => {
            let tx = conn.transaction().map_err(|_| ApiError::unavailable())?;
            if has_pending(&tx, network).map_err(internal)? {
                return Err(busy());
            }
            // A radio may transmit after attachment. Neither retained generation remains a stopped-source proof.
            tx.execute("UPDATE coordinator_checkpoints SET metadata=json_set(metadata,'$.restorable',json('false')) WHERE network=?1 AND json_extract(metadata,'$.restorable')=1",[network.to_string()]).map_err(|_|ApiError::unavailable())?;
            tx.commit().map_err(|_| ApiError::unavailable())?;
            Ok(Outcome::None)
        }
        Change::BeginSaved {
            expected,
            intent,
            operation,
        } => {
            let checkpoint = read(conn, intent.source.network_id, false)
                .map_err(internal)?
                .ok_or_else(|| {
                    ApiError::new(
                        409,
                        "checkpoint_missing",
                        "No current recovery checkpoint is available.",
                    )
                })?;
            if checkpoint.metadata != intent.source {
                return Err(ApiError::new(
                    409,
                    "checkpoint_changed",
                    "The recovery checkpoint changed before commitment.",
                ));
            }
            apply(
                conn,
                budget,
                stats,
                state_stats,
                Change::Begin {
                    expected,
                    intent,
                    security: Box::new(checkpoint.security),
                    native: checkpoint.native,
                    operation,
                },
            )
        }
        Change::Begin {
            expected,
            intent,
            security,
            native,
            operation,
        } => begin(
            conn,
            (budget, stats),
            expected,
            (intent, security, native),
            *operation,
            None,
        ),
        Change::Attempt {
            network,
            operation,
            attempts,
        } => {
            let tx = conn.transaction().map_err(|_| ApiError::unavailable())?;
            let mut intent = pending(&tx, network)
                .map_err(internal)?
                .ok_or_else(ApiError::unavailable)?
                .intent;
            if intent.operation_id != operation {
                return Err(ApiError::new(
                    409,
                    "restore_target_changed",
                    "The unfinished restore changed before its attempt was recorded.",
                ));
            }
            // Counters an attempt may have used stay recorded until the restore completes.
            if intent.attempts.as_ref().is_some_and(|saved| {
                attempts.counters.network < saved.counters.network
                    || attempts.counters.aps < saved.counters.aps
            }) {
                return Err(ApiError::invalid(
                    "A restore attempt's counters cannot go below the recorded ones.",
                ));
            }
            intent.attempts = Some(attempts);
            intent.validate().map_err(internal)?;
            let body = metadata_json(&intent).map_err(internal)?;
            tx.execute(
                "UPDATE coordinator_restores SET metadata=?2 WHERE network=?1",
                params![network.to_string(), body],
            )
            .map_err(|_| ApiError::unavailable())?;
            quota(&tx)?;
            tx.commit().map_err(|_| ApiError::unavailable())?;
            Ok(Outcome::None)
        }
        Change::Replace {
            expected,
            previous,
            intent,
            security,
            native,
            operation,
            superseded,
        } => begin(
            conn,
            (budget, stats),
            expected,
            (intent, security, native),
            *operation,
            Some((previous, *superseded)),
        ),
        Change::Finish {
            operation,
            reconciliation,
            mut checkpoint,
            inventory,
        } => {
            let id = checkpoint.metadata.network_id;
            let tx = conn.transaction().map_err(|_| ApiError::unavailable())?;
            let mut p = pending(&tx, id).map_err(internal)?.ok_or_else(busy)?;
            bound(&p.intent, &operation).map_err(internal)?;
            // A target that kept its own address answers for the coordinator with it.
            if let Some(address) = &p.intent.target_coordinator_ieee {
                p.security.coordinator_ieee = crate::recovery::ieee(address)
                    .ok_or_else(|| ApiError::invalid("Invalid restore target address."))?;
            }
            // A coordinator switch stays running until its own completion.
            let finished = |op: &Operation| {
                op.status == "succeeded"
                    || (op.status == "running"
                        && matches!(op.action.as_str(), "network.failover" | "network.move_back"))
            };
            if !finished(operation.as_ref())
                || checkpoint.metadata.backend != p.intent.target_backend
                || checkpoint.metadata.coordinator_id != p.intent.target_coordinator_id
                || inventory
                    .networks
                    .get(&id)
                    .is_none_or(|n| n.state != "stopped" || !checkpoint.matches_network(n))
                || match (&p.native, &checkpoint.native) {
                    (None, None) => {
                        !checkpoint.metadata.restorable
                            || !crate::backup_radio::restored_matches(
                                &p.security,
                                &checkpoint.security,
                            )
                    }
                    // A formed native target has transmitted; its readback is never restorable.
                    // A restore onto other firmware (an accepted change) reads back that
                    // firmware's own versions and flags.
                    (Some(a), Some(b)) => {
                        // A record converted from another radio type reads back like a restore
                        // onto other firmware.
                        let other =
                            p.intent.source.firmware != checkpoint.metadata.firmware || a.converted;
                        checkpoint.metadata.restorable
                            || !a.counter_bound.is_some_and(|floor| {
                                if other {
                                    crate::backup_native_ember::restored_onto_other_firmware(
                                        &p.security,
                                        a,
                                        floor,
                                        &checkpoint.security,
                                        b,
                                    )
                                } else {
                                    crate::backup_native_ember::restored_by(
                                        &p.security,
                                        a,
                                        floor,
                                        &checkpoint.security,
                                        b,
                                    )
                                }
                            })
                    }
                    _ => true,
                }
            {
                return Err(ApiError::new(
                    409,
                    "restore_readback_mismatch",
                    "Verified security readback and retained network do not agree.",
                ));
            }
            save(&tx, &mut checkpoint).map_err(internal)?;
            if checkpoint.native.is_some() {
                // The pinned source bound is consumed: the restored target used counters above it.
                tx.execute("UPDATE coordinator_checkpoints SET metadata=json_set(metadata,'$.restorable',json('false')) WHERE network=?1 AND json_extract(metadata,'$.restorable')=1",[id.to_string()]).map_err(|_|ApiError::unavailable())?;
            }
            tx.execute(
                "DELETE FROM coordinator_restores WHERE network=?1",
                [id.to_string()],
            )
            .map_err(|_| ApiError::unavailable())?;
            quota(&tx)?;
            let action = operation.action.clone();
            let mut operations = vec![*operation];
            if let Some(reconciled) = reconciliation {
                // An interrupted restore is reconciled by the same kind of operation.
                // An interrupted import is reconciled by recovery.
                fn kind(a: &str) -> &str {
                    if a == crate::coordinator_recovery::IMPORT {
                        "network.recover"
                    } else {
                        a
                    }
                }
                if reconciled.operation_id == p.intent.operation_id
                    || kind(&reconciled.action) != kind(&action)
                    || !finished(reconciled.as_ref())
                    || reconciled.target.kind != "network"
                    || reconciled.target.id != id.to_string()
                {
                    return Err(ApiError::invalid("Invalid restore reconciliation receipt."));
                }
                operations.push(*reconciled);
            }
            let next =
                write_rows(&tx, budget, *stats, operations, Some(&inventory)).map_err(internal)?;
            tx.commit().map_err(|_| ApiError::unavailable())?;
            *stats = next;
            *state_stats = (0, 0);
            Ok(Outcome::Finished(inventory))
        }
        Change::Release { operation } => {
            let network = operation
                .target
                .id
                .parse::<Uuid>()
                .map_err(|_| ApiError::invalid("Invalid restore receipt target."))?;
            let tx = conn.transaction().map_err(|_| ApiError::unavailable())?;
            let refused = || {
                ApiError::new(
                    409,
                    "restore_target_changed",
                    "Only the failed recovery that journaled a restore releases it.",
                )
            };
            let current = pending(&tx, network)
                .map_err(internal)?
                .filter(|p| p.intent.operation_id == operation.operation_id)
                .ok_or_else(refused)?;
            // Only a recovery's own journal, never an import's: its pinned record is the
            // imported network's only source.
            if operation.action != "network.recover" || operation.status != "failed" {
                return Err(refused());
            }
            bound(&current.intent, &operation).map_err(internal)?;
            tx.execute(
                "DELETE FROM coordinator_restores WHERE network=?1",
                [network.to_string()],
            )
            .map_err(|_| ApiError::unavailable())?;
            let next = write_rows(&tx, budget, *stats, vec![*operation], None).map_err(internal)?;
            tx.commit().map_err(|_| ApiError::unavailable())?;
            *stats = next;
            Ok(Outcome::None)
        }
    }
}

pub(super) fn fits(conn: &Connection) -> Result<bool> {
    if !exists(conn)? {
        return Ok(true);
    }
    let count:i64=conn.query_row("SELECT count(*) FROM (SELECT network FROM coordinator_checkpoints UNION SELECT network FROM coordinator_restores)",[],|r|r.get(0))?;
    Ok(count <= NETWORKS && super::formation::fits(conn)?)
}
pub(super) fn protects(conn: &Connection, id: Uuid) -> Result<bool> {
    Ok(conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM coordinator_restores WHERE json_extract(metadata,'$.operation_id')=?1)")?.query_row::<bool,_,_>([id.to_string()],|r|r.get(0))? || super::formation::protects(conn,id)?)
}
pub(super) fn guard_commit(
    conn: &Connection,
    operations: &[Operation],
    inventory: Option<&Inventory>,
) -> Result<()> {
    let mut statement = conn.prepare_cached("SELECT network,metadata FROM coordinator_restores")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let intent: Intent = parse_meta(row.get_ref(1)?.as_str()?)?;
        for op in operations
            .iter()
            .filter(|op| op.operation_id == intent.operation_id)
        {
            bound(&intent, op)?;
            ensure!(
                matches!(op.status.as_str(), "running" | "unknown"),
                "unresolved restore cannot receive a terminal success or failure"
            );
        }
        if let Some(inventory) = inventory {
            let network = inventory
                .networks
                .get(&intent.source.network_id)
                .context("unresolved restore network cannot be removed")?;
            ensure!(
                matches!(network.state.as_str(), "stopped" | "failed"),
                "unresolved restore network cannot start"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "storage_recovery_tests.rs"]
mod tests;
