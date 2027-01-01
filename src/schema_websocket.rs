//! The `zeesm.v1` JSON-RPC contract: each method's parameters and result and each
//! notification's parameters, reusing the HTTP representations.
use super::*;
fn nullable(value: Value) -> Value {
    json!({"oneOf":[value,{"type":"null"}]})
}
/// Change kinds a subscription filter may name; each is emitted with the data below.
pub const CHANGE_KINDS: &[&str] = &[
    "network",
    "network.removed",
    "resource.upsert",
    "resource.removed",
    "resource.rejoined",
    "state",
    "event",
    "operation",
    "group.upsert",
    "group.removed",
    "binding.upsert",
    "binding.removed",
    "scene.upsert",
    "scene.removed",
    "radio_check",
    "configuration",
    "catalog",
];
pub(super) fn add(schemas: &mut Value) {
    let timestamp = json!({"type":"string","format":"date-time"});
    let removed = object(json!({"id":uuid_schema()}), &["id"]);
    let data = |kind: &str, schema: Value| json!({"if":{"properties":{"kind":{"const":kind}},"required":["kind"]},"then":{"properties":{"data":schema}}});
    let mut target = schemas["Target"].clone();
    // Radio checks name the radio they describe.
    target["oneOf"].as_array_mut().unwrap().push(object(
        json!({"kind":{"const":"radio"},"id":uuid_schema()}),
        &["kind", "id"],
    ));
    schemas["ChangeTarget"] = target;
    schemas["Change"] = object(
        json!({"cursor":reference("Cursor"),"kind":{"enum":CHANGE_KINDS},"target":reference("ChangeTarget"),"data":{},"observed_at":timestamp}),
        &["cursor", "kind", "target", "data", "observed_at"],
    );
    schemas["Change"]["allOf"] = json!([
        data("network", reference("Network")),
        data("network.removed", removed.clone()),
        data("resource.upsert", reference("Resource")),
        data(
            "resource.removed",
            object(
                json!({"id":uuid_schema(),"network_id":uuid_schema()}),
                &["id", "network_id"]
            )
        ),
        data(
            "resource.rejoined",
            object(
                json!({"resource_id":uuid_schema(),"network_id":uuid_schema(),
            "kind":{"enum":["announce","new_address","secured_rejoin","trust_center_rejoin"]},"at":timestamp,"left":{"type":"boolean"}}),
                &["resource_id", "network_id", "kind", "at", "left"]
            )
        ),
        data(
            "state",
            object(
                json!({"changes":{"type":"array","minItems":1,"items":reference("StateItem")}}),
                &["changes"]
            )
        ),
        // Event payloads add capability-specific members (endpoint, cluster, attribute) to
        // these.
        data(
            "event",
            json!({"type":"object","required":["resource_id","capability","event","parameters","source"],
            "properties":{"resource_id":uuid_schema(),"capability":{"type":"string","maxLength":64},"event":{"type":"string","maxLength":64},
                "parameters":{"type":"object"},"source":{"type":"string","maxLength":64}}})
        ),
        data("operation", reference("Operation")),
        data("group.upsert", reference("Group")),
        data("group.removed", removed.clone()),
        data("binding.upsert", reference("Binding")),
        data("binding.removed", removed.clone()),
        data("scene.upsert", reference("Scene")),
        data("scene.removed", removed),
        data("radio_check", reference("RadioCheckItem")),
        data(
            "configuration",
            object(
                json!({"revision":{"type":"string","pattern":"^[1-9][0-9]*$"},"fingerprint":{"type":"string","pattern":"^[0-9a-f]{64}$"}}),
                &["revision", "fingerprint"]
            )
        ),
        data("catalog", reference("CatalogSelection"))
    ]);
    let seen = object(
        json!({"at":timestamp,"lqi":nullable(json!({"type":"integer","minimum":0,"maximum":255})),
            "rssi":nullable(json!({"type":"integer","minimum":-128,"maximum":127})),
            "quality":{"enum":["exceptional","good","fair","weak","unknown"]}}),
        &["at", "lqi", "rssi", "quality"],
    );
    schemas["SnapshotPage"] = object(
        json!({"mode":{"const":"snapshot"},"at":reference("Cursor"),
            "networks":{"type":"array","items":reference("Network")},"resources":{"type":"array","items":reference("Resource")},
            "groups":{"type":"array","items":reference("Group")},"bindings":{"type":"array","items":reference("Binding")},
            "scenes":{"type":"array","items":reference("Scene")},
            "state":{"type":"object","additionalProperties":reference("Observation")},
            "actions":{"type":"object","propertyNames":uuid_schema(),"additionalProperties":{"type":"object"}},
            "seen":{"type":"object","propertyNames":uuid_schema(),"additionalProperties":seen}}),
        &[
            "mode",
            "at",
            "networks",
            "resources",
            "groups",
            "bindings",
            "scenes",
            "state",
            "actions",
            "seen",
        ],
    );
    schemas["StreamFilter"] = object(
        json!({"networks":{"type":"array","uniqueItems":true,"items":uuid_schema()},
            "resources":{"type":"array","uniqueItems":true,"items":uuid_schema()},
            "components":{"type":"array","uniqueItems":true,"items":uuid_schema()},
            "kinds":{"type":"array","uniqueItems":true,"maxItems":CHANGE_KINDS.len(),"items":{"enum":CHANGE_KINDS}}}),
        &[],
    );
    schemas["Subscription"] = object(
        json!({"subscription_id":uuid_schema(),"mode":{"enum":["snapshot","replay","live"]},"at":reference("Cursor")}),
        &["subscription_id", "mode"],
    );
    // A live subscription states the cursor it starts after.
    schemas["Subscription"]["if"] = json!({"properties":{"mode":{"const":"live"}}});
    schemas["Subscription"]["then"] = json!({"required":["at"]});
    schemas["Subscription"]["else"] = json!({"not":{"required":["at"]}});
}
/// Method parameters and results, notification parameters and the JSON-RPC envelopes.
pub(super) fn contract() -> Value {
    let sid = uuid_schema();
    let empty = object(json!({}), &[]);
    let paging = |extra: Value| {
        let mut properties = json!({"limit":{"type":"integer","minimum":1,"maximum":250},"cursor":{"type":"string","maxLength":128}});
        for (key, value) in extra.as_object().unwrap() {
            properties[key] = value.clone();
        }
        object(properties, &[])
    };
    let collections = json!({"enum":["networks","resources","removed_devices","groups","bindings","scenes","profiles","catalogs","operations","ota-schedules"]});
    let pages = json!({"anyOf":[reference("NetworkPage"),reference("ResourcePage"),reference("RemovedResourcePage"),
        reference("GroupPage"),reference("BindingPage"),reference("ScenePage"),reference("ProfileSummaryPage"),
        reference("OperationPage"),reference("OtaSchedulePage"),
        object(json!({"revision":{"type":"string"},"active":{},"previous":{},"items":{"type":"array"},"next_cursor":{"type":"null"}}),&["revision","active","previous","items","next_cursor"])]});
    let network = object(json!({"network_id":uuid_schema()}), &["network_id"]);
    let method = |params: Value, result: Value| json!({"params":params,"result":result});
    let sequence = json!({"type":"string","pattern":"^[0-9]+$","maxLength":20});
    json!({
        "subprotocol":"zeesm.v1",
        "request":object(json!({"jsonrpc":{"const":"2.0"},"id":{"type":"string"},"method":{"type":"string"},"params":{"type":"object"}}),&["jsonrpc","id","method"]),
        "response":{"oneOf":[
            object(json!({"jsonrpc":{"const":"2.0"},"id":{"type":"string"},"result":{}}),&["jsonrpc","id","result"]),
            object(json!({"jsonrpc":{"const":"2.0"},"id":{"type":["string","null"]},"error":object(json!({
                "code":{"enum":[-32700,-32600,-32601,-32602,-32000]},"message":{"type":"string","maxLength":1024},
                "data":reference("Error")}),&["code","message"])}),&["jsonrpc","id","error"])
        ]},
        "notification":object(json!({"jsonrpc":{"const":"2.0"},"method":{"type":"string"},"params":{"type":"object"}}),&["jsonrpc","method","params"]),
        "methods":{
            "server.info":method(empty.clone(),reference("Info")),
            "inventory.page":method(paging(json!({"collection":collections})),pages),
            "state.get":method(paging(json!({"resource_id":uuid_schema()})),reference("StateItemPage")),
            "network.map.get":method(paging(json!({"network_id":uuid_schema()})),reference("TopologyPage")),
            "network.checkup.get":method(network.clone(),reference("NetworkCheckup")),
            "network.traffic.get":method(network.clone(),reference("NetworkTraffic")),
            "network.settings.get":method(network,reference("NetworkSettings")),
            "actions.list":method(object(json!({"target":reference("Target")}),&["target"]),reference("ActionList")),
            "operations.get":method(object(json!({"operation_id":uuid_schema()}),&[]),json!({"anyOf":[reference("Operation"),reference("OperationPage")]})),
            "operations.submit":method(reference("OperationRequest"),reference("AcceptedOperation")),
            "operations.cancel":method(json!({"allOf":[reference("CancellationRequest")],"properties":{"operation_id":uuid_schema()},"required":["operation_id"]}),reference("AcceptedOperation")),
            "stream.subscribe":method(object(json!({"filter":reference("StreamFilter"),"after":reference("Cursor"),"snapshot":{"type":"boolean","default":true}}),&[]),reference("Subscription")),
            "stream.unsubscribe":method(object(json!({"subscription_id":sid}),&["subscription_id"]),empty.clone()),
            "logs.follow":method(object(json!({"after":sequence,"epoch":uuid_schema(),"level":{"enum":["error","warn","info","debug","trace"]},"network":uuid_schema()}),&[]),
                object(json!({"subscription_id":sid,"epoch":uuid_schema(),"after":sequence}),&["subscription_id","epoch","after"])),
            "logs.unfollow":method(object(json!({"subscription_id":sid}),&["subscription_id"]),empty)
        },
        "notifications":{
            "stream.snapshot.begin":object(json!({"subscription_id":sid,"at":reference("Cursor")}),&["subscription_id","at"]),
            "stream.snapshot.page":object(json!({"subscription_id":sid,"data":reference("SnapshotPage")}),&["subscription_id","data"]),
            "stream.snapshot.end":object(json!({"subscription_id":sid,"at":reference("Cursor")}),&["subscription_id","at"]),
            "stream.change":object(json!({"subscription_id":sid,"change":reference("Change")}),&["subscription_id","change"]),
            "stream.gap":object(json!({"subscription_id":sid,"reason":{"enum":["history_unavailable","snapshot_limit","access_revoked"]}}),&["subscription_id","reason"]),
            "logs.lines":object(json!({"subscription_id":sid,"epoch":uuid_schema(),"items":{"type":"array","maxItems":128,"items":reference("LogLine")},
                "gap":{"type":"boolean"},"dropped":sequence,"network_dropped":nullable(sequence.clone())}),
                &["subscription_id","epoch","items","gap","dropped","network_dropped"]),
            "logs.closed":object(json!({"subscription_id":sid,"error":reference("Error")}),&["subscription_id","error"])
        }
    })
}
