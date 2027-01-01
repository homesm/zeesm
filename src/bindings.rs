//! Binding intent and readback use stable component identities and never imply delivery.
use crate::model::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

/// Who asked for a binding. Records older than this field carry no origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Automatic device setup bound a component to the coordinator.
    DeviceSetup,
    User,
}
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct Binding {
    pub id: Uuid,
    pub network_id: Uuid,
    pub revision: String,
    pub source: Uuid,
    pub cluster: u16,
    pub destination: Target,
    pub observed_revision: Option<String>,
    pub status: String,
    #[serde(default)]
    pub removed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// A removal was requested and not yet confirmed: the device should no longer hold it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removing: bool,
}
impl Binding {
    /// Whether the source device should hold this binding, when that is settled: `None`
    /// for removed records, copies left on removed devices and work in flight.
    pub fn wanted(&self) -> Option<bool> {
        match self.status.as_str() {
            "removed" | "left_on_device" | "pending" => None,
            "orphaned" => Some(false),
            _ => Some(!self.removing),
        }
    }
}
#[derive(Clone, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct Intent {
    pub binding: Binding,
    pub action: String,
    pub wire_arguments: Value,
    pub expected_revision: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Set {
    source: Uuid,
    cluster: u16,
    destination: Target,
}

fn endpoint(inventory: &Inventory, id: Uuid, network: Uuid, cleanup: bool) -> ApiResult<Value> {
    let (r, c) = inventory
        .resources_with_removed()
        .filter(|r| cleanup || inventory.resources.contains_key(&r.id))
        .find_map(|r| r.components.iter().find(|c| c.id == id).map(|c| (r, c)))
        .ok_or_else(|| ApiError::new(404, "not_found", "binding component not found"))?;
    if r.network_id != network {
        return Err(ApiError::invalid("bindings cannot cross networks"));
    }
    Ok(json!({"ieee":r.external_ids.ieee(),"endpoint":c.endpoint}))
}
/// Binding quota: 512 user bindings plus three coordinator setup bindings per admitted device,
/// as a colour light binds On/Off, Level Control and Color Control.
pub fn limit(device_limit: usize) -> usize {
    512 + 3 * device_limit
}
pub fn prepare(
    inventory: &Inventory,
    request: &OperationRequest,
    limit: usize,
) -> ApiResult<Option<Intent>> {
    if !request.action.starts_with("binding.") {
        return Ok(None);
    }
    let target = request
        .target
        .id
        .parse::<Uuid>()
        .map_err(|_| ApiError::invalid("invalid target ID"))?;
    let (mut binding, expected_revision) = if request.action == "binding.set" {
        if request.target.kind != "network" {
            return Err(ApiError::invalid("binding.set targets a network"));
        }
        let network = inventory
            .networks
            .get(&target)
            .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
        let args: Set = serde_json::from_value(request.arguments.clone())
            .map_err(|e| ApiError::invalid(e.to_string()))?;
        let existing = inventory.bindings.values().find(|b| {
            b.network_id == target
                && b.source == args.source
                && b.cluster == args.cluster
                && b.destination == args.destination
        });
        let b = if let Some(b) = existing {
            let mut b = b.clone();
            b.revision = (b.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
            b
        } else {
            if inventory.bindings.len() >= limit {
                return Err(ApiError::new(
                    429,
                    "resource_limit",
                    "binding quota reached",
                ));
            }
            Binding {
                id: Uuid::new_v4(),
                network_id: target,
                revision: "1".into(),
                source: args.source,
                cluster: args.cluster,
                destination: args.destination,
                observed_revision: None,
                status: "pending".into(),
                removed_at: None,
                origin: None,
                removing: false,
            }
        };
        (b, network.revision.clone())
    } else {
        if request.target.kind != "binding"
            || !matches!(request.action.as_str(), "binding.read" | "binding.remove")
            || request.arguments != json!({})
        {
            return Err(ApiError::invalid(
                "binding read/remove require a binding target and empty arguments",
            ));
        }
        let b = inventory
            .bindings
            .get(&target)
            .filter(|b| b.status != "removed")
            .cloned()
            .ok_or_else(|| ApiError::new(404, "not_found", "binding not found"))?;
        let revision = b.revision.clone();
        (b, revision)
    };
    if inventory
        .binding_intents
        .values()
        .any(|i| i.binding.id == binding.id)
    {
        return Err(ApiError::new(
            409,
            "operation_in_progress",
            "binding already has pending work",
        ));
    }
    let source = endpoint(
        inventory,
        binding.source,
        binding.network_id,
        request.action != "binding.set",
    )?;
    let destination_id = binding
        .destination
        .id
        .parse::<Uuid>()
        .map_err(|_| ApiError::invalid("invalid destination ID"))?;
    let destination = match binding.destination.kind.as_str() {
        "component" => {
            if destination_id == binding.source {
                return Err(ApiError::invalid(
                    "binding source and destination must differ",
                ));
            }
            let mut v = endpoint(
                inventory,
                destination_id,
                binding.network_id,
                request.action != "binding.set",
            )?;
            v["kind"] = json!("device");
            v
        }
        "network" => {
            if destination_id != binding.network_id {
                return Err(ApiError::invalid(
                    "coordinator binding cannot cross networks",
                ));
            }
            let identity = inventory
                .networks
                .get(&destination_id)
                .and_then(|n| n.coordinator_identity.as_ref())
                .ok_or_else(|| {
                    ApiError::new(
                        409,
                        "identity_required",
                        "coordinator identity is not verified",
                    )
                })?;
            json!({"kind":"device","ieee":identity.coordinator_ieee,"endpoint":1})
        }
        "group" => {
            let g = inventory
                .groups
                .get(&destination_id)
                .filter(|g| g.network_id == binding.network_id)
                .ok_or_else(|| {
                    ApiError::invalid("destination group must exist in the same network")
                })?;
            json!({"kind":"group","zigbee_group_id":g.zigbee_group_id})
        }
        _ => {
            return Err(ApiError::invalid(
                "binding destination must be a component, group or its network coordinator",
            ));
        }
    };
    let wire_arguments = json!({"binding_id":binding.id,"source":source,"cluster":binding.cluster,"destination":destination});
    match request.action.as_str() {
        "binding.set" => binding.removing = false,
        "binding.remove" => binding.removing = true,
        _ => {}
    }
    binding.status = "pending".into();
    binding.removed_at = None;
    Ok(Some(Intent {
        binding,
        action: request.action.clone(),
        wire_arguments,
        expected_revision,
    }))
}
/// What a finished binding operation established.
pub struct Finished {
    pub binding: Uuid,
    pub complete: bool,
    /// The source's table no longer holds a binding its last readback confirmed.
    pub drifted: bool,
}
pub fn finish(inventory: &mut Inventory, id: Uuid, result: &Value) -> ApiResult<Finished> {
    let intent = inventory
        .binding_intents
        .get(&id)
        .cloned()
        .ok_or_else(|| ApiError::invalid("binding intent missing"))?;
    if !result["present"].is_boolean()
        || !result["verified"].is_boolean()
        || result["binding"] != intent.wire_arguments
    {
        return Err(ApiError::invalid("invalid binding readback"));
    }
    let present = result["present"] == true;
    let complete = result["verified"] == true && (present == (intent.action != "binding.remove"));
    let mut binding = intent.binding;
    let drifted = intent.action == "binding.read"
        && result["verified"] == true
        && !present
        && binding.observed_revision.as_ref() == Some(&binding.revision);
    binding.observed_revision = complete.then(|| binding.revision.clone());
    binding.status = if complete && intent.action == "binding.remove" {
        "removed"
    } else if complete {
        "confirmed"
    } else if drifted {
        "drifted"
    } else if intent.action == "binding.remove" && inventory.removed_component(binding.source) {
        // A removed device's own table could not be cleared: the copy stays there.
        "left_on_device"
    } else if intent.action == "binding.remove"
        && binding.destination.kind == "component"
        && binding
            .destination
            .id
            .parse::<Uuid>()
            .is_ok_and(|d| inventory.removed_component(d))
    {
        // Still to be erased from its current source, which reconciliation retries.
        "orphaned"
    } else {
        "unconfirmed"
    }
    .into();
    retire_unreachable(inventory, &intent.action, &mut binding);
    let id_binding = binding.id;
    binding.removed_at = (binding.status == "removed").then(now);
    inventory.bindings.insert(id_binding, binding);
    inventory.binding_intents.remove(&id);
    Ok(Finished {
        binding: id_binding,
        complete,
        drifted,
    })
}
/// A component an interview dropped no longer exists anywhere, so an unbind for it that
/// the device did not confirm only drops the record.
fn retire_unreachable(inventory: &Inventory, action: &str, binding: &mut Binding) {
    let exists = |id: Uuid| {
        inventory
            .resources_with_removed()
            .any(|r| r.components.iter().any(|c| c.id == id))
    };
    let destination = (binding.destination.kind == "component")
        .then(|| binding.destination.id.parse::<Uuid>().ok())
        .flatten();
    if action == "binding.remove"
        && binding.status != "removed"
        && (!exists(binding.source) || destination.is_some_and(|d| !exists(d)))
    {
        binding.status = "removed".into();
        binding.observed_revision = None;
    }
}
/// Coordinator bindings automatic setup created. Records older than the origin field count
/// when the component's current setup plan binds the same cluster to the coordinator.
pub fn automatic(binding: &Binding, planned: impl Fn(Uuid, u16) -> bool) -> bool {
    binding.destination.kind == "network"
        && binding.destination.id == binding.network_id.to_string()
        && match binding.origin {
            Some(origin) => origin == Origin::DeviceSetup,
            None => planned(binding.source, binding.cluster),
        }
}
pub fn interrupted(inventory: &mut Inventory, id: Uuid, status: &str) -> Option<Uuid> {
    let intent = inventory.binding_intents.remove(&id)?;
    let mut b = intent.binding;
    let removed_destination = b.destination.kind == "component"
        && b.destination
            .id
            .parse::<Uuid>()
            .is_ok_and(|d| inventory.removed_component(d));
    // An unfinished erasure of a removed device's binding keeps that meaning.
    b.status = if intent.action == "binding.remove" && inventory.removed_component(b.source) {
        "left_on_device"
    } else if intent.action == "binding.remove" && removed_destination {
        "orphaned"
    } else {
        status
    }
    .into();
    b.observed_revision = None;
    retire_unreachable(inventory, &intent.action, &mut b);
    if b.status == "removed" {
        b.removed_at = Some(now());
    }
    let id = b.id;
    inventory.bindings.insert(id, b);
    Some(id)
}
