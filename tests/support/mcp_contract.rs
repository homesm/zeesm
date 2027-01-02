//! MCP follows the published API contract: every action in the OpenAPI `x-actions` is
//! described, discovered, scope-checked and answered alike over the API, the stdio helper and
//! the HTTP connector, and results stay within each transport's response budget.
use super::*;
use crate::mcp_tests::Mcp;

/// The dangerous actions as administration.md lists them, independently of their definitions.
const DANGEROUS: [&str; 16] = [
    "network.create",
    "network.reset",
    "network.recover",
    "network.failover",
    "network.move_back",
    "network.remove",
    "network.channel.set",
    "network.key.rotate",
    "backup.restore",
    "backup.import_coordinator",
    "catalog.rollback",
    "device.leave",
    "device.forget",
    "device.replace",
    "network.touchlink.reset",
    "network.touchlink.hue_reset",
];
const SCOPES: [&str; 7] = [
    "read",
    "control",
    "network.manage",
    "profiles.manage",
    "configuration.manage",
    "backup.manage",
    "diagnostics",
];
/// Definition fields discovery publishes unchanged for every target.
const FIXED: [&str; 7] = [
    "summary",
    "target_kinds",
    "permission",
    "idempotent",
    "timeout_max_ms",
    "revision_required",
    "dangerous",
];

/// An API answer: the HTTP status and body, waiting out the credential's request budget.
async fn api(w: &World, token: &str, path: &str, body: Option<&Value>) -> (u64, Value) {
    for _ in 0..100 {
        let request = match body {
            Some(body) => w.client.post(format!("{}{path}", w.url)).json(body),
            None => w.client.get(format!("{}{path}", w.url)),
        };
        let response = request.bearer_auth(token).send().await.unwrap();
        let status = u64::from(response.status().as_u16());
        let value: Value = response.json().await.unwrap();
        if status == 429 && value["code"] == "rate_limit" {
            tokio::time::sleep(Wait::from_millis(100)).await;
            continue;
        }
        return (status, value);
    }
    panic!("{path}: the API request budget did not refill");
}
/// A tool result as the API would answer it: errors carry the API status and error object.
fn answer(result: &Value, success: u64) -> (u64, Value) {
    if result["isError"] == true {
        let status = result["structuredContent"]["status"]
            .as_u64()
            .unwrap_or_else(|| panic!("tool error without status: {result}"));
        assert_eq!(
            result["content"][0]["text"], result["structuredContent"]["error"]["message"],
            "tool errors keep the plain message as text: {result}"
        );
        (status, result["structuredContent"]["error"].clone())
    } else {
        (success, result["structuredContent"].clone())
    }
}
struct Stdio {
    client: Mcp,
    id: u64,
}
impl Stdio {
    async fn start(w: &World, principal: &str) -> Self {
        let path = w.dir.path().join(format!("{principal}.token"));
        Self {
            client: Mcp::start_token(w, &path, "2026-07-28").await,
            id: 100,
        }
    }
    async fn list(&mut self) -> Value {
        self.id += 1;
        let reply = self
            .client
            .rpc(json!({"jsonrpc":"2.0","id":self.id,"method":"tools/list","params":{}}))
            .await;
        reply["result"]["tools"].clone()
    }
    async fn call(&mut self, name: &str, arguments: Value, success: u64) -> (u64, Value) {
        for _ in 0..100 {
            // The helper admits 20 input frames a second; stay within it.
            tokio::time::sleep(Wait::from_millis(55)).await;
            self.id += 1;
            let reply = self.client.rpc(json!({"jsonrpc":"2.0","id":self.id,"method":"tools/call","params":{"name":name,"arguments":arguments}})).await;
            let (status, value) = answer(&reply["result"], success);
            if status == 429 && value["code"] == "rate_limit" {
                continue;
            }
            return (status, value);
        }
        panic!("{name}: the stdio helper's API budget did not refill");
    }
}
/// A tool call over HTTP MCP, waiting out the connector's request budgets.
async fn http(w: &World, token: &str, name: &str, arguments: Value, success: u64) -> (u64, Value) {
    for _ in 0..100 {
        let response = w
            .client
            .post(format!("{}/mcp", w.url))
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", "tools/call")
            .header("Mcp-Name", name)
            .json(&message(
                "2026-07-28",
                "tools/call",
                json!({"name":name,"arguments":arguments}),
            ))
            .send()
            .await
            .unwrap();
        if response.status() == 429 {
            tokio::time::sleep(Wait::from_millis(100)).await;
            continue;
        }
        assert_eq!(response.status(), 200, "{name}");
        let reply: Value = response.json().await.unwrap();
        return answer(&reply["result"], success);
    }
    panic!("{name}: the MCP request budget did not refill");
}
/// A network-level creation and the record ID its result names under `key`.
async fn created(w: &World, action: &str, arguments: Value, key: &str) -> String {
    let done = execute(w, "network", NETWORK, action, arguments).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    done["result"][key]
        .as_str()
        .unwrap_or_else(|| panic!("{action} named no {key}: {done}"))
        .to_owned()
}

