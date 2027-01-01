//! One on-demand management job owns checking, preparation and commitment.
use crate::{
    app::{Action, App},
    catalog_install::Installed,
    catalog_selection::*,
    configuration_apply::Command,
    model::*,
    profiles::Catalog,
    storage::Store,
};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;

pub struct Activate {
    pub generation_id: Option<Uuid>,
    pub revision: u64,
}
async fn control(app: &App, command: Command) -> ApiResult<Value> {
    app.call("admin", Action::ConfigurationControl(command))
        .await
}
fn failed() -> ApiError {
    ApiError::new(
        422,
        "catalog_activation_failed",
        "Catalog activation could not be prepared; check the installed contents, assignments and storage.",
    )
}
async fn state(store: &Store) -> ApiResult<State> {
    serde_json::from_value(store.catalog_selection(Request::State).await?)
        .map_err(|_| ApiError::unavailable())
}
async fn installed(store: &Store, id: Uuid) -> ApiResult<Installed> {
    serde_json::from_value::<Option<Installed>>(
        store
            .catalog(crate::catalog_install::Request::Get(id))
            .await?,
    )
    .map_err(|_| ApiError::unavailable())?
    .ok_or_else(|| ApiError::new(404, "not_found", "Installed catalog generation not found."))
}
pub(crate) async fn selected(
    store: &Store,
    config: &crate::config::Config,
) -> Result<Option<(Arc<Catalog>, Point, String)>> {
    let state = state(store)
        .await
        .map_err(|e| anyhow::anyhow!("{}", e.message))?;
    let Some(point) = state.active.clone() else {
        return Ok(None);
    };
    let record = match point.source {
        Source::Installed { generation_id } => Some(
            installed(store, generation_id)
                .await
                .map_err(|e| anyhow::anyhow!("{}", e.message))?,
        ),
        _ => None,
    };
    let trust = state.trust().to_owned();
    let directory = config.data_dir.join("catalogs");
    let catalog = tokio::task::spawn_blocking({
        let point = point.clone();
        move || {
            let _lock = crate::catalog_install::lock(&directory)?;
            load(&directory, &state, &point, record.as_ref())
        }
    })
    .await??;
    Ok(Some((Arc::new(catalog), point, trust)))
}
pub(crate) async fn execute(
    app: &App,
    config: &crate::config::Config,
    id: Uuid,
    expected: i64,
    input: Activate,
) -> ApiResult<()> {
    control(
        app,
        Command::SelectionCheck {
            id,
            expected,
            starting: true,
        },
    )
    .await?;
    let store = &app.artifacts.store;
    let mut state = state(store).await?;
    if state.revision != input.revision {
        return Err(ApiError::new(
            409,
            "catalog_changed",
            "Catalog selection changed.",
        ));
    }
    if let Some(candidate) = input.generation_id {
        installed(store, candidate).await?;
    }
    let directory = config.data_dir.join("catalogs");
    let (reply, receive) = tokio::sync::oneshot::channel();
    control(
        app,
        Command::SelectionSnapshot {
            id,
            expected,
            reply,
        },
    )
    .await?;
    let current = receive.await.map_err(|_| ApiError::unavailable())?;
    if state.active.is_none()
        && state.baseline.as_ref().is_some_and(|b| {
            b.content.is_none() || b.original_fingerprint != hex::encode(current.fingerprint())
        })
    {
        store.catalog_selection(Request::BaselineReset).await?;
        state = super::catalog_activation::state(store).await?;
    }
    if state.active.is_none() && state.baseline.is_none() {
        let baseline = Baseline {
            generation_id: id,
            original_fingerprint: hex::encode(current.fingerprint()),
            trust: if config.development_catalog.is_some() {
                "unsigned-development"
            } else {
                "bundled"
            }
            .into(),
            content: None,
        };
        store
            .catalog_selection(Request::BaselineReserve {
                baseline,
                candidate: input.generation_id.ok_or_else(|| {
                    ApiError::new(
                        409,
                        "catalog_rollback_unavailable",
                        "No previous catalog selection exists.",
                    )
                })?,
            })
            .await?;
        crate::fault::point("catalog.baseline_reserved");
        state = super::catalog_activation::state(store).await?;
    }
    let lock = Arc::new(
        tokio::task::spawn_blocking({
            let directory = directory.clone();
            move || crate::catalog_install::lock(&directory)
        })
        .await
        .map_err(|_| failed())?
        .map_err(|_| failed())?,
    );
    if let Some(baseline) = state.baseline.clone().filter(|b| b.content.is_none()) {
        let baseline = tokio::task::spawn_blocking({
            let directory = directory.clone();
            let lock = lock.clone();
            move || {
                let _lock = lock;
                snapshot(&directory, &current, baseline)
            }
        })
        .await
        .map_err(|_| failed())?
        .map_err(|_| failed())?;
        store
            .catalog_selection(Request::BaselineFinish(baseline.clone()))
            .await?;
        crate::fault::point("catalog.baseline_saved");
        state.baseline = Some(baseline);
    }
    let (mut point, assignments) = match input.generation_id {
        Some(generation_id) => (
            Point {
                source: Source::Installed { generation_id },
                fingerprint: String::new(),
            },
            BTreeMap::new(),
        ),
        None => {
            let prior = state.previous.as_ref().ok_or_else(|| {
                ApiError::new(
                    409,
                    "catalog_rollback_unavailable",
                    "No previous catalog selection exists.",
                )
            })?;
            (prior.point.clone(), prior.assignments.clone())
        }
    };
    if state
        .active
        .as_ref()
        .is_some_and(|p| p.source == point.source)
    {
        return Err(ApiError::new(
            409,
            "catalog_already_active",
            "This catalog generation is already selected.",
        ));
    }
    let record = match point.source {
        Source::Installed { generation_id } => Some(installed(store, generation_id).await?),
        Source::Baseline { .. } => None,
    };
    let catalog = tokio::task::spawn_blocking({
        let directory = directory.clone();
        let state = state.clone();
        let point = point.clone();
        let record = record.clone();
        let lock = lock.clone();
        move || -> Result<Catalog> {
            let _lock = lock;
            if point.fingerprint.is_empty() {
                let record = record.as_ref().unwrap();
                let parent = directory.join("generations");
                ensure!(
                    std::fs::symlink_metadata(&parent)?.is_dir(),
                    "missing generations directory"
                );
                crate::catalog_package::private_directory(&parent)?;
                crate::catalog_package::validate_retained(
                    &parent.join(record.generation_id.to_string()),
                    &record.manifest,
                )
            } else {
                load(&directory, &state, &point, record.as_ref())
            }
        }
    })
    .await
    .map_err(|_| failed())?
    .map_err(|_| failed())?;
    point.fingerprint = hex::encode(catalog.fingerprint());
    let plans = crate::configuration_apply::catalog::Prepared::prepare_assignments(
        app,
        id,
        Arc::new(catalog),
        input.generation_id.is_none().then_some(&assignments),
    )
    .await
    .map_err(|e| {
        e.downcast_ref::<crate::configuration_apply::catalog::Failure>()
            .map_or_else(failed, |f| {
                let v = f.public();
                ApiError::new(
                    409,
                    v["code"].as_str().unwrap(),
                    v["message"].as_str().unwrap(),
                )
            })
    })?;
    state.active = Some(point);
    let prepared = Prepared {
        identities: if input.generation_id.is_none() {
            state
                .previous
                .as_ref()
                .map(|p| p.identities.clone())
                .unwrap_or_default()
        } else {
            BTreeMap::new()
        },
        state,
        plans,
        assignments,
        installed: record,
        _lock: lock,
    };
    crate::fault::point("catalog.prepared");
    if crate::fault::fails_once("catalog.prepared_late") {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    control(
        app,
        Command::SelectionCommit {
            id,
            expected,
            prepared: Box::new(prepared),
        },
    )
    .await?;
    Ok(())
}
