//! Direct control ("works without the hub"): which remotes and wall switches can control which
//! lights by themselves, computed on request from interview descriptors, groups and binding
//! records. Nothing is stored, scanned or polled here; setting it up and stopping it use the
//! ordinary group and binding operations, so every step keeps its own durable outcome.
use crate::{bindings::Binding, model::*, permissions::Policy};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// On/Off, Level Control and Color Control: the commands a remote or wall switch sends.
pub const CLUSTERS: [u16; 3] = [0x0006, 0x0008, 0x0300];
const ON_OFF: u16 = 0x0006;
/// A Power Configuration server usually means a battery device that sleeps between presses.
const POWER_CONFIGURATION: u16 = 0x0001;
/// Every list in a response holds at most this many entries.
const LIMIT: usize = 256;
/// Models (manufacturer, model identifier as reported) whose commands always go to the
/// coordinator: they accept and store bindings but never send through them, so they cannot
/// control lights directly. Each entry is measured on hardware, with the date of its check.
const GATEWAY_ONLY: [(&str, &str); 1] = [
    // Checked on hardware on 2026-10-12.
    ("eWeLink", "SNZB-01P"),
];

/// Whether the device sends its commands only to the coordinator, whatever its bindings say.
fn gateway_only(resource: &Resource) -> bool {
    GATEWAY_ONLY.iter().any(|(manufacturer, model)| {
        resource.manufacturer == *manufacturer && resource.model == *model
    })
}

/// One endpoint of a current device, represented by one of its components.
#[derive(Clone, Copy)]
struct Point<'a> {
    resource: &'a Resource,
    component: &'a Component,
}
impl Point<'_> {
    fn json(&self) -> Value {
        json!({"component_id":self.component.id,"resource_id":self.resource.id,"name":self.resource.name,"key":self.component.key,"endpoint":self.component.endpoint,"availability":self.resource.availability})
    }
}

/// Endpoint IDs with the direct-control clusters each sends or accepts.
type Clusters = Vec<(u8, Vec<u16>)>;

/// Bindings of one controller endpoint to one destination.
struct Link<'a> {
    source: Point<'a>,
    destination: &'a Target,
    bindings: Vec<&'a Binding>,
}

/// Endpoints that send (`output`) or accept these clusters, with those clusters. An endpoint
/// qualifies only with On/Off, the command every remote and light shares; a device that sends
/// only to the coordinator has no sending endpoint.
fn endpoints(inventory: &Inventory, resource: &Resource, output: bool) -> Clusters {
    if output && gateway_only(resource) {
        return vec![];
    }
    let Some(descriptor) = inventory.descriptors.get(&resource.id) else {
        return vec![];
    };
    descriptor
        .endpoints()
        .into_iter()
        .filter_map(|e| {
            let list = if output {
                &e.output_clusters
            } else {
                &e.input_clusters
            };
            let found = CLUSTERS
                .into_iter()
                .filter(|c| list.contains(c))
                .collect::<Vec<_>>();
            found.contains(&ON_OFF).then_some((e.id, found))
        })
        .collect()
}

/// Whether the device probably sleeps, so binding changes need it awake.
fn may_sleep(inventory: &Inventory, resource: &Resource) -> bool {
    inventory.descriptors.get(&resource.id).is_some_and(|d| {
        d.endpoints()
            .iter()
            .any(|e| e.input_clusters.contains(&POWER_CONFIGURATION))
    })
}

/// The component standing for an endpoint: one with the `preferred` capability first, then the
/// lowest key, so the choice is stable across requests.
fn representative<'a>(resource: &'a Resource, endpoint: u8, preferred: &str) -> Option<Point<'a>> {
    let rank = |c: &Component| !c.capabilities.iter().any(|v| v["id"] == preferred);
    resource
        .components
        .iter()
        .filter(|c| c.endpoint == endpoint)
        .min_by(|a, b| (rank(a), &a.key).cmp(&(rank(b), &b.key)))
        .map(|component| Point {
            resource,
            component,
        })
}

