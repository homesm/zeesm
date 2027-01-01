use age::secrecy::ExposeSecret;
use serde_json::{Value, json};
use std::io::Write;
use uuid::Uuid;
use zeesm::{
    backup_application::Snapshot,
    backup_archive::{self, Input, Manifest},
    backup_bundle::{self, ValidationError},
    coordinator_backup::Key,
    model::*,
};

struct Fixture {
    manifest: Manifest,
    application: Snapshot,
    portable: Option<Value>,
    native: Option<Value>,
    identities: Value,
    catalog: Value,
    connectors: Option<Value>,
}
impl Fixture {
    fn new() -> Self {
        let network = Uuid::new_v4();
        let device = Uuid::new_v4();
        let mut inventory = Inventory::default();
        inventory.networks.insert(
            network,
            serde_json::from_value(json!({
                "id":network,"name":"Saved mesh","backend":"emulator","state":"stopped",
                "revision":"1","channel":15,"permit_join_until":null,"firmware":"zeesm-emulator/1",
                "coordinator_identity":{"coordinator_ieee":"0x00124b0000000001",
                    "extended_pan_id":"0x00124b0000000002","pan_id":6754}
            }))
            .unwrap(),
        );
        inventory.resources.insert(
            device,
            Resource {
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
                ha_exposure: Default::default(),
                interview: Default::default(),
                custom_name: false,
                left_at: None,
                availability_settings: None,
                joined_at: None,
            },
        );
        Self {
            manifest: Manifest {
                kind: "zeesm-backup".into(),
                schema_version: 1,
                created_at: now(),
                network_id: network,
                source_backend: "emulator".into(),
                source_firmware: "zeesm-emulator/1".into(),
                coordinator_ieee: "0x00124b0000000001".into(),
                security_state_complete: true,
                exclusions: [
                    "api_credentials",
                    "browser_sessions",
                    "tls_private_keys",
                    "broker_credentials",
                    "transient_observations",
                ]
                .map(String::from)
                .to_vec(),
                files: vec![],
            },
            application: Snapshot::capture(&inventory, network).unwrap(),
            portable: Some(
                json!({"metadata":{"format":"zigpy/open-coordinator-backup","version":1,"source":"zeesm@0.1"},
                "coordinator_ieee":"00124b0000000001","pan_id":"1a62","extended_pan_id":"00124b0000000002",
                "channel":15,"channel_mask":[15],"security_level":5,"nwk_update_id":0,
                "network_key":{"key":Key::generate(),"sequence_number":0,"frame_counter":200},"devices":[]}),
            ),
            native: None,
            identities: json!({"format":"zeesm-identity-map","schema_version":1,"network_id":network,
                "source":"zeesm","canonical_records":"application.cbor","external_aliases":[]}),
            catalog: json!({"format":"zeesm-catalog-reference","schema_version":1,"fingerprint":"a".repeat(64),
                "revision":"0","selection":null,"trust":"bundled"}),
            connectors: Some(
                json!({"format":"zeesm-connector-settings","schema_version":1,"network_id":network,
                "mqtt":{"base_topic":"zeesm/test","discovery":false},"host_credentials_included":false}),
            ),
        }
    }
    fn ember() -> Self {
        let mut f = Self::new();
        f.manifest.source_backend = "ember".into();
        f.manifest.source_firmware = "EZSP/13/1234".into();
        f.application
            .inventory
            .networks
            .values_mut()
            .next()
            .unwrap()
            .backend = "ezsp".into();
        let p = f.portable.as_mut().unwrap();
        p["stack_specific"] = json!({"ezsp":{}});
        p["devices"] = json!([{"ieee_address":"00124b0000000003","nwk_address":"1234","is_child":false,
            "link_key":{"key":Key::generate(),"rx_counter":123,"tx_counter":456}}]);
        f.native = Some(
            json!({"format":"zeesm-ember-security","version":1,"coordinator":p,
            "extra":{"protocol":13,"stack_version":4660,"security_flags":16,"extended_security_flags":0,
                "trust_center_key":Key::generate(),"aps_frame_counter":100,"alternate_network_key":null,
                "key_table_capacity":1,"child_table_capacity":0,
                "link_metadata":[{"index":0,"ieee":"00124b0000000003",
                    "context":"0400000003000000004b1200000000000000","flags":14}],"children":[]}}),
        );
        f
    }
    fn members(&self) -> Vec<(&'static str, Vec<u8>)> {
        let mut app = vec![];
        self.application.write(&mut app).unwrap();
        let mut members = vec![
            ("application.cbor", app),
            ("catalog.json", serde_json::to_vec(&self.catalog).unwrap()),
            (
                "identity-map.json",
                serde_json::to_vec(&self.identities).unwrap(),
            ),
        ];
        for (name, v) in [
            ("coordinator.json", &self.portable),
            ("coordinator.native", &self.native),
            ("connectors.json", &self.connectors),
        ] {
            if let Some(v) = v {
                members.push((name, serde_json::to_vec(v).unwrap()));
            }
        }
        members
    }
    fn encode(&self, key: &age::x25519::Identity) -> Vec<u8> {
        self.encode_members(key, self.members())
    }
    fn encode_members(
        &self,
        key: &age::x25519::Identity,
        members: Vec<(&'static str, Vec<u8>)>,
    ) -> Vec<u8> {
        let serializers: Vec<_> = members
            .iter()
            .map(|(_, bytes)| {
                move |w: &mut dyn Write| -> anyhow::Result<()> { Ok(w.write_all(bytes)?) }
            })
            .collect();
        let inputs: Vec<_> = members
            .iter()
            .zip(&serializers)
            .map(|((name, _), encode)| Input { name, encode })
            .collect();
        let mut out = vec![];
        backup_archive::write(
            &mut out,
            &[key.to_public().to_string()],
            self.manifest.clone(),
            &inputs,
        )
        .unwrap();
        out
    }
}
#[test]
fn bundle_validates_all_members_and_preserves_unknown_devices_without_restore_authority() {
    let key = zeesm::backup_archive::generate_identity();
    for mut f in [Fixture::new(), Fixture::ember()] {
        for connectors in [true, false] {
            if !connectors {
                f.connectors = None;
            }
            let bytes = f.encode(&key);
            let b = backup_bundle::read(bytes.as_slice(), &key).unwrap();
            assert_eq!(b.manifest().network_id, f.manifest.network_id);
            assert_eq!(b.application().inventory.resources.len(), 1);
            assert_eq!(b.connectors().is_some(), connectors);
            let report = b.report();
            assert_eq!(report["validation"], "archive_consistency");
            assert_eq!(report["restore_authorized"], false);
            assert_eq!(report["records"]["devices"], 1);
            assert_eq!(report["native_ember_records"], f.native.is_some());
            assert!(
                report["required_destination_checks"]
                    .as_array()
                    .unwrap()
                    .len()
                    >= 5
            );
        }
    }
}
#[test]
fn bundle_handles_native_only_incomplete_and_optional_metadata_without_inventing_keys() {
    let key = zeesm::backup_archive::generate_identity();
    let mut f = Fixture::ember();
    f.portable = None;
    let b = backup_bundle::read(f.encode(&key).as_slice(), &key).unwrap();
    assert!(b.native_ember().is_some());
    assert_eq!(b.coordinator().devices.len(), 1);
    f.native.as_mut().unwrap()["coordinator"]["metadata"]["internal"] =
        json!({"non_critical":"discarded"});
    assert!(backup_bundle::read(f.encode(&key).as_slice(), &key).is_ok());
    f = Fixture::ember();
    f.native = None;
    assert!(matches!(
        backup_bundle::read(f.encode(&key).as_slice(), &key),
        Err(ValidationError::Consistency)
    ));
    f.manifest.security_state_complete = false;
    let b = backup_bundle::read(f.encode(&key).as_slice(), &key).unwrap();
    assert_eq!(b.report()["exporter_claims_complete_security"], false);
    assert_eq!(b.report()["restore_authorized"], false);
}
#[test]
fn bundle_rejects_cross_member_mismatches_even_with_valid_encryption_and_all_checksums() {
    let key = zeesm::backup_archive::generate_identity();
    for case in 0..11 {
        let mut f = Fixture::new();
        match case {
            0 => f.manifest.network_id = Uuid::new_v4(),
            1 => f.manifest.coordinator_ieee = "0x00124b0000000009".into(),
            2 => f.manifest.source_backend = "znp".into(),
            3 => f.portable.as_mut().unwrap()["pan_id"] = json!("1234"),
            4 => f.portable.as_mut().unwrap()["extended_pan_id"] = json!("00124b0000000009"),
            5 => {
                let p = f.portable.as_mut().unwrap();
                p["channel"] = json!(16);
                p["channel_mask"] = json!([16]);
            }
            6 => f.catalog["revision"] = json!("2"),
            7 => f.identities["network_id"] = json!(Uuid::new_v4()),
            8 => f.connectors.as_mut().unwrap()["network_id"] = json!(Uuid::new_v4()),
            9 => f.portable.as_mut().unwrap()["stack_specific"] = json!({"ezsp":{}}),
            10 => {
                f.application
                    .inventory
                    .resources
                    .values_mut()
                    .next()
                    .unwrap()
                    .external_ids = ExternalIds::ieee_only(&f.manifest.coordinator_ieee)
            }
            _ => unreachable!(),
        }
        let encrypted = f.encode(&key);
        assert!(backup_archive::read(encrypted.as_slice(), &key, |_, _| Ok(())).is_ok());
        assert!(
            matches!(
                backup_bundle::read(encrypted.as_slice(), &key),
                Err(ValidationError::Consistency)
            ),
            "case {case}"
        );
    }
}
#[test]
fn bundle_rejects_native_portable_key_counter_and_provenance_disagreement() {
    let key = zeesm::backup_archive::generate_identity();
    for case in 0..8 {
        let mut f = Fixture::ember();
        let p = &mut f.native.as_mut().unwrap()["coordinator"];
        match case {
            0 => p["network_key"]["key"] = serde_json::to_value(Key::generate()).unwrap(),
            1 => p["network_key"]["frame_counter"] = json!(201),
            2 => p["network_key"]["frame_counter"] = json!(199),
            3 => p["network_key"]["sequence_number"] = json!(1),
            4 => p["devices"][0]["link_key"]["tx_counter"] = json!(457),
            5 => p["devices"][0]["link_key"]["rx_counter"] = json!(122),
            6 => {
                p["devices"][0]["link_key"]["key"] = serde_json::to_value(Key::generate()).unwrap()
            }
            7 => f.manifest.source_firmware = "EZSP/14/1234".into(),
            _ => unreachable!(),
        }
        assert!(
            matches!(
                backup_bundle::read(f.encode(&key).as_slice(), &key),
                Err(ValidationError::Consistency)
            ),
            "case {case}"
        );
    }
}
#[test]
fn bundle_metadata_rejects_unsupported_aliases_claims_secrets_duplicates_and_trailers() {
    let key = zeesm::backup_archive::generate_identity();
    for (name, field, value, error) in [
        (
            "identity-map.json",
            "external_aliases",
            json!([{"old":"new"}]),
            ValidationError::IdentityMap,
        ),
        (
            "identity-map.json",
            "source",
            json!("foreign"),
            ValidationError::IdentityMap,
        ),
        (
            "identity-map.json",
            "canonical_records",
            json!("other.cbor"),
            ValidationError::IdentityMap,
        ),
        (
            "catalog.json",
            "trust",
            json!("installed"),
            ValidationError::Catalog,
        ),
        (
            "catalog.json",
            "fingerprint",
            json!("unbounded"),
            ValidationError::Catalog,
        ),
        (
            "catalog.json",
            "revision",
            json!("01"),
            ValidationError::Catalog,
        ),
        (
            "connectors.json",
            "host_credentials_included",
            json!(true),
            ValidationError::Connectors,
        ),
        (
            "connectors.json",
            "mqtt",
            json!({"base_topic":"wild/+","discovery":true}),
            ValidationError::Connectors,
        ),
        (
            "connectors.json",
            "password",
            json!(Uuid::new_v4().to_string()),
            ValidationError::Connectors,
        ),
    ] {
        let mut f = Fixture::new();
        match name {
            "identity-map.json" => f.identities[field] = value,
            "catalog.json" => f.catalog[field] = value,
            _ => f.connectors.as_mut().unwrap()[field] = value,
        }
        assert!(
            matches!(backup_bundle::read(f.encode(&key).as_slice(),&key),Err(e) if e==error),
            "{name} {field}"
        );
    }
    let f = Fixture::new();
    for (name, error) in [
        ("identity-map.json", ValidationError::IdentityMap),
        ("catalog.json", ValidationError::Catalog),
        ("connectors.json", ValidationError::Connectors),
    ] {
        for duplicate in [false, true] {
            let mut members = f.members();
            let bytes = &mut members.iter_mut().find(|(n, _)| *n == name).unwrap().1;
            if duplicate {
                bytes.pop();
                bytes.extend_from_slice(br#", "schema_version":1}"#);
            } else {
                bytes.extend_from_slice(b" {}");
            }
            assert!(
                matches!(backup_bundle::read(f.encode_members(&key,members).as_slice(),&key),Err(e) if e==error)
            );
        }
    }
}
#[test]
fn bundle_checks_catalog_selection_shape_without_trusting_archived_claims() {
    let key = zeesm::backup_archive::generate_identity();
    let mut f = Fixture::new();
    f.catalog["selection"] = json!({"source":{"kind":"installed","generation_id":Uuid::new_v4()},"fingerprint":"a".repeat(64)});
    assert!(matches!(
        backup_bundle::read(f.encode(&key).as_slice(), &key),
        Err(ValidationError::Catalog)
    ));
    f.catalog["trust"] = json!("installed");
    assert_eq!(
        backup_bundle::read(f.encode(&key).as_slice(), &key)
            .unwrap()
            .report()["restore_authorized"],
        false
    );
    f.catalog["selection"]["fingerprint"] = json!("b".repeat(64));
    assert!(matches!(
        backup_bundle::read(f.encode(&key).as_slice(), &key),
        Err(ValidationError::Catalog)
    ));
}
#[test]
fn bundle_never_returns_a_candidate_before_final_authentication_or_integrity_checks() {
    let key = zeesm::backup_archive::generate_identity();
    let f = Fixture::new();
    let encrypted = f.encode(&key);
    for n in [
        0,
        10,
        encrypted.len() / 2,
        encrypted.len() - 17,
        encrypted.len() - 1,
    ] {
        assert!(backup_bundle::read(&encrypted[..n], &key).is_err());
    }
    let mut altered = encrypted.clone();
    let end = altered.len() - 1;
    altered[end] ^= 1;
    assert!(matches!(
        backup_bundle::read(altered.as_slice(), &key),
        Err(ValidationError::Envelope)
    ));
    let mut trailing = encrypted;
    trailing.push(1);
    assert!(matches!(
        backup_bundle::read(trailing.as_slice(), &key),
        Err(ValidationError::Envelope)
    ));
}
#[test]
fn bundle_cli_reports_only_fixed_metadata_and_redacts_failed_parse_input() {
    let dir = tempfile::tempdir().unwrap();
    let identity_path = dir.path().join("identity.key");
    backup_archive::keygen(&identity_path).unwrap();
    let secret = std::fs::read_to_string(&identity_path).unwrap();
    let key: age::x25519::Identity = secret.trim().parse().unwrap();
    let f = Fixture::new();
    let path = dir.path().join("backup.age");
    std::fs::write(&path, f.encode(&key)).unwrap();
    let run = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["backup", "validate", "--archive"])
            .arg(&path)
            .arg("--identity-file")
            .arg(&identity_path)
            .output()
            .unwrap()
    };
    let output = run();
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["network_id"], json!(f.manifest.network_id));
    assert_eq!(report["restore_authorized"], false);
    let marker = Key::generate();
    let marker = serde_json::to_value(marker).unwrap();
    let marker = marker.as_str().unwrap();
    let mut members = f.members();
    members
        .iter_mut()
        .find(|(n, _)| *n == "catalog.json")
        .unwrap()
        .1 = format!("{{\"format\":\"{marker}\"}}").into_bytes();
    std::fs::write(&path, f.encode_members(&key, members)).unwrap();
    let output = run();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("catalog reference"));
    assert!(!error.contains(marker));
    assert!(!error.contains(secret.trim()));
    assert!(!error.contains(key.to_string().expose_secret()));
    assert_eq!(std::fs::read_to_string(&identity_path).unwrap(), secret);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&identity_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!run().status.success());
    }
}

