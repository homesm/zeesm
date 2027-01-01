use crate::{model::*, permissions::Policy};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filter {
    pub networks: BTreeSet<Uuid>,
    pub resources: BTreeSet<Uuid>,
    pub components: BTreeSet<Uuid>,
    pub kinds: BTreeSet<String>,
}
impl Filter {
    pub fn includes(&self, kind: &str) -> bool {
        self.kinds.is_empty() || self.kinds.contains(kind)
    }

    pub fn inventory_kind(&self, kind: &str) -> bool {
        self.includes(&format!("{kind}.upsert")) || self.includes(&format!("{kind}.removed"))
    }
    pub fn validate(&self, inventory: &Inventory, policy: &Policy) -> ApiResult<()> {
        if self.networks.len() + self.resources.len() + self.components.len() > 256
            || self.kinds.len() > crate::schema::websocket::CHANGE_KINDS.len()
        {
            return Err(ApiError::invalid(
                "filter exceeds 256 IDs or names more change kinds than exist",
            ));
        }
        for (kind, ids) in [
            ("network", &self.networks),
            ("resource", &self.resources),
            ("component", &self.components),
        ] {
            for id in ids {
                if (kind == "network" && !inventory.networks.contains_key(id))
                    || !policy.target(
                        inventory,
                        &Target {
                            kind: kind.into(),
                            id: id.to_string(),
                        },
                    )
                {
                    return Err(ApiError::new(
                        403,
                        "permission_denied",
                        "filter includes an unauthorized or unknown ID",
                    ));
                }
            }
        }
        if self
            .kinds
            .iter()
            .any(|k| !crate::schema::websocket::CHANGE_KINDS.contains(&k.as_str()))
        {
            return Err(ApiError::invalid("unknown change kind"));
        }
        Ok(())
    }
    pub fn network(&self, id: Uuid) -> bool {
        self.networks.is_empty() || self.networks.contains(&id)
    }
    pub fn resource(&self, r: &Resource) -> bool {
        self.network(r.network_id)
            && (self.resources.is_empty() || self.resources.contains(&r.id))
            && (self.components.is_empty()
                || r.components.iter().any(|c| self.components.contains(&c.id)))
    }
    pub fn component(&self, id: Uuid) -> bool {
        self.components.is_empty() || self.components.contains(&id)
    }
    pub fn target(&self, inventory: &Inventory, t: &Target) -> bool {
        if self.networks.is_empty() && self.resources.is_empty() && self.components.is_empty() {
            return true;
        }
        let Ok(id) = t.id.parse::<Uuid>() else {
            return false;
        };
        match t.kind.as_str() {
            "network" => {
                self.network(id) && self.resources.is_empty() && self.components.is_empty()
            }
            "resource" => inventory
                .resource_metadata(id)
                .is_some_and(|r| self.resource(r)),
            "component" => {
                self.component(id)
                    && inventory
                        .resources_with_removed()
                        .any(|r| self.resource(r) && r.components.iter().any(|c| c.id == id))
            }
            "group" => inventory
                .groups
                .get(&id)
                .or_else(|| inventory.removed_groups.get(&id).map(|r| &r.group))
                .is_some_and(|g| {
                    self.network(g.network_id)
                        && ((self.resources.is_empty() && self.components.is_empty())
                            || g.members.iter().chain(&g.pending_removals).any(|id| {
                                self.target(
                                    inventory,
                                    &Target {
                                        kind: "component".into(),
                                        id: id.to_string(),
                                    },
                                )
                            }))
                }),
            "binding" => inventory.bindings.get(&id).is_some_and(|b| {
                self.target(
                    inventory,
                    &Target {
                        kind: "component".into(),
                        id: b.source.to_string(),
                    },
                ) || self.target(inventory, &b.destination)
            }),
            "scene" => inventory.scenes.get(&id).is_some_and(|s| {
                s.targets.iter().chain(&s.pending_removals).any(|v| {
                    self.target(
                        inventory,
                        &Target {
                            kind: "component".into(),
                            id: v.component_id.to_string(),
                        },
                    )
                })
            }),
            _ => false,
        }
    }
    /// Whether a change of `kind` on `target` passes the filter.
    pub fn change(&self, inventory: &Inventory, kind: &str, target: &Target) -> bool {
        self.includes(kind) && self.target(inventory, target)
    }
    /// Whether a change of `kind` on `target` passes the filter and the principal may see it;
    /// `owner_resource` is the change's internal lookup hint (see [`Change`]).
    pub(crate) fn visible_change(
        &self,
        inventory: &Inventory,
        policy: &Policy,
        kind: &str,
        target: &Target,
        owner_resource: Option<Uuid>,
    ) -> bool {
        if !self.includes(kind) {
            return false;
        }
        // Service-wide changes reach the principals that may read what they describe: radio
        // checks and settings revisions need configuration authority, catalog selections
        // profile authority.
        let service = match kind {
            "configuration" | "radio_check" => Some(crate::configuration::authorize(policy)),
            "catalog" => Some(crate::catalog_install::authorize(policy)),
            _ => None,
        };
        if let Some(allowed) = service {
            return allowed.is_ok()
                && self.networks.is_empty()
                && self.resources.is_empty()
                && self.components.is_empty();
        }
        // Reports already know their owning resource. Resolve its current metadata
        // once instead of scanning every device for each subscriber and report.
        // Revalidate membership so profile changes/removal never turn a hint into a grant.
        if target.kind == "component"
            && let Some(owner) = owner_resource
            && let Some(resource) = inventory.resource_metadata(owner)
            && let Ok(component) = target.id.parse::<Uuid>()
            && resource.components.iter().any(|c| c.id == component)
        {
            return self.resource(resource)
                && self.component(component)
                && (policy.admin || policy.resource(resource));
        }
        self.change(inventory, kind, target) && (policy.admin || policy.target(inventory, target))
    }
}

#[cfg(test)]
#[path = "stream_filter_tests.rs"]
mod tests;