/// Current components of one network, by ID.
fn components(inventory: &Inventory, network: Uuid) -> BTreeMap<Uuid, Point<'_>> {
    inventory
        .resources
        .values()
        .filter(|r| r.network_id == network)
        .flat_map(|resource| {
            resource.components.iter().map(move |component| {
                (
                    component.id,
                    Point {
                        resource,
                        component,
                    },
                )
            })
        })
        .collect()
}

/// Whether `component` is a current controller endpoint in `network`: a component on an
/// endpoint that sends On/Off commands.
pub fn controller(inventory: &Inventory, network: Uuid, component: Uuid) -> bool {
    inventory
        .resources
        .values()
        .filter(|r| r.network_id == network)
        .any(|r| {
            r.components
                .iter()
                .find(|c| c.id == component)
                .is_some_and(|c| {
                    endpoints(inventory, r, true)
                        .iter()
                        .any(|(endpoint, _)| *endpoint == c.endpoint)
                })
        })
}

/// Direct-control bindings in one network, grouped by controller endpoint and destination: a
/// controller output cluster bound to a group or to another device's endpoint that accepts it.
/// Coordinator bindings (reports to zeesm) and other clusters are not direct control.
fn links<'a>(
    inventory: &'a Inventory,
    policy: &Policy,
    index: &BTreeMap<Uuid, Point<'a>>,
    network: Uuid,
) -> Vec<Link<'a>> {
    let mut cache: BTreeMap<(Uuid, bool), Clusters> = BTreeMap::new();
    let mut handles = |point: Point<'a>, cluster: u16, output: bool| {
        cache
            .entry((point.resource.id, output))
            .or_insert_with(|| endpoints(inventory, point.resource, output))
            .iter()
            .any(|(endpoint, clusters)| {
                *endpoint == point.component.endpoint && clusters.contains(&cluster)
            })
    };
    let mut found: BTreeMap<(Uuid, u8, &'a str, &'a str), Link<'a>> = BTreeMap::new();
    for b in inventory.bindings.values() {
        if b.network_id != network || b.status == "removed" || !CLUSTERS.contains(&b.cluster) {
            continue;
        }
        let Some(source) = index.get(&b.source).copied() else {
            continue;
        };
        if !handles(source, b.cluster, true) || !policy.binding(inventory, b) {
            continue;
        }
        let direct = match b.destination.kind.as_str() {
            "group" => true,
            "component" => b
                .destination
                .id
                .parse::<Uuid>()
                .ok()
                .and_then(|id| index.get(&id).copied())
                .is_some_and(|target| {
                    target.resource.id != source.resource.id && handles(target, b.cluster, false)
                }),
            _ => false,
        };
        if !direct {
            continue;
        }
        found
            .entry((
                source.resource.id,
                source.component.endpoint,
                b.destination.kind.as_str(),
                b.destination.id.as_str(),
            ))
            .or_insert_with(|| Link {
                source,
                destination: &b.destination,
                bindings: vec![],
            })
            .bindings
            .push(b);
    }
    let mut links = found.into_values().collect::<Vec<_>>();
    for link in &mut links {
        link.bindings.sort_by_key(|b| b.cluster);
    }
    links
}

