use super::*;
use crate::{
    catalog_selection::{Baseline, Request, STATE_BYTES, Source, State},
    model::*,
};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) const TABLE: &str =
    "CREATE TABLE catalog_selection (id INTEGER PRIMARY KEY CHECK(id=1), body TEXT NOT NULL)";
pub(super) fn load(conn: &Connection) -> Result<State> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='catalog_selection')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(State::default());
    }
    let oversized: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM catalog_selection WHERE length(CAST(body AS BLOB))>1048576)",
        [],
        |r| r.get(0),
    )?;
    anyhow::ensure!(!oversized, "catalog selection exceeds bound");
    let body: Option<String> = conn
        .query_row("SELECT body FROM catalog_selection WHERE id=1", [], |r| {
            r.get(0)
        })
        .optional()?;
    let state: State = body
        .map(|b| serde_json::from_str(&b))
        .transpose()?
        .unwrap_or_default();
    state.validate()?;
    Ok(state)
}
fn save(conn: &Connection, state: &State) -> Result<()> {
    state.validate()?;
    conn.execute("INSERT INTO catalog_selection VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET body=excluded.body",[super::encode(state,STATE_BYTES)?])?;
    Ok(())
}
pub(super) fn validate(conn: &Connection, inventory: &Inventory) -> Result<()> {
    let state = load(conn)?;
    anyhow::ensure!(
        inventory.catalog_revision() == state.revision.to_string(),
        "catalog selection/inventory revision mismatch"
    );
    for p in state
        .active
        .iter()
        .chain(state.previous.iter().map(|v| &v.point))
    {
        if let Source::Installed { generation_id } = p.source {
            anyhow::ensure!(
                super::catalogs::get(conn, generation_id)?.is_some(),
                "selected catalog missing"
            );
        }
    }
    if let Some(Source::Installed { generation_id }) = state.removing {
        anyhow::ensure!(
            super::catalogs::get(conn, generation_id)?.is_some(),
            "catalog removal reservation missing"
        );
    }
    let installed_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='catalog_installations')",
        [],
        |r| r.get(0),
    )?;
    let count: i64 = if installed_table {
        conn.query_row("SELECT count(*) FROM catalog_installations", [], |r| {
            r.get(0)
        })?
    } else {
        0
    };
    anyhow::ensure!(
        count + i64::from(state.baseline.is_some()) <= 3,
        "combined catalog generation limit exceeded"
    );
    Ok(())
}
pub(super) fn recover(conn: &Connection, directory: &Path) -> Result<()> {
    let mut state = load(conn)?;
    if state.removing.is_some() {
        let _lock = crate::catalog_install::lock(directory)?;
        finish_removal(conn, directory, &mut state)?;
    }
    if state.baseline.as_ref().is_some_and(|b| b.content.is_none()) {
        let _lock = crate::catalog_install::lock(directory)?;
        super::catalogs::remove(&directory.join("baseline"), &mut 1100, 0)?;
        state.baseline = None;
        save(conn, &state)?;
    }
    Ok(())
}
fn finish_removal(conn: &Connection, directory: &Path, state: &mut State) -> Result<()> {
    let Some(source) = state.removing.clone() else {
        return Ok(());
    };
    anyhow::ensure!(
        !state.protected(&source),
        "cannot collect a protected catalog"
    );
    let path = match &source {
        Source::Installed { generation_id } => {
            let parent = directory.join("generations");
            if parent.symlink_metadata().is_ok() {
                crate::catalog_package::private_directory(&parent)?;
            }
            parent.join(generation_id.to_string())
        }
        Source::Baseline { .. } => directory.join("baseline"),
    };
    // Persisted ownership and charges remain until every file is removed and
    // the parent directory is synced. An interrupted delete resumes on open.
    super::catalogs::remove(&path, &mut 1100, 0)?;
    let transaction = conn.unchecked_transaction()?;
    match source {
        Source::Installed { generation_id } => {
            transaction.execute(
                "DELETE FROM catalog_installations WHERE id=?1",
                [generation_id.to_string()],
            )?;
        }
        Source::Baseline { .. } => state.baseline = None,
    }
    state.removing = None;
    save(&transaction, state)?;
    transaction.commit()?;
    Ok(())
}
/// Reclaim one unprotected generation only when a management request needs a
/// slot. No timer, directory scan or resident history cache is required.
pub(super) fn free_slot(conn: &Connection, directory: &Path, keep: Option<Uuid>) -> Result<()> {
    recover(conn, directory)?;
    let mut state = load(conn)?;
    let count: i64 = conn.query_row("SELECT count(*) FROM catalog_installations", [], |r| {
        r.get(0)
    })?;
    if count + i64::from(state.baseline.is_some()) < 3 {
        return Ok(());
    }
    let source = state
        .baseline
        .as_ref()
        .filter(|b| b.content.is_some() && state.active.is_some())
        .map(|b| Source::Baseline {
            generation_id: b.generation_id,
        })
        .filter(|s| !state.protected(s));
    let source = match source {
        Some(source) => Some(source),
        None => {
            let mut query = conn.prepare("SELECT id FROM catalog_installations WHERE body IS NOT NULL ORDER BY json_extract(body,'$.installed_at'),id LIMIT 3")?;
            let ids = query
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            ids.into_iter()
                .map(|id| id.parse::<Uuid>())
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|id| Some(*id) != keep)
                .map(|generation_id| Source::Installed { generation_id })
                .find(|s| !state.protected(s))
        }
    };
    if let Some(source) = source {
        let _lock = crate::catalog_install::lock(directory)?;
        state.removing = Some(source);
        save(conn, &state)?;
        finish_removal(conn, directory, &mut state)?;
    }
    Ok(())
}
fn same_baseline(a: &Baseline, b: &Baseline) -> bool {
    a.generation_id == b.generation_id
        && a.original_fingerprint == b.original_fingerprint
        && a.trust == b.trust
}
pub(super) fn apply(
    conn: &mut Connection,
    directory: &Path,
    budget: &Budget,
    stats: &mut (i64, i64),
    state_stats: &mut (i64, i64),
    request: Request,
) -> ApiResult<Value> {
    let internal = |_: anyhow::Error| ApiError::unavailable();
    match request {
        Request::State => Ok(json!(load(conn).map_err(internal)?)),
        Request::BaselineReset => {
            let mut state = load(conn).map_err(internal)?;
            if state.active.is_some() {
                return Err(ApiError::new(
                    409,
                    "catalog_in_use",
                    "The baseline is protected by an active selection.",
                ));
            }
            let _lock = crate::catalog_install::lock(directory).map_err(internal)?;
            super::catalogs::remove(&directory.join("baseline"), &mut 1100, 0).map_err(internal)?;
            state.baseline = None;
            save(conn, &state).map_err(internal)?;
            Ok(Value::Null)
        }
        Request::BaselineReserve {
            baseline,
            candidate,
        } => {
            recover(conn, directory).map_err(internal)?;
            free_slot(conn, directory, Some(candidate)).map_err(internal)?;
            let transaction = conn.transaction().map_err(|_| ApiError::unavailable())?;
            let mut state = load(&transaction).map_err(internal)?;
            if state.baseline.is_some() || state.active.is_some() || baseline.content.is_some() {
                return Err(ApiError::unavailable());
            }
            let count: i64 = transaction
                .query_row("SELECT count(*) FROM catalog_installations", [], |r| {
                    r.get(0)
                })
                .map_err(|_| ApiError::unavailable())?;
            if count >= 3 {
                return Err(ApiError::new(
                    429,
                    "resource_limit",
                    "A catalog slot is required to retain the current interpretation for rollback.",
                ));
            }
            state.baseline = Some(baseline);
            save(&transaction, &state).map_err(internal)?;
            super::capacity::require(&transaction, budget).map_err(|_| {
                ApiError::new(
                    429,
                    "resource_limit",
                    "Insufficient shared storage for a rollback catalog snapshot.",
                )
            })?;
            transaction.commit().map_err(|_| ApiError::unavailable())?;
            Ok(Value::Null)
        }
        Request::BaselineFinish(baseline) => {
            let transaction = conn.transaction().map_err(|_| ApiError::unavailable())?;
            let mut state = load(&transaction).map_err(internal)?;
            if !state
                .baseline
                .as_ref()
                .is_some_and(|old| same_baseline(old, &baseline) && old.content.is_none())
                || baseline.content.is_none()
            {
                return Err(ApiError::unavailable());
            }
            state.baseline = Some(baseline);
            save(&transaction, &state).map_err(internal)?;
            transaction.commit().map_err(|_| ApiError::unavailable())?;
            Ok(Value::Null)
        }
        Request::Commit {
            expected,
            state,
            inventory,
            operation,
            installed,
        } => {
            let transaction = conn.transaction().map_err(|_| ApiError::unavailable())?;
            let old = load(&transaction).map_err(internal)?;
            if old.revision != expected
                || expected.checked_add(1) != Some(state.revision)
                || inventory.catalog_revision() != state.revision.to_string()
            {
                return Err(ApiError::new(
                    409,
                    "catalog_changed",
                    "Catalog selection changed; review and retry.",
                ));
            }
            if !matches!(
                operation.action.as_str(),
                "catalog.activate" | "catalog.rollback"
            ) || operation.status != "succeeded"
            {
                return Err(ApiError::unavailable());
            }
            let point = state.active.as_ref().ok_or_else(ApiError::unavailable)?;
            if let Source::Installed { generation_id } = point.source {
                let current = super::catalogs::get(&transaction, generation_id)
                    .map_err(internal)?
                    .ok_or_else(ApiError::unavailable)?;
                if installed
                    .as_ref()
                    .is_none_or(|i| json!(i) != json!(current))
                {
                    return Err(ApiError::unavailable());
                }
            }
            state.validate().map_err(internal)?;
            let body = super::encode(&*state, STATE_BYTES).map_err(|_| {
                ApiError::new(
                    429,
                    "resource_limit",
                    "Catalog rollback assignments and identities exceed the 1 MiB metadata bound.",
                )
            })?;
            transaction.execute("INSERT INTO catalog_selection VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET body=excluded.body", [body])
                .map_err(|_| ApiError::unavailable())?;
            let operation_deadline = operation.deadline.clone();
            let next = super::write_rows(
                &transaction,
                budget,
                *stats,
                vec![*operation],
                Some(&inventory),
            )
            .map_err(internal)?;
            super::capacity::require(&transaction, budget).map_err(internal)?;
            if chrono::DateTime::parse_from_rfc3339(&operation_deadline)
                .map_or(true, |d| d <= chrono::Utc::now())
            {
                return Err(ApiError::new(
                    410,
                    "operation_expired",
                    "Catalog activation deadline elapsed before commitment.",
                ));
            }
            transaction.commit().map_err(|_| ApiError::unavailable())?;
            *stats = next;
            *state_stats = (0, 0);
            Ok(state.public())
        }
    }
}
