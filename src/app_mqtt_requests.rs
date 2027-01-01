//! MQTT device, binding, reporting, scene and network-map requests resolved against the
//! current inventory, one shared operation at a time, and the reads answered without one.
use super::*;
use crate::mqtt_management::{DeviceRequest, device, endpoint_component, group};

/// One resolved step of a device request.
pub(super) enum Step {
    /// Admit this operation; the detail names what it touches.
    Run(OperationRequest, Value),
    /// The step cannot run; the request records it as failed and continues.
    Skip(Value, String),
}
/// Most links a `networkmap` reply carries.
const MAP_LINKS: usize = 10_000;

fn envelope(kind: &str, id: impl ToString, action: &str, arguments: Value) -> OperationRequest {
    crate::mqtt::envelope(kind, &id.to_string(), action, arguments)
}
/// The input and output clusters of one device endpoint.
fn endpoint_clusters(descriptor: Option<&radio::Descriptor>, endpoint: u8) -> (Vec<u16>, Vec<u16>) {
    let Some(d) = descriptor else {
        return (vec![], vec![]);
    };
    if d.endpoint == endpoint {
        return (d.clusters.clone(), d.output_clusters.clone());
    }
    d.additional_endpoints
        .iter()
        .find(|e| e.id == endpoint)
        .map_or((vec![], vec![]), |e| {
            (e.input_clusters.clone(), e.output_clusters.clone())
        })
}
impl Actor {
    /// Step `step` of a device request, or `None` when none is left.
    pub(super) fn mqtt_device_step(
        &self,
        network: Uuid,
        request: &DeviceRequest,
        step: u16,
    ) -> ApiResult<Option<Step>> {
        let inventory = &self.inventory;
        match request {
            DeviceRequest::Remove { id, force, .. } => {
                if step > 1 || (*force && step > 0) {
                    return Ok(None);
                }
                let resource = device(inventory, network, id)?;
                let (action, arguments) = if !force && step == 0 {
                    ("device.leave", json!({}))
                } else {
                    ("device.forget", json!({"detach":true}))
                };
                let mut operation = envelope("resource", resource.id, action, arguments);
                operation.expected_revision = Some(resource.revision.clone());
                Ok(Some(Step::Run(operation, Value::Null)))
            }
            DeviceRequest::Options { id, options } => {
                let Some((key, value)) = options.iter().nth(step as usize) else {
                    return Ok(None);
                };
                let resource = device(inventory, network, id)?;
                if key == "ha_exposure" {
                    let mut operation = envelope(
                        "resource",
                        resource.id,
                        "device.exposure",
                        json!({"ha_exposure":value}),
                    );
                    operation.expected_revision = Some(resource.revision.clone());
                    return Ok(Some(Step::Run(
                        operation,
                        json!({"from":{"ha_exposure":resource.ha_exposure}}),
                    )));
                }
                if key == "availability" {
                    let mut operation = envelope(
                        "resource",
                        resource.id,
                        "device.availability.set",
                        crate::mqtt_management::availability_option(value)?,
                    );
                    operation.expected_revision = Some(resource.revision.clone());
                    return Ok(Some(Step::Run(
                        operation,
                        json!({"from":{"availability":resource.availability_settings}}),
                    )));
                }
                let shown = crate::mqtt_model::shown(key);
                let value_json =
                    serde_json::to_value(resource).map_err(|_| ApiError::unavailable())?;
                let fields = crate::mqtt_model::fields(&value_json, &Value::Null);
                let field = fields
                    .iter()
                    .find(|f| f.key == *key && f.writable())
                    .ok_or_else(|| {
                        ApiError::invalid(format!(
                            "unsupported option: {shown}; options are ha_exposure, availability and the device's writable properties"
                        ))
                    })?;
                let previous = field.component["id"]
                    .as_str()
                    .and_then(|c| inventory.state.get(&format!("{c}/{}", field.property)))
                    .filter(|o| o.quality == "known" && !o.stale)
                    .map_or(Value::Null, |o| o.value.clone());
                let mut operations =
                    crate::mqtt_model::commands(&value_json, "set", &json!({key: value}), None)
                        .map_err(ApiError::invalid)?;
                if operations.len() != 1 {
                    return Err(ApiError::invalid(format!("unsupported option: {shown}")));
                }
                Ok(Some(Step::Run(
                    operations.remove(0),
                    json!({"from":{key: previous}}),
                )))
            }
            DeviceRequest::Configure(id) => {
                if step > 0 {
                    return Ok(None);
                }
                crate::mqtt_management::Request::Interview(id.clone())
                    .operation(inventory, network)
                    .map(|operation| Some(Step::Run(operation, Value::Null)))
            }
            DeviceRequest::Reporting {
                id,
                endpoint,
                cluster,
                attribute,
                minimum,
                maximum,
                change,
            } => {
                if step > 0 {
                    return Ok(None);
                }
                let resource = device(inventory, network, id)?;
                let (component, property) =
                    self.reporting_property(resource, endpoint, cluster, attribute)?;
                let mut arguments = json!({"property":property,"minimum_interval_s":minimum,"maximum_interval_s":maximum});
                if let Some(change) = change {
                    arguments["change_raw"] = json!(change);
                }
                let mut operation =
                    envelope("component", component, "reporting.configure", arguments);
                operation.expected_revision = Some(resource.revision.clone());
                Ok(Some(Step::Run(operation, Value::Null)))
            }
            DeviceRequest::ReportingRead {
                id,
                endpoint,
                cluster,
                attributes,
            } => {
                let Some(attribute) = attributes.get(step as usize) else {
                    return Ok(None);
                };
                let resource = device(inventory, network, id)?;
                let (component, property) =
                    self.reporting_property(resource, endpoint, cluster, attribute)?;
                Ok(Some(Step::Run(
                    envelope(
                        "component",
                        component,
                        "reporting.read",
                        json!({"property":property}),
                    ),
                    json!({"attribute":attribute}),
                )))
            }
            DeviceRequest::Bind {
                unbind,
                from,
                from_endpoint,
                to,
                to_endpoint,
                clusters,
            } => {
                let source_resource = device(inventory, network, from)?;
                let source = endpoint_component(source_resource, from_endpoint)?;
                let (destination, target) = self.bind_target(network, to, to_endpoint.as_ref())?;
                let siblings = source_resource
                    .components
                    .iter()
                    .filter(|c| c.endpoint == source.endpoint)
                    .map(|c| c.id)
                    .collect::<Vec<_>>();
                let recorded = |cluster: u16| {
                    inventory.bindings.values().find(|b| {
                        b.network_id == network
                            && b.status != "removed"
                            && siblings.contains(&b.source)
                            && b.cluster == cluster
                            && serde_json::to_value(&b.destination).ok().as_ref()
                                == Some(&destination)
                    })
                };
                let list = match clusters {
                    Some(names) => names
                        .iter()
                        .map(|n| {
                            crate::mqtt_management::devices_cluster(n)
                                .ok_or_else(|| ApiError::invalid("unknown cluster"))
                        })
                        .collect::<ApiResult<Vec<_>>>()?,
                    None if *unbind => {
                        let mut list = inventory
                            .bindings
                            .values()
                            .filter(|b| {
                                b.network_id == network
                                    && b.status != "removed"
                                    && siblings.contains(&b.source)
                                    && serde_json::to_value(&b.destination).ok().as_ref()
                                        == Some(&destination)
                            })
                            .map(|b| b.cluster)
                            .collect::<Vec<_>>();
                        list.sort_unstable();
                        list.dedup();
                        list
                    }
                    None => {
                        let descriptor = inventory.descriptors.get(&source_resource.id);
                        let (input, output) = endpoint_clusters(descriptor, source.endpoint);
                        let target_clusters = target.map(|(resource, endpoint)| {
                            endpoint_clusters(inventory.descriptors.get(&resource), endpoint)
                        });
                        crate::mqtt_management::BIND_CANDIDATES
                            .into_iter()
                            .filter(|c| input.contains(c) || output.contains(c))
                            .filter(|c| match &target_clusters {
                                None => true,
                                Some((target_in, target_out)) => {
                                    (target_in.contains(c) && output.contains(c))
                                        || (input.contains(c) && target_out.contains(c))
                                }
                            })
                            .collect()
                    }
                };
                let Some(cluster) = list.get(step as usize).copied() else {
                    return Ok(None);
                };
                let detail =
                    json!({"cluster":crate::mqtt_management::devices_cluster_name(cluster)});
                if *unbind {
                    return Ok(Some(match recorded(cluster) {
                        Some(binding) => Step::Run(
                            envelope("binding", binding.id, "binding.remove", json!({})),
                            detail,
                        ),
                        None => Step::Skip(
                            detail,
                            "no binding of this cluster to the target is recorded".into(),
                        ),
                    }));
                }
                Ok(Some(Step::Run(
                    envelope(
                        "network",
                        network,
                        "binding.set",
                        json!({"source":source.id,"cluster":cluster,"destination":destination}),
                    ),
                    detail,
                )))
            }
            DeviceRequest::BindsClear {
                target,
                ieee_list,
                attempted,
            } => {
                let resource = device(inventory, network, target)?;
                let coordinator = inventory
                    .networks
                    .get(&network)
                    .and_then(|n| n.coordinator_identity.as_ref())
                    .map(|i| i.coordinator_ieee.to_ascii_lowercase());
                let destination_ieee = |b: &crate::bindings::Binding| -> Option<String> {
                    match b.destination.kind.as_str() {
                        "network" => coordinator.clone(),
                        "component" => {
                            let id = b.destination.id.parse::<Uuid>().ok()?;
                            inventory
                                .resources
                                .values()
                                .find(|r| r.components.iter().any(|c| c.id == id))
                                .and_then(|r| r.external_ids.ieee())
                                .map(str::to_ascii_lowercase)
                        }
                        _ => None,
                    }
                };
                let next = inventory
                    .bindings
                    .values()
                    .filter(|b| {
                        b.network_id == network
                            && b.status != "removed"
                            && !attempted.contains(&b.id)
                            && resource.components.iter().any(|c| c.id == b.source)
                            && ieee_list.as_ref().is_none_or(|list| {
                                destination_ieee(b).is_some_and(|ieee| list.contains(&ieee))
                            })
                    })
                    .min_by_key(|b| b.id);
                Ok(next.map(|b| {
                    Step::Run(
                        envelope("binding", b.id, "binding.remove", json!({})),
                        json!({"record":b.id}),
                    )
                }))
            }
            DeviceRequest::MembersRemoveAll {
                device: name,
                endpoint,
                attempted,
            } => {
                let resource = device(inventory, network, name)?;
                let selected = endpoint_component(resource, endpoint)?;
                let siblings = resource
                    .components
                    .iter()
                    .filter(|c| c.endpoint == selected.endpoint)
                    .map(|c| c.id)
                    .collect::<Vec<_>>();
                let next = inventory
                    .groups
                    .values()
                    .filter(|g| {
                        g.network_id == network
                            && !attempted.contains(&g.id)
                            && g.members.iter().any(|m| siblings.contains(m))
                    })
                    .min_by_key(|g| g.id);
                Ok(next.map(|g| {
                    let members = g
                        .members
                        .iter()
                        .filter(|m| !siblings.contains(m))
                        .collect::<Vec<_>>();
                    let mut operation = envelope(
                        "group",
                        g.id,
                        "group.members.set",
                        json!({"members":members}),
                    );
                    operation.expected_revision = Some(g.revision.clone());
                    Step::Run(operation, json!({"record":g.id}))
                }))
            }
            DeviceRequest::CoordinatorCheck | DeviceRequest::NetworkMap { .. } => Err(
                ApiError::invalid("this request is answered without an operation"),
            ),
        }
    }
    /// The component and friendly property a Zigbee2MQTT `{endpoint, cluster, attribute}`
    /// names, through the device's validated reporting mappings.
    fn reporting_property(
        &self,
        resource: &Resource,
        endpoint: &Value,
        cluster: &Value,
        attribute: &Value,
    ) -> ApiResult<(Uuid, String)> {
        let cluster = crate::mqtt_management::devices_cluster(cluster)
            .ok_or_else(|| ApiError::invalid("unknown cluster"))?;
        let attribute = crate::mqtt_management::devices_attribute(cluster, attribute)
            .ok_or_else(|| ApiError::invalid("unknown attribute"))?;
        let options = crate::reporting::options(resource, self.plans.get(&resource.id));
        let wanted = match endpoint {
            Value::String(s) if s == "default" => None,
            selector => Some(endpoint_component(resource, selector)?.endpoint),
        };
        options
            .iter()
            .filter(|o| o["cluster"] == cluster && o["attribute"] == attribute)
            .filter_map(|o| {
                let id = o["component_id"].as_str()?.parse::<Uuid>().ok()?;
                let c = resource.components.iter().find(|c| c.id == id)?;
                Some((c.endpoint, id, o["property"].as_str()?.to_owned()))
            })
            .filter(|(e, ..)| wanted.is_none_or(|w| *e == w))
            .min_by_key(|(e, ..)| *e)
            .map(|(_, id, property)| (id, property))
            .ok_or_else(|| {
                ApiError::new(
                    422,
                    "unsupported_reporting",
                    "no validated reporting mapping for this endpoint, cluster and attribute",
                )
            })
    }
    /// A binding destination: the coordinator, a group, or a device endpoint (with the
    /// device and endpoint, whose clusters a default bind matches).
    fn bind_target(
        &self,
        network: Uuid,
        to: &Value,
        to_endpoint: Option<&Value>,
    ) -> ApiResult<(Value, Option<(Uuid, u8)>)> {
        let inventory = &self.inventory;
        let name = match to {
            Value::String(name) => name.clone(),
            number => number.to_string(),
        };
        if name.eq_ignore_ascii_case("coordinator") {
            return Ok((json!({"kind":"network","id":network}), None));
        }
        let as_device = device(inventory, network, &name).ok();
        let as_group = group(inventory, network, &name).ok();
        match (as_device, as_group) {
            (Some(_), Some(_)) => Err(ApiError::invalid("ambiguous MQTT device/group alias")),
            (Some(resource), None) => {
                let component =
                    endpoint_component(resource, to_endpoint.unwrap_or(&json!("default")))?;
                Ok((
                    json!({"kind":"component","id":component.id}),
                    Some((resource.id, component.endpoint)),
                ))
            }
            (None, Some(g)) => Ok((json!({"kind":"group","id":g.id}), None)),
            (None, None) => Err(ApiError::invalid("unknown bind target")),
        }
    }
    /// Reads the gateway answers without radio work: the coordinator check and the network
    /// map, both from the latest saved neighbor tables.
    pub(super) fn mqtt_query(
        &self,
        principal: &str,
        network: Uuid,
        request: &crate::mqtt_management::Request,
    ) -> ApiResult<Value> {
        if principal != "mqtt" || !self.config.mqtt.enabled {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "internal connector operation",
            ));
        }
        let policy = self.policy(principal)?;
        policy.require("read")?;
        if !policy.network(network) {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "network outside grants",
            ));
        }
        let crate::mqtt_management::Request::Device(request) = request else {
            return Err(ApiError::invalid("not a query"));
        };
        let n = self
            .inventory
            .networks
            .get(&network)
            .ok_or_else(|| ApiError::new(404, "not_found", "network not found"))?;
        let map = self.inventory.topology.get(&network).ok_or_else(|| {
            ApiError::new(
                409,
                "map_required",
                "No neighbor tables have been read for this network; request network/map/scan first",
            )
        })?;
        let coordinator = n
            .coordinator_identity
            .as_ref()
            .map(|i| i.coordinator_ieee.to_ascii_lowercase())
            .unwrap_or_default();
        let resources = self
            .inventory
            .resources
            .values()
            .filter(|r| r.network_id == network)
            .collect::<Vec<_>>();
        let logical = |r: &Resource| {
            self.inventory
                .descriptors
                .get(&r.id)
                .and_then(|d| d.node)
                .map(|n| n.logical_type)
        };
        match request {
            DeviceRequest::CoordinatorCheck => {
                let seen = map
                    .pages
                    .iter()
                    .filter(|p| p.source_ieee.eq_ignore_ascii_case(&coordinator))
                    .flat_map(|p| p.neighbors.iter().map(|n| n.ieee.to_ascii_lowercase()))
                    .collect::<std::collections::BTreeSet<_>>();
                let missing = resources
                    .iter()
                    .filter(|r| r.left_at.is_none() && logical(r) == Some(1))
                    .filter_map(|r| r.external_ids.ieee())
                    .filter(|ieee| !seen.contains(&ieee.to_ascii_lowercase()))
                    .map(|ieee| json!({"ieee_address":ieee,"friendly_name":ieee}))
                    .collect::<Vec<_>>();
                Ok(json!({"missing_routers":missing}))
            }
            DeviceRequest::NetworkMap { kind } => {
                let links = map.pages.iter().map(|p| p.neighbors.len()).sum::<usize>();
                if links > MAP_LINKS {
                    return Err(ApiError::new(
                        413,
                        "resource_limit",
                        "The network map holds more links than one MQTT reply carries; read it through the HTTP API",
                    ));
                }
                let mut addresses = BTreeMap::new();
                for page in &map.pages {
                    addresses.insert(page.source_ieee.to_ascii_lowercase(), page.source_address);
                    for neighbor in &page.neighbors {
                        addresses
                            .entry(neighbor.ieee.to_ascii_lowercase())
                            .or_insert(neighbor.address);
                    }
                }
                let kind_name = |t: Option<u8>| match t {
                    Some(0) => "Coordinator",
                    Some(1) => "Router",
                    Some(2) => "EndDevice",
                    _ => "Unknown",
                };
                let mut nodes = vec![
                    json!({"ieeeAddr":coordinator,"friendlyName":"Coordinator","type":"Coordinator",
                    "networkAddress":addresses.get(&coordinator).copied().unwrap_or(0)}),
                ];
                for r in &resources {
                    let Some(ieee) = r.external_ids.ieee() else {
                        continue;
                    };
                    let mut node = json!({"ieeeAddr":ieee,"friendlyName":ieee,"type":kind_name(logical(r)),
                        "manufacturerName":r.manufacturer,"modelID":r.model,
                        "definition":{"model":r.model,"vendor":r.manufacturer,"description":r.name}});
                    if let Some(address) = addresses.get(&ieee.to_ascii_lowercase()) {
                        node["networkAddress"] = json!(address);
                    }
                    nodes.push(node);
                }
                let mut edges = vec![];
                for page in &map.pages {
                    for neighbor in &page.neighbors {
                        edges.push(json!({"source":{"ieeeAddr":neighbor.ieee,"networkAddress":neighbor.address},
                            "target":{"ieeeAddr":page.source_ieee,"networkAddress":page.source_address},
                            "lqi":neighbor.lqi,"linkquality":neighbor.lqi,"depth":neighbor.depth,
                            "relationship":neighbor.relationship,"deviceType":neighbor.device_type,
                            "sourceIeeeAddr":neighbor.ieee,"targetIeeeAddr":page.source_ieee,
                            "sourceNwkAddr":neighbor.address,"routes":[]}));
                    }
                }
                let raw = json!({"nodes":nodes,"links":edges});
                let value = match *kind {
                    "graphviz" => json!(crate::mqtt_management::render_graphviz(&raw)),
                    "plantuml" => json!(crate::mqtt_management::render_plantuml(&raw)),
                    _ => raw,
                };
                Ok(json!({"type":kind,"routes":false,"value":value}))
            }
            _ => Err(ApiError::invalid("not a query")),
        }
    }
    /// Zigbee2MQTT scene commands sent to a group's `/set`: store the members' current state,
    /// add a scene with explicit values, recall, remove, remove all and rename. `None` when
    /// the payload holds no scene command.
    pub(super) fn mqtt_scene_command(
        &self,
        network: Uuid,
        name: &str,
        payload: &Value,
        endpoint: Option<u8>,
    ) -> ApiResult<Option<Vec<OperationRequest>>> {
        let Some(object) = payload.as_object() else {
            return Ok(None);
        };
        if !object.keys().any(|k| k.starts_with("scene_")) {
            return Ok(None);
        }
        let invalid = |message: &str| Err(ApiError::invalid(message));
        if object.len() != 1 || endpoint.is_some() {
            return invalid("a scene command goes alone in a message to a group's set topic");
        }
        let inventory = &self.inventory;
        let g = match group(inventory, network, name) {
            Ok(g) => g,
            Err(_) if device(inventory, network, name).is_ok() => {
                return invalid(
                    "zeesm stores Zigbee scenes per group; add the device to a group and send scene commands to the group",
                );
            }
            Err(error) => return Err(error),
        };
        let (key, value) = object.iter().next().unwrap();
        let scene_id = |v: &Value| -> ApiResult<u8> {
            let n = crate::json_numbers::unsigned(v)
                .or_else(|| crate::json_numbers::unsigned(&v["ID"]))
                .ok_or_else(|| ApiError::invalid("scene ID must be 0 to 255"))?;
            u8::try_from(n).map_err(|_| ApiError::invalid("scene ID must be 0 to 255"))
        };
        let scenes = || {
            inventory.scenes.values().filter(|s| {
                s.network_id == network
                    && s.status != "removed"
                    && s.execution == "device"
                    && s.group_id == Some(g.id)
            })
        };
        let find = |id: u8| {
            scenes()
                .find(|s| s.zigbee_scene_id == Some(id))
                .ok_or_else(|| ApiError::invalid("no scene with this ID is stored in the group"))
        };
        let store = |id: u8, name: String, values: Vec<Value>| -> ApiResult<OperationRequest> {
            if values.is_empty() {
                return Err(ApiError::invalid(
                    "the group's members have no known state to store",
                ));
            }
            let arguments = json!({"name":name,"execution":"device","group_id":g.id,
                "zigbee_scene_id":id,"values":values});
            Ok(match scenes().find(|s| s.zigbee_scene_id == Some(id)) {
                Some(existing) => envelope("scene", existing.id, "scene.store", arguments),
                None => envelope("network", network, "scene.store", arguments),
            })
        };
        let name_of = |v: &Value, id: u8| -> ApiResult<String> {
            match v.get("name") {
                None | Some(Value::Null) => Ok(format!("Scene {id}")),
                Some(Value::String(n))
                    if !n.trim().is_empty()
                        && n.len() <= 128
                        && !n.chars().any(char::is_control) =>
                {
                    Ok(n.clone())
                }
                Some(_) => Err(ApiError::invalid(
                    "scene name must be 1..128 visible characters",
                )),
            }
        };
        Ok(Some(match key.as_str() {
            "scene_recall" => vec![envelope(
                "scene",
                find(scene_id(value)?)?.id,
                "scene.recall",
                json!({}),
            )],
            "scene_remove" => vec![envelope(
                "scene",
                find(scene_id(value)?)?.id,
                "scene.remove",
                json!({}),
            )],
            "scene_remove_all" => scenes()
                .map(|s| envelope("scene", s.id, "scene.remove", json!({})))
                .collect(),
            "scene_store" => {
                let id = scene_id(value)?;
                vec![store(id, name_of(value, id)?, self.captured(g))?]
            }
            "scene_add" => {
                let id = scene_id(&value["ID"])?;
                vec![store(
                    id,
                    name_of(value, id)?,
                    self.scene_values(g, value)?,
                )?]
            }
            "scene_rename" => {
                let id = scene_id(&value["ID"])?;
                let existing = find(id)?;
                let values = existing
                    .targets
                    .iter()
                    .map(|t| json!({"component_id":t.component_id,"values":t.values}))
                    .collect();
                vec![store(id, name_of(value, id)?, values)?]
            }
            _ => return invalid("unsupported scene command"),
        }))
    }
    /// Scene values from the group members' known readings: on/off, level and colour of
    /// each member endpoint. An endpoint's colour is stored in one mode: the one its colour
    /// mode reading names, or else the first of XY, hue/saturation and temperature it knows.
    fn captured(&self, g: &Group) -> Vec<Value> {
        let mut values = vec![];
        let mut colored = std::collections::BTreeSet::new();
        for (component, entry) in self.member_components(g) {
            let known = |id: Uuid, property: &str| {
                self.inventory
                    .state
                    .get(&format!("{id}/{property}"))
                    .filter(|o| o.quality == "known" && !o.stale)
                    .map(|o| o.value.clone())
            };
            let reading = |property: &str| known(component.id, property);
            let endpoint = self
                .inventory
                .resources
                .values()
                .find(|r| r.components.iter().any(|c| c.id == component.id))
                .map(|r| (r.id, component.endpoint, r));
            if entry.starts_with("zeesm.color_")
                && let Some((resource, number, r)) = endpoint
            {
                if colored.contains(&(resource, number)) {
                    continue;
                }
                let mode = r
                    .components
                    .iter()
                    .filter(|c| c.endpoint == number)
                    .find(|c| c.capabilities.iter().any(|v| v["id"] == "zeesm.color_mode"))
                    .and_then(|c| known(c.id, "color_mode"));
                let active = match mode.as_ref().and_then(Value::as_str) {
                    Some("xy") => entry == "zeesm.color_xy",
                    Some("hs") => entry == "zeesm.color_hs",
                    Some("temperature") => entry == "zeesm.color_temperature",
                    _ => true,
                };
                if !active {
                    continue;
                }
            }
            let value = match entry {
                "zeesm.switch" => reading("on").map(|v| json!({"on":v})),
                "zeesm.level" => reading("level").map(|v| json!({"level":v})),
                "zeesm.color_xy" => reading("color_x")
                    .zip(reading("color_y"))
                    .map(|(x, y)| json!({"color_x":x,"color_y":y})),
                "zeesm.color_hs" => reading("hue")
                    .zip(reading("saturation"))
                    .map(|(h, s)| json!({"hue":h,"saturation":s})),
                "zeesm.color_temperature" => {
                    reading("color_temperature_mired").map(|v| json!({"color_temperature_mired":v}))
                }
                _ => None,
            };
            if let Some(value) = value
                && values.len() < 32
            {
                if entry.starts_with("zeesm.color_")
                    && let Some((resource, number, _)) = endpoint
                {
                    colored.insert((resource, number));
                }
                values.push(json!({"component_id":component.id,"values":value}));
            }
        }
        values
    }
    /// Scene values from a `scene_add` payload, for every member endpoint offering them.
    fn scene_values(&self, g: &Group, add: &Value) -> ApiResult<Vec<Value>> {
        let mut values = vec![];
        for (component, entry) in self.member_components(g) {
            let value = match entry {
                "zeesm.switch" => match add.get("state").and_then(Value::as_str) {
                    Some("ON") => Some(json!({"on":true})),
                    Some("OFF") => Some(json!({"on":false})),
                    Some(_) => return Err(ApiError::invalid("state must be ON or OFF")),
                    None => None,
                },
                "zeesm.level" => add.get("brightness").map(|b| json!({"level":b})),
                "zeesm.color_xy" => add
                    .get("color")
                    .filter(|c| c.get("x").is_some())
                    .map(|c| json!({"color_x":c["x"],"color_y":c["y"]})),
                "zeesm.color_hs" => add
                    .get("color")
                    .filter(|c| c.get("hue").is_some())
                    .map(|c| json!({"hue":c["hue"],"saturation":c["saturation"]})),
                "zeesm.color_temperature" => add
                    .get("color_temp")
                    .map(|v| json!({"color_temperature_mired":v})),
                _ => None,
            };
            if let Some(value) = value
                && values.len() < 32
            {
                values.push(json!({"component_id":component.id,"values":value}));
            }
        }
        Ok(values)
    }
    /// Components on the group members' endpoints with the capability a scene stores.
    fn member_components<'a>(&'a self, g: &Group) -> Vec<(&'a Component, &'static str)> {
        let mut out = vec![];
        for member in &g.members {
            let Some(resource) = self
                .inventory
                .resources
                .values()
                .find(|r| r.components.iter().any(|c| c.id == *member))
            else {
                continue;
            };
            let Some(own) = resource.components.iter().find(|c| c.id == *member) else {
                continue;
            };
            for component in resource
                .components
                .iter()
                .filter(|c| c.endpoint == own.endpoint)
            {
                for capability in [
                    "zeesm.switch",
                    "zeesm.level",
                    "zeesm.color_xy",
                    "zeesm.color_hs",
                    "zeesm.color_temperature",
                ] {
                    if component.capabilities.iter().any(|c| c["id"] == capability)
                        && !out
                            .iter()
                            .any(|(c, _): &(&Component, _)| c.id == component.id)
                    {
                        out.push((component, capability));
                    }
                }
            }
        }
        out
    }
}
