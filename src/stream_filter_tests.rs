use super::*;
use serde_json::json;

#[test]
fn report_lookup_hint_preserves_current_permissions_filters_and_retirement_semantics() {
    let resource_id = Uuid::new_v4();
    let network = Uuid::new_v4();
    let component = Uuid::new_v4();
    let other = Uuid::new_v4();
    let resource: Resource = serde_json::from_value(json!({
        "id":resource_id,"network_id":network,"revision":"1","name":"device",
        "external_ids":{},"components":[{"id":component,"key":"switch","endpoint":1,"capabilities":[]}],
        "availability":"available","manufacturer":"fixture","model":"fixture","profile_id":"fixture"
    })).unwrap();
    let mut inventory = Inventory::default();
    inventory.resources.insert(resource_id, resource.clone());
    let mut change = Change {
        owner_resource: Some(resource_id),
        cursor: Cursor {
            epoch: Uuid::nil(),
            seq: "1".into(),
        },
        kind: "state".into(),
        target: Target {
            kind: "component".into(),
            id: component.to_string(),
        },
        data: json!({}),
        observed_at: now(),
    };
    for lifecycle in 0..5 {
        match lifecycle {
            1 => inventory
                .resources
                .get_mut(&resource_id)
                .unwrap()
                .components
                .clear(),
            2 => {
                inventory.resources.remove(&resource_id);
                inventory.removed_resources.insert(
                    resource_id,
                    RemovedResource {
                        id: resource_id,
                        resource: resource.clone(),
                        descriptor: None,
                        assignment: None,
                        removed_at: now(),
                    },
                );
            }
            3 => inventory.removed_resources.clear(),
            4 => {
                inventory.resources.insert(resource_id, resource.clone());
            }
            _ => {}
        }
        for hint in [Some(resource_id), Some(other), None] {
            change.owner_resource = hint;
            for admin in [true, false] {
                for grants in [vec![], vec![resource_id], vec![other]] {
                    for networks in [vec![], vec![network], vec![other]] {
                        let policy = Policy {
                            admin,
                            scopes: vec!["read".into()],
                            networks,
                            resources: grants.clone(),
                        };
                        for network_filter in [vec![], vec![network], vec![other]] {
                            for resource_filter in [vec![], vec![resource_id], vec![other]] {
                                for component_filter in [vec![], vec![component], vec![other]] {
                                    for kind in [
                                        vec![],
                                        vec!["state".to_string()],
                                        vec!["operation".to_string()],
                                    ] {
                                        let filter = Filter {
                                            networks: network_filter.iter().copied().collect(),
                                            resources: resource_filter.iter().copied().collect(),
                                            components: component_filter.iter().copied().collect(),
                                            kinds: kind.into_iter().collect(),
                                        };
                                        let expected =
                                            filter.change(&inventory, &change.kind, &change.target)
                                                && (policy.admin
                                                    || policy.target(&inventory, &change.target));
                                        assert_eq!(
                                            filter.visible_change(
                                                &inventory,
                                                &policy,
                                                &change.kind,
                                                &change.target,
                                                change.owner_resource
                                            ),
                                            expected,
                                            "lifecycle={lifecycle}, hint={hint:?}, admin={admin}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn resource_hint_is_never_sent_or_accepted_on_the_wire() {
    let owner = Uuid::new_v4();
    let mut wire = json!({"cursor":{"epoch":Uuid::nil(),"seq":"1"},"kind":"state",
        "target":{"kind":"component","id":Uuid::new_v4()},"data":{},"observed_at":now(),
        "owner_resource":owner});
    let mut parsed: Change = serde_json::from_value(wire.clone()).unwrap();
    assert!(parsed.owner_resource.is_none());
    parsed.owner_resource = Some(owner);
    wire.as_object_mut().unwrap().remove("owner_resource");
    assert_eq!(serde_json::to_value(parsed).unwrap(), wire);
}
