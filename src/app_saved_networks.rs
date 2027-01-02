//! Saved networks in the actor. A loaded network that has been stopped and idle for a while
//! moves to its stored row (`saved_networks`); a request that needs it loads it back first.
//! Saving and loading run only while the configuration executor is idle, so they never change
//! the configuration revision under executor work, and they write in an order that leaves the
//! network in both the file and its row if interrupted, which startup resolves by loading it.
use super::*;
use crate::{
    config::NetworkConfig,
    saved_networks::{self as saved, Definition},
    storage::saved::{Fields, Reply, Request, Row},
};
use anyhow::Context;
use std::collections::BTreeSet;
use std::time::Duration as Wait;
use tokio::time::Instant as Deadline;

/// A Start of a saved network waiting for the configuration executor, within its deadline.
pub(super) struct PendingLoad {
    operation: Uuid,
    deadline: Deadline,
}
/// One read of saved records at a time across the gateway: a read parses at most every saved
/// device once, so this bounds what parsed records hold in memory outside the request budget.
pub(crate) static SAVED_READS: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(1));
/// Changes to saved networks' stored records: saves, loads and devices marked as left there.
/// A read made outside the actor is used only if this did not change since it began. Shared by
/// every gateway in the process, so another one's change can only cause an extra read.
pub(crate) static STORED_CHANGES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
fn stored_changed() {
    STORED_CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}
/// Saved networks' records read and parsed before a request reaches the actor, with the
/// stored-record change count the read began at.
pub struct Prefetched {
    pub generation: u64,
    pub parts: Vec<(Uuid, Inventory)>,
}
/// Whether a snapshot filter shows devices, groups, bindings or scenes of saved networks.
pub(crate) fn wants_records(filter: &crate::stream_filter::Filter) -> bool {
    filter.resources.is_empty()
        && filter.components.is_empty()
        && ["resource", "group", "binding", "scene"]
            .iter()
            .any(|kind| filter.inventory_kind(kind))
}
impl App {
    /// Read and parse saved networks' records outside the actor, holding the one read slot
    /// until the returned permit is dropped.
    pub(crate) async fn prefetch_saved(
        &self,
        fields: Fields,
    ) -> ApiResult<(tokio::sync::SemaphorePermit<'static>, Prefetched)> {
        let permit = SAVED_READS
            .acquire()
            .await
            .map_err(|_| ApiError::unavailable())?;
        let generation = STORED_CHANGES.load(std::sync::atomic::Ordering::SeqCst);
        let parts = match self
            .artifacts
            .store
            .saved(Request::Parts(fields))
            .await
            .map_err(reply_error)?
        {
            Reply::Parts(parts) => parts,
            _ => return Err(ApiError::unavailable()),
        };
        Ok((permit, Prefetched { generation, parts }))
    }
}
/// What a stream snapshot shows of saved networks: their records as lists show them, and the
/// devices, groups, bindings and scenes they own.
#[derive(Default)]
pub(super) struct SavedSnapshot {
    pub networks: Vec<Network>,
    pub parts: Vec<Inventory>,
}
/// How one configuration revision changed which networks the file holds.
#[derive(Clone, Copy)]
pub(super) struct Membership {
    revision: i64,
    network: Uuid,
    loaded: bool,
}
/// Membership revisions kept for rebasing settings drafts; older drafts must reload.
const MEMBERSHIPS: usize = 64;
/// Load a saved network without starting it, to change its settings; it is saved again after
/// it has been stopped and idle for a while.
pub(super) const LOAD: &str = "network.load";

fn busy() -> ApiError {
    ApiError::new(
        409,
        "network_saved_busy",
        "This network is saved on disk and loads when the current coordinator task finishes. Try again shortly.",
    )
}
fn reply_error(error: anyhow::Error) -> ApiError {
    tracing::warn!(%error, "saved network storage failed");
    ApiError::unavailable()
}
async fn write_file(source: std::path::PathBuf, config: &Config) -> anyhow::Result<()> {
    let document = toml::to_string(config)?;
    tokio::task::spawn_blocking(move || crate::configuration_file::replace(&source, &document))
        .await?
}

