//! The executable HTTP contract, serialized once and identified by its SHA-256 ETag.
use crate::actions::{definitions, object, uuid_schema};
use axum::body::Bytes;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;
#[path = "schema_artifacts.rs"]
mod artifacts;
#[path = "schema_configuration.rs"]
mod configuration;
#[path = "schema_credentials.rs"]
mod credentials;
#[path = "schema_inventory.rs"]
mod inventory;
#[path = "schema_migration.rs"]
mod migration;
#[path = "schema_update.rs"]
mod update;
#[path = "schema_views.rs"]
mod views;
#[path = "schema_websocket.rs"]
pub mod websocket;

pub struct Document {
    pub body: Bytes,
    pub etag: String,
}
pub fn document() -> &'static Document {
    static DOCUMENT: OnceLock<Document> = OnceLock::new();
    DOCUMENT.get_or_init(|| {
        let body = serde_json::to_vec(&openapi()).unwrap();
        let etag = format!("\"{}\"", hex::encode(Sha256::digest(&body)));
        Document {
            body: Bytes::from(body),
            etag,
        }
    })
}
fn reference(name: &str) -> Value {
    json!({"$ref":format!("#/components/schemas/{name}")})
}
fn parameter(name: &str, location: &str, required: bool, schema: Value) -> Value {
    json!({"name":name,"in":location,"required":required,"schema":schema})
}
fn content(schema: Value) -> Value {
    json!({"application/json":{"schema":schema}})
}
fn response(description: &str, schema: Value) -> Value {
    json!({"description":description,"content":content(schema)})
}
fn operation(summary: &str, code: &str, schema: Value) -> Value {
    let mut v = json!({"summary":summary,"responses":{"default":response("Structured API error",reference("Error"))}});
    v["responses"][code] = response("Successful response", schema);
    v
}
/// The shared operation envelope without the per-action alternatives: every action name,
/// the target forms and the admission fields. MCP `execute` publishes it as its input.
pub fn operation_envelope() -> Value {
    let revision = json!({"type":"string","pattern":"^[0-9]+$","maxLength":20});
    let timestamp = json!({"type":"string","format":"date-time"});
    let target = json!({"oneOf":[
        object(json!({"kind":{"enum":["network","resource","component","group","binding","scene"]},"id":uuid_schema()}),&["kind","id"]),
        object(json!({"kind":{"const":"service"},"id":{"const":"daemon"}}),&["kind","id"])
    ]});
    object(
        json!({"request_id":uuid_schema(),"admit_before":timestamp,"target":target,"action":{"type":"string","enum":definitions().iter().map(|d|d.action).collect::<Vec<_>>()},"arguments":{"type":"object","default":{}},"timeout_ms":{"type":"integer","minimum":1,"maximum":14400000,"default":30000},"expected_revision":revision,"confirm_within_ms":{"type":"integer","minimum":1,"maximum":120000}}),
        &["request_id", "admit_before", "target", "action"],
    )
}
pub fn openapi() -> Value {
    let revision = json!({"type":"string","pattern":"^[0-9]+$","maxLength":20});
    let timestamp = json!({"type":"string","format":"date-time"});
    let target = operation_envelope()["properties"]["target"].clone();
    let request = operation_envelope();
    let alternatives=definitions().iter().map(|d|{
        let arguments=d.arguments.value();
        // Nonempty argument schemas must not be bypassed through the default {}.
        let required_arguments=arguments["required"].as_array().is_some_and(|r|!r.is_empty())||arguments.get("oneOf").is_some();
        let mut v=json!({"properties":{"action":{"const":d.action},"arguments":arguments,"target":{"properties":{"kind":{"enum":d.target_kinds}}}}});
        if d.revision_required{v["required"]=json!(["expected_revision"]);}
        if required_arguments{
            let required=v.as_object_mut().unwrap().entry("required").or_insert(json!([]));required.as_array_mut().unwrap().push(json!("arguments"));
        }
        v
    }).collect::<Vec<_>>();
    let mut request = request;
    request["oneOf"] = json!(alternatives);
    let observation = object(
        json!({"value":{},"quality":{"enum":["known","unknown","unavailable"]},"observed_at":{"type":["string","null"],"format":"date-time"},"source":{"type":"string"},"revision":revision,"stale":{"type":"boolean"}}),
        &[
            "value",
            "quality",
            "observed_at",
            "source",
            "revision",
            "stale",
        ],
    );
    let capability = json!({"type":"object","required":["id","schema_major","properties","commands","events"],"properties":{"id":{"type":"string"},"schema_major":{"type":"integer"},"properties":{"type":"object"},"commands":{"type":"object"},"events":{"type":"object"}}});
    let component = object(
        json!({"id":uuid_schema(),"key":{"type":"string"},"endpoint":{"type":"integer","minimum":1,"maximum":242},"capabilities":{"type":"array","items":reference("Capability")}}),
        &["id", "key", "endpoint", "capabilities"],
    );
    let resource = object(
        json!({"id":uuid_schema(),"network_id":uuid_schema(),"revision":revision,"name":{"type":"string"},"external_ids":{"type":"object"},"components":{"type":"array","items":reference("Component")},"availability":{"type":"string"},"manufacturer":{"type":"string"},"model":{"type":"string"},"profile_id":{"type":"string"},"ha_exposure":{"enum":["none","mqtt","zha"]},"interview":{"enum":["complete","incomplete","failed"]},"custom_name":{"type":"boolean"},"left_at":timestamp,"joined_at":timestamp,
            "availability_settings":object(json!({"tracked":{"type":"boolean"},"timeout_seconds":{"type":"integer","minimum":60,"maximum":604800},"ping":{"type":"boolean"}}),&[])}),
        &[
            "id",
            "network_id",
            "revision",
            "name",
            "external_ids",
            "components",
            "availability",
            "manufacturer",
            "model",
            "profile_id",
        ],
    );
    let accepted = object(
        json!({"operation_id":uuid_schema(),"status":{"type":"string"},"status_url":{"type":"string"}}),
        &["operation_id", "status", "status_url"],
    );
    let cancel = object(
        json!({"request_id":uuid_schema(),"admit_before":timestamp}),
        &["request_id", "admit_before"],
    );
    let cursor = object(
        json!({"epoch":uuid_schema(),"seq":revision}),
        &["epoch", "seq"],
    );
    let page = object(
        json!({"items":{"type":"array","maxItems":250,"items":{}},"next_cursor":{"type":["string","null"]},"snapshot_id":uuid_schema(),"at":reference("Cursor")}),
        &["items", "next_cursor", "snapshot_id", "at"],
    );
    let action = json!({"type":"object","required":["action","summary","target_kinds","arguments","permission","idempotent","timeout_max_ms","revision_required","dangerous","evidence"],"properties":{"action":{"type":"string"},"summary":{"type":"string"},"target_kinds":{"type":"array","items":{"type":"string"}},"arguments":{"type":"object"},"permission":{"type":"string"},"idempotent":{"type":"boolean"},"timeout_max_ms":{"type":"integer"},"revision_required":{"type":"boolean"},"dangerous":{"type":"boolean","description":"The action can permanently remove, replace, erase or move a network, a coordinator's contents or a device record; ask the user before sending it"},"evidence":{"type":"array","items":{"type":"string"}},"available":{"type":"boolean"},"unavailable_reason":{"type":["string","null"],"maxLength":64,"description":"Why the action is unavailable; null or absent while it is available"},"suggested_channel":{"type":"integer","minimum":11,"maximum":26,"description":"network.create: the channel a new network takes, the one farthest from the gateway's other networks, then one between the Wi-Fi channels"},"zcl":reference("GenericClusterDescription")}});
    let mut schemas = json!({"OperationRequest":request,"Target":target,"Observation":observation,"Capability":capability,"Component":component,"Resource":resource,"AcceptedOperation":accepted,"CancellationRequest":cancel,"Cursor":cursor,"Page":page,"Action":action,
        "Error":object(json!({"code":{"type":"string"},"message":{"type":"string"},"request_id":{"type":["string","null"]}}),&["code","message","request_id"]),
        "Operation":object(json!({"operation_id":uuid_schema(),"request_id":uuid_schema(),"target":reference("Target"),"action":{"type":"string"},"status":{"enum":["queued","running","succeeded","failed","cancelled","expired","unknown"]},"created_at":timestamp,"updated_at":timestamp,"deadline":timestamp,"evidence":{"type":"array","items":reference("Evidence")},"outcomes":{"type":"array","items":{}},"result":{},"error":{"oneOf":[{"type":"null"},reference("OperationError")]}}),&["operation_id","request_id","target","action","status","created_at","updated_at","deadline","evidence","result","error"]),
        // Evidence kinds and their members depend on the action and backend; every entry names
        // its kind and when it was recorded.
        "Evidence":{"type":"object","required":["kind","at"],"properties":{"kind":{"type":"string","pattern":"^[a-z][a-z0-9_]*$","maxLength":64},"at":timestamp,"source":{"type":"string","maxLength":64}}},
        "OperationError":{"type":"object","required":["code","message"],"properties":{"code":{"type":"string","pattern":"^[a-z][a-z0-9_]*$","maxLength":64},"message":{"type":"string","maxLength":1024}}},
        "Session":object(json!({"csrf_token":{"type":"string","minLength":64,"maxLength":64},"expires_in":{"type":"integer","minimum":0,"maximum":28800}}),&["csrf_token","expires_in"]),
        "ActionList":object(json!({"target":reference("Target"),"revision":revision,"items":{"type":"array","items":reference("Action")},"controls":{"type":"object","description":"Group targets only: light controls the group offers, derived on read from member capabilities"}}),&["target","revision","items"])
    });
    // Devices a coordinator snapshot cannot restore completely: Zigbee 4.0 authentication
    // tokens left out, or frame counter synchronization that cannot be written back.
    let incomplete_devices = json!({"type":"array","minItems":1,"maxItems":256,"uniqueItems":true,"items":{"type":"string","format":"hex64","maxLength":18}});
    let entries = json!({"type":"integer","minimum":0,"maximum":256});
    schemas["CoordinatorSnapshotResult"] = object(
        json!({"network_id":uuid_schema(),"captured_at":timestamp,"retained":{"const":true},"restorable":{"type":"boolean"},"source_state":{"enum":["ready","stopped"]},"incomplete_devices":incomplete_devices,
            "key_table":object(json!({"used":entries,"size":entries}),&["used","size"])}),
        &[
            "network_id",
            "captured_at",
            "retained",
            "restorable",
            "source_state",
        ],
    );
    let channel = json!({"type":"integer","minimum":11,"maximum":26});
    let level = json!({"enum":["quiet","moderate","busy"]});
    schemas["ChannelScanResult"] = object(
        json!({"source":{"type":"string","maxLength":32},"duration":{"type":"integer","minimum":1,"maximum":5},"scanned_at":timestamp,
            "current_channel":{"oneOf":[channel,{"type":"null"}]},
            "channels":{"type":"array","maxItems":16,"items":object(json!({"channel":channel,"energy":{"type":"integer","minimum":0,"maximum":255},"rssi_dbm":{"type":["integer","null"],"minimum":-128,"maximum":127},"level":level}),&["channel","energy","rssi_dbm","level"])},
            "recommended_channel":{"oneOf":[channel,{"type":"null"}]},"reason":{"enum":["quietest","preferred","current_good","no_readings"]},
            "recommended_level":{"oneOf":[level,{"type":"null"}]},"alternatives":{"type":"array","maxItems":2,"items":channel}}),
        &[
            "source",
            "duration",
            "scanned_at",
            "current_channel",
            "channels",
            "recommended_channel",
            "reason",
            "recommended_level",
            "alternatives",
        ],
    );
    // Touchlink results. Nullable values are `oneOf` with a null constant, so the fixed
    // validator in actions.rs can check results against these schemas.
    let tl_ieee = json!({"type":"string","format":"hex64","minLength":18,"maxLength":18});
    let byte = json!({"type":"integer","minimum":0,"maximum":255});
    let word = json!({"type":"integer","minimum":0,"maximum":65535});
    let absent = json!({"const":null});
    let nullable = |v: &Value| json!({"oneOf":[v,absent]});
    let restored = json!({"network_channel":channel,"channel_restored":{"const":true}});
    let with = |mut fields: Value, required: &[&str]| {
        for (k, v) in restored.as_object().unwrap() {
            fields[k] = v.clone();
        }
        let mut keys = required.to_vec();
        keys.extend(["network_channel", "channel_restored"]);
        object(fields, &keys)
    };
    let device = object(
        json!({"ieee":tl_ieee,"channel":channel,"rssi_dbm":nullable(&json!({"type":"integer","minimum":-128,"maximum":127})),"lqi":nullable(&byte),
            "factory_new":{"type":"boolean"},"logical_type":{"enum":["coordinator","router","end_device","unknown"]},"rx_on_when_idle":{"type":"boolean"},
            "pan_id":word,"extended_pan_id":tl_ieee,"network_address":word,"network_update_id":byte,"logical_channel":byte,"sub_devices":byte,
            "endpoint":nullable(&byte),"profile_id":nullable(&word),"device_id":nullable(&word),"device_version":nullable(&byte)}),
        &[
            "ieee",
            "channel",
            "rssi_dbm",
            "lqi",
            "factory_new",
            "logical_type",
            "rx_on_when_idle",
            "pan_id",
            "extended_pan_id",
            "network_address",
            "network_update_id",
            "logical_channel",
            "sub_devices",
            "endpoint",
            "profile_id",
            "device_id",
            "device_version",
        ],
    );
    schemas["TouchlinkScanResult"] = with(
        json!({"scanned_at":{"type":"string","maxLength":64},"complete":{"type":"boolean"},
            "channels_scanned":{"type":"array","maxItems":16,"items":channel},
            "devices":{"type":"array","maxItems":crate::touchlink::MAX_RESULTS,"items":device},
            "truncated":{"type":"integer","minimum":0,"maximum":u32::MAX}}),
        &[
            "scanned_at",
            "complete",
            "channels_scanned",
            "devices",
            "truncated",
        ],
    );
    schemas["TouchlinkIdentifyResult"] = with(
        json!({"ieee":tl_ieee,"channel":channel,"duration":{"type":"integer","minimum":0,"maximum":60},"responded":{"const":true}}),
        &["ieee", "channel", "duration", "responded"],
    );
    schemas["TouchlinkResetResult"] = with(
        json!({"ieee":tl_ieee,"channel":channel,"transmitted":{"const":true},"factory_new":nullable(&json!({"type":"boolean"}))}),
        &["ieee", "channel", "transmitted", "factory_new"],
    );
    schemas["TouchlinkHueResetResult"] = with(
        json!({"serial_numbers":{"type":"array","minItems":1,"maxItems":crate::touchlink::MAX_SERIALS,"items":{"type":"string","format":"hex","minLength":6,"maxLength":6}},
            "extended_pan_id":tl_ieee,"channels_sent":{"type":"array","minItems":1,"maxItems":16,"items":channel},
            "channels_failed":{"type":"array","maxItems":16,"items":channel}}),
        &[
            "serial_numbers",
            "extended_pan_id",
            "channels_sent",
            "channels_failed",
        ],
    );
    // A failed recovery, takeover or move back; `checkpoint_incomplete` names the devices to
    // accept with `accept_incomplete_devices`, and `firmware_changed` the checkpoint's and the
    // coordinator's firmware to accept with `accept_firmware_change`.
    let firmware = json!({"type":"string","maxLength":128});
    // `radio_changed` names the coordinator address and the attached radio to accept with
    // `adopt_radio`; `radio_type_changed` describes a move to another radio type; an import's
    // refusal carries its preflight report.
    let address = json!({"type":"string","format":"hex64","maxLength":18});
    // `network.attach`: the coordinator's address and firmware, the network it runs as
    // coordinator (null when it is blank, which only check_only reports) and whether this
    // network took it over.
    let held = object(
        json!({"pan_id":{"type":"integer","minimum":0,"maximum":65534},"extended_pan_id":tl_ieee,"channel":channel}),
        &["pan_id", "extended_pan_id", "channel"],
    );
    schemas["NetworkAttachResult"] = object(
        json!({"network_id":uuid_schema(),"coordinator_ieee":tl_ieee,"firmware":firmware,"network":nullable(&held),"adopted":{"type":"boolean"}}),
        &[
            "network_id",
            "coordinator_ieee",
            "firmware",
            "network",
            "adopted",
        ],
    );
    // `network.reset`: the fresh network's creation outcome, whether the coordinator's copy of
    // the old network was erased (false when the coordinator was already blank) and that the
    // private coordinator snapshots were deleted.
    schemas["NetworkResetResult"] = object(
        json!({"network_id":uuid_schema(),"state":{"const":"stopped"},"security_state_verified":{"type":"boolean"},
            "created_operation_id":uuid_schema(),"devices_to_pair_again":{"type":"integer","minimum":0,"maximum":u32::MAX},
            "radio_erased":{"type":"boolean"},"private_snapshots_deleted":{"const":true}}),
        &[
            "network_id",
            "state",
            "security_state_verified",
            "created_operation_id",
            "devices_to_pair_again",
            "radio_erased",
            "private_snapshots_deleted",
        ],
    );
    schemas["RestoreError"] = object(
        json!({"code":{"type":"string"},"message":{"type":"string"},"incomplete_devices":incomplete_devices,"firmware_change":object(json!({"from":firmware,"to":firmware,"restorable":{"type":"boolean"},"from_label":firmware,"to_label":firmware}),&["from","to","restorable"]),
            "radio_change":object(json!({"coordinator_ieee":address,"radio":address}),&["coordinator_ieee","radio"]),
            "radio_move":{"type":"object"},"preflight":{"type":"object"}}),
        &["code", "message"],
    );
    schemas["Operation"]["allOf"] = json!([
        {"if":{"properties":{"action":{"const":"network.backup"},"status":{"const":"succeeded"}},"required":["action","status"]},"then":{"properties":{"result":reference("CoordinatorSnapshotResult")}}},
        {"if":{"properties":{"action":{"const":crate::channel_scan::ACTION},"status":{"const":"succeeded"}},"required":["action","status"]},"then":{"properties":{"result":reference("ChannelScanResult")}}},
        {"if":{"properties":{"action":{"const":crate::touchlink::SCAN},"status":{"const":"succeeded"}},"required":["action","status"]},"then":{"properties":{"result":reference("TouchlinkScanResult")}}},
        {"if":{"properties":{"action":{"const":crate::touchlink::IDENTIFY},"status":{"const":"succeeded"}},"required":["action","status"]},"then":{"properties":{"result":reference("TouchlinkIdentifyResult")}}},
        {"if":{"properties":{"action":{"const":crate::touchlink::RESET},"status":{"const":"succeeded"}},"required":["action","status"]},"then":{"properties":{"result":reference("TouchlinkResetResult")}}},
        {"if":{"properties":{"action":{"const":crate::touchlink::HUE_RESET},"status":{"const":"succeeded"}},"required":["action","status"]},"then":{"properties":{"result":reference("TouchlinkHueResetResult")}}},
        {"if":{"properties":{"action":{"const":crate::network_attach::ACTION},"status":{"const":"succeeded"}},"required":["action","status"]},"then":{"properties":{"result":reference("NetworkAttachResult")}}},
        {"if":{"properties":{"action":{"const":crate::formation::RESET},"status":{"const":"succeeded"}},"required":["action","status"]},"then":{"properties":{"result":reference("NetworkResetResult")}}},
        {"if":{"properties":{"action":{"enum":["network.recover","network.failover","network.move_back",crate::coordinator_recovery::IMPORT]},"status":{"const":"failed"}},"required":["action","status"]},"then":{"properties":{"error":reference("RestoreError")}}}
    ]);
    for d in definitions() {
        schemas[format!("Arguments.{}", d.action)] = d.arguments.value();
    }
    // Discovery's description of one component's standard cluster for zcl.* actions.
    let value_schema = json!({"type":"object","required":["type"],"properties":{"type":{"enum":["boolean","integer","number","string"]},"minimum":{"type":"integer"},"maximum":{"type":"integer"},"minLength":{"type":"integer"},"maxLength":{"type":"integer"},"format":{"const":"hex64"}}});
    let attribute = object(
        json!({"name":{"type":"string"},"id":{"type":"integer","minimum":0,"maximum":65535},"data_type":{"type":"string"},"access":{"enum":["read","read_write"]},"schema":value_schema}),
        &["name", "id", "data_type"],
    );
    let argument = object(
        json!({"name":{"type":"string"},"data_type":{"type":"string"},"schema":value_schema}),
        &["name", "data_type", "schema"],
    );
    let command = object(
        json!({"name":{"type":"string"},"id":{"type":"integer","minimum":0,"maximum":255},"arguments":{"type":"array","maxItems":32,"items":argument}}),
        &["name", "id", "arguments"],
    );
    schemas["GenericClusterDescription"] = object(
        json!({"cluster":{"type":"string"},"cluster_id":{"type":"integer","minimum":0,"maximum":65535},"attributes":{"type":"array","maxItems":256,"items":attribute},"commands":{"type":"array","maxItems":64,"items":command}}),
        &["cluster", "cluster_id"],
    );
    schemas["RemovedResource"] = object(
        json!({"id":uuid_schema(),"resource":reference("Resource"),"descriptor":{"type":["object","null"]},"assignment":{"type":["string","null"]},"removed_at":timestamp}),
        &["id", "resource", "descriptor", "assignment", "removed_at"],
    );
    schemas["StateExpectation"] = object(
        json!({"path":{"type":"string","maxLength":256},"expected_value":{}}),
        &["path"],
    );
    schemas["OperationProgress"] = object(
        json!({"stage":{"type":"string","maxLength":64},"completed":{"type":"integer","minimum":0,"maximum":65535},"total":{"type":"integer","minimum":1,"maximum":65535}}),
        &["stage", "completed", "total"],
    );
    schemas["Operation"]["properties"]["progress"] = reference("OperationProgress");
    schemas["Session"]["properties"]["principal"] = json!({"type":"string"});
    schemas["Session"]["properties"]["scopes"] = json!({"type":"array","items":{"type":"string"},"maxItems":crate::permissions::SCOPES.len()});
    schemas["Operation"]["properties"]["state_expectations"] =
        json!({"type":"array","maxItems":256,"items":reference("StateExpectation")});
    #[cfg(feature = "zha")]
    schemas
        .as_object_mut()
        .unwrap()
        .extend(crate::zha::schemas().as_object().unwrap().clone());
    inventory::add(&mut schemas);
    let text = json!({"type":"string","maxLength":128});
    schemas["RadioCheck"] = json!({"type":"object","additionalProperties":false,
        "required":["radio_id","checked_at","driver","connection","finding","source","verified","current","hardware_tested"],
        "properties":{"radio_id":uuid_schema(),"checked_at":timestamp.clone(),"driver":{"type":"string","maxLength":16},
            "connection":{"type":"string","pattern":"^[0-9a-f]{16}$","description":"Digest of the connection settings the check used"},
            "finding":{"enum":["zigbee_coordinator","unsupported_firmware","other_driver","thread_radio","no_answer","unreachable","in_use"]},
            "source":{"enum":["probe","running_network"]},"verified":{"type":"boolean"},
            "current":{"type":"boolean","description":"The radio's connection settings are unchanged since the check"},
            "hardware_tested":{"type":"boolean","description":"This driver's check has been run against real coordinator hardware"},
            "detected_driver":{"type":"string","maxLength":16},"firmware":text,"firmware_version":{"oneOf":[{"type":"string"},{"type":"null"}],"description":"Readable firmware name derived from the raw identity"},"ieee":text,"chip":text,
            "reason":{"enum":["in_use_elsewhere","connection_failed"]},"network":text}});
    schemas["RadioCheckItem"] = json!({"type":"object","additionalProperties":false,"required":["radio_id","checking","check"],
        "properties":{"radio_id":uuid_schema(),"checking":{"type":"boolean"},"check":{"oneOf":[reference("RadioCheck"),{"type":"null"}]}}});
    credentials::add(&mut schemas);
    let mut paths = json!({});
    for (path, summary) in [
        ("info", "Build, interface and backend metadata"),
        ("health", "Process, storage and network readiness"),
        (
            "runtime",
            "On-demand runtime summary: build, memory, CPU, storage, networks, coordinators and devices; requires read",
        ),
        (
            "configuration",
            "Redacted configuration; requires configuration.manage",
        ),
    ] {
        paths[format!("/api/v1/{path}")] =
            json!({"get":operation(summary,"200",json!({"type":"object"}))});
    }
    let sequence = json!({"type":"string","pattern":"^[0-9]+$","maxLength":20});
    schemas["LogLine"] = object(
        json!({"seq":sequence,"at":timestamp,"level":{"enum":["error","warn","info","debug","trace"]},
            "target":{"type":"string","maxLength":256},"network":{"oneOf":[uuid_schema(),{"type":"null"}]},
            "message":{"type":"string","maxLength":1024},"truncated":{"type":"boolean"}}),
        &[
            "seq",
            "at",
            "level",
            "target",
            "network",
            "message",
            "truncated",
        ],
    );
    schemas["LogPage"] = object(
        json!({"epoch":uuid_schema(),"items":{"type":"array","maxItems":250,"items":reference("LogLine")},
            "next_after":sequence,"oldest_seq":sequence,"newest_seq":sequence,"gap":{"type":"boolean"},
            "more":{"type":"boolean"},"dropped":sequence,"network_dropped":{"oneOf":[sequence.clone(),{"type":"null"}]}}),
        &[
            "epoch",
            "items",
            "next_after",
            "oldest_seq",
            "newest_seq",
            "gap",
            "more",
            "dropped",
            "network_dropped",
        ],
    );
    let mut logs = operation(
        "Recent daemon log lines (1,024 lines or 256 KiB retained) for diagnostics within network grants: JSON pages of at most 250 lines and 240 KiB, or every retained line with format=text",
        "200",
        reference("LogPage"),
    );
    logs["parameters"] = json!([
        parameter("after", "query", false, sequence.clone()),
        parameter("epoch", "query", false, uuid_schema()),
        parameter(
            "level",
            "query",
            false,
            json!({"enum":["error","warn","info","debug","trace"]})
        ),
        parameter("network", "query", false, uuid_schema()),
        parameter(
            "limit",
            "query",
            false,
            json!({"type":"integer","minimum":1,"maximum":250})
        ),
        parameter("format", "query", false, json!({"enum":["json","text"]})),
    ]);
    logs["responses"]["200"]["content"]["text/plain"] =
        json!({"schema":{"type":"string","maxLength":524288}});
    paths["/api/v1/logs"] = json!({ "get": logs });
    configuration::add(&mut schemas, &mut paths);
    schemas["InstalledCatalog"] = object(
        json!({
            "generation_id":uuid_schema(),"installed_at":{"type":"string","format":"date-time"},
            "package_version":{"type":"string","maxLength":64},"target":{"type":"string","maxLength":192},
            "sha512":{"type":"string","pattern":"^[0-9a-f]{128}$"},
            "length":{"type":"integer","minimum":1,"maximum":67108864},"status":{"const":"installed"}
        }),
        &[
            "generation_id",
            "installed_at",
            "package_version",
            "target",
            "sha512",
            "length",
            "status",
        ],
    );
    schemas["CatalogSource"] = object(
        json!({"kind":{"enum":["installed","baseline"]},"generation_id":uuid_schema()}),
        &["kind", "generation_id"],
    );
    schemas["CatalogPoint"] = object(
        json!({"source":reference("CatalogSource"),"fingerprint":{"type":"string","pattern":"^[0-9a-f]{64}$"}}),
        &["source", "fingerprint"],
    );
    let optional_point = json!({"oneOf":[reference("CatalogPoint"),{"type":"null"}]});
    schemas["CatalogSelection"] = object(
        json!({"revision":revision,"active":optional_point,"previous":optional_point}),
        &["revision", "active", "previous"],
    );
    schemas["Action"]["properties"]["revision"] = revision.clone();
    paths["/api/v1/catalogs"] = json!({"get":operation("Read catalog selection and up to three installed generations; global read and profiles.manage required","200",
        object(json!({"revision":revision,"active":optional_point,"previous":optional_point,"items":{"type":"array","maxItems":3,"items":reference("InstalledCatalog")},"next_cursor":{"type":"null"}}),&["revision","active","previous","items","next_cursor"]))});
    let paging = json!([
        parameter(
            "limit",
            "query",
            false,
            json!({"type":"integer","minimum":1,"maximum":250,"default":100})
        ),
        parameter(
            "cursor",
            "query",
            false,
            json!({"type":"string","maxLength":128})
        )
    ]);
    let collections = json!({"type":"string","enum":["networks","resources","removed_devices","groups","bindings","scenes","profiles","catalogs","operations"]});
    paths["/api/v1/{collection}"] = json!({"parameters":[parameter("collection","path",true,collections.clone())],"get":operation("Read a stable, bounded collection snapshot","200",reference("Page"))});
    paths["/api/v1/{collection}"]["get"]["parameters"] = paging.clone();
    let objects = [
        "Network",
        "Resource",
        "RemovedResource",
        "Group",
        "Binding",
        "Scene",
        "ProfileSummary",
        "Operation",
        "OtaSchedule",
    ]
    .map(reference);
    paths["/api/v1/{collection}/{id}"] = json!({"parameters":[parameter("collection","path",true,collections),parameter("id","path",true,json!({"type":"string"}))],"get":operation("Read an authorized object","200",json!({"anyOf":objects}))});
    paths["/api/v1/{collection}/{id}"]["get"]["parameters"] = json!([parameter(
        "If-None-Match",
        "header",
        false,
        json!({"type":"string"})
    )]);
    for code in ["200", "304"] {
        if code == "304" {
            paths["/api/v1/{collection}/{id}"]["get"]["responses"][code] = json!({"description":"Authorized object matches the supplied validator; no response body"});
        }
        paths["/api/v1/{collection}/{id}"]["get"]["responses"][code]["headers"] = json!({"ETag":{"description":"Strong SHA-256 validator of the exact response bytes","schema":{"type":"string"}},"Cache-Control":{"schema":{"const":"no-store"}},"Vary":{"schema":{"const":"Authorization, Cookie"}}});
    }
    for (suffix, summary, schema) in [
        ("state", "Read typed device observations", reference("Page")),
        (
            "interview",
            "Read endpoint, identity and profile diagnostics; requires diagnostics",
            json!({"type":"object"}),
        ),
        (
            "signal",
            "Read when the device was last heard and the last hop's link quality and signal strength; runtime state, no radio traffic",
            json!({"type":"object"}),
        ),
        (
            "direct-control",
            "Read what this device can control directly (lights, reusable groups, free group ID) and its direct links with confirmed or requested bindings; computed on request",
            json!({"type":"object"}),
        ),
        (
            "replacements",
            "List compatible devices that can replace this current or removed device and the groups, bindings and scenes a replacement moves; computed on read",
            json!({"type":"object"}),
        ),
    ] {
        let key = format!("/api/v1/resources/{{id}}/{suffix}");
        paths[&key] = json!({"parameters":[parameter("id","path",true,uuid_schema())],"get":operation(summary,"200",schema)});
        if suffix == "state" {
            paths[&key]["get"]["parameters"] = paging.clone();
        }
    }
    paths["/api/v1/resources/{id}/support"] = json!({"parameters":[parameter("id","path",true,uuid_schema()),parameter("after","query",false,json!({"type":"integer","minimum":0}))],"get":operation("Read the device's support recording: state, steps, discovery results and at most 256 records after the cursor; requires diagnostics; runtime state, no radio traffic","200",json!({"type":"object","required":["resource_id","state","records","steps","discovery","next","more"]}))});
    paths["/api/v1/resources/{id}/support/draft"] = json!({"parameters":[parameter("id","path",true,uuid_schema())],"get":operation("Build a draft local profile from the device's interview and support recording; requires diagnostics","200",json!({"type":"object","required":["source","notes","same_as"],"properties":{"source":{"type":"string"},"notes":{"type":"array","items":{"type":"string"}},"same_as":{"type":"array","items":{"type":"object"}}}}))});
    paths["/api/v1/resources/{id}/support/bundle"] = json!({"parameters":[parameter("id","path",true,uuid_schema())],"get":operation("Download the device's support file (JSON attachment, at most 2 MiB): device description, interpretation, recording and draft profile without keys, addresses or lock codes; requires diagnostics","200",json!({"type":"object","required":["format","version","device","recording","draft"]}))});
    paths["/api/v1/local-profiles"] = json!({"get":operation("List the local profiles installed on this gateway with their revision and the devices using them; requires read","200",json!({"type":"object","required":["revision","limits","profiles"]}))});
    paths["/api/v1/local-profiles/{id}"] = json!({"parameters":[parameter("id","path",true,json!({"type":"string","maxLength":512}))],"get":operation("Read one local profile with its source; requires read","200",json!({"type":"object","required":["id","version","source"]}))});
    paths["/api/v1/local-profiles/validate"] = json!({"post":operation("Validate local profile source and name the devices it would apply to; read-only; requires profiles.manage","200",json!({"type":"object","required":["valid","errors","profile","devices"]}))});
    paths["/api/v1/local-profiles/validate"]["post"]["requestBody"] = json!({"required":true,"content":{"application/json":{"schema":{"type":"object","additionalProperties":false,"required":["source"],"properties":{"source":{"type":"string","maxLength":65536}}}}}});
    paths["/api/v1/direct-control"] = json!({"get":operation("List readable devices with an endpoint that sends On/Off commands, so they can control lights directly; computed on request, at most 256","200",json!({"type":"object","required":["items","truncated"],"properties":{"items":{"type":"array","maxItems":256,"items":{"type":"object"}},"truncated":{"type":"boolean"}}}))});
    paths["/api/v1/networks/{id}/topology"] = json!({"parameters":[parameter("id","path",true,uuid_schema())],"get":operation("Read a saved map and lightweight device labels; requires whole-network read access; performs no radio scan","200",reference("TopologyPage"))});
    paths["/api/v1/networks/{id}/topology"]["get"]["parameters"] = paging.clone();
    paths["/api/v1/networks/{id}/checkup"] = json!({"parameters":[parameter("id","path",true,uuid_schema())],"get":operation("Plain advice for one network from availability, last-hop signal, offline counts since the gateway started and the saved map; map advice requires whole-network read access; performs no radio traffic","200",reference("NetworkCheckup"))});
    paths["/api/v1/networks/{id}/traffic"] = json!({"parameters":[parameter("id","path",true,uuid_schema())],"get":operation("Traffic statistics of one network since its traffic_statistics setting was switched on: message rates, repeated reports, delivery failures by cause, estimated airtime and findings; empty and enabled false while the setting is off; network-wide counters require whole-network read access; performs no radio traffic","200",reference("NetworkTraffic"))});
    paths["/api/v1/networks/{id}/settings"] = json!({"parameters":[parameter("id","path",true,uuid_schema())],"get":operation("One network's settings: each option's value, default, limits, availability for the network's driver, how a change applies and the action that changes it; connection settings only with configuration authority","200",reference("NetworkSettings"))});
    schemas["BatteryItem"] = json!({"type":"object","additionalProperties":false,
        "required":["resource_id","network_id","name","battery","reported_at","stale","status","days_left","samples"],
        "properties":{"resource_id":uuid_schema(),"network_id":uuid_schema(),"name":{"type":"string","description":"Untrusted device label"},
            "battery":{"type":["number","null"],"minimum":0,"maximum":100,"description":"Current reported percentage"},
            "reported_at":{"type":["string","null"],"format":"date-time"},"stale":{"type":"boolean"},
            "status":{"enum":["replace_soon","estimate","not_enough_history","unknown"]},
            "days_left":{"type":["integer","null"],"minimum":0,"maximum":crate::battery::MAX_DAYS,"description":"Rough days until 10 %, from the daily trend since the last battery change"},
            "samples":{"type":"integer","minimum":0,"maximum":crate::battery::HISTORY,"description":"Daily samples in the current trend"}}});
    schemas["BatteryPage"] = json!({"allOf":[reference("Page"),{"properties":{"items":{"type":"array","maxItems":250,"items":reference("BatteryItem")}}}]});
    paths["/api/v1/batteries"] = json!({"get":operation("Battery planner: authorized battery-powered devices, soonest replacement first, with rough estimates from at most one daily battery reading per device; requires read; computed on request without radio traffic","200",reference("BatteryPage"))});
    paths["/api/v1/batteries"]["get"]["parameters"] = paging.clone();
    paths["/api/v1/networks/{id}/batteries"] = json!({"parameters":[parameter("id","path",true,uuid_schema())],"get":operation("Battery planner for one readable network","200",reference("BatteryPage"))});
    paths["/api/v1/networks/{id}/batteries"]["get"]["parameters"] = paging.clone();
    schemas["OtaSchedule"] = json!({"type":"object","required":["resource_id","network_id","start","end","from_file_version","image","check_id","created_at"],
        "properties":{"resource_id":uuid_schema(),"network_id":uuid_schema(),
            "name":{"type":"string","maxLength":256,"description":"Untrusted device label, as the device is called now"},
            "start":{"type":"string","format":"date-time","description":"The update starts once the window opens"},
            "end":{"type":"string","format":"date-time","description":"The update must end when the window closes; a window that closes before it starts is recorded as a failed device.ota.update with error schedule_missed"},
            "from_file_version":{"type":"integer","minimum":0,"maximum":u32::MAX,"description":"The OTA file version the device ran when it was checked"},
            "image":{"type":"object","required":["file_version","url","index_url"],"properties":{"file_version":{"type":"integer","minimum":0,"maximum":u32::MAX},
                "size":{"type":["integer","null"],"minimum":1},"url":{"type":"string"},"index_url":{"type":"string"},"vendor":{"type":"string"}}},
            "check_id":uuid_schema(),"created_at":{"type":"string","format":"date-time"}}});
    // Ordered by device ID and continued after the last one; no frozen snapshot.
    schemas["OtaSchedulePage"] = object(
        json!({"items":{"type":"array","maxItems":250,"items":reference("OtaSchedule")},"next_cursor":{"oneOf":[uuid_schema(),{"type":"null"}]}}),
        &["items", "next_cursor"],
    );
    paths["/api/v1/ota-schedules"] = json!({"get":operation("Scheduled firmware updates of authorized devices, one per device, ordered by device; requires read. Create, replace or remove one with device.ota.schedule and device.ota.unschedule","200",reference("OtaSchedulePage"))});
    paths["/api/v1/ota-schedules"]["get"]["parameters"] = paging.clone();
    paths["/api/v1/ota-schedules/{id}"] = json!({"parameters":[parameter("id","path",true,uuid_schema())],"get":operation("The scheduled firmware update of one device (resource ID)","200",reference("OtaSchedule"))});
    paths["/api/v1/radio-checks"] = json!({"get":operation("List the latest read-only firmware check of each configured radio; requires unscoped configuration authority","200",json!({"type":"object","required":["items"],"properties":{"items":{"type":"array","maxItems":crate::config::REGISTRY_RADIOS,"items":reference("RadioCheckItem")}}}))});
    paths["/api/v1/radio-checks/{id}"] = json!({"parameters":[parameter("id","path",true,uuid_schema())],"post":operation("Check now whether a configured radio runs Zigbee coordinator firmware for its driver; reads versions and addresses only and waits for a running check; requires configuration authority","200",reference("RadioCheck"))});
    schemas["LiveBackup"] = object(
        json!({"folder":{"type":"string","pattern":"^live-backups/[0-9]{8}T[0-9]{6}[.][0-9]{3}Z$"},
            "files":{"type":"array","maxItems":crate::backup_live::MAX_FILES+1,"items":object(json!({"path":{"type":"string","minLength":1,"maxLength":4096},"bytes":{"type":"integer","minimum":0},"sha256":{"type":"string","pattern":"^[0-9a-f]{64}$"}}),&["path","bytes","sha256"])},
            "checkpoints":{"type":"array","items":object(json!({"network":uuid_schema(),"live":{"type":"boolean"},"detail":{"type":"string","maxLength":1024}}),&["network","live"])}}),
        &["folder", "files", "checkpoints"],
    );
    paths["/api/v1/backup/live"] = json!({"post":operation("Copy the gateway's data while its networks run: a live coordinator checkpoint of each running network first (at most 40 s together), then the database through SQLite's VACUUM INTO and the data directory's other files (not staged transfers), into live-backups/<UTC time>/ in the data directory, of which the newest three are kept; requires backup.manage","200",reference("LiveBackup"))});
    paths["/api/v1/actions"] = json!({"get":operation("Discover permitted actions for a target; requires read","200",reference("ActionList"))});
    paths["/api/v1/actions"]["get"]["parameters"] = json!([
        parameter(
            "target_kind",
            "query",
            true,
            json!({"type":"string","enum":["network","resource","component","group","binding","scene","service"]})
        ),
        parameter(
            "target_id",
            "query",
            true,
            json!({"oneOf":[uuid_schema(),{"const":"daemon"}]})
        )
    ]);
    paths["/api/v1/operations"] = json!({"get":operation("List authorized operations","200",reference("Page")),"post":operation("Admit an operation durably; acceptance is not physical confirmation","202",reference("AcceptedOperation"))});
    paths["/api/v1/operations"]["get"]["parameters"] = paging;
    paths["/api/v1/operations"]["post"]["requestBody"] =
        json!({"required":true,"content":content(reference("OperationRequest"))});
    for (path, id, summary) in [
        (
            "/api/v1/operations/{id}/cancel",
            "id",
            "Cancel untransmitted work",
        ),
        (
            "/api/v1/credentials/{principal}/revoke",
            "principal",
            "Revoke a credential and its queued operations",
        ),
    ] {
        paths[path] = json!({"parameters":[parameter(id,"path",true,if id=="id"{uuid_schema()}else{json!({"type":"string"})})],"post":operation(summary,"202",reference("AcceptedOperation"))});
        paths[path]["post"]["requestBody"] =
            json!({"required":true,"content":content(reference("CancellationRequest"))});
    }
    paths["/api/v1/session"] = json!({"post":operation("Exchange an API bearer token for a browser session","200",reference("Session")),"get":operation("Resume the current browser session and its CSRF token","200",reference("Session")),"delete":{"summary":"Revoke the current browser session","responses":{"204":{"description":"Session revoked"},"default":response("Structured API error",reference("Error"))}}});
    paths["/api/v1/session"]["post"]["security"] = json!([{"bearerToken":[]}]);
    paths["/api/v1/schema"] = json!({"get":operation("Versioned OpenAPI and action schemas with conditional ETag validation","200",json!({"type":"object"}))});
    paths["/api/v1/schema"]["get"]["parameters"] = json!([parameter(
        "If-None-Match",
        "header",
        false,
        json!({"type":"string"})
    )]);
    paths["/api/v1/schema"]["get"]["responses"]["304"] =
        json!({"description":"Schema ETag unchanged"});
    paths["/api/v1/ws"] = json!({"get":{"summary":"Authenticated JSON-RPC 2.0 WebSocket upgrade","responses":{"101":{"description":"WebSocket upgrade"},"default":response("Structured API error",reference("Error"))}}});
    views::add(&mut schemas);
    migration::add(&mut schemas);
    views::paths(&mut paths);
    websocket::add(&mut schemas);
    artifacts::add(&mut schemas);
    artifacts::paths(&mut paths);
    inventory::paths(&mut paths);
    credentials::paths(&mut paths);
    update::add(&mut schemas, &mut paths);
    #[cfg(feature = "zha")]
    {
        paths["/api/v1/zha/ws"] = json!({"get":{"summary":"Optional ZHA remote gateway; registered only when enabled","parameters":[parameter("Sec-WebSocket-Protocol","header",true,json!({"const":"zeesm.zha.v1"}))],"responses":{"101":{"description":"ZHA RPC connection; zha.hello negotiation required within 10 seconds"},"default":response("Structured API error",reference("Error"))}},"x-rpc-methods":crate::zha::METHODS,"x-notifications":["zha.snapshot.begin","zha.snapshot.page","zha.snapshot.end","zha.change","zha.gap","zha.checkpoint"]});
    }
    let websocket = websocket::contract();
    let methods = websocket["methods"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    json!({"openapi":"3.1.0","jsonSchemaDialect":"https://json-schema.org/draft/2020-12/schema","info":{"title":"zeesm API","version":"1.0.0","description":"Scoped bearer tokens or same-origin browser sessions. Session mutations require X-CSRF-Token. JSON bodies are bounded to 256 KiB; binary artifacts use separate declared-length and streaming bounds. Discovery describes implemented actions; readiness and argument-dependent checks are repeated at admission."},"security":[{"bearerToken":[]},{"browserSession":[]}],"paths":paths,"components":{"schemas":schemas,"securitySchemes":{"bearerToken":{"type":"http","scheme":"bearer"},"browserSession":{"type":"apiKey","in":"cookie","name":"zeesm_session"}}},"x-actions":definitions(),"x-websocket-methods":methods,"x-websocket":websocket})
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Each `.route("PATH", handlers)` call in a router source: the path and its methods.
    fn routes(source: &str) -> Vec<(String, Vec<&'static str>)> {
        let mut found = vec![];
        let mut rest = source;
        while let Some(start) = rest.find(".route(") {
            rest = &rest[start + ".route(".len()..];
            let mut depth = 1;
            let end = rest
                .char_indices()
                .find(|(_, c)| {
                    match c {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                })
                .map(|(i, _)| i)
                .expect("balanced route call");
            let call = &rest[..end];
            let path = call.split('"').nth(1).expect("route path literal");
            // Handlers are `get(f)`, `post(f)`, `.post(f)`, `axum::routing::put(f)` and so on.
            let methods = ["get", "post", "put", "patch", "delete"]
                .into_iter()
                .filter(|m| {
                    call.match_indices(&format!("{m}(")).any(|(i, _)| {
                        i == 0
                            || !call.as_bytes()[i - 1].is_ascii_alphanumeric()
                                && call.as_bytes()[i - 1] != b'_'
                    })
                })
                .collect::<Vec<_>>();
            found.push((path.to_owned(), methods));
        }
        found
    }
    #[test]
    fn every_served_route_has_a_documented_precise_response() {
        let document = openapi();
        let mut checked = 0;
        for (path, methods) in routes(include_str!("api.rs"))
            .into_iter()
            .chain(routes(include_str!("api_sign_in.rs")))
            .chain(routes(include_str!("api_update.rs")))
        {
            if !path.starts_with("/v1/") || (path == "/v1/zha/ws" && !cfg!(feature = "zha")) {
                continue;
            }
            let documented = &document["paths"][format!("/api{path}")];
            assert!(
                documented.is_object(),
                "{path} is served but not documented"
            );
            assert!(!methods.is_empty(), "{path} has no recognised method");
            for method in methods {
                let operation = &documented[method];
                assert!(operation.is_object(), "{method} {path} is not documented");
                let responses = operation["responses"].as_object().unwrap();
                assert!(
                    responses.contains_key("default"),
                    "{method} {path} has no error response"
                );
                for (code, response) in responses {
                    let Some(schema) = response.pointer("/content/application~1json/schema") else {
                        continue;
                    };
                    assert_ne!(
                        schema,
                        &json!({"type":"object"}),
                        "{method} {path} {code} has a placeholder schema"
                    );
                }
                checked += 1;
            }
        }
        assert!(checked >= 50, "only {checked} routes found");
    }
    #[test]
    fn every_schema_reference_resolves_and_compiles() {
        fn walk(value: &Value, refs: &mut Vec<String>) {
            match value {
                Value::Object(map) => {
                    if let Some(Value::String(target)) = map.get("$ref") {
                        refs.push(target.clone());
                    }
                    map.values().for_each(|v| walk(v, refs));
                }
                Value::Array(items) => items.iter().for_each(|v| walk(v, refs)),
                _ => {}
            }
        }
        let document = openapi();
        let mut refs = vec![];
        walk(&document, &mut refs);
        assert!(refs.len() > 100);
        for target in refs {
            let pointer = target.strip_prefix('#').expect("local reference");
            assert!(document.pointer(pointer).is_some(), "{target} is missing");
        }
        for name in document["components"]["schemas"]
            .as_object()
            .unwrap()
            .keys()
        {
            let root = json!({"$ref":format!("#/components/schemas/{name}"),"components":document["components"]});
            jsonschema::draft202012::new(&root)
                .unwrap_or_else(|error| panic!("{name} does not compile: {error}"));
        }
        let websocket = &document["x-websocket"];
        for (name, method) in websocket["methods"].as_object().unwrap() {
            for part in ["params", "result"] {
                let root = json!({"allOf":[method[part]],"components":document["components"]});
                jsonschema::draft202012::new(&root)
                    .unwrap_or_else(|error| panic!("{name} {part} does not compile: {error}"));
            }
        }
        assert_eq!(
            document["x-websocket-methods"].as_array().unwrap().len(),
            websocket["methods"].as_object().unwrap().len()
        );
    }
    #[test]
    fn every_change_kind_declares_its_data() {
        let document = openapi();
        let change = &document["components"]["schemas"]["Change"];
        let declared = change["allOf"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["if"]["properties"]["kind"]["const"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(declared, websocket::CHANGE_KINDS);
        assert_eq!(
            change["properties"]["kind"]["enum"],
            json!(websocket::CHANGE_KINDS)
        );
    }
}
