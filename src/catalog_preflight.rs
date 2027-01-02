//! A single on-demand candidate generation, prepared without blocking the actor.
use super::{Command, Controller};
use crate::{
    app::App,
    model::Inventory,
    profiles::{Catalog, Plan},
    radio::Descriptor,
};
use anyhow::{Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use uuid::Uuid;

#[derive(Debug)]
pub(crate) enum Failure {
    Capacity,
    Unsupported,
    Matching,
    InventoryChanged,
    Dependency,
}
impl Failure {
    pub fn public(&self) -> serde_json::Value {
        let (code, message) = match self {
            Self::Capacity => (
                "catalog_working_set_capacity",
                "The candidate catalog's active device plans exceed the selected resource profile.",
            ),
            Self::Unsupported => (
                "catalog_device_unsupported",
                "The candidate catalog would remove support for a currently interpreted device.",
            ),
            Self::Matching => (
                "catalog_matching_failed",
                "The candidate catalog cannot resolve a recorded interview or explicit profile assignment.",
            ),
            Self::InventoryChanged => (
                "catalog_inventory_changed",
                "Device interviews or interpretations changed during preparation. Review the configuration and retry.",
            ),
            Self::Dependency => (
                "catalog_dependency_conflict",
                "The candidate catalog changes components used by a group, binding or scene. Reconcile those records before applying it.",
            ),
        };
        serde_json::json!({"code":code,"message":message})
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.public()["message"].as_str().unwrap())
    }
}
impl std::error::Error for Failure {}

pub struct Device {
    pub id: Uuid,
    pub baseline: [u8; 32],
    pub descriptor: Option<Descriptor>,
    pub assignment: Option<String>,
    pub required: bool,
    /// The gateway's local profiles, the second matching layer.
    pub local: Arc<Catalog>,
}
impl Device {
    pub(crate) fn read(inventory: &Inventory, local: &Arc<Catalog>, id: Uuid) -> Self {
        let resource = &inventory.resources[&id];
        Self {
            local: local.clone(),
            id,
            baseline: Self::fingerprint(inventory, id),
            descriptor: inventory.descriptors.get(&id).cloned(),
            assignment: inventory.profile_assignments.get(&id).cloned(),
            required: !resource.components.is_empty()
                && !matches!(resource.profile_id.as_str(), "" | "unresolved"),
        }
    }
    pub(crate) fn fingerprint(inventory: &Inventory, id: Uuid) -> [u8; 32] {
        let resource = &inventory.resources[&id];
        crate::profiles::content_fingerprint(&(
            resource.network_id,
            &resource.profile_id,
            &resource.components,
            inventory.descriptors.get(&id),
            inventory.profile_assignments.get(&id),
        ))
    }
}
pub struct Entry {
    pub baseline: [u8; 32],
    pub plan: Option<Plan>,
}
pub struct Prepared {
    pub catalog: Arc<Catalog>,
    pub devices: BTreeMap<Uuid, Entry>,
    distinct: BTreeSet<usize>,
    owned: usize,
    limit: usize,
}
impl Prepared {
    pub(crate) fn new(catalog: Arc<Catalog>) -> Result<Self> {
        ensure!(
            catalog.owned_bytes() <= 4 * 1024 * 1024,
            "catalog index exceeds budget"
        );
        let owned = catalog.owned_bytes() + 64 * 1024;
        Ok(Self {
            catalog,
            devices: BTreeMap::new(),
            distinct: BTreeSet::new(),
            owned,
            limit: 16 * 1024 * 1024,
        })
    }
    pub(crate) async fn device(&mut self, device: Device) -> Result<()> {
        ensure!(
            self.devices.len() < 1000,
            "catalog preparation device bound exceeded"
        );
        let catalog = self.catalog.clone();
        let (id, baseline, plan) = tokio::task::spawn_blocking(move || -> Result<_> {
            let plan = match device.descriptor {
                Some(descriptor) => match device.assignment {
                    Some(id) => Some(
                        catalog
                            .assigned_with(Some(&device.local), &descriptor, &id)
                            .map_err(|_| Failure::Matching)?,
                    ),
                    None => catalog
                        .resolve_with(Some(&device.local), &descriptor)
                        .map_err(|_| Failure::Matching)?,
                },
                None => None,
            };
            if device.required && plan.is_none() {
                return Err(Failure::Unsupported.into());
            }
            Ok((device.id, device.baseline, plan))
        })
        .await??;
        if let Some(plan) = &plan
            && self.distinct.insert(plan.allocation_identity())
        {
            self.owned = self.owned.saturating_add(plan.owned_bytes());
        }
        // Same active-plan accounting as ordinary assignment. Temporary
        // fingerprints/index nodes additionally fit below 256 KiB at 1,000 devices.
        if self.owned + (self.devices.len() + 1) * 96 > self.limit {
            return Err(Failure::Capacity.into());
        }
        self.devices.insert(id, Entry { baseline, plan });
        Ok(())
    }
    pub(crate) async fn prepare(app: &App, operation: Uuid, catalog: Arc<Catalog>) -> Result<Self> {
        Self::prepare_assignments(app, operation, catalog, None).await
    }
    pub(crate) async fn prepare_assignments(
        app: &App,
        operation: Uuid,
        catalog: Arc<Catalog>,
        assignments: Option<&BTreeMap<Uuid, Option<String>>>,
    ) -> Result<Self> {
        let mut prepared = Self::new(catalog)?;
        let mut after = None;
        loop {
            let (reply, receive) = tokio::sync::oneshot::channel();
            Controller::command(
                app,
                Command::CatalogNext {
                    id: operation,
                    after,
                    reply,
                },
            )
            .await?;
            let Some(mut device) = receive.await? else {
                break;
            };
            if let Some(assignment) = assignments.and_then(|map| map.get(&device.id)) {
                device.assignment = assignment.clone();
            }
            after = Some(device.id);
            prepared.device(device).await?;
        }
        Ok(prepared)
    }
}
