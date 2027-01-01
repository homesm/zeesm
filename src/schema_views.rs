//! Computed views: build and readiness, the runtime summary, direct control, replacements,
//! UI language packs and each principal's UI settings. Each schema names exactly the members
//! the daemon writes.
use super::*;
fn nullable(value: Value) -> Value {
    json!({"oneOf":[value,{"type":"null"}]})
}
fn count() -> Value {
    json!({"type":"integer","minimum":0})
}
fn text(max: usize) -> Value {
    json!({"type":"string","maxLength":max})
}
fn array(items: Value, max: usize) -> Value {
    json!({"type":"array","maxItems":max,"items":items})
}
/// A closed object whose members are all required.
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
    let timestamp = json!({"type":"string","format":"date-time"});
    let decimal = json!({"type":"string","pattern":"^[0-9]+$","maxLength":20});
    let ieee = json!({"type":"string","pattern":"^0x[0-9a-f]{16}$"});
    let profile = json!({"enum":["debug","release"]});
    let backends = json!({"enum":["emulator","znp","xbee","deconz","ezsp","ember","espzb","zhs"]});
    let features = json!({"enum":["ui","mqtt","mcp","zha","radio-znp","radio-ezsp","radio-deconz","radio-xbee","radio-espzb","radio-zhs","self-update"]});
    schemas["Info"] = record(json!({
        "name":{"const":"zeesm"},"version":text(64),"api_version":{"const":1},
        "build":record(json!({"source_commit":nullable(text(64)),"built_at":nullable(text(32)),"profile":profile})),
        "implementation":text(64),"epoch":uuid_schema(),
        "limits":record(json!({"devices":{"type":"integer","minimum":1},"radio_queue":{"type":"integer","minimum":1}})),
        "backends":{"type":"array","uniqueItems":true,"maxItems":8,"items":backends},
        "interfaces":{"type":"array","uniqueItems":true,"items":{"enum":["http","websocket"]}},
        "hardware_verified":{"type":"boolean"}
    }));
    schemas["Health"] = record(json!({
        "process":{"enum":["ready","degraded"]},"storage":{"enum":["ready","unavailable"]},
        "networks":{"type":"array","items":record(json!({"id":uuid_schema(),"state":text(32)}))},
        "saved_networks":count()
    }));
    let level = json!({"enum":["error","warn","info","debug","trace"]});
    schemas["NetworkLogging"] = record(json!({
        "level":nullable(level),"expires_at":nullable(text(64)),"expired":{"type":"boolean"},
        "verbose_limit_per_second":count(),"verbose_dropped":decimal.clone(),"last_dropped_at":nullable(timestamp.clone())
    }));
    schemas["RuntimeNetwork"] = record(json!({
        "id":uuid_schema(),"name":text(128),"backend":text(16),"state":text(32),
        "desired_state":{"enum":["running","stopped"]},"channel":{"type":"integer","minimum":0,"maximum":26},
        "pan_id":nullable(json!({"type":"integer","minimum":0,"maximum":65535})),"extended_pan_id":nullable(ieee.clone()),
        "firmware":nullable(text(128)),"firmware_version":nullable(text(128)),
        "diagnostic":nullable(reference("CoordinatorDiagnostic")),"reconnect":{"type":"boolean"},
        "reconnect_status":nullable(reference("ReconnectStatus")),"on_backup":nullable(reference("BackupRun")),
        "permit_join_until":nullable(timestamp.clone()),"coordinator_id":nullable(uuid_schema()),
        "ready_seconds":nullable(count()),"devices":count(),"devices_online":count(),"battery_powered":count(),
        "roles":nullable(record(json!({"routers":count(),"end_devices":count(),"unknown":count()}))),
        "logging":reference("NetworkLogging"),
        "serial_link":nullable(record(json!({"not_ready":decimal.clone(),"reserved_control":decimal.clone()})))
    }));
    let served = record(json!({"id":uuid_schema(),"name":text(128),"state":text(32)}));
    // Firmware, address and power are reported only while a served network is ready.
    schemas["RuntimeRadio"] = object(
        json!({"id":uuid_schema(),"name":text(64),"backend":text(16),"address":text(4096),"in_use":{"type":"boolean"},
            "networks":array(served,4),"firmware":nullable(text(128)),"firmware_version":nullable(text(128)),
            "ieee":nullable(ieee.clone()),"transmit_power_dbm":nullable(json!({"type":"integer","minimum":-128,"maximum":127}))}),
        &["id", "name", "backend", "address", "in_use", "networks"],
    );
    schemas["RuntimeCoordinator"] = record(json!({
        "id":uuid_schema(),"name":text(128),"model":nullable(text(64)),"in_use":{"type":"boolean"},
        "radios":array(reference("RuntimeRadio"),4)
    }));
    let switchable = json!({"enum":["not_included","off","starting","live"]});
    schemas["ConnectorStatus"] = record(json!({
        "api":record(json!({"state":{"const":"live"},"clients":count()})),
        "ui":record(json!({"state":switchable})),
        "mqtt":record(json!({"state":{"enum":["not_included","off","idle","connecting","partial","live"]},"sessions":count(),"connected":count()})),
        "mcp":record(json!({"state":switchable})),
        "zha":record(json!({"state":switchable,"clients":count()}))
    }));
    let bytes = nullable(count());
    let percent = nullable(json!({"type":"number","minimum":0}));
    // Linux also reports virtual size and threads; other values are null where the system
    // does not report them.
    schemas["RuntimeProcess"] = object(
        json!({"rss_bytes":bytes,"private_resident_bytes":bytes,"rss_peak_bytes":bytes,"virtual_bytes":bytes,
            "threads":bytes,"cpu_seconds":percent,"cpu_percent_average":percent,
            "cpu_percent_since_previous_request":percent,"executable_bytes":bytes,
            "data_bytes":bytes,"data_peak_bytes":bytes,"program_resident_bytes":bytes}),
        &[
            "rss_bytes",
            "private_resident_bytes",
            "rss_peak_bytes",
            "cpu_seconds",
            "cpu_percent_average",
            "cpu_percent_since_previous_request",
            "executable_bytes",
            "data_bytes",
            "data_peak_bytes",
            "program_resident_bytes",
        ],
    );
    // Shown only to a grant for the whole gateway; null otherwise.
    schemas["RuntimeMemory"] = record(json!({
        "measured_at":text(40),
        "parts":record(json!({"devices":count(),"readings":count(),"network_map":count(),
            "groups_scenes_bindings":count(),"operations":count(),"event_replay":count(),"logs":count(),"database":count()})),
        "other_bytes":bytes
    }));
    schemas["RuntimeSummary"] = record(json!({
        "app":record(json!({"name":{"const":"zeesm"},"version":text(64),"api_version":{"const":1},
            "build":record(json!({"profile":profile,"target":text(64),"source_commit":nullable(text(64)),"built_at":nullable(text(32)),
                "features":{"type":"array","uniqueItems":true,"items":features}})),
            "uptime_seconds":count()})),
        "process":reference("RuntimeProcess"),
        "memory":nullable(reference("RuntimeMemory")),
        "storage":record(json!({"database_bytes":count(),"free_bytes":nullable(count())})),
        "networks":record(json!({"configured":count(),"states":{"type":"object","additionalProperties":count()},
            "items":{"type":"array","items":reference("RuntimeNetwork")},"saved":count(),"running":count()})),
        "coordinators":record(json!({"configured":count(),"in_use":count(),"radios":count(),"radios_in_use":count(),
            "items":{"type":"array","items":reference("RuntimeCoordinator")}})),
        "devices":record(json!({"total":count(),"online":count(),"limit":count()})),
        "connectors":record(json!({"ui":{"type":"boolean"},"mqtt":{"type":"boolean"},"mcp":{"type":"boolean"},"zha":{"type":"boolean"}})),
        "connector_status":reference("ConnectorStatus"),
        "operations":record(json!({"active":count()})),
        "logs":record(json!({"lines":count(),"bytes":count(),"line_limit":count(),"byte_limit":count(),"verbose_dropped":decimal}))
    }));
    direct_control(schemas);
    replacements(schemas);
    let entry = object(
        json!({"locale":{"type":"string","pattern":"^[a-z]{2,3}(-[A-Z][a-z]{3})?$"},"name":text(64),"file":text(64),
            "size":{"type":"integer","minimum":1,"maximum":crate::ui_languages::PACK_BYTES},"sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"},
            "machine_translated":{"type":"boolean"}}),
        &[
            "locale",
            "name",
            "file",
            "size",
            "sha256",
            "machine_translated",
        ],
    );
    schemas["LanguagePack"] = entry;
    schemas["LanguageList"] = record(json!({
        "source_configured":{"type":"boolean"},"installed":{"type":"array","items":reference("LanguagePack")},
        "available":nullable(json!({"type":"array","items":reference("LanguagePack")}))
    }));
    ui_settings(schemas);
    schemas["Error"] = object(
        json!({"code":{"type":"string","pattern":"^[a-z][a-z0-9_]*$","maxLength":64},"message":text(1024),
            "request_id":nullable(uuid_schema()),"details":{"type":"object"},
            "retry_after_ms":{"type":"integer","minimum":1,"maximum":60000,"description":"Present on transient refusals that end with the work causing them; matches Retry-After"}}),
        &["code", "message", "request_id"],
    );
}
fn ui_settings(schemas: &mut Value) {
    use crate::ui_settings::{DEVICES, NETWORKS};
    let level = json!({"enum":["important","normal","off"]});
    let devices =
        json!({"type":"array","maxItems":DEVICES,"uniqueItems":true,"items":uuid_schema()});
    schemas["UiSettings"] = record(json!({
        "language":nullable(json!({"type":"string","pattern":"^(en|[a-z]{2,3}(-[A-Z][a-z]{3})?)$"})),
        "appearance":record(json!({"mode":{"enum":["system","light","dark"]},
            "style":{"type":"string","pattern":"^[a-z0-9-]{1,32}$"}})),
        "layouts":record(json!({"supported_devices":{"enum":["list","tiles"]},
            "devices":{"enum":["default","list","compact"]}})),
        "notifications":record(json!({
            "presentation":{"enum":["mixed","cards","panel","highlights","off"]},
            "categories":record(json!({"switches":level,"buttons":level,"doors_motion":level,
                "sensors":level,"command_failures":level,"network":level})),
            "always":devices,"never":devices,
            "networks":{"type":"array","maxItems":NETWORKS,"uniqueItems":true,"items":uuid_schema()}
        })),
        "logs":record(json!({"level":{"enum":["error","warn","info","debug","trace"]},
            "network":nullable(uuid_schema()),"follow":{"type":"boolean"}}))
    }));
    schemas["UiSettingsStored"] = record(json!({
        "revision":{"type":"integer","minimum":0,"description":"0 when nothing is stored and the settings are the defaults"},
        "settings":reference("UiSettings")
    }));
    schemas["UiSettingsUpdate"] = record(json!({
        "expected_revision":{"type":"integer","minimum":0},
        "settings":reference("UiSettings")
    }));
}
fn direct_control(schemas: &mut Value) {
    let status = schemas["Binding"]["properties"]["status"].clone();
    let group_status = schemas["Group"]["properties"]["status"].clone();
    let state = json!({"enum":["confirmed","requested","failed"]});
    let cluster = json!({"type":"integer","minimum":0,"maximum":65535});
    let endpoint = json!({"type":"integer","minimum":1,"maximum":240});
    let name = text(256);
    let point = record(json!({
        "component_id":uuid_schema(),"resource_id":uuid_schema(),"name":name,"key":text(64),
        "endpoint":endpoint,"availability":text(32)
    }));
    let with = |extra: Value| {
        let mut value = point.clone();
        for (key, schema) in extra.as_object().unwrap() {
            value["properties"][key] = schema.clone();
            value["required"].as_array_mut().unwrap().push(json!(key));
        }
        value
    };
    let destination =
        record(json!({"kind":{"enum":["component","group","network"]},"id":uuid_schema()}));
    let binding = record(json!({
        "id":uuid_schema(),"cluster":cluster,"status":status,"state":state,
        "revision":json!({"type":"string","pattern":"^[0-9]+$"}),"observed_revision":nullable(json!({"type":"string","pattern":"^[0-9]+$"}))
    }));
    let clusters = array(cluster.clone(), 16);
    let link = record(json!({
        "source":point,"destination":destination,
        "group":nullable(record(json!({"id":uuid_schema(),"name":name,"zigbee_group_id":{"type":"integer","minimum":0,"maximum":65535},"status":group_status,"created_for_this_control":{"type":"boolean"}}))),
        "group_removable":{"type":"boolean"},"lights":array(with(json!({"state":state})),256),
        "bindings":array(binding.clone(),32),"state":state
    }));
    let member = record(
        json!({"component_id":uuid_schema(),"resource_id":uuid_schema(),"endpoint":endpoint}),
    );
    let group = record(json!({
        "id":uuid_schema(),"name":name,"zigbee_group_id":{"type":"integer","minimum":0,"maximum":65535},"status":group_status,
        "members":array(member,32),"confirmed_members":array(uuid_schema(),32),"pending_removals":count(),
        "controller":nullable(uuid_schema())
    }));
    let control = record(json!({
        "component_id":uuid_schema(),"key":text(64),"endpoint":endpoint,"clusters":clusters,
        "targets":array(with(json!({"clusters":clusters})),256),"targets_truncated":{"type":"boolean"},
        "groups":array(group,256),"links":array(link,256)
    }));
    let controlled = record(json!({
        "controller":point,"destination":destination,"group":nullable(record(json!({"id":uuid_schema(),"name":name}))),
        "light":point,"bindings":array(binding,32),"state":state
    }));
    schemas["DirectControlView"] = record(json!({
        "resource_id":uuid_schema(),"network_id":uuid_schema(),"name":name,"may_sleep":{"type":"boolean"},
        "sends_only_to_gateway":{"type":"boolean"},"controls":array(control,240),"controlled_by":array(controlled,256),
        "free_group_id":nullable(json!({"type":"integer","minimum":0,"maximum":65535}))
    }));
    let summary = record(
        json!({"component_id":uuid_schema(),"key":text(64),"endpoint":endpoint,"clusters":clusters}),
    );
    schemas["DirectControllers"] = record(json!({
        "items":array(record(json!({"resource_id":uuid_schema(),"network_id":uuid_schema(),"name":name,"model":text(256),
            "may_sleep":{"type":"boolean"},"controls":array(summary,240)})),256),
        "truncated":{"type":"boolean"}
    }));
}
fn replacements(schemas: &mut Value) {
    let name = text(256);
    let max = crate::replacement::MAX_RECORDS;
    let label = |required: &[&str], properties: Value| object(properties, required);
    let component = label(
        &["kind", "id"],
        json!({"kind":{"const":"component"},"id":uuid_schema(),"device_id":uuid_schema(),"name":name,"component":text(64)}),
    );
    let destination = json!({"oneOf":[
        component.clone(),
        label(&["kind","id","name"],json!({"kind":{"enum":["group","network"]},"id":uuid_schema(),"name":nullable(name.clone())})),
        label(&["kind","id"],json!({"kind":{"enum":["resource","service","binding","scene"]},"id":{"type":"string","maxLength":36}}))
    ]});
    let candidate = record(json!({
        "id":uuid_schema(),"name":name,"revision":{"type":"string","pattern":"^[0-9]+$"},"network_id":uuid_schema(),
        "network_name":nullable(name.clone()),"same_network":{"type":"boolean"},"manufacturer":name,"model":name,
        "availability":text(32),"battery":{"type":"boolean"},"ieee":nullable(json!({"type":"string","pattern":"^0x[0-9a-f]{16}$"}))
    }));
    schemas["ReplacementView"] = record(json!({
        "resource_id":uuid_schema(),"name":name,"revision":{"type":"string","pattern":"^[0-9]+$"},"removed":{"type":"boolean"},
        "network_id":uuid_schema(),"network_name":nullable(name.clone()),
        "journal":nullable(record(json!({"replacement_id":uuid_schema(),"name":name,"started_at":{"type":"string","format":"date-time"}}))),
        "settings":record(json!({"name":name,"replaced_name":name,"ha_exposure":{"enum":["none","mqtt","zha"]}})),
        "records":record(json!({
            "groups":array(record(json!({"id":uuid_schema(),"name":name})),max),
            "bindings":array(record(json!({"id":uuid_schema(),"cluster":{"type":"integer","minimum":0,"maximum":65535},
                "status":schemas["Binding"]["properties"]["status"].clone(),"source":component,"destination":destination})),max),
            "scenes":array(record(json!({"id":uuid_schema(),"name":name,"execution":{"enum":["host","device"]}})),max),
            "too_many":{"type":"boolean"},"host_scenes_kept":{"type":"boolean"}
        })),
        "candidates":array(candidate,crate::replacement::MAX_CANDIDATES),
        "active_operation":nullable(uuid_schema())
    }));
}
pub(super) fn paths(paths: &mut Value) {
    for (path, summary, schema) in [
        (
            "/api/v1/info",
            "Build, interface and backend metadata",
            "Info",
        ),
        (
            "/api/v1/health",
            "Process, storage and network readiness within the principal's network grants",
            "Health",
        ),
        (
            "/api/v1/runtime",
            "On-demand runtime summary: build, memory, CPU, storage, networks, coordinators and devices; requires read",
            "RuntimeSummary",
        ),
        (
            "/api/v1/direct-control",
            "List readable devices with an endpoint that sends On/Off commands, so they can control lights directly; computed on request, at most 256",
            "DirectControllers",
        ),
    ] {
        paths[path] = json!({"get":operation(summary,"200",reference(schema))});
    }
    paths["/api/v1/resources/{id}/direct-control"]["get"]["responses"]["200"]["content"] =
        content(reference("DirectControlView"));
    paths["/api/v1/resources/{id}/replacements"]["get"]["responses"]["200"]["content"] =
        content(reference("ReplacementView"));
    let mut languages = operation(
        "Installed UI language packs; with available=true and configuration.manage, also the configured source's index",
        "200",
        reference("LanguageList"),
    );
    languages["parameters"] = json!([parameter(
        "available",
        "query",
        false,
        json!({"type":"boolean"})
    )]);
    paths["/api/v1/ui/languages"] = json!({ "get": languages });
    paths["/api/v1/ui/languages/{locale}"] = json!({
        "parameters":[parameter("locale","path",true,json!({"type":"string","pattern":"^[a-z]{2,3}(-[A-Z][a-z]{3})?$"}))],
        "put":operation("Download, verify and install one language pack from the configured source; requires configuration.manage","200",
            object(json!({"installed":reference("LanguagePack")}),&["installed"])),
        "delete":operation("Remove one installed language pack; requires configuration.manage","200",
            object(json!({"removed":{"type":"boolean"}}),&["removed"]))
    });
    let mut save = operation(
        "Replace the caller's own UI settings at the revision read; 409 revision_conflict after another change, 429 resource_limit when 128 principals already store settings; requires read",
        "200",
        reference("UiSettingsStored"),
    );
    save["requestBody"] = json!({"required":true,"content":content(reference("UiSettingsUpdate"))});
    paths["/api/v1/ui/settings"] = json!({
        "get":operation("The caller's own UI settings, or the defaults at revision 0; requires read","200",reference("UiSettingsStored")),
        "put":save
    });
    paths["/api/v1/schema"]["get"]["responses"]["200"]["content"] = content(object(
        json!({"openapi":{"const":"3.1.0"},"jsonSchemaDialect":{"type":"string"},"info":{"type":"object"},
            "security":{"type":"array"},"paths":{"type":"object"},"components":{"type":"object"},
            "x-actions":{"type":"array"},"x-websocket-methods":{"type":"array","items":{"type":"string"}},
            "x-websocket":{"type":"object"}}),
        &[
            "openapi",
            "jsonSchemaDialect",
            "info",
            "security",
            "paths",
            "components",
            "x-actions",
            "x-websocket-methods",
            "x-websocket",
        ],
    ));
}
