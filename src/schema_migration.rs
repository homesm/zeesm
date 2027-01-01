//! Results of the migration operations: coordinator recovery, moves between radios and
//! imports of other applications' coordinator backups, and storage migration.
use super::*;
fn nullable(value: Value) -> Value {
    json!({"oneOf":[value,{"type":"null"}]})
}
pub(super) fn add(schemas: &mut Value) {
    let ieee = json!({"type":"string","pattern":"^0x[0-9a-f]{16}$"});
    let text = json!({"type":"string","maxLength":128});
    let count = json!({"type":"integer","minimum":0});
    let driver = json!({"type":"string","maxLength":16});
    let devices = json!({"type":"array","maxItems":65536,"items":ieee});
    // What a destination radio type cannot take from the source; members appear only when
    // something was left out.
    schemas["LeftOut"] = object(
        json!({"addresses_learned":devices,"roles_assumed":count,"zigbee4_devices":devices,
            "hashed_trust_center_key":{"const":true},"children_rejoin":count,
            "link_keys_dropped":devices,"source_without_device_tables":{"const":true}}),
        &[],
    );
    // The tables a Z-Stack radio's restore writes into, as the radio reported their sizes.
    let entries = json!({"type":"integer","minimum":0,"maximum":65535});
    schemas["RadioTables"] = object(
        json!({"devices":entries,"derived_keys":entries,"stored_keys":entries}),
        &["devices", "derived_keys", "stored_keys"],
    );
    // A refused move names the coordinator address and the radio as well, and whether the radio
    // holds an older copy of the network, which the move erases first.
    schemas["RadioMove"] = object(
        json!({"from_driver":driver,"to_driver":driver,"from":text,"to":text,"from_label":text,"to_label":text,
            "coordinator_ieee":ieee,"radio":ieee,"address_written":{"type":"boolean"},"left_out":reference("LeftOut"),
            "radio_tables":reference("RadioTables"),"replaces_outdated_copy":{"const":true}}),
        &["from_driver", "to_driver", "from", "to", "left_out"],
    );
    // What a Zigbee2MQTT data directory adds to an import's check: the files read, its MQTT
    // and Home Assistant settings, and its devices, groups and reporting with what is left out.
    let listed = json!({"type":"array","maxItems":32,"items":ieee});
    schemas["Zigbee2mqttImport"] = object(
        json!({"source":{"enum":["folder","archive"]},
            "files":{"type":"array","maxItems":16,"items":{"type":"string","maxLength":128}},
            "base_topic":nullable(json!({"type":"string","maxLength":256})),"adapter":nullable(json!({"type":"string","maxLength":256})),
            "home_assistant":{"type":"boolean"},"home_assistant_identities":count,"default_network_key":{"type":"boolean"},
            "devices":count,"described":count,"named":count,"configured_reportings":count,"groups":count,"group_members":count,
            "left_out":object(json!({"not_described":count,"not_described_devices":listed,"green_power":count,
                "green_power_devices":listed,"names_refused":count,"names_refused_devices":listed,"group_members_waiting":count}),
                &["not_described","not_described_devices","green_power","green_power_devices","names_refused","names_refused_devices","group_members_waiting"])}),
        &[
            "source",
            "files",
            "base_topic",
            "adapter",
            "home_assistant",
            "home_assistant_identities",
            "default_network_key",
            "devices",
            "described",
            "named",
            "configured_reportings",
            "groups",
            "group_members",
            "left_out",
        ],
    );
    schemas["ImportPreflight"] = object(
        json!({"format":{"enum":["open_coordinator_backup","zigpy_network_backup","zigbee2mqtt_configuration"]},"source":text,
            "source_driver":{"enum":["znp","ezsp","deconz","xbee","espzb","zhs","zeesm","unknown"]},
            "zigbee2mqtt":reference("Zigbee2mqttImport"),
            "created_at":nullable(json!({"type":"string","format":"date-time"})),"coordinator_ieee":ieee,
            "pan_id":{"type":"integer","minimum":0,"maximum":65535},"extended_pan_id":ieee,
            "channel":{"type":"integer","minimum":11,"maximum":26},"devices":count,"devices_with_link_keys":count,
            "radio":object(json!({"driver":driver,"firmware":text,"address":ieee,"holds":{"enum":["nothing","this_network","other_network"]}}),&["driver","firmware","address","holds"]),
            "writes_radio":{"type":"boolean"},"address_written":{"type":"boolean"},"counters_bounded":{"type":"boolean"},
            "left_out":nullable(reference("LeftOut")),"importable":{"type":"boolean"},"refusal":nullable(json!({"type":"string","maxLength":64})),
            "radio_tables":reference("RadioTables")}),
        &[
            "format",
            "source",
            "source_driver",
            "created_at",
            "coordinator_ieee",
            "pan_id",
            "extended_pan_id",
            "channel",
            "devices",
            "devices_with_link_keys",
            "radio",
            "writes_radio",
            "address_written",
            "counters_bounded",
            "left_out",
            "importable",
            "refusal",
        ],
    );
    let firmware = object(
        json!({"from":text,"to":text,"from_label":text,"to_label":text}),
        &["from", "to", "from_label", "to_label"],
    );
    // One restore completion serves recovery, backup-radio switches, moves and imports;
    // members beyond the first two describe what this restore did.
    schemas["CoordinatorRestoreResult"] = object(
        json!({"network_id":uuid_schema(),"state":{"const":"stopped"},"security_state_verified":{"type":"boolean"},
            "restored_operation_id":uuid_schema(),"incomplete_devices":devices,"firmware_change":firmware,
            "radio_move":reference("RadioMove"),"address_written":{"const":true},"alternate_network_key_dropped":{"const":true},
            "radio_adopted":ieee,"coordinator_checkpoint_restorable":{"type":"boolean"},
            "applied":{"const":true},"radio_written":{"type":"boolean"},"preflight":reference("ImportPreflight"),
            "replaced_network":uuid_schema(),
            "previous_radio":{"enum":["erased","other_network","blank","in_use","none"]},
            "outdated_copy_erased":{"const":true},
            "other_network_erased":reference("CoordinatorIdentity"),
            "records_left_out":object(json!({"group_members":count,"groups":{"type":"array","maxItems":1024,"items":{"type":"integer","minimum":1,"maximum":65527}}}),&["group_members","groups"])}),
        &["network_id", "state"],
    );
    schemas["CoordinatorImportCheck"] = object(
        json!({"applied":{"const":false},"preflight":reference("ImportPreflight")}),
        &["applied", "preflight"],
    );
    // `backup.import_identities`: what Home Assistant's registries said about the network's ZHA
    // devices, what is kept for MQTT discovery and what is left out.
    let registry_files = json!({"type":"array","maxItems":3,"uniqueItems":true,
        "items":{"enum":["core.entity_registry","core.device_registry","core.area_registry"]}});
    schemas["IdentityImportResult"] = object(
        json!({"network_id":uuid_schema(),"applied":{"type":"boolean"},
            "home_assistant":object(json!({"input":{"enum":["folder","archive"]},"files":registry_files,
                "devices":count,"matched":count,"names":count,"names_kept":count,"areas":count,"entities":count,
                "aliases_not_carried":count,
                "left_out":object(json!({"devices_elsewhere":count,"devices_elsewhere_list":listed,
                    "entities_unrecognized":count,"entities_other_domains":count,"entities_over_limit":count,
                    "names_refused":count,"areas_unknown":count}),
                    &["devices_elsewhere","devices_elsewhere_list","entities_unrecognized","entities_other_domains",
                        "entities_over_limit","names_refused","areas_unknown"])}),
                &["input","files","devices","matched","names","names_kept","areas","entities","aliases_not_carried","left_out"])}),
        &["network_id", "applied", "home_assistant"],
    );
    schemas["StorageMigrationResult"] = object(
        json!({"previous_data_dir":{"type":"string","maxLength":4096},"data_dir":{"type":"string","maxLength":4096},
            "files":count,"bytes":count,"verified":{"const":true},"previous_retained":{"const":true}}),
        &[
            "previous_data_dir",
            "data_dir",
            "files",
            "bytes",
            "verified",
            "previous_retained",
        ],
    );
    schemas["RestoreError"]["properties"]["radio_move"] = reference("RadioMove");
    // The network an occupied radio holds, so a client can name it in replace_network.
    schemas["RestoreError"]["properties"]["radio_holds"] = reference("CoordinatorIdentity");
    // The network of this gateway an occupied radio holds, which erase_other_network never
    // erases.
    schemas["RestoreError"]["properties"]["held_by"] = uuid_schema();
    // A review of a restore that erases another network first names it, so the request that
    // accepts the review names it in erase_other_network again.
    schemas["RestoreError"]["properties"]["other_network"] = reference("CoordinatorIdentity");
    schemas["RestoreError"]["properties"]["preflight"] = reference("ImportPreflight");
    // A restore replaced after its radio was found holding nothing of it names its successor.
    schemas["RestoreError"]["properties"]["replaced_by"] = uuid_schema();
    // A review of an unresolved restore checked again, which leaves that restore pending.
    schemas["RestoreError"]["properties"]["reviewed_again"] = json!({"const":true});
    let succeeded = |actions: Value, result: Value| {
        json!({"if":{"properties":{"action":{"enum":actions},"status":{"const":"succeeded"}},"required":["action","status"]},
            "then":{"properties":{"result":result}}})
    };
    let conditions = schemas["Operation"]["allOf"].as_array_mut().unwrap();
    conditions.push(succeeded(
        json!(["network.recover", "network.failover", "network.move_back"]),
        reference("CoordinatorRestoreResult"),
    ));
    conditions.push(succeeded(
        json!([crate::coordinator_recovery::IMPORT]),
        json!({"oneOf":[reference("CoordinatorImportCheck"),reference("CoordinatorRestoreResult")]}),
    ));
    conditions.push(succeeded(
        json!([crate::storage_migration::ACTION]),
        reference("StorageMigrationResult"),
    ));
    conditions.push(succeeded(
        json!([crate::identity_map::ACTION]),
        reference("IdentityImportResult"),
    ));
}
