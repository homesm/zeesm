use serde_json::json;
use std::io::Write;
use uuid::Uuid;
use zeesm::{backup_application::Snapshot, model::*};
fn inventory() -> (Inventory, Uuid, Uuid) {
    let network = Uuid::new_v4();
    let device = Uuid::new_v4();
    let mut i = Inventory::default();
    let n:Network=serde_json::from_value(json!({"id":network,"name":"Saved mesh","backend":"emulator","state":"stopped","revision":"1","channel":15,"permit_join_until":null,"firmware":"emulator/1","coordinator_identity":{"coordinator_ieee":"0x00124b0000000001","extended_pan_id":"0x00124b0000000002","pan_id":6754}})).unwrap();
    i.networks.insert(network, n);
    // Unknown devices with no supported capabilities must remain recoverable.
    i.resources.insert(
        device,
        Resource {
            ha_exposure: Default::default(),
            interview: Default::default(),
            custom_name: false,
            left_at: None,
            availability_settings: None,
            joined_at: None,
            id: device,
            network_id: network,
            revision: "1".into(),
            name: "Unknown device".into(),
            external_ids: ExternalIds::ieee_only("0x00124b0000000003"),
            components: vec![],
            availability: "online".into(),
            manufacturer: "Example".into(),
            model: "Unmapped".into(),
            profile_id: "unsupported".into(),
        },
    );
    (i, network, device)
}
#[test]
fn application_backup_keeps_network_identity_and_unknown_devices_without_host_or_transient_state() {
    let (mut i, n, d) = inventory();
    let other = Uuid::new_v4();
    let mut other_network = i.networks[&n].clone();
    other_network.id = other;
    i.networks.insert(other, other_network);
    i.revoked_principals
        .insert("private-authority-history".into());
    i.state.insert(
        "unrelated".into(),
        Observation {
            value: json!("private-transient-marker"),
            quality: "known".into(),
            observed_at: None,
            source: "test".into(),
            revision: 1,
            stale: false,
        },
    );
    let snapshot = Snapshot::capture(&i, n).unwrap();
    let mut bytes = vec![];
    snapshot.write(&mut bytes).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("private-authority-history"));
    assert!(!String::from_utf8_lossy(&bytes).contains("private-transient-marker"));
    let restored = Snapshot::read(&mut bytes.as_slice())
        .unwrap()
        .into_candidate()
        .unwrap();
    assert_eq!(restored.networks.len(), 1);
    assert_eq!(restored.networks[&n].id, n);
    assert_eq!(restored.resources[&d].id, d);
    assert_eq!(restored.resources[&d].availability, "unavailable");
    assert!(!restored.networks[&n].autostart);
    assert!(
        restored.state.is_empty()
            && restored.managed_credentials.is_empty()
            && restored.revoked_principals.is_empty()
    );
}
#[test]
fn application_backup_rejects_large_record_hints_tags_corrupt_identity_and_trailers() {
    let (i, n, _) = inventory();
    let mut bytes = vec![];
    Snapshot::capture(&i, n).unwrap().write(&mut bytes).unwrap();
    for (offset, value) in [(2, 0x9f), (7, 0x9f), (8, 15), (9, 0x7a)] {
        let mut bad = bytes.clone();
        bad[offset] = value;
        assert!(Snapshot::read(&mut bad.as_slice()).is_err());
    }
    let mut bad = bytes.clone();
    bad[10..14].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(Snapshot::read(&mut bad.as_slice()).is_err());
    let mut bad = bytes.clone();
    bad.push(0);
    assert!(Snapshot::read(&mut bad.as_slice()).is_err());
    for length in [0, 6, 14, bytes.len() - 1] {
        assert!(Snapshot::read(&mut &bytes[..length]).is_err());
    }
    let mut bad = i.clone();
    bad.resources.values_mut().next().unwrap().network_id = Uuid::new_v4();
    // A direct hostile snapshot, unlike capture's network filtering.
    assert!(Snapshot { inventory: bad }.validate().is_err());
}
#[test]
fn application_backup_roundtrips_through_encrypted_envelope_and_validates_before_use() {
    let (i, n, d) = inventory();
    let snapshot = Snapshot::capture(&i, n).unwrap();
    let identity = zeesm::backup_archive::generate_identity();
    let mut out = vec![];
    let manifest = zeesm::backup_archive::Manifest {
        kind: "zeesm-backup".into(),
        schema_version: 1,
        created_at: now(),
        network_id: n,
        source_backend: "emulator".into(),
        source_firmware: "fixture/1".into(),
        coordinator_ieee: "0x00124b0000000001".into(),
        security_state_complete: false,
        exclusions: vec![
            "api_credentials".into(),
            "browser_sessions".into(),
            "tls_private_keys".into(),
            "radio_security".into(),
            "transient_observations".into(),
        ],
        files: vec![],
    };
    let encode = |w: &mut dyn Write| snapshot.write(w);
    let empty = |w: &mut dyn Write| -> anyhow::Result<()> { Ok(w.write_all(b"{}")?) };
    let inputs = [
        zeesm::backup_archive::Input {
            name: "application.cbor",
            encode: &encode,
        },
        zeesm::backup_archive::Input {
            name: "coordinator.json",
            encode: &empty,
        },
        zeesm::backup_archive::Input {
            name: "catalog.json",
            encode: &empty,
        },
        zeesm::backup_archive::Input {
            name: "identity-map.json",
            encode: &empty,
        },
    ];
    zeesm::backup_archive::write(
        &mut out,
        &[identity.to_public().to_string()],
        manifest,
        &inputs,
    )
    .unwrap();
    let (_, mut values) = zeesm::backup_archive::read(out.as_slice(), &identity, |name, r| {
        if name == "application.cbor" {
            Ok(Some(Snapshot::read(r)?))
        } else {
            Ok(None)
        }
    })
    .unwrap();
    let restored = values.remove(0).unwrap().into_candidate().unwrap();
    assert_eq!(restored.resources[&d].id, d);
}

