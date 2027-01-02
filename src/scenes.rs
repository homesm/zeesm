//! Explicit host or device scenes, with typed values and per-target outcomes.
use crate::model::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Device targets one scene stores values for at most, removals included.
pub const MAX_VALUES: usize = 32;
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct Values {
    pub component_id: Uuid,
    pub values: BTreeMap<String, Value>,
}
#[derive(Clone, Debug, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct Scene {
    pub id: Uuid,
    pub network_id: Uuid,
    pub name: String,
    pub revision: String,
    pub execution: String,
    pub group_id: Option<Uuid>,
    pub zigbee_scene_id: Option<u8>,
    pub targets: Vec<Values>,
    #[serde(default)]
    pub pending_removals: Vec<Values>,
    /// Values of removed devices whose stored scene could not be erased on the device. They
    /// block nothing and are never sent again; a replacement of the removed record restores
    /// them on the new device. At most 32.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_on_devices: Vec<Values>,
    pub target_revisions: BTreeMap<Uuid, String>,
    pub observed_revision: Option<String>,
    pub status: String,
    #[serde(default)]
    pub removed_at: Option<String>,
    pub outcomes: Vec<Value>,
}
#[derive(Clone, Serialize, Deserialize, crate::held_bytes::Held)]
pub struct Intent {
    pub scene: Scene,
    pub action: String,
    pub wire_arguments: Value,
    pub expected_revision: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    name: String,
    execution: String,
    group_id: Option<Uuid>,
    zigbee_scene_id: Option<u8>,
    /// The values asked for; absent with `capture`.
    #[serde(default)]
    values: Option<Vec<Values>>,
    /// The group's lights store their own state now (device execution only).
    #[serde(default)]
    capture: bool,
}
pub fn prepare(inventory: &Inventory, request: &OperationRequest) -> ApiResult<Option<Intent>> {
    if !request.action.starts_with("scene.") {
        return Ok(None);
    }
    let target = request
        .target
        .id
        .parse::<Uuid>()
        .map_err(|_| ApiError::invalid("invalid target"))?;
    let existing = if request.target.kind == "scene" {
        Some(
            inventory
                .scenes
                .get(&target)
                .filter(|s| s.status != "removed")
                .cloned()
                .ok_or_else(|| ApiError::new(404, "not_found", "scene not found"))?,
        )
    } else {
        None
    };
    let (mut scene, expected_revision) = if request.action == "scene.store" {
        if !matches!(request.target.kind.as_str(), "network" | "scene") {
            return Err(ApiError::invalid(
                "scene.store targets a network or existing scene",
            ));
        }
        let mut args: Store = serde_json::from_value(request.arguments.clone())
            .map_err(|e| ApiError::invalid(e.to_string()))?;
        if args.capture {
            if args.execution != "device" || args.values.is_some() {
                return Err(ApiError::invalid(
                    "capture stores a device scene of a group's lights and takes no values",
                ));
            }
            let group = args
                .group_id
                .and_then(|id| inventory.groups.get(&id))
                .ok_or_else(|| ApiError::invalid("scene group unavailable"))?;
            let values = crate::scene_values::current(inventory, group);
            if values.is_empty() {
                return Err(ApiError::new(
                    409,
                    "state_unknown",
                    "No light of the group reported its state yet: switch them once, then store the scene.",
                ));
            }
            if values.len() > MAX_VALUES {
                return Err(ApiError::invalid(format!(
                    "The group's lights have {} values now; a scene stores at most {MAX_VALUES}.",
                    values.len()
                )));
            }
            args.values = Some(values);
        }
        let capture = args.capture;
        let values = args
            .values
            .take()
            .ok_or_else(|| ApiError::invalid("scene requires values"))?;
        if args.name.trim().is_empty()
            || args.name.len() > 128
            || !matches!(args.execution.as_str(), "host" | "device")
            || values.is_empty()
            || values.len() > MAX_VALUES
        {
            return Err(ApiError::invalid(
                "scene requires a name, explicit execution mode and 1..32 targets",
            ));
        }
        if (args.execution == "device"
            && (args.group_id.is_none() || args.zigbee_scene_id.is_none()))
            || (args.execution == "host"
                && (args.group_id.is_some() || args.zigbee_scene_id.is_some()))
        {
            return Err(ApiError::invalid(
                "device scenes require group_id and zigbee_scene_id; host scenes omit them",
            ));
        }
        let network = existing.as_ref().map_or(target, |s| s.network_id);
        let n = inventory
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
        if existing.is_none() && inventory.scenes.len() >= 256 {
            return Err(ApiError::new(429, "resource_limit", "scene quota reached"));
        }
        let id = existing.as_ref().map_or_else(Uuid::new_v4, |s| s.id);
        if inventory.scenes.values().any(|s| {
            s.id != id
                && s.status != "removed"
                && args.execution == "device"
                && s.network_id == network
                && s.group_id == args.group_id
                && s.zigbee_scene_id == args.zigbee_scene_id
        }) {
            return Err(ApiError::new(
                409,
                "scene_exists",
                "device scene ID already used in this group",
            ));
        }
        if existing.as_ref().is_some_and(|s| {
            s.execution != args.execution
                || s.group_id != args.group_id
                || s.zigbee_scene_id != args.zigbee_scene_id
        }) {
            return Err(ApiError::invalid(
                "scene execution and device key are immutable; remove and create a new scene",
            ));
        }
        let mut pending_removals = vec![];
        if args.execution == "device"
            && let Some(old) = &existing
        {
            for target in old.targets.iter().chain(&old.pending_removals) {
                if !values.iter().any(|v| v.component_id == target.component_id)
                    && !pending_removals
                        .iter()
                        .any(|v: &Values| v.component_id == target.component_id)
                {
                    pending_removals.push(target.clone());
                }
            }
        }
        if values.len() + pending_removals.len() > MAX_VALUES {
            return Err(ApiError::invalid(
                "scene update exceeds 32 total device targets including removals",
            ));
        }
        let revision = existing.as_ref().map_or("1".into(), |s| {
            (s.revision.parse::<u64>().unwrap_or(0) + 1).to_string()
        });
        let expected = existing
            .as_ref()
            .map_or_else(|| n.revision.clone(), |s| s.revision.clone());
        (
            Scene {
                id,
                network_id: network,
                name: args.name,
                revision,
                execution: args.execution,
                group_id: args.group_id,
                zigbee_scene_id: args.zigbee_scene_id,
                targets: values,
                pending_removals,
                left_on_devices: existing
                    .as_ref()
                    .map_or_else(Vec::new, |s| s.left_on_devices.clone()),
                target_revisions: BTreeMap::new(),
                observed_revision: None,
                status: "pending".into(),
                removed_at: None,
                outcomes: vec![],
            },
            (expected, capture),
        )
    } else {
        if !matches!(
            request.action.as_str(),
            "scene.read" | "scene.recall" | "scene.remove"
        ) || request.arguments != json!({})
        {
            return Err(ApiError::invalid(
                "scene read/recall/remove require empty arguments",
            ));
        }
        let s = existing.ok_or_else(|| ApiError::invalid("scene target required"))?;
        let rev = s.revision.clone();
        (s, (rev, false))
    };
    let (expected_revision, capture) = expected_revision;
    if inventory
        .scene_intents
        .values()
        .any(|i| i.scene.id == scene.id)
    {
        return Err(ApiError::new(
            409,
            "operation_in_progress",
            "scene already has pending work",
        ));
    }
    if request.action == "scene.recall" && !scene.pending_removals.is_empty() {
        return Err(ApiError::new(
            409,
            "reconciliation_required",
            "finish previous scene member removals before recall",
        ));
    }
    let group = scene
        .group_id
        .map(|id| {
            inventory
                .groups
                .get(&id)
                .filter(|g| g.network_id == scene.network_id)
                .ok_or_else(|| ApiError::invalid("scene group unavailable"))
        })
        .transpose()?;
    let mut members = vec![];
    let mut seen = BTreeSet::new();
    let mut color_endpoints = BTreeSet::new();
    for target in &scene.targets {
        if !seen.insert(target.component_id) {
            return Err(ApiError::invalid("duplicate scene target"));
        }
        let (r, c) = inventory
            .resources
            .values()
            .find_map(|r| {
                r.components
                    .iter()
                    .find(|c| c.id == target.component_id)
                    .map(|c| (r, c))
            })
            .ok_or_else(|| ApiError::new(404, "not_found", "scene component unavailable"))?;
        if r.network_id != scene.network_id
            || group.is_some_and(|g| {
                !g.members.iter().any(|id| {
                    r.components
                        .iter()
                        .any(|other| other.id == *id && other.endpoint == c.endpoint)
                })
            })
        {
            return Err(ApiError::invalid(
                "scene target must belong to its network and device group",
            ));
        }
        let values = json!(target.values);
        crate::scene_values::validate(c, request, &values)?;
        let (action, _, _) = crate::scene_values::command(&values)?;
        if action.starts_with("color.") && !color_endpoints.insert((r.id, c.endpoint)) {
            return Err(ApiError::invalid(
                "a scene may select only one color mode per physical endpoint",
            ));
        }
        // Every typed value has a device scene extension (on/off, level and the three color
        // modes), so device and host scenes accept the same values.
        if request.action == "scene.store" {
            scene.target_revisions.insert(c.id, r.revision.clone());
        }
        members.push(json!({"component_id":c.id,"ieee":r.external_ids.ieee(),"endpoint":c.endpoint,"values":target.values}));
    }
    let mut remove_members = vec![];
    for target in &scene.pending_removals {
        let (r, c) = inventory
            .resources_with_removed()
            .find_map(|r| {
                r.components
                    .iter()
                    .find(|c| c.id == target.component_id)
                    .map(|c| (r, c))
            })
            .ok_or_else(|| {
                ApiError::new(
                    409,
                    "reconciliation_required",
                    "removed scene endpoint is unavailable",
                )
            })?;
        remove_members
            .push(json!({"component_id":c.id,"ieee":r.external_ids.ieee(),"endpoint":c.endpoint}));
    }
    let (members, remove_members) = if scene.execution == "device" {
        crate::scene_values::coalesce(members, remove_members)?
    } else {
        (members, remove_members)
    };
    let mut wire_arguments = json!({"scene_id":scene.id,"execution":scene.execution,"zigbee_group_id":group.map(|g|g.zigbee_group_id),"zigbee_scene_id":scene.zigbee_scene_id,"members":members,"remove_members":remove_members});
    if capture {
        wire_arguments["capture"] = json!(true);
    }
    scene.status = "pending".into();
    scene.outcomes.clear();
    Ok(Some(Intent {
        scene,
        action: request.action.clone(),
        wire_arguments,
        expected_revision,
    }))
}
pub fn local_result(intent: &Intent) -> Option<Value> {
    (intent.scene.execution=="host"&&intent.action!="scene.recall").then(||json!({"local":true,"members":intent.scene.targets.iter().map(|t|json!({"component_id":t.component_id,"status":"confirmed","evidence":"durable host scene configuration"})).collect::<Vec<_>>()}))
}
/// What a finished scene operation established.
pub struct Finished {
    pub scene: Uuid,
    pub status: String,
    /// Targets of a confirmed scene whose stored entry a read or recall no longer found.
    pub drifted: Vec<Uuid>,
}
/// Keep values of removed devices as leftovers of `scene`, at most 32.
pub fn leave_on_devices(scene: &mut Scene, values: impl IntoIterator<Item = Values>) {
    for v in values {
        if !scene
            .left_on_devices
            .iter()
            .any(|l| l.component_id == v.component_id)
        {
            scene.left_on_devices.push(v);
        }
    }
    let excess = scene.left_on_devices.len().saturating_sub(32);
    scene.left_on_devices.drain(..excess);
}
pub fn finish(inventory: &mut Inventory, id: Uuid, result: &Value) -> ApiResult<Finished> {
    let intent = inventory
        .scene_intents
        .get(&id)
        .cloned()
        .ok_or_else(|| ApiError::invalid("scene intent missing"))?;
    let outcomes = result["members"]
        .as_array()
        .ok_or_else(|| ApiError::invalid("scene outcomes missing"))?;
    let expected: BTreeSet<_> = intent
        .scene
        .targets
        .iter()
        .chain(&intent.scene.pending_removals)
        .map(|t| t.component_id)
        .collect();
    let mut seen = BTreeSet::new();
    for o in outcomes {
        let id = o["component_id"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
            .ok_or_else(|| ApiError::invalid("invalid scene target outcome"))?;
        if !expected.contains(&id)
            || !seen.insert(id)
            || !matches!(
                o["status"].as_str(),
                Some("confirmed" | "failed" | "unknown" | "not_transmitted")
            )
        {
            return Err(ApiError::invalid("invalid or duplicate scene outcome"));
        }
    }
    if seen != expected {
        return Err(ApiError::invalid("incomplete scene outcomes"));
    }
    let status = if outcomes.iter().all(|o| o["status"] == "confirmed") {
        "succeeded"
    } else if outcomes.iter().any(|o| o["status"] == "unknown") {
        "unknown"
    } else {
        "failed"
    };
    let confirmed = |component: Uuid| {
        outcomes
            .iter()
            .any(|o| o["component_id"] == component.to_string() && o["status"] == "confirmed")
    };
    let mut scene = intent.scene;
    // Lights that stored their own state say what they hold: the record takes it, value by
    // value, where the light kept one of those the gateway had observed.
    if intent.action == "scene.store" && intent.wire_arguments["capture"] == true {
        for target in &mut scene.targets {
            let Some(stored) = outcomes
                .iter()
                .find(|o| o["component_id"] == target.component_id.to_string())
                .and_then(|o| o["stored"].as_object())
            else {
                continue;
            };
            for (key, value) in &mut target.values {
                if let Some(held) = stored.get(key) {
                    *value = held.clone();
                }
            }
        }
    }
    let drifted = if matches!(intent.action.as_str(), "scene.read" | "scene.recall")
        && scene.execution == "device"
        && scene.observed_revision.as_ref() == Some(&scene.revision)
    {
        scene
            .targets
            .iter()
            .map(|t| t.component_id)
            .filter(|c| {
                outcomes
                    .iter()
                    .any(|o| o["component_id"] == c.to_string() && o["status"] == "failed")
            })
            .collect()
    } else {
        vec![]
    };
    // A removal that did not finish keeps nothing to store: what the devices did not confirm
    // removing stays to be removed.
    if intent.action == "scene.remove" {
        let unconfirmed = scene
            .targets
            .iter()
            .filter(|t| !confirmed(t.component_id))
            .cloned()
            .collect::<Vec<_>>();
        scene.targets.clear();
        scene.target_revisions.clear();
        for target in unconfirmed {
            if !scene
                .pending_removals
                .iter()
                .any(|v| v.component_id == target.component_id)
            {
                scene.pending_removals.push(target);
            }
        }
    }
    let (left, pending): (Vec<Values>, Vec<Values>) = scene
        .pending_removals
        .iter()
        .filter(|t| !confirmed(t.component_id))
        .cloned()
        .partition(|t| inventory.removed_component(t.component_id));
    scene.pending_removals = pending;
    leave_on_devices(&mut scene, left);
    scene.outcomes = outcomes.clone();
    scene.status = if intent.action == "scene.remove" && scene.pending_removals.is_empty() {
        "removed"
    } else if status == "succeeded" {
        "confirmed"
    } else if !drifted.is_empty() {
        "drifted"
    } else {
        "partial"
    }
    .into();
    if matches!(intent.action.as_str(), "scene.store" | "scene.read") {
        scene.observed_revision = (status == "succeeded").then(|| scene.revision.clone());
    }
    if !drifted.is_empty() {
        scene.observed_revision = None;
    }
    let scene_id = scene.id;
    scene.removed_at = (scene.status == "removed").then(now);
    inventory.scenes.insert(scene_id, scene);
    inventory.scene_intents.remove(&id);
    Ok(Finished {
        scene: scene_id,
        status: status.into(),
        drifted,
    })
}
pub fn interrupted(inventory: &mut Inventory, id: Uuid, status: &str) -> Option<Uuid> {
    let intent = inventory.scene_intents.remove(&id)?;
    let mut scene = intent.scene;
    scene.status = status.into();
    scene.observed_revision = None;
    let id = scene.id;
    inventory.scenes.insert(id, scene);
    Some(id)
}