#[tokio::test]
async fn mcp_contract_describes_checks_and_answers_every_api_action_alike() {
    let mut w = World::start(false).await;
    let issuer = Issuer::start().await;
    credentials(
        &mut w,
        &[
            ("peer", &SCOPES),
            ("peer_stdio", &SCOPES),
            ("reader", &["read"]),
            ("reader_stdio", &["read"]),
            ("backup", &["read", "backup.manage"]),
            ("backup_stdio", &["read", "backup.manage"]),
        ],
    )
    .await;
    enable_with(&w, &issuer, vec![], &SCOPES).await;
    let schema = w.get("/api/v1/schema").await;
    let actions = schema["x-actions"].as_array().unwrap().clone();
    assert_eq!(actions.len(), 124);
    assert!(
        actions.iter().any(|a| a["action"] == "switch.power_on.set"),
        "the power-on behavior action is part of the contract"
    );
    for action in &actions {
        let name = action["action"].as_str().unwrap();
        assert_eq!(action["dangerous"], DANGEROUS.contains(&name), "{name}");
    }

    // Both transports publish one tool list; execute takes the shared envelope.
    let everything = issuer.token(&w, &SCOPES.join(" "));
    let mut stdio = Stdio::start(&w, "peer_stdio").await;
    let tools = stdio.list().await;
    let listed = rpc(&w, &everything, "2026-07-28", "tools/list", json!({})).await;
    assert_eq!(listed["result"]["tools"], tools);
    let tool = |name: &str| {
        tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("{name}: {tools}"))
            .clone()
    };
    let execute_tool = tool("execute");
    let mut envelope = schema["components"]["schemas"]["OperationRequest"].clone();
    envelope.as_object_mut().unwrap().remove("oneOf");
    assert_eq!(
        execute_tool["inputSchema"]["properties"]["request"],
        envelope
    );
    let offered =
        execute_tool["inputSchema"]["properties"]["request"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .clone();
    for action in &actions {
        assert!(
            offered.contains(&action["action"]),
            "{} is missing from MCP execute",
            action["action"]
        );
    }
    assert_eq!(offered.len(), actions.len());
    assert_eq!(execute_tool["annotations"]["destructiveHint"], true);
    assert_eq!(
        tool("cancel_operation")["annotations"]["readOnlyHint"],
        false
    );
    for t in tools.as_array().unwrap() {
        if !["execute", "cancel_operation"].contains(&t["name"].as_str().unwrap()) {
            assert_eq!(t["annotations"]["readOnlyHint"], true, "{t}");
        }
    }

    // Targets of every kind, created through the shared operations. No binding exists, so
    // binding actions meet the grant check of an unknown binding on every transport.
    let (resource, component) = w.component().await;
    let group = created(
        &w,
        "group.create",
        json!({"name":"Contract group","members":[component]}),
        "group_id",
    )
    .await;
    let scene = created(&w, "scene.store", json!({"name":"Contract scene","execution":"host","values":[{"component_id":component,"values":{"on":true}}]}), "scene_id").await;
    let binding = Uuid::new_v4().to_string();
    let mut targets = vec![
        ("network", NETWORK.to_owned()),
        ("service", "daemon".to_owned()),
        ("group", group.clone()),
        ("scene", scene.clone()),
    ];
    for item in w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
    {
        targets.push(("resource", item["id"].as_str().unwrap().to_owned()));
        for c in item["components"].as_array().unwrap() {
            targets.push(("component", c["id"].as_str().unwrap().to_owned()));
        }
    }
    let target_of = |kind: &str| match kind {
        "network" => NETWORK.to_owned(),
        "service" => "daemon".to_owned(),
        "resource" => resource.clone(),
        "component" => component.clone(),
        "group" => group.clone(),
        "binding" => binding.clone(),
        "scene" => scene.clone(),
        other => panic!("unknown target kind {other}"),
    };

    for (principal, scopes) in [
        ("peer", SCOPES.join(" ")),
        ("reader", "read".to_owned()),
        ("backup", "read backup.manage".to_owned()),
    ] {
        let token = credential(&w, principal);
        let oauth = issuer.token(&w, &scopes);
        let mut stdio = Stdio::start(&w, &format!("{principal}_stdio")).await;
        // Discovery lists the same actions with the same definitions.
        for (kind, id) in &targets {
            let arguments = json!({"target_kind":kind,"target_id":id});
            let expected = api(
                &w,
                &token,
                &format!("/api/v1/actions?target_kind={kind}&target_id={id}"),
                None,
            )
            .await;
            let over_stdio = stdio
                .call("available_actions", arguments.clone(), 200)
                .await;
            let over_http = http(&w, &oauth, "available_actions", arguments, 200).await;
            assert_eq!(over_stdio, expected, "{principal} stdio {kind} {id}");
            assert_eq!(over_http, expected, "{principal} HTTP {kind} {id}");
            if expected.0 != 200 {
                continue;
            }
            for item in expected.1["items"].as_array().unwrap() {
                let definition = actions
                    .iter()
                    .find(|a| a["action"] == item["action"])
                    .unwrap_or_else(|| panic!("{item} is not a published action"));
                for field in FIXED {
                    assert_eq!(item[field], definition[field], "{} {field}", item["action"]);
                }
            }
        }
        // Settings and firmware schedules follow the same scopes on every transport.
        let settings = api(
            &w,
            &token,
            &format!("/api/v1/networks/{NETWORK}/settings"),
            None,
        )
        .await;
        let arguments = json!({"network_id":NETWORK});
        assert_eq!(
            stdio.call("network_settings", arguments.clone(), 200).await,
            settings
        );
        assert_eq!(
            http(&w, &oauth, "network_settings", arguments, 200).await,
            settings
        );
        let schedules = api(&w, &token, "/api/v1/ota-schedules?limit=100", None).await;
        assert_eq!(
            stdio.call("firmware_schedules", json!({}), 200).await,
            schedules
        );
        assert_eq!(
            http(&w, &oauth, "firmware_schedules", json!({}), 200).await,
            schedules
        );

        // Every action reaches the shared admission and is answered alike. The probe
        // argument fails every action's schema, so nothing is admitted.
        for action in &actions {
            let name = action["action"].as_str().unwrap();
            let kind = action["target_kinds"][0].as_str().unwrap();
            let mut body = request(
                kind,
                &target_of(kind),
                name,
                json!({"zeesm_contract_probe":{"nested":[]}}),
            );
            body["expected_revision"] = json!("1");
            let expected = api(&w, &token, "/api/v1/operations", Some(&body)).await;
            assert!(
                (400..500).contains(&expected.0),
                "{name} answered the probe with {expected:?}"
            );
            body["request_id"] = json!(Uuid::new_v4());
            let over_stdio = stdio.call("execute", json!({"request":body}), 202).await;
            body["request_id"] = json!(Uuid::new_v4());
            let over_http = http(&w, &oauth, "execute", json!({"request":body}), 202).await;
            assert_eq!(over_stdio, expected, "{name} over stdio as {principal}");
            assert_eq!(over_http, expected, "{name} over HTTP with {scopes}");
            if principal == "reader" && action["permission"] != "read" {
                assert_eq!(expected.0, 403, "{name}: {expected:?}");
                assert_eq!(expected.1["code"], "permission_denied", "{name}");
            }
        }
    }
    // The subject's grant covers every scope; a token with read and backup.manage still
    // cannot recover, fail over, move back or import, which also need network.manage.
    let narrowed = issuer.token(&w, "read backup.manage");
    for name in [
        "network.recover",
        "network.failover",
        "network.move_back",
        "backup.import_coordinator",
    ] {
        let mut body = request("network", NETWORK, name, json!({}));
        body["expected_revision"] =
            w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
        let refused = http(&w, &narrowed, "execute", json!({"request":body}), 202).await;
        assert_eq!(refused.0, 403, "{name}: {refused:?}");
        assert_eq!(
            refused.1["message"], "network.manage scope required",
            "{name}"
        );
    }
}