fn with_management() -> (Inventory, Uuid, Uuid, Uuid, Uuid, Uuid) {
    let (mut i, network, device) = inventory();
    let component = Uuid::new_v4();
    let r = i.resources.get_mut(&device).unwrap();
    r.components.push(Component {
        id: component,
        key: "switch".into(),
        endpoint: 1,
        capabilities: vec![capability("zeesm.switch@1").into()],
    });
    let descriptor = serde_json::from_value(json!({"ieee":r.external_ids.ieee(),"manufacturer":"Example","model":"Switch","endpoint":1,"clusters":[6]})).unwrap();
    i.descriptors.insert(device, descriptor);
    let group = Uuid::new_v4();
    i.groups.insert(
        group,
        Group {
            id: group,
            network_id: network,
            name: "Lights".into(),
            revision: "2".into(),
            zigbee_group_id: 1,
            members: vec![component],
            pending_removals: vec![],
            confirmed_members: vec![component],
            observed_revision: Some("2".into()),
            status: "confirmed".into(),
            outcomes: vec![json!({"old":"private-observation-marker"})],
            left_on_devices: vec![],
            controller: None,
        },
    );
    let binding = Uuid::new_v4();
    i.bindings.insert(
        binding,
        zeesm::bindings::Binding {
            id: binding,
            network_id: network,
            revision: "1".into(),
            source: component,
            cluster: 6,
            destination: Target {
                kind: "group".into(),
                id: group.to_string(),
            },
            observed_revision: Some("1".into()),
            status: "confirmed".into(),
            removed_at: None,
            origin: None,
            removing: false,
        },
    );
    let scene = Uuid::new_v4();
    i.scenes.insert(
        scene,
        zeesm::scenes::Scene {
            id: scene,
            network_id: network,
            name: "Lights on".into(),
            revision: "1".into(),
            execution: "device".into(),
            group_id: Some(group),
            zigbee_scene_id: Some(1),
            targets: vec![zeesm::scenes::Values {
                component_id: component,
                values: [("on".into(), json!(true))].into(),
            }],
            pending_removals: vec![],
            left_on_devices: vec![],
            target_revisions: [(component, "1".into())].into(),
            observed_revision: Some("1".into()),
            status: "confirmed".into(),
            removed_at: None,
            outcomes: vec![json!({"old":"private-observation-marker"})],
        },
    );
    (i, network, device, group, binding, scene)
}
#[test]
fn application_backup_preserves_deleted_identity_and_cleanup_without_replaying_observations() {
    let (mut i, n, device, group, binding, scene) = with_management();
    let resource = i.resources.remove(&device).unwrap();
    let descriptor = i.descriptors.remove(&device);
    i.removed_resources.insert(
        device,
        RemovedResource {
            id: device,
            resource,
            descriptor,
            assignment: Some("example/switch".into()),
            removed_at: now(),
        },
    );
    let removed = i.groups.remove(&group).unwrap();
    i.removed_groups.insert(
        group,
        RemovedGroup {
            group: removed,
            removed_at: now(),
        },
    );
    i.bindings.get_mut(&binding).unwrap().status = "removed".into();
    i.bindings.get_mut(&binding).unwrap().removed_at = Some(now());
    i.scenes.get_mut(&scene).unwrap().status = "removed".into();
    i.scenes.get_mut(&scene).unwrap().removed_at = Some(now());
    let mut bytes = vec![];
    Snapshot::capture(&i, n).unwrap().write(&mut bytes).unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("private-observation-marker"));
    let restored = Snapshot::read(&mut bytes.as_slice())
        .unwrap()
        .into_candidate()
        .unwrap();
    assert!(restored.resources.is_empty() && restored.groups.is_empty());
    assert_eq!(restored.removed_resources[&device].resource.id, device);
    assert_eq!(
        restored.removed_resources[&device].assignment.as_deref(),
        Some("example/switch")
    );
    assert_eq!(restored.bindings[&binding].status, "removed");
    assert_eq!(restored.scenes[&scene].status, "removed");
    assert!(
        restored.removed_groups[&group]
            .group
            .confirmed_members
            .is_empty()
    );
    assert!(restored.scenes[&scene].observed_revision.is_none());
    let mut bad = i.clone();
    bad.removed_resources
        .get_mut(&device)
        .unwrap()
        .descriptor
        .as_mut()
        .unwrap()
        .ieee = "0x00124b0000000099".into();
    assert!(Snapshot { inventory: bad }.validate().is_err());
    let mut bad = i;
    bad.removed_groups.get_mut(&group).unwrap().removed_at = "invalid".into();
    assert!(Snapshot { inventory: bad }.validate().is_err());
}
#[test]
fn application_backup_rejects_aliasing_and_inconsistent_management_records() {
    let (i, n, device, group, binding, scene) = with_management();
    Snapshot::capture(&i, n).unwrap();
    let c = i.resources[&device].components[0].id;
    let mut bad = i.clone();
    bad.groups.get_mut(&group).unwrap().pending_removals.push(c);
    assert!(Snapshot { inventory: bad }.validate().is_err());
    let mut bad = i.clone();
    let mut alias = bad.resources[&device].clone();
    alias.id = Uuid::new_v4();
    alias.components.clear();
    bad.resources.insert(alias.id, alias);
    assert!(Snapshot { inventory: bad }.validate().is_err());
    let mut bad = i.clone();
    bad.bindings.get_mut(&binding).unwrap().destination = Target {
        kind: "component".into(),
        id: c.to_string(),
    };
    assert!(Snapshot { inventory: bad }.validate().is_err());
    for value in [json!(123), json!("true"), json!(null)] {
        let mut bad = i.clone();
        bad.scenes.get_mut(&scene).unwrap().targets[0]
            .values
            .insert("on".into(), value);
        assert!(Snapshot { inventory: bad }.validate().is_err());
    }
    let mut bad = i.clone();
    bad.scenes.get_mut(&scene).unwrap().targets[0]
        .values
        .insert("unexpected".into(), json!(true));
    assert!(Snapshot { inventory: bad }.validate().is_err());
    let mut bad = i.clone();
    bad.scenes.get_mut(&scene).unwrap().execution = "host".into();
    assert!(Snapshot { inventory: bad }.validate().is_err());
    let mut bad = i.clone();
    let mut other = bad.scenes[&scene].clone();
    other.id = Uuid::new_v4();
    bad.scenes.insert(other.id, other);
    assert!(Snapshot { inventory: bad }.validate().is_err());
    // A removed scene's old device key may be reused without reviving that record.
    let mut good = i;
    let mut old = good.scenes[&scene].clone();
    old.id = Uuid::new_v4();
    old.status = "removed".into();
    old.removed_at = Some(now());
    good.scenes.insert(old.id, old);
    Snapshot::capture(&good, n).unwrap();
}
