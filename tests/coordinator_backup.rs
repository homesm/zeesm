use serde_json::{Value, json};
use zeesm::coordinator_backup::{Backup, Key};
fn document() -> Value {
    // Key bytes exist only in this ephemeral test process, never in retained fixtures.
    json!({"metadata":{"format":"zigpy/open-coordinator-backup","version":1,"source":"zeesm-test@1","internal":{"ignored":"non-critical metadata"}},
        "stack_specific":{"zstack":{"tclk_seed":Key::generate()}},
        "coordinator_ieee":"00124B0000000001","pan_id":"1A62","extended_pan_id":"00124B0000000002",
        "channel":15,"channel_mask":[11,15],"security_level":5,"nwk_update_id":0,
        "network_key":{"key":Key::generate(),"sequence_number":0,"frame_counter":123456},
        "devices":[{"ieee_address":"00124B0000000003","nwk_address":null,
            "link_key":{"key":Key::generate(),"rx_counter":100,"tx_counter":200}}]})
}
fn parse(v: &Value) -> anyhow::Result<Backup> {
    Backup::read(&mut serde_json::to_vec(v)?.as_slice())
}
#[test]
fn portable_backup_keeps_full_keys_counters_and_normalizes_address_byte_order() {
    let value = document();
    let a = parse(&value).unwrap();
    assert_eq!(a.identity().coordinator_ieee, "0x00124b0000000001");
    assert_eq!(a.identity().pan_id, 0x1a62);
    assert!(a.devices[0].is_child);
    assert_eq!(a.network_key.frame_counter, 123456);
    let b = parse(&serde_json::to_value(&a).unwrap()).unwrap();
    assert!(a.network_key.key.same(&b.network_key.key));
    assert!(
        a.devices[0]
            .link_key
            .as_ref()
            .unwrap()
            .key
            .same(&b.devices[0].link_key.as_ref().unwrap().key)
    );
    assert!(
        a.stack_specific
            .zstack
            .as_ref()
            .unwrap()
            .tclk_seed
            .as_ref()
            .unwrap()
            .same(
                b.stack_specific
                    .zstack
                    .as_ref()
                    .unwrap()
                    .tclk_seed
                    .as_ref()
                    .unwrap()
            )
    );
    assert_eq!(
        serde_json::to_value(a).unwrap()["metadata"].get("internal"),
        None
    );
}
#[test]
fn portable_backup_rejects_incomplete_ambiguous_and_out_of_range_security_records() {
    let original = document();
    let variants = [
        ("/network_key/key", json!("not-a-key-secret-marker")),
        ("/network_key/frame_counter", json!(4294967296u64)),
        ("/network_key/frame_counter", json!(-1)),
        ("/network_key/sequence_number", json!(256)),
        ("/devices/0/link_key/key", json!("0000000000000000")),
        ("/devices/0/link_key/rx_counter", json!(1.5)),
        (
            "/devices/0/ieee_address",
            original["coordinator_ieee"].clone(),
        ),
        ("/devices/0/nwk_address", json!("FFFF")),
        ("/coordinator_ieee", json!("0x00124b0000000001")),
        ("/pan_id", json!("1A62garbage")),
        ("/extended_pan_id", json!("0000000000000000")),
        ("/channel_mask", json!([15, 15])),
        ("/channel_mask", json!([11])),
        ("/security_level", json!(8)),
        ("/metadata/format", json!("another-format")),
        ("/metadata/version", json!(2)),
        ("/metadata/source", json!("unversioned")),
        (
            "/stack_specific",
            json!({"unknown":{"required_security_state":true}}),
        ),
    ];
    for (path, value) in variants {
        let mut bad = original.clone();
        *bad.pointer_mut(path).unwrap() = value;
        let error = parse(&bad)
            .err()
            .expect("accepted malformed coordinator backup")
            .to_string();
        assert!(!error.contains("secret-marker"));
    }
    for name in ["metadata", "devices", "network_key", "coordinator_ieee"] {
        let mut bad = original.clone();
        bad.as_object_mut().unwrap().remove(name);
        assert!(parse(&bad).is_err());
    }
    let mut bad = original.clone();
    let duplicate = bad["devices"][0].clone();
    bad["devices"].as_array_mut().unwrap().push(duplicate);
    assert!(parse(&bad).is_err());
    let mut bad = original.clone();
    bad["devices"][0]["unknown_counter"] = json!(123);
    assert!(parse(&bad).is_err());
    let mut duplicate = serde_json::to_string(&original).unwrap();
    duplicate.insert_str(1, "\"security_level\":0,");
    assert!(Backup::read(&mut duplicate.as_bytes()).is_err());
}
#[test]
fn portable_backup_bounds_input_and_does_not_invent_counter_freshness() {
    let mut value = document();
    value["network_key"]["frame_counter"] = json!(u32::MAX);
    // Saturation is valid historical format data; activation must refuse reuse.
    let backup = parse(&value).unwrap();
    assert_eq!(backup.network_key.frame_counter, u32::MAX);
    let mut oversized = std::io::repeat(b' ');
    assert!(Backup::read(&mut oversized).is_err());
    let mut extra = serde_json::to_vec(&value).unwrap();
    extra.extend_from_slice(b"{}");
    assert!(Backup::read(&mut extra.as_slice()).is_err());
}
