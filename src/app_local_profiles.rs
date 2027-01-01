//! Installing and removing local profiles, and the device reinterpretation they share with
//! explicit profile assignment.
use super::*;
use crate::local_profiles::{self as local, Set};
use crate::storage::local_profiles::Record;

impl Actor {
    /// Apply a device's new interpretation to `inventory`: components, profile ID, revision
    /// and observations. Refuses a change to components that groups, bindings, scenes or
    /// pending operations use. Returns the changed resource and the observation changes to
    /// publish after the commit.
    pub(super) fn reinterpret(
        &self,
        inventory: &mut Inventory,
        id: Uuid,
        plan: Option<&Plan>,
        source: &'static str,
    ) -> ApiResult<(Resource, Vec<Value>)> {
        let resource = self
            .inventory
            .resources
            .get(&id)
            .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
        let descriptor =
            self.inventory.descriptors.get(&id).ok_or_else(|| {
                ApiError::new(409, "interview_required", "device interview required")
            })?;
        let mut changed = resource.clone();
        changed.components = profile_components(id, descriptor, plan, &resource.components);
        changed.profile_id = plan.map_or_else(|| "unresolved".into(), |p| p.profile.id.clone());
        let changed_ids = resource
            .components
            .iter()
            .filter(|old| !changed.components.iter().any(|new| new == *old))
            .map(|c| c.id)
            .collect::<std::collections::BTreeSet<_>>();
        if self.component_dependencies(&changed_ids) {
            return Err(ApiError::new(
                409,
                "profile_dependency_conflict",
                "profile changes a component used by a group, binding or scene; reconcile those records first",
            ));
        }
        let resource_target = id.to_string();
        if self.operations.values().any(|o| {
            o.active()
                && (o.target.id == resource_target
                    || o.target
                        .id
                        .parse::<Uuid>()
                        .is_ok_and(|v| resource.components.iter().any(|c| c.id == v)))
        }) {
            return Err(ApiError::new(
                409,
                "profile_operation_conflict",
                "a pending operation uses this device",
            ));
        }
        changed.revision = (changed.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        let component_ids = resource
            .components
            .iter()
            .map(|c| c.id.to_string())
            .collect::<std::collections::BTreeSet<_>>();
        // A different interpretation cannot retain observations decoded by the previous plan.
        let removed_paths = inventory
            .state
            .keys()
            .filter(|path| {
                path.split_once('/')
                    .is_some_and(|(c, _)| component_ids.contains(c))
            })
            .cloned()
            .collect::<Vec<_>>();
        let mut state_changes = vec![];
        for path in &removed_paths {
            let previous = inventory
                .state
                .remove(path)
                .expect("path was read from the state");
            if path.split_once('/').is_some_and(|(component, _)| {
                changed
                    .components
                    .iter()
                    .any(|c| c.id.to_string() == component)
            }) {
                let observation = Observation {
                    value: Value::Null,
                    quality: "unknown".into(),
                    observed_at: None,
                    source: source.into(),
                    revision: previous.revision + 1,
                    stale: true,
                };
                state_changes.push(json!({"path":path,"observation":observation}));
                inventory.state.insert(path.clone(), observation);
            }
        }
        inventory.resources.insert(id, changed.clone());
        Ok((changed, state_changes))
    }
    /// Publish one device's reinterpretation after its commit.
    pub(super) fn publish_reinterpretation(
        &mut self,
        changed: &Resource,
        state_changes: Vec<Value>,
    ) {
        self.emit(
            "resource.upsert",
            Target {
                kind: "resource".into(),
                id: changed.id.to_string(),
            },
            json!(changed),
        );
        for change in state_changes {
            let Some((component, _)) = change["path"].as_str().and_then(|p| p.split_once('/'))
            else {
                continue;
            };
            let component = component.to_owned();
            self.emit(
                "state",
                Target {
                    kind: "component".into(),
                    id: component,
                },
                json!({"changes":[change]}),
            );
        }
    }
    /// The plan budget with several devices' plans replaced.
    fn replaced_plan_budget(&self, replaced: &BTreeMap<Uuid, Option<Plan>>) -> ApiResult<()> {
        let limit = 16 * 1024 * 1024;
        let mut owned = self.catalog.owned_bytes()
            + self.local_profiles.catalog.owned_bytes()
            + 64 * 1024
            + (self.plans.len() + replaced.len()) * 96;
        let mut seen = std::collections::BTreeSet::new();
        for plan in self
            .plans
            .iter()
            .filter(|(id, _)| !replaced.contains_key(id))
            .map(|(_, p)| p)
            .chain(replaced.values().flatten())
        {
            if seen.insert(plan.allocation_identity()) {
                owned = owned.saturating_add(plan.owned_bytes());
            }
        }
        if owned > limit {
            return Err(ApiError::new(
                422,
                "resource_limit",
                "active profile working set exceeds budget",
            ));
        }
        Ok(())
    }
    /// `profile.local.install` and `profile.local.remove` on the daemon service.
    pub(super) async fn local_profile_change(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
    ) -> ApiResult<Value> {
        if request.target.kind != "service" || request.target.id != "daemon" {
            return Err(ApiError::invalid(
                "local profiles are managed on the daemon service",
            ));
        }
        let expected = request.expected_revision.as_ref().ok_or_else(|| {
            ApiError::new(
                428,
                "revision_required",
                "local profile changes require expected_revision",
            )
        })?;
        if expected != &self.local_profiles.revision() {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "local profiles changed",
            ));
        }
        let arguments = request
            .arguments
            .as_object()
            .ok_or_else(|| ApiError::invalid("arguments must be an object"))?;
        enum Change {
            Put(Box<Record>),
            Delete(String),
            Unchanged,
        }
        let (next, change, profile_id, version, models) = match request.action.as_str() {
            "profile.local.install" => {
                let source = arguments
                    .get("source")
                    .and_then(Value::as_str)
                    .filter(|_| arguments.len() == 1)
                    .ok_or_else(|| ApiError::invalid("profile.local.install takes only source"))?;
                let profile = local::parse(source).map_err(invalid_profile)?;
                let sha256 = local::digest(source);
                let existing = self.local_profiles.get(&profile.id);
                if existing.is_some_and(|e| e.sha256 == sha256 && e.error.is_none()) {
                    let (id, version) = (profile.id.clone(), profile.version.clone());
                    (
                        self.local_profiles.clone(),
                        Change::Unchanged,
                        id,
                        version,
                        std::collections::BTreeSet::new(),
                    )
                } else {
                    if existing.is_some_and(|e| e.version == profile.version) {
                        return Err(ApiError::new(
                            409,
                            "profile_version_exists",
                            "this profile version is installed with other source; raise the version",
                        ));
                    }
                    if existing.is_none()
                        && self.local_profiles.installed.len() >= crate::profiles::LOCAL_LIMIT
                    {
                        return Err(ApiError::new(
                            422,
                            "local_profile_limit",
                            "the gateway holds the most local profiles it can; remove one first",
                        ));
                    }
                    let mut models = profile
                        .matches
                        .iter()
                        .filter_map(|m| m.model.clone())
                        .collect::<std::collections::BTreeSet<_>>();
                    models.extend(self.local_models(&profile.id));
                    let record = Record {
                        id: profile.id.clone(),
                        version: profile.version.clone(),
                        sha256,
                        installed_at: now(),
                        installed_by: principal.into(),
                        source: source.into(),
                    };
                    let (id, version) = (profile.id.clone(), profile.version.clone());
                    let next = self
                        .local_profiles
                        .with(&record, profile)
                        .map_err(invalid_profile)?;
                    (next, Change::Put(Box::new(record)), id, version, models)
                }
            }
            "profile.local.remove" => {
                let id = arguments
                    .get("profile_id")
                    .and_then(Value::as_str)
                    .filter(|_| arguments.len() == 1)
                    .ok_or_else(|| {
                        ApiError::invalid("profile.local.remove takes only profile_id")
                    })?;
                let installed = self.local_profiles.get(id).ok_or_else(|| {
                    ApiError::new(404, "not_found", "local profile not installed")
                })?;
                let assigned = self
                    .inventory
                    .profile_assignments
                    .values()
                    .filter(|p| p.as_str() == id)
                    .count();
                if assigned > 0 {
                    return Err(ApiError::new(
                        409,
                        "profile_in_use",
                        format!(
                            "{assigned} device(s) are assigned to this profile; clear their assignment first"
                        ),
                    ));
                }
                let version = installed.version.clone();
                let models = self.local_models(id);
                let next = self
                    .local_profiles
                    .without(id)
                    .map_err(|e| ApiError::new(500, "internal", e.to_string()))?;
                (
                    next,
                    Change::Delete(id.to_owned()),
                    id.to_owned(),
                    version,
                    models,
                )
            }
            _ => return Err(ApiError::invalid("unknown local profile action")),
        };
        // Devices whose interpretation can change: those using or assigned to the profile, and
        // those whose model a matcher of the old or new version names.
        let candidates = self
            .inventory
            .resources
            .values()
            .filter(|r| self.inventory.descriptors.contains_key(&r.id))
            .filter(|r| {
                r.profile_id == profile_id
                    || self.inventory.profile_assignments.get(&r.id) == Some(&profile_id)
                    || self
                        .inventory
                        .descriptors
                        .get(&r.id)
                        .is_some_and(|d| models.contains(d.model.trim_end_matches('\0')))
            })
            .map(|r| r.id)
            .collect::<Vec<_>>();
        let mut replaced = BTreeMap::new();
        for id in candidates {
            let descriptor = self.inventory.descriptors[&id].clone();
            let assignment = self.inventory.profile_assignments.get(&id).cloned();
            let plan = self
                .catalog
                .prepare_device(&next.catalog, &descriptor, assignment.as_deref())
                .await
                .unwrap_or(None);
            let current = self.plans.get(&id);
            let same = match (current, &plan) {
                (Some(a), Some(b)) => a.allocation_identity() == b.allocation_identity(),
                (None, None) => true,
                _ => false,
            };
            if !same {
                replaced.insert(id, plan);
            }
        }
        self.replaced_plan_budget(&replaced)?;
        let mut inventory = self.inventory.clone();
        let mut published = vec![];
        for (id, plan) in &replaced {
            published.push(self.reinterpret(
                &mut inventory,
                *id,
                plan.as_ref(),
                "local_profile",
            )?);
        }
        let created = now();
        let changed = replaced.keys().map(Uuid::to_string).collect::<Vec<_>>();
        let operation = Operation {
            progress: None,
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action.clone(),
            status: "succeeded".into(),
            created_at: created.clone(),
            updated_at: created.clone(),
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            evidence: vec![
                json!({"kind":"durable_local_commit","at":created,"source":"local_profiles"}),
            ],
            outcomes: vec![],
            result: Some(json!({"profile_id":profile_id,"version":version,"changed":changed})),
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        let extra: crate::storage::Extra = match change {
            Change::Put(record) => {
                Box::new(move |conn| crate::storage::local_profiles::put(conn, &record))
            }
            Change::Delete(id) => {
                Box::new(move |conn| crate::storage::local_profiles::delete(conn, &id))
            }
            Change::Unchanged => Box::new(|_| Ok(())),
        };
        let inventory = self
            .store
            .commit_inventory_with(vec![operation.clone()], inventory, extra)
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.inventory = inventory;
        self.local_profiles = next;
        for (id, plan) in replaced {
            match plan {
                Some(plan) => {
                    self.plans.insert(id, plan);
                    self.queue_device_setup(id, false);
                }
                None => {
                    self.plans.remove(&id);
                }
            }
        }
        for (resource, state_changes) in published {
            self.publish_reinterpretation(&resource, state_changes);
        }
        self.operations
            .insert(operation.operation_id, operation.clone());
        self.emit("operation", request.target, json!(operation));
        Ok(accepted(&operation))
    }
    /// The models an installed local profile's matchers name.
    fn local_models(&self, id: &str) -> std::collections::BTreeSet<String> {
        self.local_profiles
            .profile(id)
            .into_iter()
            .flat_map(|p| p.matches.iter().filter_map(|m| m.model.clone()))
            .collect()
    }
    /// `GET /api/v1/local-profiles` and `/api/v1/local-profiles/{id}`.
    pub(super) async fn local_profiles_query(
        &self,
        policy: &crate::permissions::Policy,
        id: Option<&str>,
    ) -> ApiResult<Value> {
        let devices = |profile: &str| {
            self.inventory
                .resources
                .values()
                .filter(|r| r.profile_id == profile && policy.resource(r))
                .map(|r| r.id)
                .collect::<Vec<_>>()
        };
        let Some(id) = id else {
            return Ok(json!({
                "revision": self.local_profiles.revision(),
                "limits": {"profiles": crate::profiles::LOCAL_LIMIT, "source_bytes": local::SOURCE_BYTES},
                "profiles": self.local_profiles.installed.iter()
                    .map(|p| self.local_profiles.json(p, &devices(&p.id)))
                    .collect::<Vec<_>>(),
            }));
        };
        let installed = self
            .local_profiles
            .get(id)
            .ok_or_else(|| ApiError::new(404, "not_found", "local profile not installed"))?;
        let record = self
            .store
            .local_profile(id.to_owned())
            .await
            .map_err(|_| ApiError::unavailable())?
            .ok_or_else(|| ApiError::new(404, "not_found", "local profile not installed"))?;
        let mut value = self.local_profiles.json(installed, &devices(id));
        value["source"] = json!(record.source);
        value["revision"] = json!(self.local_profiles.revision());
        Ok(value)
    }
    /// `POST /api/v1/local-profiles/validate`: read-only validation of profile source and the
    /// devices it would apply to.
    pub(super) async fn validate_local_profile(
        &self,
        policy: &crate::permissions::Policy,
        source: &str,
    ) -> ApiResult<Value> {
        let profile = match local::parse(source) {
            Ok(profile) => profile,
            Err(error) => {
                let message = error.to_string();
                return Ok(
                    json!({"valid":false,"errors":[{"message":message,"path":local::error_path(&message)}],"profile":null,"devices":[]}),
                );
            }
        };
        let record = Record {
            id: profile.id.clone(),
            version: profile.version.clone(),
            sha256: local::digest(source),
            installed_at: now(),
            installed_by: "validation".into(),
            source: String::new(),
        };
        let summary = json!({"id":profile.id,"version":profile.version,"vendor":profile.vendor,"model":profile.model,
            "components":profile.components.iter().map(|c| &c.key).collect::<Vec<_>>(),
            "datapoints":profile.datapoints.len(),"attributes":profile.attributes.len(),"same_as":profile.same_as});
        let models = profile
            .matches
            .iter()
            .filter_map(|m| m.model.clone())
            .collect::<std::collections::BTreeSet<_>>();
        let candidate = match self.local_profiles.with(&record, profile.clone()) {
            Ok(set) => set,
            Err(error) => {
                let message = error.to_string();
                return Ok(
                    json!({"valid":false,"errors":[{"message":message,"path":null}],"profile":summary,"devices":[]}),
                );
            }
        };
        let only = Set::default()
            .with(&record, profile.clone())
            .map_err(|e| ApiError::new(500, "internal", e.to_string()))?;
        let mut devices = vec![];
        for r in self
            .inventory
            .resources
            .values()
            .filter(|r| policy.resource(r))
        {
            let Some(descriptor) = self.inventory.descriptors.get(&r.id) else {
                continue;
            };
            if !models.contains(descriptor.model.trim_end_matches('\0')) {
                continue;
            }
            let assigned = self.inventory.profile_assignments.get(&r.id);
            let effect = if assigned == Some(&profile.id) {
                "assigned"
            } else {
                // The profile would be the device's automatic interpretation, or one it can
                // only be assigned while a catalog profile keeps the device.
                let automatic = self
                    .catalog
                    .prepare_device(&candidate.catalog, descriptor, None)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|plan| plan.profile.id == profile.id);
                if automatic && assigned.is_none() {
                    "automatic"
                } else if self
                    .catalog
                    .prepare_device(&only.catalog, descriptor, Some(&profile.id))
                    .await
                    .is_ok()
                {
                    "assignable"
                } else {
                    continue;
                }
            };
            devices.push(json!({"resource_id":r.id,"name":r.name,"effect":effect}));
            if devices.len() == 256 {
                break;
            }
        }
        Ok(json!({"valid":true,"errors":[],"profile":summary,"devices":devices}))
    }
}
/// A refused profile; schema messages already name the instance path.
fn invalid_profile(error: anyhow::Error) -> ApiError {
    ApiError::new(422, "invalid_profile", error.to_string())
}
