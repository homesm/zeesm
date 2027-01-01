use crate::{config::Config, model::*};
use chrono::{DateTime, Utc};
use uuid::Uuid;
pub const SCOPES: &[&str] = &[
    "read",
    "control",
    "network.manage",
    "profiles.manage",
    "configuration.manage",
    "backup.manage",
    "diagnostics",
];
/// A scope that databases of schema 12 and earlier may still hold. Stored credentials lose it
/// when the database is opened; a configured credential that still lists it fails validation.
pub const RETIRED_SCOPE: &str = "confirm";
#[derive(Clone)]
pub struct Policy {
    pub admin: bool,
    pub scopes: Vec<String>,
    pub networks: Vec<Uuid>,
    pub resources: Vec<Uuid>,
}
impl Policy {
    pub fn resolve(config: &Config, principal: &str) -> ApiResult<Self> {
        if principal == "admin" {
            return Ok(Self {
                admin: true,
                scopes: SCOPES.iter().map(|s| s.to_string()).collect(),
                networks: vec![],
                resources: vec![],
            });
        }
        if principal == "mqtt" && config.mqtt.enabled {
            return Ok(Self {
                admin: false,
                scopes: vec![
                    "read".into(),
                    "control".into(),
                    "network.manage".into(),
                    "diagnostics".into(),
                ]
                .into_iter()
                .chain(
                    (config.backup.mqtt_exports
                        || config.backup.mqtt_recovery
                        || config.backup.mqtt_snapshots)
                        .then(|| "backup.manage".into()),
                )
                .collect(),
                networks: config.shared_networks(
                    &config.mqtt.excluded_networks,
                    &config.networks.iter().map(|n| n.id).collect::<Vec<_>>(),
                ),
                resources: vec![],
            });
        }
        if let Some(mut policy) = config.mcp.policy(principal) {
            policy.networks =
                config.shared_networks(&config.mcp.excluded_networks, &policy.networks);
            return Ok(policy);
        }
        let c = config
            .api
            .credentials
            .iter()
            .find(|c| c.principal == principal)
            .ok_or_else(|| ApiError::new(401, "unauthenticated", "principal unavailable"))?;
        if c.expires_at
            .as_ref()
            .is_some_and(|e| DateTime::parse_from_rfc3339(e).is_ok_and(|t| t <= Utc::now()))
        {
            return Err(ApiError::new(401, "unauthenticated", "credential expired"));
        }
        Ok(Self {
            admin: false,
            scopes: c.scopes.clone(),
            networks: c.networks.clone(),
            resources: c.resources.clone(),
        })
    }
    pub fn require(&self, scope: &str) -> ApiResult<()> {
        if self.scopes.iter().any(|s| s == scope) {
            Ok(())
        } else {
            Err(ApiError::new(
                403,
                "permission_denied",
                format!("{scope} scope required"),
            ))
        }
    }
    pub fn network(&self, id: Uuid) -> bool {
        self.networks.is_empty() || self.networks.contains(&id)
    }
    pub fn resource(&self, r: &Resource) -> bool {
        self.network(r.network_id) && (self.resources.is_empty() || self.resources.contains(&r.id))
    }
    pub fn component(&self, inventory: &Inventory, id: Uuid) -> bool {
        inventory
            .resources_with_removed()
            .any(|r| self.resource(r) && r.components.iter().any(|c| c.id == id))
    }
    pub fn group(&self, inventory: &Inventory, g: &Group) -> bool {
        self.network(g.network_id)
            && g.members
                .iter()
                .chain(&g.pending_removals)
                .chain(&g.left_on_devices)
                .all(|id| self.component(inventory, *id))
            && (self.resources.is_empty()
                || !g.members.is_empty()
                || !g.pending_removals.is_empty()
                || !g.left_on_devices.is_empty())
    }
    pub fn target(&self, inventory: &Inventory, target: &Target) -> bool {
        if target.kind == "service" {
            return target.id == "daemon" && self.networks.is_empty() && self.resources.is_empty();
        }
        let Ok(id) = target.id.parse::<Uuid>() else {
            return false;
        };
        match target.kind.as_str() {
            "network" => self.network(id) && self.resources.is_empty(),
            "resource" => inventory
                .resource_metadata(id)
                .is_some_and(|r| self.resource(r)),
            "component" => self.component(inventory, id),
            "group" => inventory
                .groups
                .get(&id)
                .or_else(|| inventory.removed_groups.get(&id).map(|r| &r.group))
                .is_some_and(|g| self.group(inventory, g)),
            "binding" => inventory
                .bindings
                .get(&id)
                .is_some_and(|b| self.binding(inventory, b)),
            "scene" => inventory
                .scenes
                .get(&id)
                .is_some_and(|s| self.scene(inventory, s)),
            _ => false,
        }
    }
    pub fn operation(&self, inventory: &Inventory, request: &OperationRequest) -> ApiResult<()> {
        if matches!(
            request.action.as_str(),
            "catalog.install" | "catalog.activate" | "catalog.rollback"
        ) {
            crate::catalog_install::authorize(self)?;
        }
        if matches!(
            request.action.as_str(),
            "configuration.apply"
                | "configuration.network.set"
                | "configuration.networks.set"
                | "network.remove"
                | "configuration.connectors.set"
                | crate::storage_migration::ACTION
        ) {
            crate::configuration::authorize(self)?;
        }
        // Support recordings hold device traffic: every one of their actions needs
        // diagnostics, and discovery, which transmits, also control.
        if request.action.starts_with("device.support.") {
            self.require("diagnostics")?;
        }
        // The recovery policy decides whether Start restores a checkpoint by itself:
        // choosing it is backup authority, like an explicit restore.
        if request.action == "network.settings.set" && request.arguments.get("recovery").is_some() {
            self.require("backup.manage")?;
        }
        if matches!(
            request.action.as_str(),
            "network.recover"
                | "network.create"
                | crate::formation::RESET
                | crate::network_attach::ACTION
                | "network.failover"
                | "network.move_back"
                | crate::coordinator_recovery::IMPORT
                | crate::identity_map::ACTION
        ) {
            self.require("network.manage")?;
            self.require("read")?;
        }
        // A reset also deletes the network's private coordinator snapshots: giving up the
        // recovery copies is backup authority.
        if request.action == crate::formation::RESET {
            self.require("backup.manage")?;
        }
        let scope =
            crate::actions::definition(&request.action).map_or("network.manage", |d| d.permission);
        self.require(scope)?;
        if self.admin {
            return Ok(());
        }
        if !self.target(inventory, &request.target) {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "target is outside this principal's grants",
            ));
        }
        if request.action == "binding.set" {
            let source = request.arguments["source"]
                .as_str()
                .and_then(|v| v.parse::<Uuid>().ok());
            let destination =
                serde_json::from_value::<Target>(request.arguments["destination"].clone()).ok();
            if source.is_none_or(|id| !self.component(inventory, id))
                || destination.is_none_or(|t| !self.target(inventory, &t))
            {
                return Err(ApiError::new(
                    403,
                    "permission_denied",
                    "binding endpoint outside grants",
                ));
            }
        }
        if let Some(values) = request.arguments["values"].as_array()
            && values.iter().any(|v| {
                v["component_id"]
                    .as_str()
                    .and_then(|s| s.parse::<Uuid>().ok())
                    .is_none_or(|id| !self.component(inventory, id))
            })
        {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "scene target outside grants",
            ));
        }
        if let Some(members) = request.arguments["members"].as_array()
            && members.iter().any(|v| {
                v.as_str()
                    .and_then(|s| s.parse::<Uuid>().ok())
                    .is_none_or(|id| !self.component(inventory, id))
            })
        {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "group member is outside this principal's grants",
            ));
        }
        if let Some(controller) = request.arguments.get("controller")
            && controller
                .as_str()
                .and_then(|s| s.parse::<Uuid>().ok())
                .is_none_or(|id| !self.component(inventory, id))
        {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "controller is outside this principal's grants",
            ));
        }
        Ok(())
    }
    pub fn binding(&self, inventory: &Inventory, b: &crate::bindings::Binding) -> bool {
        self.network(b.network_id)
            && self.component(inventory, b.source)
            && self.target(inventory, &b.destination)
    }
    pub fn scene(&self, inventory: &Inventory, s: &crate::scenes::Scene) -> bool {
        self.network(s.network_id)
            && s.targets
                .iter()
                .chain(&s.pending_removals)
                .chain(&s.left_on_devices)
                .all(|v| self.component(inventory, v.component_id))
    }
}

pub fn read_token(path: &std::path::Path) -> anyhow::Result<String> {
    let token = String::from_utf8(crate::file_input::read(path, 513, true)?)?;
    let token = token.trim().to_owned();
    if !(64..=512).contains(&token.len()) {
        anyhow::bail!("token length must be 64..512 characters");
    }
    Ok(token)
}