/// Confirmed only when the device's binding table matched the current desired revision.
fn binding_state(b: &Binding) -> &'static str {
    if b.status == "confirmed" && b.observed_revision.as_ref() == Some(&b.revision) {
        "confirmed"
    } else if b.status == "failed" {
        "failed"
    } else {
        "requested"
    }
}
fn combine(a: &'static str, b: &'static str) -> &'static str {
    if a == "failed" || b == "failed" {
        "failed"
    } else if a == "confirmed" && b == "confirmed" {
        "confirmed"
    } else {
        "requested"
    }
}
/// The state of the On/Off binding, or of the first binding when there is none.
fn primary(link: &Link<'_>) -> &'static str {
    link.bindings
        .iter()
        .copied()
        .find(|b| b.cluster == ON_OFF)
        .or(link.bindings.first().copied())
        .map_or("requested", binding_state)
}
fn group<'a>(inventory: &'a Inventory, link: &Link<'_>) -> Option<&'a Group> {
    if link.destination.kind != "group" {
        return None;
    }
    let id = link.destination.id.parse::<Uuid>().ok()?;
    inventory.groups.get(&id)
}
/// Whether direct-control setup created this group for the controller endpoint `source`.
fn created_for(index: &BTreeMap<Uuid, Point<'_>>, group: &Group, source: Point<'_>) -> bool {
    group
        .controller
        .and_then(|id| index.get(&id))
        .is_some_and(|p| {
            p.resource.id == source.resource.id && p.component.endpoint == source.component.endpoint
        })
}

/// The lights a link reaches, each with its state: the On/Off binding combined, for a group,
/// with that light's confirmed membership. Requested membership is not confirmation.
fn lights<'a>(
    inventory: &'a Inventory,
    index: &BTreeMap<Uuid, Point<'a>>,
    link: &Link<'a>,
) -> Vec<(Point<'a>, &'static str)> {
    let bound = primary(link);
    if link.destination.kind == "component" {
        return link
            .destination
            .id
            .parse::<Uuid>()
            .ok()
            .and_then(|id| index.get(&id).copied())
            .map(|p| vec![(p, bound)])
            .unwrap_or_default();
    }
    let Some(group) = group(inventory, link) else {
        return vec![];
    };
    group
        .members
        .iter()
        .filter_map(|member| {
            let point = index.get(member).copied()?;
            let joined = if group.confirmed_members.contains(member) {
                "confirmed"
            } else if group
                .outcomes
                .iter()
                .any(|o| o["component_id"] == member.to_string() && o["status"] == "failed")
            {
                "failed"
            } else {
                "requested"
            };
            Some((point, combine(bound, joined)))
        })
        .collect()
}
fn bindings_json(link: &Link<'_>) -> Vec<Value> {
    link.bindings
        .iter()
        .map(|b| {
            json!({"id":b.id,"cluster":b.cluster,"status":b.status,"state":binding_state(b),"revision":b.revision,"observed_revision":b.observed_revision})
        })
        .collect()
}
fn link_json<'a>(
    inventory: &'a Inventory,
    index: &BTreeMap<Uuid, Point<'a>>,
    link: &Link<'a>,
) -> Value {
    let lights = lights(inventory, index, link);
    let group = group(inventory, link);
    let created = group.is_some_and(|g| created_for(index, g, link.source));
    // Stopping direct control also removes the group only when setup made it for this
    // controller and no other binding or device scene uses it.
    let removable = group.is_some_and(|g| {
        created
            && !inventory.bindings.values().any(|b| {
                !matches!(b.status.as_str(), "removed" | "left_on_device")
                    && b.destination.kind == "group"
                    && b.destination.id == link.destination.id
                    && !link.bindings.iter().any(|own| own.id == b.id)
            })
            && !inventory
                .scenes
                .values()
                .any(|s| s.status != "removed" && s.group_id == Some(g.id))
    });
    let state = if lights.is_empty() {
        primary(link)
    } else if lights.iter().any(|(_, s)| *s == "failed") {
        "failed"
    } else if lights.iter().all(|(_, s)| *s == "confirmed") {
        "confirmed"
    } else {
        "requested"
    };
    let lights = lights
        .iter()
        .map(|(point, state)| {
            let mut value = point.json();
            value["state"] = json!(state);
            value
        })
        .collect::<Vec<_>>();
    json!({"source":link.source.json(),"destination":link.destination,
        "group":group.map(|g| json!({"id":g.id,"name":g.name,"zigbee_group_id":g.zigbee_group_id,"status":g.status,"created_for_this_control":created})),
        "group_removable":removable,"lights":lights,"bindings":bindings_json(link),"state":state})
}