/// The wire size of a result: its structured value and the escaped text copy.
fn wire(value: &Value) -> usize {
    let bytes = serde_json::to_vec(value).unwrap();
    2 * bytes.len() + bytes.iter().filter(|b| matches!(b, b'"' | b'\\')).count() + 2
}
/// Every page of `list_devices` asked for 250 at a time, with each page's wire size.
async fn listed_pages(
    mut call: impl AsyncFnMut(Value) -> (u64, Value),
) -> (Vec<Value>, Vec<usize>) {
    let (mut items, mut sizes, mut cursor) = (vec![], vec![], None::<String>);
    loop {
        let mut arguments = json!({"limit":250});
        if let Some(cursor) = &cursor {
            arguments["cursor"] = json!(cursor);
        }
        let (status, page) = call(arguments).await;
        assert_eq!(status, 200, "{page}");
        sizes.push(wire(&page));
        items.extend(page["items"].as_array().unwrap().iter().cloned());
        cursor = page["next_cursor"].as_str().map(String::from);
        if cursor.is_none() {
            return (items, sizes);
        }
    }
}

#[tokio::test]
async fn mcp_pages_beyond_the_response_budget_continue_within_it_on_both_transports() {
    let w = World::start_extra(
        false,
        0,
        250,
        0,
        false,
        &["--workload", "twelve-properties"],
    )
    .await;
    let issuer = Issuer::start().await;
    enable(&w, &issuer, vec![]).await;
    let token = issuer.token(&w, "read");
    let all = crate::mixed_workload_tests::all(&w, "resources").await;
    assert_eq!(all.len(), 250);
    // The API fills a page up to 256 KiB; such a page exceeds MCP's wire budgets once the
    // SDK adds its escaped text copy.
    let mut first = json!({"items":[],"next_cursor":"00000000-0000-4000-8000-000000000000:250","snapshot_id":Uuid::nil(),"at":{"epoch":Uuid::nil(),"seq":"1"}});
    for item in &all {
        first["items"].as_array_mut().unwrap().push(item.clone());
        if serde_json::to_vec(&first).unwrap().len() > 256 * 1024 - 512 {
            first["items"].as_array_mut().unwrap().pop();
            break;
        }
    }
    assert!(
        wire(&first) > 512 * 1024 + 4096,
        "the fixture's first API page is only {} bytes on the wire",
        wire(&first)
    );
    let api_pages = all.len().div_ceil(first["items"].as_array().unwrap().len());
    // HTTP: pages keep what fits and continue in the same snapshot.
    let (items, sizes) =
        listed_pages(async |arguments| http(&w, &token, "list_devices", arguments, 200).await)
            .await;
    assert_eq!(items, all);
    assert!(sizes.iter().all(|size| *size <= 512 * 1024), "{sizes:?}");
    assert!(sizes.len() > api_pages, "{sizes:?}");
    // Stdio: the same within its 256 KiB message budget.
    let mut stdio = Mcp::start(&w, false, "2026-07-28").await;
    let mut id = 10;
    let (items, sizes) = listed_pages(async |arguments| {
        id += 1;
        let reply = stdio.rpc(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"list_devices","arguments":arguments}})).await;
        assert!(reply.to_string().len() <= 256 * 1024);
        answer(&reply["result"], 200)
    })
    .await;
    assert_eq!(items, all);
    assert!(sizes.iter().all(|size| *size <= 256 * 1024), "{sizes:?}");
    // Every listing was read to its end: no snapshot is left holding the shared quota.
    let again = tool(&w, &token, "2026-07-28", "list_devices", json!({"limit":5})).await;
    assert_eq!(
        again["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        5,
        "{again}"
    );
}