#[test]
fn bundle_normalizes_saved_runtime_claims_before_returning_a_candidate() {
    let key = zeesm::backup_archive::generate_identity();
    let mut f = Fixture::new();
    let network = f
        .application
        .inventory
        .networks
        .values_mut()
        .next()
        .unwrap();
    network.state = "running".into();
    network.autostart = true;
    network.desired_state = "running".into();
    network.coordinator_id = Some(Uuid::new_v4());
    network.identity_coordinator_id = network.coordinator_id;
    network.lifecycle_operation = Some(Uuid::new_v4());
    network.permit_join_until = Some(now());
    f.application
        .inventory
        .resources
        .values_mut()
        .next()
        .unwrap()
        .availability = "online".into();
    let b = backup_bundle::read(f.encode(&key).as_slice(), &key).unwrap();
    let network = &b.application().inventory.networks[&f.manifest.network_id];
    assert_eq!(network.state, "stopped");
    assert_eq!(network.desired_state, "stopped");
    assert!(!network.autostart);
    assert!(network.coordinator_id.is_none() && network.identity_coordinator_id.is_none());
    assert!(network.lifecycle_operation.is_none() && network.permit_join_until.is_none());
    assert_eq!(
        b.application()
            .inventory
            .resources
            .values()
            .next()
            .unwrap()
            .availability,
        "unavailable"
    );
}
