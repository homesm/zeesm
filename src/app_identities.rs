//! `backup.import_identities`: reads Home Assistant's registries (an uploaded ZIP archive of
//! its `.storage` folder, or that folder on the gateway host) on the blocking pool while the
//! actor waits, matches their ZHA devices with the network's devices by IEEE address and, in one
//! transaction with the operation, replaces the network's ZHA identities and names devices
//! that have no name of their own. Nothing is sent to a radio.
use super::*;
use crate::{
    identity_map::{self, Known},
    storage::identities::{Import, ROWS, Source},
};

impl Actor {
    pub(super) async fn submit_identity_import(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        network: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        let policy = self.policy(principal)?;
        for scope in ["read", "backup.manage", "network.manage"] {
            policy.require(scope)?;
        }
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::new(404, "not_found", "Network not found."))?;
        if request.expected_revision.as_ref() != Some(&n.revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "Network revision changed.",
            ));
        }
        let check_only = request.arguments["check_only"] == true;
        let read = match &request.arguments["path"] {
            Value::String(path) => {
                // Reading a host folder is the gateway configuration authority that names
                // host paths elsewhere.
                policy.require("configuration.manage")?;
                let path = std::path::PathBuf::from(path);
                if !path.is_absolute() {
                    return Err(ApiError::invalid(
                        "path must name the folder with an absolute path",
                    ));
                }
                tokio::task::spawn_blocking(move || identity_map::read_folder(&path)).await
            }
            Value::Null => {
                let artifact_id = request.arguments["artifact_id"]
                    .as_str()
                    .and_then(|v| v.parse::<Uuid>().ok())
                    .ok_or_else(|| ApiError::invalid("artifact_id"))?;
                let metadata = self
                    .artifacts
                    .store
                    .artifact(crate::artifacts::Request::Get(artifact_id))
                    .await?
                    .filter(|m| {
                        m.ready
                            && m.kind == crate::artifacts::Kind::BackupImport
                            && (policy.admin || m.principal == principal)
                            && m.expires_at > Utc::now().timestamp()
                    })
                    .ok_or_else(|| ApiError::new(404, "not_found", "Upload not found."))?;
                if metadata.length > crate::z2m_import::ARCHIVE_LIMIT {
                    return Err(ApiError::new(
                        422,
                        "registry_invalid",
                        "Home Assistant registry archives are at most 32 MiB.",
                    ));
                }
                let lease = self.artifacts.lease(artifact_id)?;
                let path = self.artifacts.path(artifact_id);
                let length = metadata.length;
                let read = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
                    let file = std::fs::File::open(path)?;
                    identity_map::read_archive(file, length)
                })
                .await;
                drop(lease);
                read
            }
            _ => return Err(ApiError::invalid("path")),
        };
        let registry = match read {
            Ok(Ok(registry)) => registry,
            // Fixed categories only: never registry excerpts.
            Ok(Err(error)) => {
                return Err(ApiError::new(
                    422,
                    "registry_invalid",
                    format!(
                        "The input is not a set of Home Assistant registries zeesm can read: {error:#}."
                    ),
                ));
            }
            Err(_) => return Err(ApiError::unavailable()),
        };
        let known = self
            .inventory
            .resources
            .values()
            .filter(|r| r.network_id == network)
            .filter_map(|r| {
                r.external_ids.ieee().map(|ieee| Known {
                    id: r.id,
                    ieee: ieee.to_ascii_lowercase(),
                    custom_name: r.custom_name,
                })
            })
            .collect::<Vec<_>>();
        let planned = identity_map::plan(&registry, &known);
        drop(registry);
        if !check_only {
            let stored = self
                .store
                .identity_rows()
                .await
                .map_err(|_| ApiError::unavailable())?;
            if stored + planned.rows.len() as i64 > ROWS {
                return Err(ApiError::new(
                    429,
                    "resource_limit",
                    "The gateway's external identity records are full.",
                ));
            }
        }
        let created = now();
        let operation_id = Uuid::new_v4();
        let mut inventory = None;
        let mut renamed = vec![];
        if !check_only {
            let mut next = self.inventory.clone();
            for (id, name) in &planned.names {
                if let Some(resource) = next.resources.get_mut(id) {
                    resource.name = name.clone();
                    resource.custom_name = true;
                    resource.revision =
                        (resource.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
                    renamed.push(resource.clone());
                }
            }
            inventory = Some(next);
        }
        let op = Operation {
            operation_id,
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action.clone(),
            status: "succeeded".into(),
            created_at: created.clone(),
            updated_at: created.clone(),
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            state_expectations: vec![],
            evidence: vec![
                json!({"kind":"durable_local_commit","at":created,"source":"identity_import"}),
            ],
            outcomes: vec![],
            result: Some(
                json!({"network_id":network,"applied":!check_only,"home_assistant":planned.report}),
            ),
            error: None,
            progress: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        match inventory {
            Some(next) => {
                let import = Import {
                    network,
                    source: Source::Zha,
                    provenance: json!({"input":planned.report["input"],"files":planned.report["files"],
                        "devices":planned.report["matched"],"entities":planned.report["entities"],
                        "imported_at":created,"operation_id":operation_id}),
                    rows: planned.rows,
                };
                let writes: crate::storage::Extra =
                    Box::new(move |conn| crate::storage::identities::replace(conn, &import));
                self.inventory = self
                    .store
                    .commit_inventory_with(vec![op.clone()], next, writes)
                    .await
                    .map_err(|_| ApiError::unavailable())?;
            }
            None => {
                self.store
                    .operation(op.clone())
                    .await
                    .map_err(|_| ApiError::unavailable())?;
            }
        }
        self.operations.insert(op.operation_id, op.clone());
        for resource in renamed {
            let target = Target {
                kind: "resource".into(),
                id: resource.id.to_string(),
            };
            self.emit("resource.upsert", target, json!(resource));
        }
        self.emit("operation", op.target.clone(), json!(op));
        Ok(accepted(&op))
    }
}