async fn stage(
    w: &World,
    token: &str,
    bytes: &[u8],
    kind: &str,
    subject: Option<&str>,
) -> (u16, Value) {
    use sha2::{Digest, Sha256};
    let mut request = w
        .client
        .post(format!("{}/api/v1/artifacts", w.url))
        .bearer_auth(token)
        .header("content-type", "application/octet-stream")
        .header("x-zeesm-artifact-kind", kind)
        .header("x-zeesm-artifact-length", bytes.len())
        .header(
            "x-zeesm-artifact-sha256",
            hex::encode(Sha256::digest(bytes)),
        );
    if let Some(subject) = subject {
        request = request.header("x-zeesm-artifact-for", subject);
    }
    let response = request.body(bytes.to_vec()).send().await.unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

#[tokio::test]
async fn mcp_http_subjects_run_artifact_actions_on_files_an_administrator_staged_for_them() {
    let dir = tempfile::tempdir().unwrap();
    let received = dir.path().join("received.ota");
    let mut w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--ota-received", received.to_str().unwrap()],
    )
    .await;
    credentials(&mut w, &[("operator", &["read", "network.manage"])]).await;
    let issuer = Issuer::start().await;
    enable(&w, &issuer, vec![]).await;
    let token = issuer.token(&w, "read control network.manage");
    let payload: Vec<u8> = (0..700u32).map(|i| (i * 7 % 251) as u8).collect();
    let bytes = crate::ota_tests::image(0x1234, 0x5678, 0x0100_0005, &payload);
    let (resource, _) = w.component().await;
    let update = async |artifact: &Value| {
        let mut body = request(
            "resource",
            &resource,
            "device.ota.update",
            json!({"artifact_id":artifact}),
        );
        body["expected_revision"] =
            w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
        body["timeout_ms"] = json!(120_000);
        http(&w, &token, "execute", json!({"request":body}), 202).await
    };
    // A file the administrator staged for itself stays its own.
    let (status, own) = stage(&w, &w.token, &bytes, "ota", None).await;
    assert_eq!(status, 201, "{own}");
    let (status, refused) = update(&own["artifact_id"]).await;
    assert_eq!(
        (status, &refused["code"]),
        (404, &json!("not_found")),
        "{refused}"
    );
    // Only an administrator can stage for a subject, and only for an enrolled subject that
    // holds the kind's scope.
    let operator = credential(&w, "operator");
    let (status, body) = stage(&w, &operator, &bytes, "ota", Some("integration-client")).await;
    assert_eq!(
        (status, &body["code"]),
        (403, &json!("permission_denied")),
        "{body}"
    );
    let (status, body) = stage(&w, &w.token, &bytes, "ota", Some("unknown-client")).await;
    assert_eq!(
        (status, &body["code"]),
        (422, &json!("invalid_arguments")),
        "{body}"
    );
    let (status, body) = stage(
        &w,
        &w.token,
        b"{}",
        "backup_import",
        Some("integration-client"),
    )
    .await;
    assert_eq!(status, 422, "{body}");
    assert_eq!(body["message"], "the named MCP subject lacks backup.manage");
    // A file staged for the subject runs the subject's update to completion.
    let (status, staged) = stage(&w, &w.token, &bytes, "ota", Some("integration-client")).await;
    assert_eq!(status, 201, "{staged}");
    let (status, receipt) = update(&staged["artifact_id"]).await;
    assert_eq!(status, 202, "{receipt}");
    let id = receipt["operation_id"].as_str().unwrap();
    let done = crate::ota_tests::finish(&w, id).await;
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["result"]["file_version"], 0x0100_0005);
    assert_eq!(std::fs::read(&received).unwrap(), bytes);
}