/// Endpoints of other devices in the controller's network that accept On/Off, with the
/// clusters both sides support, sorted by device name.
fn targets<'a>(
    inventory: &'a Inventory,
    policy: &Policy,
    controller: &Resource,
    sent: &[u16],
) -> Vec<(Point<'a>, Vec<u16>)> {
    let mut found = vec![];
    for r in inventory.resources.values() {
        // A device that announced it left cannot receive commands until it joins again.
        if r.network_id != controller.network_id
            || r.id == controller.id
            || r.left_at.is_some()
            || !policy.resource(r)
        {
            continue;
        }
        for (endpoint, accepted) in endpoints(inventory, r, false) {
            if let Some(point) = representative(r, endpoint, "zeesm.switch") {
                let common = accepted
                    .into_iter()
                    .filter(|c| sent.contains(c))
                    .collect::<Vec<_>>();
                found.push((point, common));
            }
        }
    }
    found.sort_by(|(a, _), (b, _)| {
        (&a.resource.name, a.resource.id, a.component.endpoint).cmp(&(
            &b.resource.name,
            b.resource.id,
            b.component.endpoint,
        ))
    });
    found
}

/// One device: what it can control directly (with candidate lights, groups it could reuse and
/// its existing direct links) and which controllers reach it directly.
fn view(inventory: &Inventory, policy: &Policy, resource: &Resource) -> Value {
    let network = resource.network_id;
    let index = components(inventory, network);
    let links = links(inventory, policy, &index, network);
    let mut controls = vec![];
    for (endpoint, sent) in endpoints(inventory, resource, true) {
        let Some(source) = representative(resource, endpoint, "zeesm.button") else {
            continue;
        };
        let targets = targets(inventory, policy, resource, &sent);
        let reachable = targets
            .iter()
            .map(|(p, _)| (p.resource.id, p.component.endpoint))
            .collect::<BTreeSet<_>>();
        // Groups whose members are all lights this controller can reach; setup reuses one
        // with exactly the chosen lights instead of creating another.
        let groups = inventory
            .groups
            .values()
            .filter(|g| {
                g.network_id == network && !g.members.is_empty() && policy.group(inventory, g)
            })
            .filter_map(|g| {
                let members = g
                    .members
                    .iter()
                    .map(|id| index.get(id).copied())
                    .collect::<Option<Vec<_>>>()?;
                if !members
                    .iter()
                    .all(|p| reachable.contains(&(p.resource.id, p.component.endpoint)))
                {
                    return None;
                }
                let members = members
                    .iter()
                    .map(|p| json!({"component_id":p.component.id,"resource_id":p.resource.id,"endpoint":p.component.endpoint}))
                    .collect::<Vec<_>>();
                Some(
                    json!({"id":g.id,"name":g.name,"zigbee_group_id":g.zigbee_group_id,"status":g.status,"members":members,"confirmed_members":g.confirmed_members,"pending_removals":g.pending_removals.len(),"controller":g.controller}),
                )
            })
            .take(LIMIT)
            .collect::<Vec<_>>();
        let own = links
            .iter()
            .filter(|l| {
                l.source.resource.id == resource.id && l.source.component.endpoint == endpoint
            })
            .take(LIMIT)
            .map(|l| link_json(inventory, &index, l))
            .collect::<Vec<_>>();
        let listed = targets
            .iter()
            .take(LIMIT)
            .map(|(point, clusters)| {
                let mut value = point.json();
                value["clusters"] = json!(clusters);
                value
            })
            .collect::<Vec<_>>();
        controls.push(json!({"component_id":source.component.id,"key":source.component.key,"endpoint":endpoint,"clusters":sent,
            "targets":listed,"targets_truncated":targets.len() > LIMIT,"groups":groups,"links":own}));
    }
    let mut controlled_by = vec![];
    for link in links.iter().filter(|l| l.source.resource.id != resource.id) {
        for (light, state) in lights(inventory, &index, link) {
            if light.resource.id != resource.id || controlled_by.len() >= LIMIT {
                continue;
            }
            let group = group(inventory, link).map(|g| json!({"id":g.id,"name":g.name}));
            controlled_by.push(
                json!({"controller":link.source.json(),"destination":link.destination,"group":group,
                "light":light.json(),"bindings":bindings_json(link),"state":state}),
            );
        }
    }
    json!({"resource_id":resource.id,"network_id":network,"name":resource.name,"may_sleep":may_sleep(inventory, resource),
        "sends_only_to_gateway":gateway_only(resource),"controls":controls,"controlled_by":controlled_by,"free_group_id":crate::groups::free_zigbee_group_id(inventory, network).ok()})
}