impl Actor {
    /// Networks that are running, starting or set to run, plus Starts waiting to load.
    pub(super) fn running_networks(&self) -> usize {
        self.inventory
            .networks
            .values()
            .filter(|n| n.desired_state == "running" || self.radios.contains_key(&n.id))
            .count()
            + self.pending_loads.len()
    }
    /// Devices registered across every network, loaded or saved.
    pub(super) fn registered_devices(&self) -> usize {
        self.inventory.resources.len() + self.saved_devices
    }
    /// Devices every saved network holds, from their stored counts.
    pub(super) async fn saved_device_count(&self) -> anyhow::Result<usize> {
        if self.source.is_none() {
            return Ok(0);
        }
        let Reply::Records(records) = self.store.saved(Request::Records).await? else {
            anyhow::bail!("unexpected saved network reply");
        };
        Ok(records.iter().map(|(_, devices)| devices).sum())
    }
    fn executor_idle(&self) -> bool {
        self.configuration_work.is_none()
            && self.configuration_pending.is_none()
            && self.backup_network.is_none()
    }
    /// A loaded network may be saved: stopped by choice, not set to start with the gateway,
    /// and holding no session, transition, capture, recovery, backup-radio, firmware or
    /// battery work, nor any active operation on it or its devices (a device setup step in
    /// flight is one).
    /// Waiting setup jobs are not work: they wait for the network to run and are queued
    /// again from the devices' plans once it does.
    pub(super) fn save_ready(&self, network: Uuid) -> bool {
        let Some(n) = self.inventory.networks.get(&network) else {
            return false;
        };
        let devices = |id: &Uuid| {
            self.inventory
                .resources
                .get(id)
                .is_some_and(|r| r.network_id == network)
        };
        self.source.is_some()
            && self.executor_idle()
            && self
                .config
                .networks
                .iter()
                .any(|c| c.id == network && !c.autostart)
            && n.state == "stopped"
            && n.desired_state == "stopped"
            && n.lifecycle_operation.is_none()
            && !self.radios.contains_key(&network)
            && !self.network_transitions.contains_key(&network)
            && !self.automatic_starts.contains_key(&network)
            && !self.start_lanes.contains_key(&network)
            && !self.follow_up_active(network)
            && !self.capture_holds(network)
            && !self.pending_loads.contains_key(&network)
            && !self.restores.contains_key(&network)
            && !self.creations.contains_key(&network)
            && !self.reconnects.contains_key(&network)
            && self.switching.is_none()
            && !self.switch_queue.contains_key(&network)
            && !self.probes.contains_key(&network)
            && self.probing.is_none()
            && self.automatic_backup.is_none()
            && !self.ota_jobs.contains_key(&network)
            && self.ota_check.is_none()
            && !self.battery_pending.iter().any(|p| devices(&p.resource))
            && !self.replacing.values().any(devices)
            && !self
                .operations
                .values()
                .any(|op| op.active() && self.operation_network(op) == Some(network))
    }
    /// Save every loaded network that has been stopped and idle for the whole delay, also
    /// after startup (once startup recovery and automatic starts are decided).
    /// Readiness is checked at most once a second, so a busy actor does not repeat it for
    /// every message; a skipped check wakes the actor again when that second ends.
    pub(super) async fn drive_saving(&mut self) {
        if self.source.is_none() || !self.save_stopped || self.stopping.borrow().is_some() {
            return;
        }
        // Only stopped networks that do not start with the gateway are ever saved.
        if self.config.networks.iter().all(|c| c.autostart) {
            self.saving.clear();
            self.saving_recheck = None;
            return;
        }
        let now = Deadline::now();
        if let Some(at) = self.saving_checked
            && now < at + Wait::from_secs(1)
            && self.saving.values().all(|due| *due > now)
        {
            self.saving_recheck = Some(at + Wait::from_secs(1));
            return;
        }
        self.saving_checked = Some(now);
        self.saving_recheck = None;
        let candidates = self
            .config
            .networks
            .iter()
            .filter(|c| !c.autostart)
            .map(|c| c.id)
            .collect::<Vec<_>>();
        self.saving.retain(|id, _| candidates.contains(id));
        for network in candidates {
            if !self.save_ready(network) {
                self.saving.remove(&network);
                continue;
            }
            let due = *self.saving.entry(network).or_insert(now + saved::delay());
            if due > now {
                continue;
            }
            match self.save_network(network).await {
                Ok(()) => {
                    self.saving.remove(&network);
                }
                Err(error) => {
                    tracing::warn!(%network, error = %format!("{error:#}"), "stopped network stays loaded; saving it to disk failed");
                    self.saving.insert(network, now + Wait::from_secs(60));
                }
            }
        }
    }
    pub(super) fn saving_deadline(&self) -> Option<Deadline> {
        self.saving
            .values()
            .copied()
            .chain(self.saving_recheck)
            .min()
    }
    fn record_membership(&mut self, revision: i64, network: Uuid, loaded: bool) {
        if self.memberships.len() >= MEMBERSHIPS {
            self.memberships.pop_front();
        }
        self.memberships.push_back(Membership {
            revision,
            network,
            loaded,
        });
        self.membership.send_modify(|generation| *generation += 1);
        stored_changed();
    }
    /// Move a stopped, idle network to its stored row. Storage commits first (the inventory
    /// without its entries, its row and the configuration record without it, together);
    /// then the configuration file follows.
    async fn save_network(&mut self, network: Uuid) -> anyhow::Result<()> {
        let source = self.source.clone().context("no configuration file")?;
        let Reply::Count(count) = self.store.saved(Request::Count).await? else {
            anyhow::bail!("unexpected saved network reply");
        };
        anyhow::ensure!(count < saved::LIMIT, "saved network limit reached");
        let definition = Definition {
            network: self
                .config
                .networks
                .iter()
                .find(|c| c.id == network)
                .cloned()
                .context("network is not configured")?,
            mqtt_base_topic: self.config.mqtt.base_topics.get(&network).cloned(),
        };
        let candidate = crate::network_configuration::without(&self.config, network)
            .map_err(|issue| anyhow::anyhow!(issue.message))?;
        let mut inventory = self.inventory.clone();
        let (part, ids) = saved::split(&mut inventory, network);
        let record = part
            .networks
            .get(&network)
            .cloned()
            .context("network record missing")?;
        let devices = part.resources.len();
        let row = Row::new(&record, &definition, &part)?;
        let document = toml::to_string(&candidate)?;
        let fingerprint = crate::configuration::fingerprint(&candidate);
        self.inventory = self
            .store
            .commit_inventory_with(
                vec![],
                inventory,
                crate::storage::saved::save(row, document, fingerprint),
            )
            .await?;
        if let Err(error) = write_file(source, &candidate).await {
            // Put the records back so memory, storage and the file agree again.
            let mut inventory = self.inventory.clone();
            saved::merge(&mut inventory, part, network)?;
            let document = toml::to_string(&self.config)?;
            let fingerprint = crate::configuration::fingerprint(&self.config);
            self.inventory = self
                .store
                .commit_inventory_with(
                    vec![],
                    inventory,
                    crate::storage::saved::load(network, Some((document, fingerprint))),
                )
                .await?;
            return Err(error.context("configuration file could not be written"));
        }
        let revision = self.store.configuration(&candidate).await;
        self.config = candidate;
        // A saved network's statistics go with its devices.
        self.traffic_configure();
        match revision {
            Ok(revision) => self.configuration_revision = revision,
            Err(error) => {
                tracing::error!(%error, "configuration revision of a saved network was not recorded")
            }
        }
        self.record_membership(self.configuration_revision, network, false);
        self.saved_devices += devices;
        self.forget_saved(network, &ids);
        // Only the network record changes: its devices, groups, bindings and scenes stay as
        // clients last received them, now read from storage. A connector session ends on it.
        self.emit(
            "network",
            network_runtime::target(network),
            json!(saved::listed(record, devices)),
        );
        self.emit_configuration();
        tracing::info!(%network, devices, "stopped network saved to disk");
        // Its records are freed; give the allocator's free pages back to the system.
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        // SAFETY: malloc_trim has no preconditions; it only releases unused allocator pages.
        drop(tokio::task::spawn_blocking(|| unsafe {
            libc::malloc_trim(0)
        }));
        Ok(())
    }
    fn emit_configuration(&mut self) {
        let revision = self.configuration_revision.to_string();
        let fingerprint = crate::configuration::fingerprint(&self.config);
        self.emit(
            "configuration",
            Target {
                kind: "service".into(),
                id: "daemon".into(),
            },
            json!({"revision":revision,"fingerprint":fingerprint}),
        );
    }
    /// Drop what memory still holds for a saved network's devices.
    fn forget_saved(&mut self, network: Uuid, ids: &BTreeSet<Uuid>) {
        // Closing counters bound only the checkpoint of the Stop that read them, which has
        // finished (no transition); the next start would clear them anyway.
        self.closing_counters.remove(&network);
        self.topology_sessions.remove(&network);
        self.ready_since.remove(&network);
        self.reconnect_switches.remove(&network);
        self.fast_poll.remove(&network);
        self.backup_refresh.remove(&network);
        self.radio_index.retain(|(n, _), _| *n != network);
        self.plans.retain(|id, _| !ids.contains(id));
        self.device_setup.retain(|id, _| !ids.contains(id));
        self.arrow_holds.retain(|id, _| !ids.contains(id));
        self.arrow_released.retain(|id, _| !ids.contains(id));
        self.recent_presses.retain(|id| !ids.contains(id));
        self.last_actions.retain(|id, _| !ids.contains(id));
        self.interview_addresses.retain(|id, _| !ids.contains(id));
        self.interview_outcomes.retain(|id, _| !ids.contains(id));
        self.reset_interviews.retain(|id| !ids.contains(id));
        self.ota_identities.send_if_modified(|known| {
            let before = known.len();
            known.retain(|id, _| !ids.contains(id));
            known.len() != before
        });
        self.ota_version_reads_forget(ids);
        self.ota_checks.retain(|id, _| !ids.contains(id));
        self.availability_forget(ids);
        for table in self.traffic.values_mut() {
            table.forget(ids);
        }
        self.dirty_observations.retain(|path| {
            path.split_once('/')
                .is_none_or(|(c, _)| !c.parse::<Uuid>().is_ok_and(|id| ids.contains(&id)))
        });
    }
    /// Load a saved network back into memory and the configuration file, stopped. Its
    /// settings are checked against the loaded networks as they are now.
    pub(super) async fn load_network(&mut self, network: Uuid) -> ApiResult<()> {
        if !self.executor_idle() {
            return Err(busy());
        }
        self.load_saved(network).await
    }
    async fn load_saved(&mut self, network: Uuid) -> ApiResult<()> {
        let source = self.source.clone().ok_or_else(ApiError::unavailable)?;
        let Reply::Saved(Some(stored)) = self
            .store
            .saved(Request::Get(network))
            .await
            .map_err(reply_error)?
        else {
            return Err(ApiError::new(404, "not_found", "network not found"));
        };
        let part: Inventory = serde_json::from_str(&stored.part)
            .map_err(|_| reply_error(anyhow::anyhow!("invalid saved network records")))?;
        // Saved devices already count toward the device limit and saved networks toward the
        // network limit, so loading one never exceeds either; these guard stores written by
        // earlier versions, which counted only loaded records.
        let limit = self.config.device_limit();
        if self.inventory.resources.len() + part.resources.len() > limit
            || self.inventory.removed_resources.len() + part.removed_resources.len() > limit
        {
            return Err(ApiError::new(
                409,
                "device_limit",
                format!(
                    "Loading this network would hold more than {limit} devices. Remove devices or networks first."
                ),
            ));
        }
        if self.config.networks.len() >= saved::NETWORK_LIMIT {
            return Err(ApiError::new(
                409,
                "network_limit",
                format!(
                    "The gateway already holds {} networks. Remove a network first.",
                    saved::NETWORK_LIMIT
                ),
            ));
        }
        let mut candidate = self.config.clone();
        candidate.networks.push(stored.definition.network.clone());
        if let Some(topic) = &stored.definition.mqtt_base_topic {
            candidate.mqtt.base_topics.insert(network, topic.clone());
        }
        let candidate = crate::configuration::check(candidate).map_err(|issue| {
            ApiError::new(
                409,
                "network_settings_conflict",
                format!(
                    "This saved network's settings conflict with a loaded network: {}",
                    issue.message
                ),
            )
        })?;
        write_file(source.clone(), &candidate)
            .await
            .map_err(reply_error)?;
        let mut inventory = self.inventory.clone();
        saved::merge(&mut inventory, part, network).map_err(reply_error)?;
        let document = toml::to_string(&candidate).map_err(|_| ApiError::unavailable())?;
        let fingerprint = crate::configuration::fingerprint(&candidate);
        match self
            .store
            .commit_inventory_with(
                vec![],
                inventory,
                crate::storage::saved::load(network, Some((document, fingerprint))),
            )
            .await
        {
            Ok(inventory) => self.inventory = inventory,
            Err(error) => {
                // The row still holds the network; the file goes back to the loaded set.
                if let Err(error) = write_file(source, &self.config).await {
                    tracing::error!(%error, "configuration file still lists a network that stays saved; startup loads it");
                }
                return Err(reply_error(error));
            }
        }
        match self.store.configuration(&candidate).await {
            Ok(revision) => self.configuration_revision = revision,
            Err(error) => {
                tracing::error!(%error, "configuration revision of a loaded network was not recorded")
            }
        }
        self.config = candidate;
        self.traffic_configure();
        self.saved_devices = self.saved_devices.saturating_sub(
            self.inventory
                .resources
                .values()
                .filter(|r| r.network_id == network)
                .count(),
        );
        self.record_membership(self.configuration_revision, network, true);
        self.rebuild_plans(network).await;
        for resource in self
            .inventory
            .resources
            .values()
            .filter(|r| r.network_id == network)
        {
            if let Some(ieee) = resource.external_ids.ieee() {
                self.radio_index
                    .insert((network, ieee.to_string()), resource.id);
            }
        }
        // Groups, bindings, scenes and the network record, then the devices as stored:
        // unavailable and stale until the network runs.
        self.publish_network_operations(network, vec![]);
        for resource in self
            .inventory
            .resources
            .values()
            .filter(|r| r.network_id == network)
            .cloned()
            .collect::<Vec<_>>()
        {
            self.emit(
                "resource.upsert",
                Target {
                    kind: "resource".into(),
                    id: resource.id.to_string(),
                },
                json!(resource),
            );
        }
        self.emit_configuration();
        tracing::info!(%network, "saved network loaded");
        Ok(())
    }
    /// Interpret a network's devices again from their stored descriptions when they have no
    /// profile plan: after a loaded network (saving dropped their plans) and whenever the
    /// coordinator comes online, since radios no longer interview known devices again. Their
    /// settings and setup steps that were waiting continue: the periodic setup scan queues
    /// steps from these plans. A device whose profile no longer resolves or no longer fits
    /// the plan budget waits for its next interview.
    pub(super) async fn rebuild_plans(&mut self, network: Uuid) {
        let devices = self
            .inventory
            .resources
            .values()
            .filter(|r| r.network_id == network && !self.plans.contains_key(&r.id))
            .map(|r| r.id)
            .collect::<Vec<_>>();
        for id in devices {
            let Some(descriptor) = self.inventory.descriptors.get(&id).cloned() else {
                continue;
            };
            let assignment = self.inventory.profile_assignments.get(&id).cloned();
            let catalog = self.catalog.clone();
            let local = self.local_profiles.catalog.clone();
            let plan = tokio::task::spawn_blocking(move || match assignment {
                Some(profile) => catalog
                    .assigned_with(Some(&local), &descriptor, &profile)
                    .ok(),
                None => catalog
                    .resolve_with(Some(&local), &descriptor)
                    .ok()
                    .flatten(),
            })
            .await
            .ok()
            .flatten();
            if let Some(plan) = plan
                && self.plan_budget(id, Some(&plan)).is_ok()
            {
                self.plans.insert(id, plan);
                self.queue_device_setup(id, false);
            }
        }
    }
    /// For a request on a saved network: a copy of the inventory that also holds that
    /// network's record as it was saved, to check the request against. `None` for any other
    /// target, which is checked against the loaded inventory.
    pub(super) async fn saved_inventory(&self, target: &Target) -> ApiResult<Option<Inventory>> {
        let Some(record) = self.saved_target(target).await? else {
            return Ok(None);
        };
        let mut inventory = self.inventory.clone();
        if target.kind == "network" {
            inventory.networks.insert(record.id, record);
            return Ok(Some(inventory));
        }
        // A request on one of its devices is checked against all of its records.
        let Some(part) = self.saved_part(record.id).await? else {
            return Ok(None);
        };
        saved::merge(&mut inventory, part, record.id).map_err(reply_error)?;
        Ok(Some(inventory))
    }
    /// Saved networks a stream snapshot lists, as the principal and filter allow, with the
    /// records each one owns when the filter asks for devices, groups, bindings or scenes.
    /// Those records arrive read and parsed outside the actor; they are read here again only
    /// if a network was saved or loaded since.
    pub(super) async fn saved_for_snapshot(
        &self,
        principal: &str,
        filter: &crate::stream_filter::Filter,
        prefetched: Option<Prefetched>,
    ) -> ApiResult<SavedSnapshot> {
        let policy = self.policy(principal)?;
        if !wants_records(filter) && !filter.includes("network")
            || !filter.resources.is_empty()
            || !filter.components.is_empty()
        {
            return Ok(SavedSnapshot::default());
        }
        let networks = if filter.includes("network") {
            self.saved_records()
                .await?
                .into_iter()
                .filter(|n| policy.network(n.id) && filter.network(n.id))
                .collect()
        } else {
            vec![]
        };
        let parts = if wants_records(filter) {
            self.current_parts(prefetched, Fields::Records)
                .await?
                .into_iter()
                .filter(|(id, _)| policy.network(*id) && filter.network(*id))
                .map(|(_, part)| part)
                .collect()
        } else {
            vec![]
        };
        Ok(SavedSnapshot { networks, parts })
    }
    /// Saved networks' records as of now: the prefetched read when no network was saved or
    /// loaded since it began, otherwise a fresh read. Networks loaded meanwhile are left out.
    pub(super) async fn current_parts(
        &self,
        prefetched: Option<Prefetched>,
        fields: Fields,
    ) -> ApiResult<Vec<(Uuid, Inventory)>> {
        let parts = match prefetched {
            Some(read)
                if read.generation == STORED_CHANGES.load(std::sync::atomic::Ordering::SeqCst) =>
            {
                read.parts
            }
            _ => self.saved_parts(fields).await?,
        };
        Ok(parts
            .into_iter()
            .filter(|(id, _)| !self.inventory.networks.contains_key(id))
            .collect())
    }
    /// The `fields` of every saved network's records, read and parsed on the storage thread.
    pub(super) async fn saved_parts(&self, fields: Fields) -> ApiResult<Vec<(Uuid, Inventory)>> {
        if self.source.is_none() {
            return Ok(vec![]);
        }
        match self
            .store
            .saved(Request::Parts(fields))
            .await
            .map_err(reply_error)?
        {
            Reply::Parts(parts) => Ok(parts),
            _ => Err(ApiError::unavailable()),
        }
    }
    /// `network.load`: the network is loaded by the time this runs (see `submit_inner`).
    pub(super) async fn submit_load(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        let network = request
            .target
            .id
            .parse::<Uuid>()
            .map_err(|_| ApiError::invalid("invalid target ID"))?;
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
        if request
            .expected_revision
            .as_ref()
            .is_some_and(|revision| *revision != n.revision)
        {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "network revision changed",
            ));
        }
        // Loading counts as use: the network is saved again only after the full delay.
        self.saving.remove(&network);
        let at = now();
        let op = Operation {
            progress: Some(Progress {
                stage: "complete".into(),
                completed: 1,
                total: 1,
            }),
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action.clone(),
            status: "succeeded".into(),
            created_at: at.clone(),
            updated_at: at.clone(),
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            evidence: vec![
                json!({"kind":"durable_local_commit","at":at,"source":"saved_networks"}),
            ],
            outcomes: vec![],
            result: Some(
                json!({"network_id":network,"loaded":true,"saved_after_seconds":saved::delay().as_secs()}),
            ),
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .operation(op.clone())
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(accepted(&op))
    }
    /// The saved network a request targets, when it targets a network that is not loaded or
    /// a device record (current or removed) that such a network holds.
    pub(super) async fn saved_target(&self, target: &Target) -> ApiResult<Option<Network>> {
        let Ok(id) = target.id.parse::<Uuid>() else {
            return Ok(None);
        };
        if self.source.is_none() {
            return Ok(None);
        }
        match target.kind.as_str() {
            "network" if !self.inventory.networks.contains_key(&id) => self.saved_record(id).await,
            "resource" if self.inventory.resource_metadata(id).is_none() => {
                match self.saved_owner(id).await? {
                    Some(network) => self.saved_record(network).await,
                    None => Ok(None),
                }
            }
            _ => Ok(None),
        }
    }
    /// The saved network holding a device record, current or removed.
    async fn saved_owner(&self, device: Uuid) -> ApiResult<Option<Uuid>> {
        match self
            .store
            .saved(Request::Owner(device))
            .await
            .map_err(reply_error)?
        {
            Reply::Owner(owner) => Ok(owner),
            _ => Err(ApiError::unavailable()),
        }
    }
    /// One saved network's records, read from storage.
    async fn saved_part(&self, network: Uuid) -> ApiResult<Option<Inventory>> {
        let Reply::Saved(stored) = self
            .store
            .saved(Request::Get(network))
            .await
            .map_err(reply_error)?
        else {
            return Err(ApiError::unavailable());
        };
        stored
            .map(|stored| {
                serde_json::from_str(&stored.part)
                    .map_err(|_| reply_error(anyhow::anyhow!("invalid saved network records")))
            })
            .transpose()
    }
    /// A device record of a saved network, read from storage, as `GET` shows it.
    pub(super) async fn saved_resource(&self, id: Uuid) -> ApiResult<Option<Resource>> {
        if self.source.is_none() || self.inventory.resource_metadata(id).is_some() {
            return Ok(None);
        }
        let Some(network) = self.saved_owner(id).await? else {
            return Ok(None);
        };
        Ok(self
            .saved_part(network)
            .await?
            .and_then(|mut part| part.resources.remove(&id)))
    }
    /// A device with IEEE address `ieee` joined `network`: its current records in saved
    /// networks are marked as left in their stored rows, in one inventory commit, and
    /// published as changed. Joins are rare, so the rows are searched only then.
    pub(super) async fn depart_saved(
        &mut self,
        network: Uuid,
        ieee: &str,
        at: &str,
    ) -> anyhow::Result<()> {
        if self.source.is_none() {
            return Ok(());
        }
        let Reply::Stored(stored) = self.store.saved(Request::Holding(ieee.to_owned())).await?
        else {
            anyhow::bail!("unexpected saved network reply");
        };
        let mut parts = vec![];
        let mut left = vec![];
        for (id, text) in stored {
            if id == network {
                continue;
            }
            let mut part: Inventory =
                serde_json::from_str(&text).context("invalid saved network records")?;
            let changed = saved::depart(&mut part, ieee, at);
            if changed.is_empty() {
                continue;
            }
            saved::check(&part, id)?;
            parts.push((id, serde_json::to_string(&part)?));
            left.extend(changed);
        }
        if parts.is_empty() {
            return Ok(());
        }
        self.inventory = self
            .store
            .commit_inventory_with(
                vec![],
                self.inventory.clone(),
                crate::storage::saved::depart(parts),
            )
            .await?;
        stored_changed();
        for resource in left {
            tracing::info!(network=%resource.network_id, resource=%resource.id, "device joined another network; its record on a saved network left");
            self.emit(
                "resource.upsert",
                Target {
                    kind: "resource".into(),
                    id: resource.id.to_string(),
                },
                json!(resource),
            );
        }
        Ok(())
    }
    /// One saved network's record as lists show it.
    pub(super) async fn saved_record(&self, network: Uuid) -> ApiResult<Option<Network>> {
        match self
            .store
            .saved(Request::Record(network))
            .await
            .map_err(reply_error)?
        {
            Reply::Record(record) => Ok(record.map(|(n, devices)| saved::listed(*n, devices))),
            _ => Err(ApiError::unavailable()),
        }
    }
    /// Every saved network's record as lists show it (at most `saved_networks::LIMIT`).
    pub(super) async fn saved_records(&self) -> ApiResult<Vec<Network>> {
        if self.source.is_none() {
            return Ok(vec![]);
        }
        match self
            .store
            .saved(Request::Records)
            .await
            .map_err(reply_error)?
        {
            Reply::Records(records) => Ok(records
                .into_iter()
                .map(|(n, devices)| saved::listed(n, devices))
                .collect()),
            _ => Err(ApiError::unavailable()),
        }
    }
    pub(super) async fn saved_count(&self) -> usize {
        match self.store.saved(Request::Count).await {
            Ok(Reply::Count(count)) => count,
            _ => 0,
        }
    }
    /// Before a request that needs a saved network, on it or on one of its devices: check the
    /// principal could act on it as if it were loaded, then load it. A Start waits for the
    /// configuration executor instead.
    pub(super) async fn load_for(
        &mut self,
        principal: &str,
        request: &OperationRequest,
        record: Network,
    ) -> ApiResult<()> {
        if request.target.kind != "network" {
            // The device's own revision is checked once its records are loaded.
            let probe = self
                .saved_inventory(&request.target)
                .await?
                .ok_or_else(|| ApiError::new(404, "not_found", "device record not found"))?;
            self.policy(principal)?.operation(&probe, request)?;
            return self.load_network(record.id).await;
        }
        let mut probe = Inventory::default();
        probe.networks.insert(record.id, record.clone());
        self.policy(principal)?.operation(&probe, request)?;
        if request
            .expected_revision
            .as_ref()
            .is_some_and(|revision| *revision != record.revision)
        {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "network revision changed",
            ));
        }
        self.load_network(record.id).await
    }
    /// Start a saved network: accept the operation now and load the network as soon as the
    /// configuration executor is free, within the Start deadline.
    pub(super) async fn submit_saved_start(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        record: Network,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        let mut probe = Inventory::default();
        probe.networks.insert(record.id, record.clone());
        self.policy(principal)?.operation(&probe, &request)?;
        if request.expected_revision.as_ref() != Some(&record.revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "network revision changed",
            ));
        }
        if self.executor_idle() {
            self.load_network(record.id).await?;
            return self
                .submit_network(principal, request, hash, record.id)
                .await;
        }
        let at = now();
        let op = Operation {
            progress: Some(Progress {
                stage: "loading".into(),
                completed: 0,
                total: 1,
            }),
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action.clone(),
            status: "running".into(),
            created_at: at.clone(),
            updated_at: at,
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64)).to_rfc3339(),
            evidence: vec![],
            outcomes: vec![],
            result: None,
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .operation(op.clone())
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.pending_loads.insert(
            record.id,
            PendingLoad {
                operation: op.operation_id,
                deadline: Deadline::now() + Wait::from_millis(request.timeout_ms),
            },
        );
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(accepted(&op))
    }
    pub(super) fn load_deadline(&self) -> Option<Deadline> {
        self.pending_loads.values().map(|p| p.deadline).min()
    }
    /// Load saved networks whose Start was waiting, and start them on the same operation.
    pub(super) async fn drive_loads(&mut self) {
        for network in self.pending_loads.keys().copied().collect::<Vec<_>>() {
            let pending = &self.pending_loads[&network];
            let (id, deadline) = (pending.operation, pending.deadline);
            let expired = Deadline::now() >= pending.deadline;
            if !expired && !self.executor_idle() {
                continue;
            }
            self.pending_loads.remove(&network);
            let Some(op) = self.operations.get(&id).filter(|op| op.active()).cloned() else {
                continue;
            };
            let authorized = self
                .policy(&op.principal_id)
                .is_ok_and(|p| p.require("network.manage").is_ok() && p.network(network));
            let outcome = if expired {
                Err(ApiError::new(
                    409,
                    "network_start_timeout",
                    "The saved network could not load before the Start deadline: another coordinator task kept running.",
                ))
            } else if !authorized {
                Err(crate::credentials::unavailable())
            } else {
                self.load_network(network).await
            };
            let result = match outcome {
                Ok(()) => self.start_loaded(network, op.clone(), deadline).await,
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                let mut op = op;
                op.status = "failed".into();
                op.updated_at = now();
                op.progress = None;
                op.error = Some(json!({"code":error.code,"message":error.message}));
                if self.store.operation(op.clone()).await.is_ok() {
                    self.operations.insert(op.operation_id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                }
            }
        }
    }
    /// Start a just-loaded network on a waiting Start operation.
    async fn start_loaded(
        &mut self,
        network: Uuid,
        mut op: Operation,
        deadline: Deadline,
    ) -> ApiResult<()> {
        if self.network_radio(network).is_none() {
            return Err(ApiError::new(
                409,
                "coordinator_unassigned",
                "Assign a coordinator before starting this network.",
            ));
        }
        op.progress = Some(Progress {
            stage: "opening_transport".into(),
            completed: 0,
            total: 1,
        });
        op.updated_at = now();
        op.evidence.push(
            json!({"kind":"durable_local_commit","at":op.updated_at,"source":"network_runtime"}),
        );
        let mut inventory = self.inventory.clone();
        let n = inventory
            .networks
            .get_mut(&network)
            .ok_or_else(ApiError::unavailable)?;
        n.reconnect_status = None;
        n.desired_state = "running".into();
        n.lifecycle_operation = Some(op.operation_id);
        n.progress = op.progress.clone();
        n.state = "startup".into();
        n.capabilities = None;
        n.diagnostic = None;
        n.error = None;
        n.revision = (n.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        self.inventory = self
            .store
            .commit_inventory(vec![op.clone()], inventory)
            .await
            .map_err(|_| ApiError::unavailable())?;
        self.publish_network_operations(network, vec![op.clone()]);
        self.begin_start(network, op.operation_id, deadline).await
    }
    /// Which loaded or saved network settings would conflict with `candidate`: a radio or
    /// transport two networks share, a radio a saved network uses that the candidate drops,
    /// or MQTT base topics that overlap.
    pub(super) async fn saved_conflicts(
        &self,
        candidate: &Config,
    ) -> ApiResult<Option<crate::configuration::Issue>> {
        if self.source.is_none() {
            return Ok(None);
        }
        let Reply::Definitions(definitions) = self
            .store
            .saved(Request::Definitions)
            .await
            .map_err(reply_error)?
        else {
            return Err(ApiError::unavailable());
        };
        // Networks on disk count toward the network limit. A change that adds no network
        // stays possible on a store written by an earlier version that holds more.
        let held = |config: &Config| {
            config.networks.len()
                + definitions
                    .iter()
                    .filter(|d| config.networks.iter().all(|n| n.id != d.network.id))
                    .count()
        };
        if held(candidate) > saved::NETWORK_LIMIT && held(candidate) > held(&self.config) {
            return Ok(Some(crate::configuration::Issue::new(
                "network_limit",
                "networks",
                &format!(
                    "A gateway holds at most {} networks, running or stopped. Remove a network first.",
                    saved::NETWORK_LIMIT
                ),
            )));
        }
        Ok(conflicts(candidate, &definitions))
    }
    /// Rebase a settings draft made before networks were saved or loaded: keep networks
    /// loaded since that the draft does not list. Networks saved since that the draft still
    /// lists are loaded before the change applies (see [`Self::load_named_networks`]), so no
    /// edit is lost. Fails if anything else changed since, or the draft is older than the
    /// kept membership history.
    pub(super) fn rebase_networks(
        &self,
        base: i64,
        networks: &mut Vec<NetworkConfig>,
    ) -> Result<(), ApiError> {
        if base == self.configuration_revision {
            return Ok(());
        }
        let changes = self
            .memberships
            .iter()
            .filter(|m| m.revision > base)
            .collect::<Vec<_>>();
        let membership_only = base > 0
            && self
                .memberships
                .front()
                .is_some_and(|m| m.revision <= base + 1)
            && changes.len() as i64 == self.configuration_revision - base;
        if !membership_only {
            return Err(ApiError::new(
                409,
                "configuration_changed",
                "Reload the effective configuration before applying this draft.",
            ));
        }
        for change in changes.iter().filter(|c| c.loaded) {
            if !networks.iter().any(|n| n.id == change.network)
                && let Some(current) = self.config.networks.iter().find(|n| n.id == change.network)
            {
                networks.push(current.clone());
            }
        }
        Ok(())
    }
    /// Rebase a configuration request's draft as [`Self::rebase_networks`] does.
    pub(super) fn rebase_request(
        &self,
        base: i64,
        request: &mut OperationRequest,
    ) -> ApiResult<()> {
        match request.action.as_str() {
            "configuration.networks.set" => {
                let mut networks: Vec<NetworkConfig> =
                    serde_json::from_value(request.arguments["settings"]["networks"].clone())
                        .map_err(|_| {
                            ApiError::invalid("invalid network and coordinator settings")
                        })?;
                self.rebase_networks(base, &mut networks)?;
                request.arguments["settings"]["networks"] = json!(networks);
            }
            "configuration.apply" => {
                let document = request.arguments["document"].as_str().unwrap_or_default();
                let mut config = crate::configuration::decode(document)
                    .map_err(|issue| ApiError::new(422, issue.code, issue.message))?;
                self.rebase_networks(base, &mut config.networks)?;
                request.arguments["document"] =
                    json!(toml::to_string(&config).map_err(|_| ApiError::unavailable())?);
            }
            // Single-network and connector edits apply to the configuration in effect.
            _ => self.rebase_networks(base, &mut vec![])?,
        }
        Ok(())
    }
    /// Load the saved networks a configuration request names, so the change applies to their
    /// stored settings and records instead of creating new networks.
    pub(super) async fn load_named_networks(
        &mut self,
        request: &OperationRequest,
    ) -> ApiResult<()> {
        if self.source.is_none() {
            return Ok(());
        }
        let ids: Vec<Uuid> = match request.action.as_str() {
            "configuration.network.set" => request.arguments["network"]["id"]
                .as_str()
                .and_then(|v| v.parse().ok())
                .into_iter()
                .collect(),
            "configuration.networks.set" => request.arguments["settings"]["networks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|n| n["id"].as_str()?.parse().ok())
                .collect(),
            "configuration.apply" => request.arguments["document"]
                .as_str()
                .and_then(|d| crate::configuration::decode(d).ok())
                .map(|c| c.networks.iter().map(|n| n.id).collect())
                .unwrap_or_default(),
            _ => vec![],
        };
        for id in ids {
            if !self.inventory.networks.contains_key(&id) && self.saved_record(id).await?.is_some()
            {
                self.load_network(id).await?;
            }
        }
        Ok(())
    }
    /// Startup: a network both in the configuration file and saved was interrupted while
    /// moving; its records return to memory with the file's settings. Saved networks that
    /// must be resolved before anything else (an unresolved restore or creation) load too.
    pub(super) async fn reconcile_saved(&mut self, saved: BTreeSet<Uuid>) -> anyhow::Result<()> {
        let configured = self
            .config
            .networks
            .iter()
            .map(|n| n.id)
            .filter(|id| saved.contains(id))
            .collect::<Vec<_>>();
        for network in configured {
            let Reply::Saved(Some(stored)) = self.store.saved(Request::Get(network)).await? else {
                anyhow::bail!("saved network disappeared during startup");
            };
            let part: Inventory = serde_json::from_str(&stored.part)?;
            let mut inventory = self.inventory.clone();
            saved::merge(&mut inventory, part, network)?;
            // The file's settings stay; startup records its configuration revision itself.
            self.inventory = self
                .store
                .commit_inventory_with(
                    vec![],
                    inventory,
                    crate::storage::saved::load(network, None),
                )
                .await?;
            self.rebuild_plans(network).await;
            tracing::info!(%network, "network listed in the configuration file loaded from its saved copy");
        }
        let unresolved = self
            .restores
            .keys()
            .chain(self.creations.keys())
            .copied()
            .filter(|id| saved.contains(id) && !self.inventory.networks.contains_key(id))
            .collect::<BTreeSet<_>>();
        // Their unresolved work needs the network in memory; nothing else runs yet.
        for network in unresolved {
            self.load_saved(network)
                .await
                .map_err(|error| anyhow::anyhow!("{}", error.message))?;
        }
        Ok(())
    }
}

/// Conflicts between `candidate` (the configuration file's networks) and saved networks.
pub(crate) fn conflicts(
    candidate: &Config,
    definitions: &[Definition],
) -> Option<crate::configuration::Issue> {
    use crate::configuration::Issue;
    let configured = candidate
        .networks
        .iter()
        .map(|n| n.id)
        .collect::<BTreeSet<_>>();
    let radios = candidate
        .radios()
        .map(|r| r.radio.id)
        .collect::<BTreeSet<_>>();
    let used = candidate
        .networks
        .iter()
        .flat_map(|n| n.coordinator_id.into_iter().chain(n.backup_coordinator_id))
        .collect::<BTreeSet<_>>();
    let transports = candidate
        .radios()
        .map(|r| r.radio.transport.clone())
        .chain(
            candidate
                .networks
                .iter()
                .filter(|n| !n.backend.is_empty())
                .map(|n| n.transport.clone()),
        )
        .collect::<BTreeSet<_>>();
    let mut taken = BTreeSet::new();
    for d in definitions
        .iter()
        .filter(|d| !configured.contains(&d.network.id))
    {
        let n = &d.network;
        for radio in n.coordinator_id.into_iter().chain(n.backup_coordinator_id) {
            if !radios.contains(&radio) {
                return Some(Issue::new(
                    "radio_used_by_saved_network",
                    "coordinators",
                    &format!(
                        "A radio removed by these settings is assigned to the saved network {}. Remove it from that network first.",
                        n.name
                    ),
                ));
            }
            if used.contains(&radio) || !taken.insert(radio) {
                return Some(Issue::new(
                    "radio_used_by_saved_network",
                    "networks",
                    &format!(
                        "A radio in these settings is assigned to the saved network {}. Remove it from that network first.",
                        n.name
                    ),
                ));
            }
        }
        if !n.backend.is_empty() && n.coordinator_id.is_none() && transports.contains(&n.transport)
        {
            return Some(Issue::new(
                "radio_used_by_saved_network",
                "networks",
                &format!(
                    "A connection in these settings is used by the saved network {}.",
                    n.name
                ),
            ));
        }
    }
    if candidate.mqtt.enabled {
        let base = |id: Uuid, topic: Option<&String>| {
            topic.cloned().unwrap_or_else(|| format!("zeesm/{id}"))
        };
        let bases = candidate
            .networks
            .iter()
            .map(|n| base(n.id, candidate.mqtt.base_topics.get(&n.id)))
            .collect::<Vec<_>>();
        for d in definitions
            .iter()
            .filter(|d| !configured.contains(&d.network.id))
        {
            let topic = base(d.network.id, d.mqtt_base_topic.as_ref());
            if bases.iter().any(|other| {
                *other == topic
                    || other.starts_with(&format!("{topic}/"))
                    || topic.starts_with(&format!("{other}/"))
            }) {
                return Some(Issue::new(
                    "mqtt_topic_used_by_saved_network",
                    "mqtt.base_topics",
                    &format!(
                        "An MQTT base topic in these settings overlaps the saved network {}.",
                        d.network.name
                    ),
                ));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network(id: Uuid, port: u16) -> NetworkConfig {
        serde_json::from_value(json!({
            "id": id, "name": format!("N{port}"), "backend": "emulator",
            "transport": format!("tcp:127.0.0.1:{port}"), "mode": "attach", "autostart": false
        }))
        .unwrap()
    }

    #[test]
    fn saved_networks_keep_their_connection_and_mqtt_topic() {
        let (loaded, saved) = (Uuid::new_v4(), Uuid::new_v4());
        let mut candidate: Config = toml::from_str("data_dir='/tmp/saved-conflicts'").unwrap();
        candidate.networks.push(network(loaded, 1));
        let other = |port: u16, topic: Option<&str>| Definition {
            network: network(saved, port),
            mqtt_base_topic: topic.map(String::from),
        };
        assert!(conflicts(&candidate, &[other(2, None)]).is_none());
        let issue = conflicts(&candidate, &[other(1, None)]).unwrap();
        assert_eq!(issue.code, "radio_used_by_saved_network");
        // A network listed in the candidate is checked as loaded, not as saved.
        let mut both = candidate.clone();
        both.networks.push(network(saved, 1));
        assert!(conflicts(&both, &[other(1, None)]).is_none());
        candidate.mqtt.enabled = true;
        candidate
            .mqtt
            .base_topics
            .insert(loaded, "home/zigbee".into());
        assert!(conflicts(&candidate, &[other(2, Some("home/zigbee2"))]).is_none());
        let issue = conflicts(&candidate, &[other(2, Some("home/zigbee/upstairs"))]).unwrap();
        assert_eq!(issue.code, "mqtt_topic_used_by_saved_network");
    }

    #[test]
    fn any_number_of_networks_can_start_with_the_gateway() {
        let mut config: Config =
            toml::from_str("resource_profile='compact'\ndata_dir='/tmp/saved-limit'").unwrap();
        for port in 1..=5 {
            let mut n = network(Uuid::new_v4(), port);
            n.autostart = true;
            config.networks.push(n);
        }
        // An earlier configuration's resource profile still loads and no longer limits networks.
        config.validate().unwrap();
        assert!(
            !toml::to_string(&config)
                .unwrap()
                .contains("resource_profile")
        );
        let invalid: Config =
            toml::from_str("resource_profile='large'\ndata_dir='/tmp/saved-limit'").unwrap();
        assert!(invalid.validate().is_err());
    }
}