/// Gateway archives and catalog packages follow the same handover: an administrator stages them
/// for an enrolled subject holding the kind's scope, within the upload API's limits, and the
/// subject restores the archive or installs the catalog through `execute` with the scopes its
/// token carries.
#[cfg(unix)]
#[tokio::test]
async fn mcp_http_subjects_restore_archives_and_install_catalogs_staged_for_them() {
    use age::secrecy::ExposeSecret;
    use std::os::unix::fs::PermissionsExt;
    let mut w = World::start(false).await;
    let devices = w.component().await;
    let key = zeesm::backup_archive::generate_identity();
    crate::backup_export_tests::stop(&w).await;
    let exported = crate::backup_export_tests::run(
        &w,
        &crate::backup_export_tests::control(
            &w,
            "network.backup.export",
            json!({"recipients":[key.to_public().to_string()]}),
        )
        .await,
    )
    .await;
    assert_eq!(exported["status"], "succeeded", "{exported}");
    let archive = w
        .client
        .get(format!(
            "{}/api/v1/artifacts/{}",
            w.url,
            exported["operation_id"].as_str().unwrap()
        ))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap()
        .to_vec();
    let identity = w.dir.path().join("restore.key");
    std::fs::write(&identity, key.to_string().expose_secret()).unwrap();
    std::fs::set_permissions(&identity, std::fs::Permissions::from_mode(0o600)).unwrap();
    // A new gateway starts with the network stopped and empty, on a blank radio.
    w.daemon.take();
    crate::coordinator_recovery_tests::replace_radio(&mut w, "normal", 0).await;
    crate::backup_restore_tests::use_data_dir(&w, "gateway-mcp");
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        config
            .replace(
                "[backup]\nautomatic_refresh=false\n",
                &format!(
                    "[backup]\nautomatic_refresh=false\nrestore_identity_file={:?}\n",
                    identity.to_string_lossy()
                ),
            )
            .replace("mode=\"attach\"\n", "mode=\"attach\"\nautostart=false\n"),
    )
    .unwrap();
    w.launch().await;
    let issuer = Issuer::start().await;
    enable_with(
        &w,
        &issuer,
        vec![],
        &["read", "network.manage", "backup.manage", "profiles.manage"],
    )
    .await;
    let token = issuer.token(&w, "read network.manage backup.manage");
    let call = async |token: &str, body: Value| {
        http(&w, token, "execute", json!({"request":body}), 202).await
    };
    let restore = async |artifact: &Value, check_only: bool| {
        let mut body = request(
            "network",
            NETWORK,
            "backup.restore",
            json!({"artifact_id":artifact,"source_retired":true,"check_only":check_only}),
        );
        body["expected_revision"] =
            w.get(&format!("/api/v1/networks/{NETWORK}")).await["revision"].clone();
        body["timeout_ms"] = json!(30000);
        body
    };
    let empty = async || {
        w.get("/api/v1/resources").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    };

    // The upload API's bounds hold for a subject's file: a declared length beyond the kind's
    // limit is refused before any byte is read.
    let oversized = w
        .client
        .post(format!("{}/api/v1/artifacts", w.url))
        .bearer_auth(&w.token)
        .header("content-type", "application/octet-stream")
        .header("x-zeesm-artifact-kind", "backup_import")
        .header("x-zeesm-artifact-length", 128 * 1024 * 1024 + 1)
        .header("x-zeesm-artifact-sha256", "0".repeat(64))
        .header("x-zeesm-artifact-for", "integration-client")
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), 413);
    assert_eq!(
        oversized.json::<Value>().await.unwrap()["code"],
        "artifact_too_large"
    );
    // The subject's own token does not authenticate the upload API.
    let (status, _) = stage(&w, &token, &archive, "backup_import", None).await;
    assert_eq!(status, 401);
    // The administrator's own archive stays its own.
    let (status, own) = stage(&w, &w.token, &archive, "backup_import", None).await;
    assert_eq!(status, 201, "{own}");
    let (status, refused) = call(&token, restore(&own["artifact_id"], true).await).await;
    assert_eq!(
        (status, &refused["code"]),
        (404, &json!("not_found")),
        "{refused}"
    );
    let (status, staged) = stage(
        &w,
        &w.token,
        &archive,
        "backup_import",
        Some("integration-client"),
    )
    .await;
    assert_eq!(status, 201, "{staged}");
    // A token without backup.manage cannot restore, though the subject's grant holds it.
    let reader = issuer.token(&w, "read network.manage");
    let (status, refused) = call(&reader, restore(&staged["artifact_id"], true).await).await;
    assert_eq!(
        (status, &refused["code"]),
        (403, &json!("permission_denied")),
        "{refused}"
    );
    // The check restores nothing; the restore brings the network's records back.
    let (status, receipt) = call(&token, restore(&staged["artifact_id"], true).await).await;
    assert_eq!(status, 202, "{receipt}");
    let checked =
        crate::backup_export_tests::done(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(checked["status"], "succeeded", "{checked}");
    assert_eq!(checked["result"]["applied"], false, "{checked}");
    assert_eq!(checked["result"]["preflight"]["devices"], 2, "{checked}");
    assert!(empty().await);
    let (status, receipt) = call(&token, restore(&staged["artifact_id"], false).await).await;
    assert_eq!(status, 202, "{receipt}");
    let id = receipt["operation_id"].as_str().unwrap();
    let restored = crate::backup_export_tests::done(&w, id).await;
    assert_eq!(restored["status"], "succeeded", "{restored}");
    assert_eq!(restored["result"]["devices_restored"], 2, "{restored}");
    assert_eq!(w.component().await, devices);
    let (status, seen) = http(
        &w,
        &token,
        "operation_status",
        json!({"operation_id":id}),
        200,
    )
    .await;
    assert_eq!((status, &seen["status"]), (200, &json!("succeeded")));

    // A listed catalog package staged for the subject installs under its profiles.manage scope.
    let (_repository, catalog) = crate::package_list_tests::listed_catalog(&w).await;
    let install = async |artifact: &Value| {
        let mut body = request(
            "service",
            "daemon",
            "catalog.install",
            json!({"artifact_id":artifact,"target":crate::package_list_tests::CATALOG_TARGET}),
        );
        body["expected_revision"] = w.get("/api/v1/configuration").await["revision"].clone();
        body["timeout_ms"] = json!(30000);
        body
    };
    let (status, own) = stage(&w, &w.token, &catalog, "profile", None).await;
    assert_eq!(status, 201, "{own}");
    let profiles = issuer.token(&w, "read profiles.manage");
    // As over the API, installation looks its artifact up when it runs: another principal's
    // file ends the admitted operation with not_found.
    let (status, receipt) = call(&profiles, install(&own["artifact_id"]).await).await;
    assert_eq!(status, 202, "{receipt}");
    let refused =
        crate::backup_export_tests::done(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(refused["status"], "failed", "{refused}");
    assert_eq!(refused["error"]["code"], "not_found", "{refused}");
    let (status, staged) = stage(
        &w,
        &w.token,
        &catalog,
        "profile",
        Some("integration-client"),
    )
    .await;
    assert_eq!(status, 201, "{staged}");
    let (status, refused) = call(&token, install(&staged["artifact_id"]).await).await;
    assert_eq!(
        (status, &refused["code"]),
        (403, &json!("permission_denied")),
        "{refused}"
    );
    let (status, receipt) = call(&profiles, install(&staged["artifact_id"]).await).await;
    assert_eq!(status, 202, "{receipt}");
    let installed =
        crate::backup_export_tests::done(&w, receipt["operation_id"].as_str().unwrap()).await;
    assert_eq!(installed["status"], "succeeded", "{installed}");
    assert_eq!(installed["result"]["status"], "installed", "{installed}");
    assert_eq!(
        w.get("/api/v1/catalogs").await["items"][0]["generation_id"],
        receipt["operation_id"]
    );
}
