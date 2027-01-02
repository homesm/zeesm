use super::*;
use crate::catalog_selection::{Point, Prepared, Previous, Request, Source};

/// Allocated only when a live catalog change overlaps accepted radio work.
/// A second change waits for this generation to drain, bounding old plan owners.
pub(super) struct Retired {
    operations: std::collections::BTreeSet<Uuid>,
    plans: BTreeMap<Uuid, Plan>,
    components: BTreeMap<Uuid, Vec<Uuid>>,
    fingerprint: String,
}
impl Actor {
    pub(super) fn selection_components(
        &self,
        id: Uuid,
        descriptor: &radio::Descriptor,
        plan: Option<&Plan>,
        prepared: &Prepared,
    ) -> ApiResult<Vec<Component>> {
        let old = &self.inventory.resources[&id];
        let mut components = profile_components(id, descriptor, plan, &old.components);
        if prepared.assignments.contains_key(&id) {
            // A rollback restores exact saved identities, including earlier
            // aliases, independently of later assignment changes.
            for component in &mut components {
                component.id = prepared
                    .identities
                    .get(&id)
                    .and_then(|m| m.get(&component.key))
                    .copied()
                    .unwrap_or_else(|| Uuid::new_v5(&id, component.key.as_bytes()));
            }
        } else if let (Some(prior), Some(next)) = (self.plans.get(&id), plan)
            && let Some(migration) = next.profile.migration.iter().find(|m| {
                m.from_profile == prior.profile.id
                    && m.from_versions.contains(&prior.profile.version)
            })
        {
            for alias in &migration.aliases {
                let source = old.components.iter().find(|c| c.key == alias.from);
                let destination = components.iter_mut().find(|c| c.key == alias.to);
                if old.components.iter().any(|c| c.key == alias.to)
                    || source.is_none()
                    || destination.is_none()
                {
                    return Err(ApiError::new(
                        409,
                        "catalog_migration_conflict",
                        "A component alias is missing its source or conflicts with an existing identity.",
                    ));
                }
                destination.unwrap().id = source.unwrap().id;
            }
        }
        if components
            .iter()
            .map(|c| c.id)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != components.len()
        {
            return Err(ApiError::new(
                409,
                "catalog_migration_conflict",
                "Component identities are ambiguous.",
            ));
        }
        Ok(components)
    }
    pub(super) fn selection_operation(&self, id: Uuid, expected: i64) -> ApiResult<Operation> {
        let op = self.configuration_operation(id)?;
        crate::catalog_install::authorize(&self.policy(&op.principal_id)?)?;
        if !matches!(op.action.as_str(), "catalog.activate" | "catalog.rollback") || !op.active() {
            return Err(ApiError::new(
                409,
                "operation_finished",
                "Catalog operation is no longer active.",
            ));
        }
        if expected != self.configuration_revision {
            return Err(ApiError::new(
                409,
                "configuration_changed",
                "Repository configuration changed.",
            ));
        }
        if DateTime::parse_from_rfc3339(&op.deadline).map_or(true, |d| d <= Utc::now()) {
            return Err(ApiError::new(
                410,
                "operation_expired",
                "Catalog activation deadline elapsed.",
            ));
        }
        if self.retired_catalog.is_some() {
            return Err(ApiError::new(
                409,
                "catalog_generation_in_use",
                "Earlier commands still own a retired catalog generation; retry after they finish.",
            ));
        }
        Ok(op)
    }
    pub(super) async fn selection_check(
        &mut self,
        id: Uuid,
        expected: i64,
        starting: bool,
    ) -> ApiResult<Value> {
        let mut op = self.selection_operation(id, expected)?;
        if starting {
            op.status = "running".into();
            op.updated_at = now();
            op.progress = Some(Progress {
                stage: "preparing_catalog".into(),
                completed: 0,
                total: 3,
            });
            self.store
                .operation(op.clone())
                .await
                .map_err(|_| ApiError::unavailable())?;
            self.operations.insert(id, op.clone());
            self.emit("operation", op.target.clone(), json!(op));
        }
        Ok(Value::Null)
    }
    pub(super) async fn selection_commit(
        &mut self,
        id: Uuid,
        expected: i64,
        mut prepared: Box<Prepared>,
    ) -> ApiResult<Value> {
        let mut op = self.selection_operation(id, expected)?;
        if self.inventory.catalog_revision() != prepared.state.revision.to_string() {
            return Err(ApiError::new(
                409,
                "catalog_changed",
                "Catalog selection changed.",
            ));
        }
        self.check_catalog_selection(&prepared.plans, Some(&prepared))?;
        let previous = match &self.selected_catalog {
            Some(point) => point.clone(),
            None => {
                let b = prepared
                    .state
                    .baseline
                    .as_ref()
                    .ok_or_else(ApiError::unavailable)?;
                if b.original_fingerprint != hex::encode(self.catalog.fingerprint()) {
                    return Err(ApiError::new(
                        409,
                        "catalog_changed",
                        "The original catalog changed before its rollback snapshot was selected.",
                    ));
                }
                Point {
                    source: Source::Baseline {
                        generation_id: b.generation_id,
                    },
                    fingerprint: b
                        .content
                        .as_ref()
                        .ok_or_else(ApiError::unavailable)?
                        .fingerprint
                        .clone(),
                }
            }
        };
        let assignments = self
            .inventory
            .resources
            .keys()
            .map(|id| (*id, self.inventory.profile_assignments.get(id).cloned()))
            .collect();
        prepared.state.previous = Some(Previous {
            point: previous,
            assignments,
            identities: self
                .inventory
                .resources
                .iter()
                .filter_map(|(id, r)| {
                    let identities: BTreeMap<_, _> = r
                        .components
                        .iter()
                        .filter(|c| c.id != Uuid::new_v5(id, c.key.as_bytes()))
                        .map(|c| (c.key.clone(), c.id))
                        .collect();
                    (!identities.is_empty()).then_some((*id, identities))
                })
                .collect(),
        });
        let expected_revision = prepared.state.revision;
        prepared.state.revision = expected_revision
            .checked_add(1)
            .filter(|v| *v <= i64::MAX as u64)
            .ok_or_else(ApiError::unavailable)?;
        let mut inventory = self.inventory.clone();
        inventory.catalog_revision = prepared.state.revision.to_string();
        if op.action == "catalog.rollback" {
            for (id, value) in &prepared.assignments {
                if !inventory.resources.contains_key(id) {
                    continue;
                }
                match value {
                    Some(value) => {
                        inventory.profile_assignments.insert(*id, value.clone());
                    }
                    None => {
                        inventory.profile_assignments.remove(id);
                    }
                }
            }
        }
        let mut resources = vec![];
        let mut state_changes = vec![];
        let mut plans = BTreeMap::new();
        for (id, entry) in &prepared.plans.devices {
            let Some(descriptor) = inventory.descriptors.get(id) else {
                continue;
            };
            let old = &self.inventory.resources[id];
            let mut resource = old.clone();
            resource.components =
                self.selection_components(*id, descriptor, entry.plan.as_ref(), &prepared)?;
            resource.profile_id = entry
                .plan
                .as_ref()
                .map_or_else(|| "unresolved".into(), |p| p.profile.id.clone());
            let changed = self.plans.get(id).map(|p| &p.profile)
                != entry.plan.as_ref().map(|p| &p.profile)
                || resource.components != old.components
                || resource.profile_id != old.profile_id;
            if changed {
                resource.revision = old
                    .revision
                    .parse::<u64>()
                    .ok()
                    .and_then(|v| v.checked_add(1))
                    .ok_or_else(ApiError::unavailable)?
                    .to_string();
                for component in &old.components {
                    let prefix = format!("{}/", component.id);
                    let paths: Vec<_> = inventory
                        .state
                        .range(prefix.clone()..)
                        .take_while(|(key, _)| key.starts_with(&prefix))
                        .map(|(key, _)| key.clone())
                        .collect();
                    for path in paths {
                        let previous = inventory.state.remove(&path).unwrap();
                        let property = &path[prefix.len()..];
                        if resource.components.iter().any(|c| {
                            c.id == component.id
                                && c.capabilities
                                    .iter()
                                    .any(|cap| cap["properties"].get(property).is_some())
                        }) {
                            let observation = Observation {
                                value: Value::Null,
                                quality: "unknown".into(),
                                observed_at: None,
                                source: "catalog_activation".into(),
                                revision: previous
                                    .revision
                                    .checked_add(1)
                                    .ok_or_else(ApiError::unavailable)?,
                                stale: true,
                            };
                            inventory.state.insert(path.clone(), observation.clone());
                            state_changes.push((component.id, *id, path, observation));
                        }
                    }
                }
                inventory.resources.insert(*id, resource.clone());
                resources.push(resource);
            }
            if let Some(plan) = &entry.plan {
                plans.insert(*id, plan.clone());
            }
        }
        let owned = self
            .operations
            .values()
            .filter(|o| o.active() && o.operation_id != id)
            .map(|o| o.operation_id)
            .collect::<std::collections::BTreeSet<_>>();
        op.status = "succeeded".into();
        op.updated_at = now();
        op.result = Some(prepared.state.public());
        op.progress = Some(Progress {
            stage: "activated".into(),
            completed: 3,
            total: 3,
        });
        op.evidence
            .push(json!({"kind":"durable_local_commit","source":"catalog","at":op.updated_at}));
        let result = self
            .store
            .catalog_selection(Request::Commit {
                expected: expected_revision,
                state: Box::new(prepared.state.clone()),
                inventory: Box::new(inventory.clone()),
                operation: Box::new(op.clone()),
                installed: prepared.installed.clone(),
            })
            .await?;
        crate::fault::point("catalog.committed");
        if !owned.is_empty() {
            self.retired_catalog = Some(Retired {
                operations: owned,
                plans: std::mem::take(&mut self.plans),
                components: self
                    .inventory
                    .resources
                    .iter()
                    .map(|(id, r)| (*id, r.components.iter().map(|c| c.id).collect()))
                    .collect(),
                fingerprint: hex::encode(self.catalog.fingerprint()),
            });
        }
        self.inventory = inventory;
        self.plans = plans;
        self.catalog = prepared.plans.catalog.clone();
        self.selected_catalog = prepared.state.active.clone();
        self.catalog_trust = prepared.state.trust().into();
        self.dirty = false;
        self.dirty_observations.clear();
        self.operations.insert(id, op.clone());
        self.configuration_work = None;
        for resource in resources {
            self.emit(
                "resource.upsert",
                Target {
                    kind: "resource".into(),
                    id: resource.id.to_string(),
                },
                json!(resource),
            );
        }
        for (component, resource, path, observation) in state_changes {
            self.emit_owned(
                "state",
                Target {
                    kind: "component".into(),
                    id: component.to_string(),
                },
                json!({"changes":[{"path":path,"observation":observation}]}),
                Some(resource),
            );
        }
        self.emit(
            "catalog",
            Target {
                kind: "service".into(),
                id: "daemon".into(),
            },
            result.clone(),
        );
        self.emit("operation", op.target.clone(), json!(op));
        Ok(result)
    }
    pub(super) fn release_catalog_operation(&mut self, id: Uuid) {
        if let Some(retired) = &mut self.retired_catalog {
            retired.operations.remove(&id);
            if retired.operations.is_empty() {
                self.retired_catalog = None;
            }
        }
    }
    pub(super) fn retired_observation(
        &self,
        id: Uuid,
        network: Uuid,
        report: &radio::Report,
    ) -> Option<(String, Observation)> {
        let retired = self
            .retired_catalog
            .as_ref()
            .filter(|r| r.operations.contains(&id))?;
        let resource = self.radio_index.get(&(network, report.ieee.clone()))?;
        let plan = retired.plans.get(resource)?;
        let (key, property, value) = plan.decode(report)?;
        let index = plan.profile.components.iter().position(|c| c.key == key)?;
        let component = retired.components.get(resource)?.get(index)?;
        Some((
            format!("{component}/{property}"),
            Observation {
                quality: if value.is_null() { "unknown" } else { "known" }.into(),
                value,
                observed_at: Some(crate::model::Stamp::now()),
                source: "zigbee.command_response".into(),
                revision: 0,
                stale: false,
            },
        ))
    }
    pub(super) fn retired_fingerprint(&self, id: Uuid) -> Option<&str> {
        self.retired_catalog
            .as_ref()
            .filter(|r| r.operations.contains(&id))
            .map(|r| r.fingerprint.as_str())
    }
}
