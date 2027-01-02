//! A single durable configuration activation intent, reconciled before radios.
use super::*;
use crate::{config::Config, configuration::Record};
use anyhow::{Context, ensure};
use uuid::Uuid;

pub(super) const TABLE: &str = "CREATE TABLE configuration_activation (id INTEGER PRIMARY KEY CHECK(id=1), operation_id TEXT NOT NULL, source TEXT NOT NULL, phase TEXT NOT NULL)";

#[derive(Clone)]
pub(crate) struct Pending {
    pub operation: Operation,
    pub source: std::path::PathBuf,
    pub rollback: bool,
}
pub(crate) enum Change {
    Commit {
        config: Box<Config>,
        expected: i64,
        source: std::path::PathBuf,
        operation: Box<Operation>,
    },
    Finish {
        operations: Vec<Operation>,
        inventory: Option<Box<Inventory>>,
        removal: Option<Removal>,
    },
    Rollback {
        operation: Box<Operation>,
    },
    /// Give up, at startup, an activation that cannot complete with the configuration file the
    /// daemon starts with: the previous settings stay, the operation fails with `error` and the
    /// intent ends in the same transaction.
    Abandon {
        error: serde_json::Value,
    },
}
/// Private per-network rows deleted with a removed network's inventory.
pub(crate) struct Removal {
    pub network: Uuid,
    /// Encrypted downloads stay until their own expiry; otherwise they expire now.
    pub keep_exports: bool,
}
fn remove_network(transaction: &Connection, removal: &Removal) -> Result<()> {
    let network = removal.network.to_string();
    for table in [
        "coordinator_checkpoints",
        "coordinator_restores",
        "coordinator_creations",
    ] {
        transaction.execute(&format!("DELETE FROM {table} WHERE network=?1"), [&network])?;
    }
    if !removal.keep_exports {
        // The export's artifact ID is its operation ID; the periodic cleanup deletes the file.
        // One second after creation is already past, and keeps the lifetime valid: startup
        // refuses artifact rows whose expiry is not after their creation.
        transaction.execute(
            "UPDATE artifacts SET expires_at=created_at+1 WHERE kind='backup_export' AND id IN (SELECT id FROM operations WHERE json_extract(body,'$.action')='network.backup.export' AND json_extract(body,'$.target.id')=?1)",
            [&network],
        )?;
    }
    Ok(())
}
pub(super) fn load(conn: &Connection) -> Result<Option<Pending>> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='configuration_activation')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(None);
    }
    let invalid:bool=conn.query_row(
        "SELECT count(*)>1 OR coalesce(max(id!=1 OR typeof(operation_id)!='text' OR length(CAST(operation_id AS BLOB))!=36 OR typeof(source)!='text' OR length(CAST(source AS BLOB)) NOT BETWEEN 1 AND 4096 OR phase NOT IN ('committed','rollback')),0) FROM configuration_activation",[],|r|r.get(0))?;
    ensure!(
        !invalid,
        "invalid configuration activation metadata; preserve data for recovery"
    );
    let row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT operation_id,source,phase FROM configuration_activation WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((id, source, phase)) = row else {
        return Ok(None);
    };
    let id: Uuid = id
        .parse()
        .context("invalid configuration activation operation ID")?;
    let source = std::path::PathBuf::from(source);
    ensure!(
        source.is_absolute(),
        "configuration activation source is not absolute"
    );
    let current = configuration::load(conn)?.context("activation configuration missing")?;
    ensure!(
        configuration::previous(conn)?.is_some(),
        "activation recovery revision missing"
    );
    let size: i64 = conn.query_row(
        "SELECT length(CAST(body AS BLOB)) FROM operations WHERE id=?1",
        [id.to_string()],
        |r| r.get(0),
    )?;
    ensure!(
        (1..=262144).contains(&size),
        "invalid activation operation size"
    );
    let body: String = conn.query_row(
        "SELECT body FROM operations WHERE id=?1",
        [id.to_string()],
        |r| r.get(0),
    )?;
    let mut operation: Operation =
        serde_json::from_str(&body).context("invalid activation operation")?;
    let (principal, hash, request): (String, String, String) = conn.query_row(
        "SELECT principal,hash,request_id FROM operations WHERE id=?1",
        [id.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(
        !principal.is_empty()
            && principal.len() <= 64
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && operation.request_id.to_string() == request,
        "invalid activation operation identity"
    );
    operation.principal_id = principal;
    operation.request_hash = hash;
    let revision = current.revision.to_string();
    ensure!(
        operation.operation_id == id
            && (matches!(
                operation.action.as_str(),
                "configuration.apply"
                    | "configuration.network.set"
                    | "configuration.networks.set"
                    | "configuration.connectors.set"
            ) && operation.target.kind == "service"
                && operation.target.id == "daemon"
                || matches!(
                    operation.action.as_str(),
                    "network.remove" | "network.settings.set"
                ) && operation.target.kind == "network"
                    && operation.target.id.parse::<Uuid>().is_ok())
            && operation.active()
            && operation
                .result
                .as_ref()
                .is_some_and(
                    |r| r["configuration_revision"].as_str() == Some(revision.as_str())
                        && r["fingerprint"] == current.fingerprint
                ),
        "inconsistent configuration activation operation; preserve data for recovery"
    );
    if let Some(result) = &operation.result {
        let has_catalog = result.get("catalog_fingerprint").is_some()
            || result.get("previous_catalog_fingerprint").is_some()
            || result.get("catalog_preflight").is_some();
        if has_catalog {
            for key in ["catalog_fingerprint", "previous_catalog_fingerprint"] {
                ensure!(
                    result[key].as_str().is_some_and(
                        |hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                    ),
                    "invalid activation catalog fingerprint"
                );
            }
            ensure!(
                result["catalog_preflight"].is_boolean(),
                "invalid activation catalog preparation flag"
            );
        }
    }
    Ok(Some(Pending {
        operation,
        source,
        rollback: phase == "rollback",
    }))
}
pub(crate) struct Applied {
    pub value: serde_json::Value,
    pub inventory: Option<Box<Inventory>>,
}

pub(super) fn apply(
    conn: &mut Connection,
    budget: &Budget,
    stats: &mut (i64, i64),
    state_stats: &mut (i64, i64),
    change: Change,
) -> Result<Applied> {
    guard_wal(conn, budget)?;
    let transaction = conn.transaction()?;
    let pending = load(&transaction)?;
    let mut next = *stats;
    let mut finished_inventory = None;
    let result = match change {
        Change::Commit {
            config,
            expected,
            source,
            mut operation,
        } => {
            ensure!(
                pending.is_none(),
                "configuration activation already pending"
            );
            let current =
                configuration::load(&transaction)?.context("current configuration missing")?;
            ensure!(
                current.revision == expected,
                "configuration revision changed"
            );
            ensure!(
                current.decode()?.data_dir == config.data_dir,
                "data directory migration required"
            );
            let selected = Budget::new(&config.data_dir);
            capacity::require(&transaction, &selected)?;
            let source = source
                .to_str()
                .context("configuration source must be UTF-8")?;
            ensure!(
                std::path::Path::new(source).is_absolute() && source.len() <= 4096,
                "invalid configuration source path"
            );
            let document = toml::to_string(&config)?;
            let fingerprint = crate::configuration::fingerprint(&config);
            let revision =
                configuration::rotate(&transaction, document, fingerprint.clone(), true)?;
            operation.status = "running".into();
            operation.updated_at = crate::model::now();
            let result = operation
                .result
                .get_or_insert_with(|| serde_json::json!({}));
            result["configuration_revision"] = serde_json::json!(revision.to_string());
            result["fingerprint"] = serde_json::json!(fingerprint);
            next = write_rows(&transaction, budget, next, vec![*operation.clone()], None)?;
            transaction.execute(
                "INSERT INTO configuration_activation VALUES(1,?1,?2,'committed')",
                params![operation.operation_id.to_string(), source],
            )?;
            // Include the activation receipt/history and any preceding artifact
            // reservation in the same transaction's final capacity decision.
            capacity::require(&transaction, &selected)?;
            serde_json::json!({"revision":revision.to_string(),"operation":operation})
        }
        Change::Finish {
            operations,
            inventory,
            removal,
        } => {
            let pending = pending.context("configuration activation missing")?;
            ensure!(
                operations
                    .iter()
                    .any(|op| op.operation_id == pending.operation.operation_id && !op.active()),
                "activation requires a final operation outcome"
            );
            // The removed network's journals go first: the commit's guards refuse an inventory
            // without a network whose unresolved restore or creation is still journaled.
            if let Some(removal) = &removal {
                remove_network(&transaction, removal)?;
            }
            next = write_rows(&transaction, budget, next, operations, inventory.as_deref())?;
            finished_inventory = inventory;
            transaction.execute("DELETE FROM configuration_activation WHERE id=1", [])?;
            serde_json::Value::Null
        }
        Change::Rollback { mut operation } => {
            let pending = pending.context("configuration activation missing")?;
            ensure!(
                pending.operation.operation_id == operation.operation_id,
                "wrong activation operation"
            );
            let current =
                configuration::load(&transaction)?.context("activation configuration missing")?;
            let previous =
                configuration::previous(&transaction)?.context("recovery configuration missing")?;
            // Keep the admitted revision monotonic while restoring its usable
            // predecessor's values. The failed candidate is not a usable backup.
            transaction.execute(
                "UPDATE configuration SET fingerprint=?1,document=?2 WHERE slot=0",
                params![previous.fingerprint, previous.document],
            )?;
            transaction.execute(
                "UPDATE configuration_activation SET phase='rollback' WHERE id=1",
                [],
            )?;
            operation.status = "running".into();
            operation.updated_at = crate::model::now();
            let result = operation
                .result
                .get_or_insert_with(|| serde_json::json!({}));
            result["configuration_revision"] = serde_json::json!(current.revision.to_string());
            result["fingerprint"] = serde_json::json!(previous.fingerprint);
            if let Some(previous) = result.get("previous_catalog_fingerprint").cloned() {
                result["catalog_fingerprint"] = previous;
            }
            next = write_rows(&transaction, budget, next, vec![*operation.clone()], None)?;
            serde_json::json!({"revision":current.revision.to_string(),"operation":operation})
        }
        Change::Abandon { error } => {
            let pending = pending.context("configuration activation missing")?;
            let current =
                configuration::load(&transaction)?.context("activation configuration missing")?;
            // A rollback already restored the previous values; otherwise restore them now,
            // keeping the admitted revision monotonic as a rollback does.
            let fingerprint = if pending.rollback {
                current.fingerprint
            } else {
                let previous = configuration::previous(&transaction)?
                    .context("recovery configuration missing")?;
                transaction.execute(
                    "UPDATE configuration SET fingerprint=?1,document=?2 WHERE slot=0",
                    params![previous.fingerprint, previous.document],
                )?;
                previous.fingerprint
            };
            let mut operation = pending.operation;
            operation.status = "failed".into();
            operation.updated_at = crate::model::now();
            // A rollback already recorded why the change failed; that reason stays.
            if !pending.rollback || operation.error.is_none() {
                operation.error = Some(error);
            }
            operation.progress = Some(crate::model::Progress {
                stage: "rolled_back".into(),
                completed: 3,
                total: 3,
            });
            let result = operation
                .result
                .get_or_insert_with(|| serde_json::json!({}));
            result["configuration_revision"] = serde_json::json!(current.revision.to_string());
            result["fingerprint"] = serde_json::json!(fingerprint);
            if let Some(previous) = result.get("previous_catalog_fingerprint").cloned() {
                result["catalog_fingerprint"] = previous;
            }
            result["file_reconciled"] = serde_json::json!(false);
            next = write_rows(&transaction, budget, next, vec![operation.clone()], None)?;
            transaction.execute("DELETE FROM configuration_activation WHERE id=1", [])?;
            serde_json::json!({"revision":current.revision.to_string(),"operation":operation})
        }
    };
    transaction.commit()?;
    *stats = next;
    if finished_inventory.is_some() {
        *state_stats = (0, 0);
    }
    Ok(Applied {
        value: result,
        inventory: finished_inventory,
    })
}

/// The pending activation and the committed record, read without writing. The caller compares
/// the activation's configuration file with the one the daemon starts with.
pub(crate) fn recover(dir: &Path) -> Result<Option<(Pending, Record)>> {
    let path = dir.join("zeesm.sqlite");
    if !path.try_exists()? {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    schema::inspect(&conn, 1024 * 1024 * 1024, false)?;
    let Some(pending) = load(&conn)? else {
        return Ok(None);
    };
    let record = configuration::load(&conn)?.context("configuration activation record missing")?;
    Ok(Some((pending, record)))
}
pub(crate) fn recovery_previous(dir: &Path, source: &Path) -> Result<Option<(Pending, Config)>> {
    let Some((pending, _)) = recover(dir)? else {
        return Ok(None);
    };
    // The runtime that failed to start used this file; startup abandoned any activation of
    // another file before it.
    ensure!(
        pending.source == source,
        "pending configuration belongs to a different configuration file"
    );
    let conn = Connection::open_with_flags(
        dir.join("zeesm.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let previous = configuration::previous(&conn)?
        .context("previous configuration missing")?
        .decode()?;
    Ok(Some((pending, previous)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn activation_keeps_racing_artifacts_and_blocks_new_reservations() {
        let temporary = tempfile::tempdir().unwrap();
        let mut config: Config = toml::from_str("data_dir='/tmp/capacity-fixture'").unwrap();
        config.data_dir = temporary.path().join("data");
        let (store, _) = Store::open(&config.data_dir).unwrap();
        assert_eq!(store.configuration(&config).await.unwrap(), 1);
        let timestamp = crate::model::now();
        let mut op:Operation=serde_json::from_value(serde_json::json!({"operation_id":Uuid::new_v4(),"request_id":Uuid::new_v4(),"target":{"kind":"service","id":"daemon"},"action":"configuration.apply","status":"queued","created_at":timestamp,"updated_at":timestamp,"deadline":timestamp,"evidence":[],"outcomes":[]})).unwrap();
        op.principal_id = "admin".into();
        op.request_hash = "ab".repeat(32);
        store.operation(op.clone()).await.unwrap();
        let artifact = || crate::artifacts::Metadata {
            artifact_id: Uuid::new_v4(),
            kind: crate::artifacts::Kind::Profile,
            principal: "admin".into(),
            length: 1024,
            sha256: "cd".repeat(32),
            created_at: chrono::Utc::now().timestamp(),
            expires_at: chrono::Utc::now().timestamp() + 900,
            ready: false,
        };
        assert!(
            store
                .capacity(Inventory::default())
                .await
                .unwrap()
                .is_empty()
        );
        // A reservation arriving after read-only preparation takes part in the commitment
        // decision and survives it.
        let racing = artifact();
        store
            .artifact(crate::artifacts::Request::Reserve(racing.clone()))
            .await
            .unwrap();
        let committed = store
            .activation(Change::Commit {
                config: Box::new(config.clone()),
                expected: 1,
                source: temporary.path().join("config.toml"),
                operation: Box::new(op.clone()),
            })
            .await
            .unwrap();
        assert_eq!(committed["revision"], "2");
        assert!(store.is_healthy());
        assert_eq!(
            store
                .artifact(crate::artifacts::Request::Get(racing.artifact_id))
                .await
                .unwrap()
                .unwrap()
                .length,
            1024
        );
        let denied = store
            .artifact(crate::artifacts::Request::Reserve(artifact()))
            .await
            .unwrap_err();
        assert_eq!(denied.code, "configuration_activating");
        let mut finished = op;
        finished.status = "succeeded".into();
        finished.result = committed["operation"]["result"]
            .as_object()
            .map(|v| serde_json::Value::Object(v.clone()));
        store
            .activation(Change::Finish {
                operations: vec![finished],
                inventory: None,
                removal: None,
            })
            .await
            .unwrap();
        store.shutdown().await.unwrap();
    }
    #[test]
    fn activation_full_failure_rolls_back_history_operation_and_intent_together() {
        let mut conn = Connection::open_in_memory().unwrap();
        schema::create(&mut conn).unwrap();
        let mut config: Config =
            toml::from_str("data_dir='/tmp/configuration-transaction'").unwrap();
        configuration::commit(
            &mut conn,
            toml::to_string(&config).unwrap(),
            crate::configuration::fingerprint(&config),
        )
        .unwrap();
        let timestamp = crate::model::now();
        let mut op:Operation=serde_json::from_value(serde_json::json!({"operation_id":Uuid::new_v4(),"request_id":Uuid::new_v4(),"target":{"kind":"service","id":"daemon"},"action":"configuration.apply","status":"queued","created_at":timestamp,"updated_at":timestamp,"deadline":timestamp,"evidence":[],"outcomes":[]})).unwrap();
        op.principal_id = "admin".into();
        op.request_hash = "ab".repeat(32);
        let temporary = tempfile::tempdir().unwrap();
        let budget = Budget {
            state_count: 64000,
            operation_count: 10000,
            operation_bytes: 32 * 1024 * 1024,
            wal_bytes: 16 * 1024 * 1024,
            wal_path: temporary.path().join("wal"),
        };
        let mut stats = (0, 0);
        let mut state = (0, 0);
        write(
            &mut conn,
            &budget,
            &mut stats,
            &mut state,
            &mut None,
            vec![op.clone()],
            None,
        )
        .unwrap();
        let before = stats;
        let pages: i64 = conn
            .pragma_query_value(None, "page_count", |r| r.get(0))
            .unwrap();
        conn.pragma_update(None, "max_page_count", pages).unwrap();
        config.ui.assets_dir = "x".repeat(50000).into();
        let change = || Change::Commit {
            config: Box::new(config.clone()),
            expected: 1,
            source: temporary.path().join("config.toml"),
            operation: Box::new(op.clone()),
        };
        let error = apply(&mut conn, &budget, &mut stats, &mut state, change())
            .err()
            .expect("activation must reject stale capacity");
        assert!(
            matches!(error.downcast_ref::<rusqlite::Error>(),Some(rusqlite::Error::SqliteFailure(e,_)) if e.code==rusqlite::ErrorCode::DiskFull),
            "{error}"
        );
        assert_eq!(stats, before);
        assert_eq!(configuration::load(&conn).unwrap().unwrap().revision, 1);
        assert!(configuration::previous(&conn).unwrap().is_none());
        assert!(load(&conn).unwrap().is_none());
        let body: String = conn
            .query_row("SELECT body FROM operations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Operation>(&body).unwrap().status,
            "queued"
        );
        conn.pragma_update(None, "max_page_count", 100).unwrap();
        apply(&mut conn, &budget, &mut stats, &mut state, change()).unwrap();
        let pending = load(&conn).unwrap().unwrap();
        assert_eq!(pending.operation.principal_id, "admin");
        assert_eq!(pending.operation.request_hash, op.request_hash);
        assert_eq!(configuration::load(&conn).unwrap().unwrap().revision, 2);
        let mut done = pending.operation;
        done.status = "succeeded".into();
        apply(
            &mut conn,
            &budget,
            &mut stats,
            &mut state,
            Change::Finish {
                operations: vec![done],
                inventory: None,
                removal: None,
            },
        )
        .unwrap();
        assert!(load(&conn).unwrap().is_none());
    }
    #[test]
    fn abandoned_activation_keeps_previous_settings_and_fails_its_operation() {
        let mut conn = Connection::open_in_memory().unwrap();
        schema::create(&mut conn).unwrap();
        let mut config: Config = toml::from_str("data_dir='/tmp/configuration-abandon'").unwrap();
        configuration::commit(
            &mut conn,
            toml::to_string(&config).unwrap(),
            crate::configuration::fingerprint(&config),
        )
        .unwrap();
        let previous = configuration::load(&conn).unwrap().unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let budget = Budget {
            state_count: 64000,
            operation_count: 10000,
            operation_bytes: 32 * 1024 * 1024,
            wal_bytes: 16 * 1024 * 1024,
            wal_path: temporary.path().join("wal"),
        };
        let (mut stats, mut state) = ((0, 0), (0, 0));
        let timestamp = crate::model::now();
        let operation = || {
            let mut op:Operation=serde_json::from_value(serde_json::json!({"operation_id":Uuid::new_v4(),"request_id":Uuid::new_v4(),"target":{"kind":"service","id":"daemon"},"action":"configuration.apply","status":"queued","created_at":timestamp,"updated_at":timestamp,"deadline":timestamp,"evidence":[],"outcomes":[]})).unwrap();
            op.principal_id = "admin".into();
            op.request_hash = "ab".repeat(32);
            op
        };
        let source = temporary.path().join("config.toml");
        // A committed change whose file could not be written: the previous settings return.
        config.ui.assets_dir = "/tmp/committed-assets".into();
        let first = operation();
        write(
            &mut conn,
            &budget,
            &mut stats,
            &mut state,
            &mut None,
            vec![first.clone()],
            None,
        )
        .unwrap();
        let commit = |conn: &mut Connection,
                      stats: &mut (i64, i64),
                      state: &mut (i64, i64),
                      op: &Operation,
                      expected: i64| {
            apply(
                conn,
                &budget,
                stats,
                state,
                Change::Commit {
                    config: Box::new(config.clone()),
                    expected,
                    source: source.clone(),
                    operation: Box::new(op.clone()),
                },
            )
            .unwrap();
        };
        commit(&mut conn, &mut stats, &mut state, &first, 1);
        let refused = serde_json::json!({"code":"configuration_source_changed","message":"m"});
        apply(
            &mut conn,
            &budget,
            &mut stats,
            &mut state,
            Change::Abandon {
                error: refused.clone(),
            },
        )
        .unwrap();
        assert!(load(&conn).unwrap().is_none(), "the intent ended");
        let current = configuration::load(&conn).unwrap().unwrap();
        assert_eq!(current.revision, 2, "the admitted revision stays");
        assert_eq!(current.fingerprint, previous.fingerprint);
        assert_eq!(current.document, previous.document);
        let stored = |conn: &Connection, id: Uuid| -> Operation {
            let body: String = conn
                .query_row(
                    "SELECT body FROM operations WHERE id=?1",
                    [id.to_string()],
                    |r| r.get(0),
                )
                .unwrap();
            serde_json::from_str(&body).unwrap()
        };
        let failed = stored(&conn, first.operation_id);
        assert_eq!(failed.status, "failed");
        assert_eq!(failed.error, Some(refused.clone()));
        assert_eq!(failed.result.as_ref().unwrap()["file_reconciled"], false);
        assert_eq!(
            failed.result.as_ref().unwrap()["fingerprint"],
            previous.fingerprint
        );
        // A change already rolled back keeps the reason it was rolled back for.
        let second = operation();
        write(
            &mut conn,
            &budget,
            &mut stats,
            &mut state,
            &mut None,
            vec![second.clone()],
            None,
        )
        .unwrap();
        commit(&mut conn, &mut stats, &mut state, &second, 2);
        let mut rolled = load(&conn).unwrap().unwrap().operation;
        let cause = serde_json::json!({"code":"configuration_file_failed","cause":"read_only_file_system","message":"m"});
        rolled.error = Some(cause.clone());
        apply(
            &mut conn,
            &budget,
            &mut stats,
            &mut state,
            Change::Rollback {
                operation: Box::new(rolled),
            },
        )
        .unwrap();
        apply(
            &mut conn,
            &budget,
            &mut stats,
            &mut state,
            Change::Abandon { error: refused },
        )
        .unwrap();
        assert!(load(&conn).unwrap().is_none());
        let failed = stored(&conn, second.operation_id);
        assert_eq!(failed.status, "failed");
        assert_eq!(failed.error, Some(cause));
        assert_eq!(configuration::load(&conn).unwrap().unwrap().revision, 3);
        // Nothing pending: abandoning again is refused rather than inventing an outcome.
        assert!(
            apply(
                &mut conn,
                &budget,
                &mut stats,
                &mut state,
                Change::Abandon {
                    error: serde_json::json!({})
                },
            )
            .is_err()
        );
    }
}