/// Devices with an endpoint that sends On/Off commands, sorted by name.
fn controllers(inventory: &Inventory, policy: &Policy) -> Value {
    let mut found = inventory
        .resources
        .values()
        .filter(|r| r.left_at.is_none() && policy.resource(r))
        .filter_map(|r| {
            let controls = endpoints(inventory, r, true)
                .into_iter()
                .filter_map(|(endpoint, clusters)| {
                    representative(r, endpoint, "zeesm.button").map(|p| {
                        json!({"component_id":p.component.id,"key":p.component.key,"endpoint":endpoint,"clusters":clusters})
                    })
                })
                .collect::<Vec<_>>();
            (!controls.is_empty()).then_some((r, controls))
        })
        .collect::<Vec<_>>();
    found.sort_by(|(a, _), (b, _)| (&a.name, a.id).cmp(&(&b.name, b.id)));
    let truncated = found.len() > LIMIT;
    let items = found
        .into_iter()
        .take(LIMIT)
        .map(|(r, controls)| {
            json!({"resource_id":r.id,"network_id":r.network_id,"name":r.name,"model":r.model,"may_sleep":may_sleep(inventory, r),"controls":controls})
        })
        .collect::<Vec<_>>();
    json!({"items":items,"truncated":truncated})
}

/// Without an ID: the controllers the principal may read. With a resource ID: that device's
/// direct-control view. Requires `read`, checked by the caller, and the resource's grant.
pub fn query(inventory: &Inventory, policy: &Policy, id: Option<&str>) -> ApiResult<Value> {
    let Some(id) = id else {
        return Ok(controllers(inventory, policy));
    };
    let id = id
        .parse::<Uuid>()
        .map_err(|_| ApiError::invalid("invalid ID"))?;
    let resource = inventory
        .resources
        .get(&id)
        .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
    if !policy.resource(resource) {
        return Err(ApiError::new(
            403,
            "permission_denied",
            "resource outside grants",
        ));
    }
    Ok(view(inventory, policy, resource))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NETWORK: Uuid = Uuid::from_u128(1);
    fn admin() -> Policy {
        Policy {
            admin: true,
            scopes: vec!["read".into()],
            networks: vec![],
            resources: vec![],
        }
    }
    /// A device with one endpoint, one component per capability and the given clusters.
    fn device(
        inventory: &mut Inventory,
        index: u128,
        name: &str,
        capabilities: &[(&str, &str)],
        input: &[u16],
        output: &[u16],
    ) -> Vec<Uuid> {
        let id = Uuid::from_u128(index << 8);
        let components = capabilities
            .iter()
            .enumerate()
            .map(|(n, (key, capability))| Component {
                id: Uuid::from_u128((index << 8) + n as u128 + 1),
                key: (*key).into(),
                endpoint: 1,
                capabilities: vec![Capability::from(json!({"id":capability}))],
            })
            .collect::<Vec<_>>();
        let ids = components.iter().map(|c| c.id).collect();
        let ieee = format!("0x{:016x}", 0x00124b0000000000u64 + index as u64);
        inventory.resources.insert(
            id,
            Resource {
                ha_exposure: HaExposure::None,
                interview: Default::default(),
                custom_name: false,
                left_at: None,
                availability_settings: None,
                joined_at: None,
                id,
                network_id: NETWORK,
                revision: "1".into(),
                name: name.into(),
                external_ids: crate::model::ExternalIds::ieee_only(&ieee),
                components,
                availability: "online".into(),
                manufacturer: "test".into(),
                model: name.into(),
                profile_id: "test".into(),
            },
        );
        inventory.descriptors.insert(
            id,
            crate::radio::Description {
                ieee,
                manufacturer: "test".into(),
                model: name.into(),
                endpoint: 1,
                clusters: input.to_vec(),
                profile_id: Some(0x0104),
                device_id: Some(0x0100),
                device_version: Some(0),
                output_clusters: output.to_vec(),
                firmware: None,
                identity_bytes: Default::default(),
                interview_attributes: vec![],
                additional_endpoints: vec![],
                node: None,
            }
            .into(),
        );
        ids
    }
    fn binding(
        inventory: &mut Inventory,
        source: Uuid,
        cluster: u16,
        kind: &str,
        destination: Uuid,
        status: &str,
    ) -> Uuid {
        let id = Uuid::new_v4();
        inventory.bindings.insert(
            id,
            Binding {
                id,
                network_id: NETWORK,
                revision: "1".into(),
                source,
                cluster,
                destination: Target {
                    kind: kind.into(),
                    id: destination.to_string(),
                },
                observed_revision: if status == "confirmed" {
                    Some("1".into())
                } else {
                    None
                },
                status: status.into(),
                removed_at: None,
                origin: None,
                removing: false,
            },
        );
        id
    }
    fn fixture() -> (Inventory, Uuid, Uuid, Uuid, Uuid) {
        let mut inventory = Inventory::default();
        let remote = device(
            &mut inventory,
            1,
            "Hall dimmer",
            &[("battery", "zeesm.battery"), ("actions", "zeesm.button")],
            &[0, 1],
            &[6, 8, 0x0300, 0x19],
        )[1];
        let lamp = device(
            &mut inventory,
            2,
            "Kitchen lamp",
            &[("light", "zeesm.switch")],
            &[0, 6, 8],
            &[0x19],
        )[0];
        let plug = device(
            &mut inventory,
            3,
            "Desk plug",
            &[("output", "zeesm.switch")],
            &[0, 6],
            &[],
        )[0];
        let sensor = device(
            &mut inventory,
            4,
            "Hall sensor",
            &[("temperature", "zeesm.temperature")],
            &[0, 1026],
            &[],
        )[0];
        (inventory, remote, lamp, plug, sensor)
    }

    #[test]
    fn candidates_offer_only_clusters_both_sides_support() {
        let (inventory, remote, lamp, plug, _) = fixture();
        let listed = query(&inventory, &admin(), None).unwrap();
        assert_eq!(listed["items"].as_array().unwrap().len(), 1, "{listed}");
        assert_eq!(
            listed["items"][0]["controls"][0]["component_id"],
            json!(remote)
        );
        let id = Uuid::from_u128(1 << 8).to_string();
        let view = query(&inventory, &admin(), Some(id.as_str())).unwrap();
        assert_eq!(view["may_sleep"], true);
        assert_eq!(view["sends_only_to_gateway"], false);
        let control = &view["controls"][0];
        assert_eq!(control["clusters"], json!([6, 8, 0x0300]));
        let targets = control["targets"].as_array().unwrap();
        assert_eq!(targets.len(), 2, "{view}");
        // Sorted by name: the plug, then the lamp; the sensor and the remote are not offered.
        assert_eq!(targets[0]["component_id"], json!(plug));
        assert_eq!(targets[0]["clusters"], json!([6]));
        assert_eq!(targets[1]["component_id"], json!(lamp));
        assert_eq!(targets[1]["clusters"], json!([6, 8]));
        assert_eq!(view["free_group_id"], 1);
        let lamp_resource = Uuid::from_u128(2 << 8).to_string();
        let lamp_view = query(&inventory, &admin(), Some(lamp_resource.as_str())).unwrap();
        assert!(lamp_view["controls"].as_array().unwrap().is_empty());
        assert!(!controller(&inventory, NETWORK, lamp));
        assert!(controller(&inventory, NETWORK, remote));
    }

    #[test]
    fn links_separate_requested_from_confirmed_and_keep_shared_groups() {
        let (mut inventory, remote, lamp, plug, sensor) = fixture();
        let group = Uuid::new_v4();
        inventory.groups.insert(
            group,
            Group {
                id: group,
                network_id: NETWORK,
                name: "Remote: Hall dimmer".into(),
                revision: "1".into(),
                zigbee_group_id: 1,
                members: vec![lamp, plug],
                pending_removals: vec![],
                confirmed_members: vec![lamp],
                observed_revision: None,
                status: "partial".into(),
                outcomes: vec![
                    json!({"component_id":lamp,"status":"confirmed"}),
                    json!({"component_id":plug,"status":"failed"}),
                ],
                left_on_devices: vec![],
                controller: Some(remote),
            },
        );
        binding(&mut inventory, remote, 6, "group", group, "confirmed");
        binding(&mut inventory, remote, 8, "group", group, "pending");
        // Reporting to zeesm and a sensor cluster are not direct control.
        binding(&mut inventory, remote, 6, "network", NETWORK, "confirmed");
        binding(
            &mut inventory,
            remote,
            1026,
            "component",
            sensor,
            "confirmed",
        );
        let id = Uuid::from_u128(1 << 8).to_string();
        let view = query(&inventory, &admin(), Some(id.as_str())).unwrap();
        let links = view["controls"][0]["links"].as_array().unwrap();
        assert_eq!(links.len(), 1, "{view}");
        let link = &links[0];
        assert_eq!(link["state"], "failed");
        assert_eq!(link["group_removable"], true);
        assert_eq!(link["bindings"][0]["state"], "confirmed");
        assert_eq!(link["bindings"][1]["state"], "requested");
        assert_eq!(link["lights"][0]["state"], "confirmed");
        assert_eq!(link["lights"][1]["state"], "failed");
        let lamp_resource = Uuid::from_u128(2 << 8).to_string();
        let lamp_view = query(&inventory, &admin(), Some(lamp_resource.as_str())).unwrap();
        assert_eq!(lamp_view["controlled_by"][0]["state"], "confirmed");
        assert_eq!(
            lamp_view["controlled_by"][0]["controller"]["component_id"],
            json!(remote)
        );
        // The group is shared once another controller binding uses it.
        let other = device(
            &mut inventory,
            5,
            "Wall switch",
            &[("actions", "zeesm.button")],
            &[0],
            &[6],
        )[0];
        binding(&mut inventory, other, 6, "group", group, "confirmed");
        let view = query(&inventory, &admin(), Some(id.as_str())).unwrap();
        assert_eq!(view["controls"][0]["links"][0]["group_removable"], false);
        assert_eq!(view["controls"][0]["groups"][0]["id"], json!(group));
        assert_eq!(view["free_group_id"], 2);
    }

    #[test]
    fn models_that_send_only_to_the_gateway_are_not_controllers() {
        let (mut inventory, _, lamp, _, _) = fixture();
        let button = device(
            &mut inventory,
            6,
            "SNZB-01P",
            &[("battery", "zeesm.battery"), ("actions", "zeesm.button")],
            &[0, 1],
            &[6],
        )[1];
        let id = Uuid::from_u128(6 << 8);
        // The same model identifier from another manufacturer is not known to ignore bindings.
        assert!(controller(&inventory, NETWORK, button));
        inventory.resources.get_mut(&id).unwrap().manufacturer = "eWeLink".into();
        assert!(!controller(&inventory, NETWORK, button));
        let listed = query(&inventory, &admin(), None).unwrap();
        let names = listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["name"].clone())
            .collect::<Vec<_>>();
        assert_eq!(names, [json!("Hall dimmer")], "{listed}");
        // A binding it stored to a light is not direct control, on either page.
        binding(&mut inventory, button, 6, "component", lamp, "confirmed");
        let view = query(&inventory, &admin(), Some(id.to_string().as_str())).unwrap();
        assert_eq!(view["sends_only_to_gateway"], true);
        assert!(view["controls"].as_array().unwrap().is_empty(), "{view}");
        let lamp_resource = Uuid::from_u128(2 << 8).to_string();
        let lamp_view = query(&inventory, &admin(), Some(lamp_resource.as_str())).unwrap();
        assert!(
            lamp_view["controlled_by"].as_array().unwrap().is_empty(),
            "{lamp_view}"
        );
    }
}
