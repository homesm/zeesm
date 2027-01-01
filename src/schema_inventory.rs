//! Public inventory responses; internal storage records stay outside this contract.
use super::*;
fn nullable(value: Value) -> Value {
    json!({"oneOf":[value,{"type":"null"}]})
}
fn integer(max: u64) -> Value {
    json!({"type":"integer","minimum":0,"maximum":max})
}
fn array(value: Value) -> Value {
    json!({"type":"array","items":value})
}
fn record(properties: Value) -> Value {
    let required = properties
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    object(properties.clone(), &required)
}
pub(super) fn add(schemas: &mut Value) {
    let revision = json!({"type":"string","pattern":"^[0-9]+$","maxLength":20});
    let text = json!({"type":"string"});
    let timestamp = json!({"type":"string","format":"date-time"});
    let ieee = json!({"type":"string","pattern":"^0x[0-9a-fA-F]{16}$"});
    let status = json!({"enum":["pending","confirmed","partial","unconfirmed","orphaned","removed","unknown","cancelled","expired","failed"]});
    schemas["TopologyNeighbor"] = record(
        json!({"ieee":ieee,"address":integer(65527),"device_type":integer(3),"relationship":integer(7),"depth":integer(255),"lqi":integer(255)}),
    );
    schemas["TopologyObservation"] = record(
        json!({"source_ieee":ieee,"source_address":integer(65527),"observed_at":timestamp,"start_index":integer(255),"total":integer(255),"neighbors":{"type":"array","maxItems":32,"items":reference("TopologyNeighbor")},"error":nullable(json!({"enum":["unreachable","inconsistent_table","unsupported","deadline"]}))}),
    );
    schemas["TopologySummary"] = record(
        json!({"kind":{"const":"summary"},"network_id":uuid_schema(),"operation_id":nullable(uuid_schema()),"started_at":nullable(timestamp.clone()),"completed_at":nullable(timestamp.clone()),"stale":{"type":"boolean"},"coverage":{"enum":["partial","unobserved"]},"truncated":{"type":"boolean"}}),
    );
    schemas["TopologyNode"] = record(
        json!({"kind":{"const":"node"},"resource_id":uuid_schema(),"ieee":ieee,"name":text,"availability":text,"battery_powered":{"type":"boolean"}}),
    );
    schemas["TopologyRecord"] = json!({"oneOf":[reference("TopologySummary"),reference("TopologyNode"),record(json!({"kind":{"const":"neighbors"},"observation":reference("TopologyObservation")}))]});
    schemas["TopologyPage"] = json!({"allOf":[reference("Page"),{"properties":{"items":{"type":"array","items":reference("TopologyRecord")}}}]});
    schemas["CoordinatorIdentity"] =
        record(json!({"coordinator_ieee":ieee,"extended_pan_id":ieee,"pan_id":integer(65535)}));
    schemas["CoordinatorCapabilities"] = record(json!({
        "protocol_version":nullable(integer(65535)),
        "api_framing":nullable(json!({"enum":[1,2]})),
        "max_aps_payload":nullable(json!({"type":"integer","minimum":32,"maximum":32767})),
        "permit_join_scope":{"enum":["network","coordinator","emulated_network"]},
        "network_create":{"type":"boolean"},"security_backup":{"type":"boolean"},"security_restore":{"type":"boolean"},"transmit_power_management":{"type":"boolean"},"transmit_power_dbm":nullable(json!({"type":"integer","minimum":-128,"maximum":127})),"cca_threshold_dbm":nullable(json!({"type":"integer","minimum":-128,"maximum":127})),"channel_management":{"type":"boolean"},"network_key_rotation":{"type":"boolean"},"permit_join_via_router":{"type":"boolean"},
        "install_codes":nullable(record(json!({"short_codes":{"type":"boolean"},"link_keys":{"type":"boolean"}}))),"touchlink":{"type":"boolean"},
        "trust_center":nullable(record(json!({"install_codes_required":{"type":"boolean"},"trust_center_rejoins":{"enum":["always","own_link_key_or_pairing_window"]}})))
    }));
    schemas["CoordinatorDiagnostic"] = json!({"enum":["connection_failed","coordinator_check_failed","resuming_network","no_saved_network","identity_check_failed","blank_radio","settings_failed","recovery_failed","connection_lost","identity_mismatch","input_lost","reconnect_stopped","backup_switch_failed","migration_required"]});
    schemas["ReconnectStatus"] = record(
        json!({"status":{"enum":["reconnecting","retrying_slowly","gave_up"]},"attempt":integer(u32::MAX as u64),"since":timestamp.clone(),"next_attempt_at":nullable(timestamp.clone()),"give_up_at":nullable(timestamp.clone())}),
    );
    schemas["BackupRun"] = record(
        json!({"main_coordinator_id":uuid_schema(),"backup_coordinator_id":uuid_schema(),"since":timestamp.clone(),"address":{"enum":["same","taken_over","changed"]},"main_radio":{"enum":["unreachable","released","stopped","other_network"]}}),
    );
    let entries = integer(256);
    schemas["KeyTable"] =
        record(json!({"used":entries,"size":entries,"captured_at":timestamp.clone()}));
    let option = json!({"type":"object","required":["applies","changed_with"],"properties":{
        "value":{},"default":{},"observed":{},"values":{"type":"array"},"expires_at_required":{"type":"array"},
        "minimum":{"type":"integer"},"maximum":{"type":"integer"},"unit":text.clone(),"bytes_per_device":{"type":"integer","minimum":1},
        "applies":{"enum":["live","network_stopped","operation"]},"available":{"type":"boolean"},
        "unavailable_reason":nullable(json!({"enum":["driver_unsupported","firmware_unsupported"]})),
        "changed_with":{"enum":["network.settings.set","network.channel.set","configuration.network.set"]}},"additionalProperties":false});
    let options = [
        "name",
        "autostart",
        "recovery",
        "reconnect",
        "reconnect_limit_seconds",
        "transmit_power_dbm",
        "logging",
        "traffic_statistics",
        "channel",
        "backup_radio",
        "connection",
    ]
    .iter()
    .map(|name| (name.to_string(), option.clone()))
    .collect::<serde_json::Map<_, _>>();
    schemas["NetworkSettings"] = record(
        json!({"network_id":uuid_schema(),"revision":revision.clone(),"configuration_revision":revision.clone(),
        "backend":text.clone(),"state":text.clone(),"options":record(Value::Object(options))}),
    );
    schemas["SecurityState"] = record(
        json!({"captured_at":timestamp.clone(),"network_key_sequence":integer(255),
        "nwk_frame_counter":integer(u32::MAX as u64),"aps_frame_counter":nullable(integer(u32::MAX as u64)),
        "hashed_trust_center_link_key":nullable(json!({"type":"boolean"})),"device_link_keys":integer(65535)}),
    );
    schemas["Network"] = record(
        json!({"coordinator_id":nullable(uuid_schema()),"coordinator_name":nullable(text.clone()),"identity_coordinator_id":nullable(uuid_schema()),"id":uuid_schema(),"name":text,"backend":text,"state":text,"revision":revision,"channel":integer(26),"transmit_power_dbm":nullable(json!({"type":"integer","minimum":-128,"maximum":127})),"permit_join_until":nullable(timestamp.clone()),"permit_join_scope":nullable(json!({"enum":["network","router","coordinator"]})),"permit_join_via":nullable(uuid_schema()),"firmware":nullable(text.clone()),"firmware_version":nullable(text.clone()),"zigbee_version":nullable(json!({"enum":["3.0","pre-3.0"]})),"zigbee4_keys":nullable(json!({"enum":["radio_firmware","host_stack"]})),"coordinator_identity":nullable(reference("CoordinatorIdentity")),"error":nullable(text.clone()),"capabilities":nullable(reference("CoordinatorCapabilities")),"diagnostic":nullable(reference("CoordinatorDiagnostic")),"autostart":{"type":"boolean"},"reconnect":{"type":"boolean"},"reconnect_limit_seconds":integer(86_400),"reconnect_status":nullable(reference("ReconnectStatus")),"on_backup":nullable(reference("BackupRun")),"key_table":nullable(reference("KeyTable")),"security":nullable(reference("SecurityState")),"desired_state":{"enum":["running","stopped"]},"lifecycle_operation":nullable(uuid_schema()),"progress":nullable(reference("OperationProgress"))}),
    );
    // Present only on saved networks, so not required.
    schemas["Network"]["properties"]["saved"] = json!({"const":true});
    schemas["Network"]["properties"]["device_count"] = integer(100_000);
    // Present only while the last Start found the radio blank, holding an older copy of the
    // network (`outdated_copy`) or holding another Zigbee network (`other_network`).
    let choice = object(
        json!({"available":{"type":"boolean"},"reason":text.clone(),"confirmation":{"enum":["firmware_changed","checkpoint_incomplete","radio_changed","radio_type_changed"]}}),
        &["available"],
    );
    schemas["BlankRadioChoice"] = choice;
    schemas["BlankRadio"] = object(
        json!({"checkpoint":reference("BlankRadioChoice"),"archive":reference("BlankRadioChoice"),"create_new":reference("BlankRadioChoice"),"devices":integer(100_000),"outdated_copy":{"const":true},"other_network":reference("CoordinatorIdentity")}),
        &["checkpoint", "archive", "create_new", "devices"],
    );
    schemas["Network"]["properties"]["blank_radio"] = reference("BlankRadio");
    schemas["Group"] = record(
        json!({"id":uuid_schema(),"network_id":uuid_schema(),"name":text,"revision":revision,"zigbee_group_id":integer(65535),"members":array(uuid_schema()),"pending_removals":array(uuid_schema()),"confirmed_members":array(uuid_schema()),"observed_revision":nullable(revision.clone()),"status":status,"outcomes":array(json!({"type":"object"}))}),
    );
    // Present only on groups that direct-control setup created for a controller endpoint.
    schemas["Group"]["properties"]["controller"] = uuid_schema();
    // Present only while removed devices keep a membership they could not erase.
    schemas["Group"]["properties"]["left_on_devices"] =
        json!({"type":"array","maxItems":32,"items":uuid_schema()});
    schemas["Binding"] = record(
        json!({"id":uuid_schema(),"network_id":uuid_schema(),"revision":revision,"source":uuid_schema(),"cluster":integer(65535),"destination":reference("Target"),"observed_revision":nullable(revision.clone()),"status":status,"removed_at":nullable(timestamp.clone())}),
    );
    // Who asked for the binding; absent on bindings recorded before it was kept.
    schemas["Binding"]["properties"]["origin"] = json!({"enum":["device_setup","user"]});
    // Present and true while a requested removal is not confirmed.
    schemas["Binding"]["properties"]["removing"] = json!({"type":"boolean"});
    schemas["SceneValues"] =
        record(json!({"component_id":uuid_schema(),"values":crate::scene_values::schema()}));
    schemas["Scene"] = record(
        json!({"id":uuid_schema(),"network_id":uuid_schema(),"name":text,"revision":revision,"execution":{"enum":["host","device"]},"group_id":nullable(uuid_schema()),"zigbee_scene_id":nullable(integer(255)),"targets":array(reference("SceneValues")),"pending_removals":array(reference("SceneValues")),"target_revisions":{"type":"object","propertyNames":uuid_schema(),"additionalProperties":revision},"observed_revision":nullable(revision.clone()),"status":status,"removed_at":nullable(timestamp.clone()),"outcomes":array(json!({"type":"object"}))}),
    );
    // Present only while removed devices keep a stored scene they could not erase.
    schemas["Scene"]["properties"]["left_on_devices"] =
        json!({"type":"array","maxItems":32,"items":reference("SceneValues")});
    schemas["ProfileSummary"] = record(
        json!({"id":text,"version":text,"support":text,"trust":{"enum":["bundled","installed","local","unsigned-development"]}}),
    );
    schemas["Endpoint"] = record(
        json!({"id":{"type":"integer","minimum":1,"maximum":242},"profile_id":nullable(integer(65535)),"device_id":nullable(integer(65535)),"device_version":nullable(integer(15)),"input_clusters":{"type":"array","maxItems":64,"items":integer(65535)},"output_clusters":{"type":"array","maxItems":64,"items":integer(65535)}}),
    );
    schemas["Descriptor"] = record(
        json!({"ieee":ieee,"manufacturer":text,"model":text,"endpoint":{"type":"integer","minimum":1,"maximum":242},"clusters":{"type":"array","maxItems":64,"items":integer(65535)},"profile_id":nullable(integer(65535)),"device_id":nullable(integer(65535)),"device_version":nullable(integer(15)),"output_clusters":{"type":"array","maxItems":64,"items":integer(65535)},"firmware":nullable(text.clone()),"identity_bytes":{"type":"object","maxProperties":4,"additionalProperties":{"type":"array","maxItems":254,"items":integer(255)}},"additional_endpoints":{"type":"array","maxItems":31,"items":reference("Endpoint")}}),
    );
    schemas["InterviewAttribute"] = record(
        json!({"endpoint":{"type":"integer","minimum":1,"maximum":240},"cluster":integer(65535),"attribute":integer(65535),"data_type":integer(255),"value":integer(u32::MAX as u64)}),
    );
    schemas["Descriptor"]["properties"]["interview_attributes"] =
        json!({"type":"array","maxItems":128,"items":reference("InterviewAttribute")});
    // Node descriptor facts; absent until the device answers a node descriptor request.
    schemas["NodeDescriptor"] = record(
        json!({"logical_type":integer(2),"manufacturer_code":integer(65535),"stack_revision":integer(127)}),
    );
    schemas["Descriptor"]["properties"]["node"] = reference("NodeDescriptor");
    schemas["Descriptor"]["required"]
        .as_array_mut()
        .unwrap()
        .push(json!("interview_attributes"));
    schemas["RemovedResource"]["properties"]["descriptor"] = nullable(reference("Descriptor"));
    schemas["ReportingMapping"] = record(
        json!({"component_id":uuid_schema(),"component_key":text,"property":text,"cluster":integer(65535),"attribute":integer(65535),"data_type":integer(255),"change_required":{"type":"boolean"},"change_max":integer(u32::MAX as u64),"change_unit":text}),
    );
    schemas["Interview"] = record(
        json!({"resource_id":uuid_schema(),"profile_id":text,"descriptor":reference("Descriptor"),"endpoints":{"type":"array","maxItems":32,"items":reference("Endpoint")},"assignment":nullable(text.clone()),"candidates":{"type":"array","maxItems":64,"items":record(json!({"id":text,"version":text,"description":text}))},"reporting":array(reference("ReportingMapping")),"last_outcome":nullable(reference("InterviewOutcome"))}),
    );
    // How the last interview that removed or failed to apply settings ended; a clean
    // interview clears it.
    let named = |kind: &str| record(json!({"kind":{"const":kind},"id":uuid_schema(),"name":text}));
    let destination =
        |kind: &str| record(json!({"kind":{"const":kind},"name":nullable(text.clone())}));
    let removed = json!({"oneOf":[named("group"),named("scene"),record(json!({
        "kind":{"const":"binding"},"id":uuid_schema(),"source":nullable(text.clone()),"cluster":integer(65535),
        "destination":{"oneOf":[record(json!({"kind":{"const":"coordinator"}})),destination("group"),destination("component")]}}))]});
    schemas["InterviewOutcome"] = json!({"oneOf":[
        record(json!({"at":timestamp,"applied":{"const":true},"removed":array(removed)})),
        record(json!({"at":timestamp,"applied":{"const":false},"error":record(json!({"code":text,"message":text}))})),
    ]});
    schemas["StateItem"] = record(json!({"path":text,"observation":reference("Observation")}));
    schemas["DeviceSignal"] = record(json!({
        "resource_id":uuid_schema(),"last_heard_at":nullable(timestamp.clone()),
        "lqi":nullable(integer(255)),
        "rssi":nullable(json!({"type":"integer","minimum":-128,"maximum":127})),
        "quality":{"enum":["exceptional","good","fair","weak","unknown"]},"path":{"const":"last_hop"},
        "reported_by_backend":record(json!({"lqi":{"type":"boolean"},"rssi":{"type":"boolean"}})),
        "last_rejoin":nullable(record(json!({"at":timestamp.clone(),"kind":{"enum":["announce","new_address","secured_rejoin","trust_center_rejoin"]}}))),
        "availability":record(json!({"tracked":{"type":"boolean"},"timeout_seconds":{"type":"integer","minimum":60,"maximum":604800},
            "ping":{"type":"boolean"},"battery":{"type":"boolean"},"own_settings":{"type":"boolean"}}))
    }));
    let count = integer(u32::MAX as u64);
    let seconds = json!({"type":"integer","minimum":0});
    schemas["CheckupDevice"] = object(
        json!({"id":uuid_schema(),"name":text,"offline_count":integer(65535),"lqi":nullable(integer(255)),
            "rssi":nullable(json!({"type":"integer","minimum":-128,"maximum":127}))}),
        &["id", "name"],
    );
    schemas["CheckupFinding"] = record(json!({
        "code":{"enum":["all_good","network_not_running","offline_now","unstable_device","weak_signal","single_parent","few_routers","not_in_map","stale_or_missing_map"]},
        "severity":{"enum":["attention","tip","good"]},
        "params":object(json!({"count":count,"devices":count,"power":{"enum":["mains","battery"]},"router":reference("CheckupDevice"),
            "routers":count,"battery_devices":count,"state":text,"map":{"enum":["missing","old"]},"age_seconds":nullable(seconds.clone())}),&[]),
        "resources":{"type":"array","maxItems":crate::network_checkup::MAX_LISTED,"items":reference("CheckupDevice")}
    }));
    let findings = crate::network_checkup::MAX_FINDINGS;
    schemas["NetworkCheckup"] = record(json!({
        "network_id":uuid_schema(),"checked_at":timestamp,"scope":{"enum":["network","devices"]},"devices":count,
        "map_completed_at":nullable(timestamp),"map_age_seconds":nullable(seconds),
        "attention":integer(findings as u64),"tips":integer(findings as u64),
        "findings":{"type":"array","maxItems":findings,"items":reference("CheckupFinding")},"truncated":{"type":"boolean"}
    }));
    // Traffic statistics (`crate::traffic`): counters, failures by cause and findings.
    let count = integer(u32::MAX as u64);
    let seconds = json!({"type":"integer","minimum":0});
    let timestamp = json!({"type":"string","format":"date-time"});
    let number = json!({"type":"number","minimum":0});
    let failures = record(
        json!({"no_ack":count,"channel_busy":count,"no_route":count,"no_response":count,
        "expired":count,"coordinator_busy":count,"other":count}),
    );
    let cluster = record(json!({"endpoint":integer(255),"cluster":integer(65535)}));
    schemas["TrafficDevice"] = record(json!({
        "id":uuid_schema(),"name":text,"messages":count,"per_minute":number,"peak_per_second":integer(65535),
        "active_percent":number,"share_percent":number,"repeats":count,"repeat_percent":number,
        "lqi_average":nullable(json!({"type":"number","minimum":0,"maximum":255})),"lqi_min":nullable(integer(255)),
        "airtime_ms":number,"time_requests":count,"failures":failures,
        "clusters":{"type":"array","maxItems":crate::traffic::RECENT_CLUSTERS,"items":cluster}
    }));
    let suggestion = record(
        json!({"endpoint":integer(255),"cluster":integer(65535),"attribute":integer(65535),
        "minimum_interval":integer(65535),"maximum_interval":integer(65535),"reportable_change":count}),
    );
    schemas["TrafficListed"] = object(
        json!({"id":uuid_schema(),"name":text,"messages":count,"per_minute":number,"peak_per_second":integer(65535),
            "share_percent":number,"repeats":count,"repeat_percent":number,"failures":count,"time_requests":count,
            "suggestions":{"type":"array","items":suggestion}}),
        &["id", "name"],
    );
    schemas["TrafficFinding"] = record(json!({
        "code":{"enum":["all_quiet","short_window","chatty_device","repeated_reports","busy_channel","unacknowledged",
            "route_requests","coordinator_busy","radio_link","expired","time_requests"]},
        "severity":{"enum":["attention","tip","good"]},
        "params":object(json!({"count":count,"devices":count,"messages":count,"seconds":seconds,"recommended_seconds":seconds,
            "failures":count,"routers":count,"frames_min":{"type":"integer","minimum":0},"frames_max":{"type":"integer","minimum":0},
            "airtime_ms":number,"per_minute":number,"input_lost":count,"link_lost":count}),&[]),
        "resources":{"type":"array","maxItems":crate::traffic::MAX_LISTED,"items":reference("TrafficListed")}
    }));
    let findings = crate::traffic::MAX_FINDINGS as u64;
    schemas["NetworkTraffic"] = record(json!({
        "network_id":uuid_schema(),"enabled":{"type":"boolean"},"scope":{"enum":["network","devices"]},
        "since":nullable(timestamp.clone()),"duration_seconds":seconds,"bytes_per_device":integer(4096),
        "memory_bytes":{"type":"integer","minimum":0},"routers":nullable(count.clone()),
        "totals":nullable(record(json!({"messages":count,"repeats":count,"time_requests":count,"failures":failures,
            "input_lost":nullable(count.clone()),"link_lost":nullable(count.clone()),"airtime_ms":number,
            "route_request_airtime_ms":number,"channel_percent":number}))),
        "devices_total":count,"devices":{"type":"array","maxItems":crate::traffic::MAX_DEVICES,"items":reference("TrafficDevice")},
        "attention":integer(findings),"tips":integer(findings),
        "findings":{"type":"array","maxItems":findings,"items":reference("TrafficFinding")},"truncated":{"type":"boolean"}
    }));
    for name in [
        "Network",
        "Resource",
        "RemovedResource",
        "Group",
        "Binding",
        "Scene",
        "ProfileSummary",
        "Operation",
        "StateItem",
    ] {
        let mut page = schemas["Page"].clone();
        page["properties"]["items"]["items"] = reference(name);
        schemas[format!("{name}Page")] = page;
    }
}
pub(super) fn paths(paths: &mut Value) {
    for (collection, name) in [
        ("networks", "Network"),
        ("resources", "Resource"),
        ("removed_devices", "RemovedResource"),
        ("groups", "Group"),
        ("bindings", "Binding"),
        ("scenes", "Scene"),
        ("profiles", "ProfileSummary"),
        ("operations", "Operation"),
    ] {
        let list = format!("/api/v1/{collection}");
        if paths.get(&list).is_none() {
            paths[&list] = paths["/api/v1/{collection}"].clone();
            paths[&list].as_object_mut().unwrap().remove("parameters");
        }
        paths[&list]["get"]["responses"]["200"]["content"] =
            content(reference(&format!("{name}Page")));
        let single = format!("{list}/{{id}}");
        paths[&single] = paths["/api/v1/{collection}/{id}"].clone();
        paths[&single]["parameters"] = json!([parameter(
            "id",
            "path",
            true,
            if collection == "profiles" {
                json!({"type":"string"})
            } else {
                uuid_schema()
            }
        )]);
        paths[&single]["get"]["responses"]["200"]["content"] = content(reference(name));
    }
    paths["/api/v1/resources/{id}/state"]["get"]["responses"]["200"]["content"] =
        content(reference("StateItemPage"));
    paths["/api/v1/resources/{id}/interview"]["get"]["responses"]["200"]["content"] =
        content(reference("Interview"));
    paths["/api/v1/resources/{id}/signal"]["get"]["responses"]["200"]["content"] =
        content(reference("DeviceSignal"));
}
