//! The gateway's own updates (`/api/v1/update`), for administrators.
use super::*;
pub(super) fn add(schemas: &mut Value, paths: &mut Value) {
    let version = json!({"type":"string","minLength":5,"maxLength":64});
    let build = json!({"type":"string","pattern":"^[0-9a-f]{7,40}$"});
    let timestamp = json!({"type":"string","format":"date-time","maxLength":40});
    let channel = json!({"enum":["dev","beta","stable"]});
    let nullable = |schema: Value| json!({"oneOf":[schema,{"type":"null"}]});
    let size = json!({"type":"integer","minimum":0});
    schemas["Update"] = object(
        json!({
            "installed":object(json!({"version":version,"build":nullable(json!({"type":"string","maxLength":64}))}),&["version","build"]),
            "installed_as":{"enum":["archive","debian","image","smhub","windows","unknown"],"description":"How the program this machine starts was installed"},
            "installs_itself":{"type":"boolean","description":"False for a program that was not installed from a release: it is told of a new version and does not install it"},
            "channel":channel,
            "automatic_checks":{"type":"boolean","description":"Whether the gateway looks for new versions by itself"},
            "checked_at":nullable(timestamp.clone()),
            "available":nullable(object(json!({
                "version":version,"build":build,"released_at":nullable(timestamp.clone()),
                "notes":{"type":["string","null"],"maxLength":2048},"changes":{"type":["string","null"],"maxLength":4000},
                "bytes":nullable(size.clone()),
            }),&["version","build","released_at","notes","changes","bytes"])),
            "problem":nullable(object(json!({"code":{"enum":["off","nothing","refused","unreachable"]},"message":{"type":"string","maxLength":1024}}),&["code","message"])),
            "install":nullable(object(json!({
                "version":version,"state":{"enum":["downloading","unpacking","saving","restarting"]},
                "bytes_done":size,"bytes_total":size,
            }),&["version","state","bytes_done","bytes_total"])),
            "previous":{"description":"The version `zeesm release rollback` returns to","oneOf":[version,{"type":"null"}]},
            "last":nullable(object(json!({
                "version":version,"build":build,"outcome":{"enum":["installed","failed"]},
                "reason":{"enum":["download","damaged","changed","storage","cannot_run","configuration","not_started"]},
                "detail":{"type":"string","maxLength":1024},"at":timestamp,
            }),&["version","build","outcome","at"])),
        }),
        &[
            "installed",
            "installed_as",
            "installs_itself",
            "channel",
            "automatic_checks",
            "checked_at",
            "available",
            "problem",
            "install",
            "previous",
            "last",
        ],
    );
    let body = |schema: Value| json!({"required":true,"content":content(schema)});
    let mut choose = operation(
        "Choose the channel new versions come from, or whether the gateway looks for them by itself; a chosen channel, and looks turned on, are looked at now; administrator only",
        "200",
        reference("Update"),
    );
    let mut choice = object(
        json!({"channel":channel,"automatic_checks":{"type":"boolean"}}),
        &[],
    );
    choice["minProperties"] = json!(1);
    choose["requestBody"] = body(choice);
    paths["/api/v1/update"] = json!({
        "get":operation("The gateway's own version, what its channel offers and how an install goes; administrator only. Served by `zeesm serve` in builds with the self-update feature","200",reference("Update")),
        "patch":choose,
    });
    paths["/api/v1/update/check"] = json!({"post":operation("Look for a new version, at most once a minute for a channel; administrator only","200",reference("Update"))});
    let mut install = operation(
        "Download, check and install exactly the offered version, then restart into it; administrator only. Conflicts: update_unsupported, update_changed, update_in_progress",
        "202",
        reference("Update"),
    );
    install["requestBody"] = body(object(
        json!({"version":version,"build":build}),
        &["version", "build"],
    ));
    paths["/api/v1/update/install"] = json!({ "post": install });
}
