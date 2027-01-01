//! Real daemon responses validated against the schemas the daemon publishes at
//! `/api/v1/schema`: every documented HTTP route and every WebSocket method and notification.
//! A response that drifts from its schema, or a documented route no test reaches, fails here.
use super::*;
use sha2::Digest;
use std::collections::BTreeSet;
use std::sync::Mutex;

pub(super) type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub(super) struct Contract {
    document: Value,
    exercised: Mutex<BTreeSet<(String, String)>>,
    /// Every mismatch found, reported together by `finish`.
    failures: Mutex<Vec<String>>,
    /// Compiled validators by schema text.
    validators: Mutex<std::collections::HashMap<String, std::sync::Arc<jsonschema::Validator>>>,
}
impl Contract {
    pub(super) async fn load(w: &World) -> Self {
        Self {
            document: w.get("/api/v1/schema").await,
            exercised: Mutex::new(BTreeSet::new()),
            failures: Mutex::new(vec![]),
            validators: Mutex::new(std::collections::HashMap::new()),
        }
    }
    /// The change kinds the published contract documents.
    pub(super) fn document_kinds(&self) -> Value {
        self.document["components"]["schemas"]["Change"]["properties"]["kind"]["enum"].clone()
    }
    /// Validate `instance` against `schema`, resolving references into the published
    /// components; formats such as `uuid` and `date-time` are checked.
    pub(super) fn validate(&self, schema: &Value, instance: &Value, context: &str) {
        let validator = self
            .validators
            .lock()
            .unwrap()
            .entry(schema.to_string())
            .or_insert_with(|| {
                let root = json!({"allOf":[schema],"components":self.document["components"]});
                std::sync::Arc::new(
                    jsonschema::draft202012::options()
                        .should_validate_formats(true)
                        .build(&root)
                        .unwrap_or_else(|error| {
                            panic!("{context}: schema does not compile: {error}")
                        }),
                )
            })
            .clone();
        let errors = validator
            .iter_errors(instance)
            .take(6)
            .map(|error| format!("{error} at {}", error.instance_path()))
            .collect::<Vec<_>>();
        if !errors.is_empty() {
            let shown = instance.to_string().chars().take(2000).collect::<String>();
            self.failures.lock().unwrap().push(format!(
                "{context} does not match its schema: {errors:#?}\n{shown}"
            ));
        }
    }
    /// Fail with every mismatch recorded so far.
    pub(super) fn finish(&self) {
        let failures = self.failures.lock().unwrap();
        assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    }
    pub(super) fn named(&self, name: &str, instance: &Value) {
        self.validate(
            &json!({"$ref":format!("#/components/schemas/{name}")}),
            instance,
            name,
        );
    }
    fn invalid(&self, name: &str, instance: &Value) -> bool {
        let root = json!({"$ref":format!("#/components/schemas/{name}"),"components":self.document["components"]});
        !jsonschema::draft202012::new(&root)
            .unwrap()
            .is_valid(instance)
    }
    /// Validate an HTTP body against the response its route documents for that status.
    fn response(&self, method: &str, template: &str, status: u16, body: &Value) {
        self.exercised
            .lock()
            .unwrap()
            .insert((method.to_owned(), template.to_owned()));
        let operation = &self.document["paths"][template][method];
        assert!(
            operation.is_object(),
            "{method} {template} is not documented"
        );
        let responses = &operation["responses"];
        let response = match responses.get(status.to_string()) {
            Some(response) => response,
            None if !(200..300).contains(&status) => &responses["default"],
            None => panic!("{method} {template} answered an undocumented {status}: {body}"),
        };
        match response.pointer("/content/application~1json/schema") {
            Some(schema) => self.validate(schema, body, &format!("{method} {template} {status}")),
            None => assert!(
                body.is_null(),
                "{method} {template} {status} has no body schema"
            ),
        }
    }
    /// One HTTP request as the test credential, paced within the credential's request budget
    /// and repeated after a `rate_limit` refusal; the response is validated against the schema.
    pub(super) async fn call(
        &self,
        w: &World,
        method: &str,
        template: &str,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        self.call_as(w, &w.token, method, template, path, body)
            .await
    }
    pub(super) async fn call_as(
        &self,
        w: &World,
        token: &str,
        method: &str,
        template: &str,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        for _ in 0..50 {
            tokio::time::sleep(Wait::from_millis(60)).await;
            let mut request = w
                .client
                .request(
                    method.to_uppercase().parse().unwrap(),
                    format!("{}{path}", w.url),
                )
                .bearer_auth(token);
            if let Some(body) = &body {
                request = request.json(body);
            }
            let response = request.send().await.unwrap();
            let status = response.status().as_u16();
            let bytes = response.bytes().await.unwrap();
            let value = if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap_or_else(|_| {
                    panic!(
                        "{method} {path} {status} is not JSON: {}",
                        String::from_utf8_lossy(&bytes)
                    )
                })
            };
            if status == 429 && value["code"] == "rate_limit" {
                tokio::time::sleep(Wait::from_millis(200)).await;
                continue;
            }
            self.response(method, template, status, &value);
            return (status, value);
        }
        panic!("{method} {path}: the request budget did not refill");
    }
    /// Admit an operation and wait for its outcome, validating the receipt and every status.
    pub(super) async fn operation(&self, w: &World, body: Value) -> Value {
        let (status, receipt) = self
            .call(
                w,
                "post",
                "/api/v1/operations",
                "/api/v1/operations",
                Some(body),
            )
            .await;
        assert_eq!(status, 202, "{receipt}");
        let id = receipt["operation_id"].as_str().unwrap();
        for _ in 0..200 {
            let (_, operation) = self
                .call(
                    w,
                    "get",
                    "/api/v1/operations/{id}",
                    &format!("/api/v1/operations/{id}"),
                    None,
                )
                .await;
            if !matches!(operation["status"].as_str(), Some("queued" | "running")) {
                return operation;
            }
        }
        panic!("operation {id} did not finish");
    }
    /// Every documented route this contract has not reached.
    fn unexercised(&self) -> Vec<(String, String)> {
        let exercised = self.exercised.lock().unwrap();
        let mut missing = vec![];
        for (path, item) in self.document["paths"].as_object().unwrap() {
            for method in ["get", "post", "put", "patch", "delete"] {
                let key = (method.to_owned(), path.clone());
                if item.get(method).is_some() && !exercised.contains(&key) {
                    missing.push(key);
                }
            }
        }
        missing
    }
    fn websocket(&self) -> &Value {
        &self.document["x-websocket"]
    }
    /// Validate one WebSocket frame: a response to `method`, or a notification.
    pub(super) fn frame(&self, method: Option<&str>, frame: &Value) {
        let contract = self.websocket();
        if frame.get("id").is_some() {
            self.validate(&contract["response"], frame, "JSON-RPC response");
            if let (Some(method), Some(result)) = (method, frame.get("result")) {
                self.validate(
                    &contract["methods"][method]["result"],
                    result,
                    &format!("{method} result"),
                );
            }
        } else {
            self.validate(&contract["notification"], frame, "JSON-RPC notification");
            let name = frame["method"].as_str().unwrap();
            let schema = &contract["notifications"][name];
            assert!(
                schema.is_object(),
                "{name} is not a documented notification"
            );
            self.validate(schema, &frame["params"], name);
        }
    }
}
pub(super) async fn connect(w: &World, token: &str) -> Socket {
    let mut request = (w.url.replace("http:", "ws:") + "/api/v1/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    request
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "zeesm.v1".parse().unwrap());
    connect_async(request).await.unwrap().0
}
/// The next text frame, answering pings; `None` once the server closed the connection.
pub(super) async fn next_frame(socket: &mut Socket) -> Option<Value> {
    loop {
        match tokio::time::timeout(Wait::from_secs(10), socket.next())
            .await
            .expect("no frame within ten seconds")
        {
            Some(Ok(Message::Text(text))) => return Some(serde_json::from_str(&text).unwrap()),
            Some(Ok(Message::Ping(payload))) => {
                let _ = socket.send(Message::Pong(payload)).await;
            }
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return None,
            Some(Ok(_)) => {}
        }
    }
}
pub(super) async fn send(socket: &mut Socket, id: &str, method: &str, params: Value) {
    socket
        .send(Message::Text(
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
}
pub(super) fn at(minutes: i64) -> String {
    (Utc::now() + Duration::minutes(minutes)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[tokio::test]
async fn rest_responses_match_the_published_schemas_on_every_documented_route() {
    let w = World::start(false).await;
    let c = Contract::load(&w).await;
    c.response("get", "/api/v1/schema", 200, &c.document);
    let (resource, component) = w.component().await;
    // Records for every collection: a group, a binding and a scene.
    for (action, arguments) in [
        (
            "group.create",
            json!({"name":"Contract group","zigbee_group_id":71,"members":[component]}),
        ),
        (
            "binding.set",
            json!({"source":component,"cluster":6,"destination":{"kind":"network","id":NETWORK}}),
        ),
        (
            "scene.store",
            json!({"name":"Contract scene","execution":"host","values":[{"component_id":component,"values":{"on":true}}]}),
        ),
    ] {
        let operation = c
            .operation(&w, request("network", NETWORK, action, arguments))
            .await;
        assert_eq!(operation["status"], "succeeded", "{operation}");
    }
    let switched = c
        .operation(
            &w,
            request("component", &component, "switch.set", json!({"on":true})),
        )
        .await;
    assert_eq!(switched["status"], "succeeded", "{switched}");
    assert!(
        switched["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "protocol_response")
    );
    // A dropped required member is a schema violation, so the checks are not vacuous.
    let mut broken = switched.clone();
    broken.as_object_mut().unwrap().remove("deadline");
    assert!(c.invalid("Operation", &broken));
    let mut broken = switched.clone();
    broken["status"] = json!("done");
    assert!(c.invalid("Operation", &broken));

    for (template, path) in [
        ("/api/v1/info", "/api/v1/info".to_owned()),
        ("/api/v1/health", "/api/v1/health".into()),
        ("/api/v1/runtime", "/api/v1/runtime".into()),
        ("/api/v1/logs", "/api/v1/logs?limit=20".into()),
        ("/api/v1/configuration", "/api/v1/configuration".into()),
        (
            "/api/v1/configuration/form",
            "/api/v1/configuration/form".into(),
        ),
        ("/api/v1/catalogs", "/api/v1/catalogs".into()),
        ("/api/v1/direct-control", "/api/v1/direct-control".into()),
        ("/api/v1/batteries", "/api/v1/batteries".into()),
        ("/api/v1/radio-checks", "/api/v1/radio-checks".into()),
        ("/api/v1/credentials", "/api/v1/credentials".into()),
        ("/api/v1/ui/languages", "/api/v1/ui/languages".into()),
        ("/api/v1/ota-schedules", "/api/v1/ota-schedules".into()),
        (
            "/api/v1/networks/{id}/topology",
            format!("/api/v1/networks/{NETWORK}/topology"),
        ),
        (
            "/api/v1/networks/{id}/checkup",
            format!("/api/v1/networks/{NETWORK}/checkup"),
        ),
        (
            "/api/v1/networks/{id}/traffic",
            format!("/api/v1/networks/{NETWORK}/traffic"),
        ),
        (
            "/api/v1/networks/{id}/settings",
            format!("/api/v1/networks/{NETWORK}/settings"),
        ),
        (
            "/api/v1/networks/{id}/batteries",
            format!("/api/v1/networks/{NETWORK}/batteries"),
        ),
        (
            "/api/v1/resources/{id}/state",
            format!("/api/v1/resources/{resource}/state"),
        ),
        (
            "/api/v1/resources/{id}/interview",
            format!("/api/v1/resources/{resource}/interview"),
        ),
        (
            "/api/v1/resources/{id}/signal",
            format!("/api/v1/resources/{resource}/signal"),
        ),
        (
            "/api/v1/resources/{id}/direct-control",
            format!("/api/v1/resources/{resource}/direct-control"),
        ),
        (
            "/api/v1/resources/{id}/replacements",
            format!("/api/v1/resources/{resource}/replacements"),
        ),
        (
            "/api/v1/ota-schedules/{id}",
            format!("/api/v1/ota-schedules/{resource}"),
        ),
        (
            "/api/v1/configuration/previous",
            "/api/v1/configuration/previous".into(),
        ),
        ("/api/v1/local-profiles", "/api/v1/local-profiles".into()),
        // No local profile is installed: the absent one answers with the error schema.
        (
            "/api/v1/local-profiles/{id}",
            "/api/v1/local-profiles/absent-profile".into(),
        ),
        (
            "/api/v1/resources/{id}/support",
            format!("/api/v1/resources/{resource}/support"),
        ),
        (
            "/api/v1/resources/{id}/support/draft",
            format!("/api/v1/resources/{resource}/support/draft"),
        ),
        (
            "/api/v1/resources/{id}/support/bundle",
            format!("/api/v1/resources/{resource}/support/bundle"),
        ),
        // An unknown collection and an absent object answer with the error schema.
        ("/api/v1/{collection}", "/api/v1/unknown-things".into()),
        (
            "/api/v1/{collection}/{id}",
            format!("/api/v1/unknown-things/{}", Uuid::new_v4()),
        ),
        // A plain request to the WebSocket route is refused with a structured error.
        ("/api/v1/ws", "/api/v1/ws".into()),
    ] {
        c.call(&w, "get", template, &path, None).await;
    }
    // Every collection page and every object in it.
    for collection in [
        "networks",
        "resources",
        "removed_devices",
        "groups",
        "bindings",
        "scenes",
        "profiles",
        "operations",
    ] {
        let template = format!("/api/v1/{collection}");
        let (status, page) = c.call(&w, "get", &template, &template, None).await;
        assert_eq!(status, 200, "{page}");
        let item = page["items"].as_array().unwrap().first().cloned();
        let id = match item {
            Some(item) => item
                .get("id")
                .or_else(|| item.get("operation_id"))
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned(),
            None => Uuid::new_v4().to_string(),
        };
        let (status, object) = c
            .call(
                &w,
                "get",
                &format!("{template}/{{id}}"),
                &format!("{template}/{id}"),
                None,
            )
            .await;
        assert!(
            status == 200 || (collection == "removed_devices" && status == 404),
            "{object}"
        );
    }
    // Validating profile source is read-only: source that is not a profile is reported invalid.
    let (status, validation) = c
        .call(
            &w,
            "post",
            "/api/v1/local-profiles/validate",
            "/api/v1/local-profiles/validate",
            Some(json!({"source":"not a profile"})),
        )
        .await;
    assert_eq!(status, 200, "{validation}");
    assert_eq!(validation["valid"], false, "{validation}");
    let (_, actions) = c
        .call(
            &w,
            "get",
            "/api/v1/actions",
            &format!("/api/v1/actions?target_kind=network&target_id={NETWORK}"),
            None,
        )
        .await;
    assert!(!actions["items"].as_array().unwrap().is_empty());
    for (kind, id) in [
        ("resource", resource.as_str()),
        ("component", component.as_str()),
        ("service", "daemon"),
    ] {
        c.call(
            &w,
            "get",
            "/api/v1/actions",
            &format!("/api/v1/actions?target_kind={kind}&target_id={id}"),
            None,
        )
        .await;
    }

    // Configuration reviews: a valid document and an invalid one.
    let (_, current) = c
        .call(
            &w,
            "get",
            "/api/v1/configuration",
            "/api/v1/configuration",
            None,
        )
        .await;
    let revision = current["revision"].clone();
    let fingerprint = current["fingerprint"].clone();
    for document in [
        current["document"].as_str().unwrap().to_owned(),
        format!(
            "unknown_setting = 1\n{}",
            current["document"].as_str().unwrap()
        ),
    ] {
        let (status, review) = c
            .call(
                &w,
                "post",
                "/api/v1/configuration/validate",
                "/api/v1/configuration/validate",
                Some(json!({"document":document,"base_revision":revision,"base_fingerprint":fingerprint})),
            )
            .await;
        assert_eq!(status, 200, "{review}");
    }
    // The test program was not installed from a release, and looks nowhere for one.
    for (method, path, body, expected) in [
        ("get", "/api/v1/update", None, 200),
        (
            "patch",
            "/api/v1/update",
            Some(json!({"channel":"beta"})),
            200,
        ),
        ("post", "/api/v1/update/check", Some(json!({})), 200),
        (
            "post",
            "/api/v1/update/install",
            Some(json!({"version":"99.0.0","build":"0".repeat(40)})),
            409,
        ),
    ] {
        let (status, answer) = c.call(&w, method, path, path, body).await;
        assert_eq!(status, expected, "{answer}");
    }
    let settings = &current["configuration"];
    c.call(
        &w,
        "post",
        "/api/v1/configuration/networks/validate",
        "/api/v1/configuration/networks/validate",
        Some(json!({"network":settings["networks"][0],"base_revision":revision})),
    )
    .await;
    c.call(
        &w,
        "post",
        "/api/v1/configuration/networks/review",
        "/api/v1/configuration/networks/review",
        Some(json!({"settings":{"networks":settings["networks"],"coordinators":settings["coordinators"]},"base_revision":revision})),
    )
    .await;
    c.call(
        &w,
        "post",
        "/api/v1/configuration/connectors/review",
        "/api/v1/configuration/connectors/review",
        Some(json!({"settings":{"mqtt":settings["mqtt"],"mcp":settings["mcp"],"zha":settings["zha"]},"base_revision":revision})),
    )
    .await;
    c.call(
        &w,
        "post",
        "/api/v1/configuration/coordinators/discover",
        "/api/v1/configuration/coordinators/discover",
        Some(json!({"address":"127.0.0.1"})),
    )
    .await;
    c.call(
        &w,
        "post",
        "/api/v1/configuration/coordinators/identify",
        "/api/v1/configuration/coordinators/identify",
        Some(json!({"backend":"znp","transport":"tcp:127.0.0.1:9"})),
    )
    .await;
    // Nothing to read: the newline-delimited answer has no line.
    let (status, _) = c
        .call(
            &w,
            "post",
            "/api/v1/configuration/coordinators/read",
            "/api/v1/configuration/coordinators/read",
            Some(json!({"coordinators":[]})),
        )
        .await;
    assert_eq!(status, 200);
    let radio = settings["networks"][0]["id"].as_str().unwrap();
    c.call(
        &w,
        "post",
        "/api/v1/radio-checks/{id}",
        &format!("/api/v1/radio-checks/{radio}"),
        None,
    )
    .await;
    // A live copy of the gateway's data, with the running network's live checkpoint.
    let (status, live) = c
        .call(
            &w,
            "post",
            "/api/v1/backup/live",
            "/api/v1/backup/live",
            None,
        )
        .await;
    assert_eq!(status, 200, "{live}");
    assert!(
        live["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == "zeesm/zeesm.sqlite"),
        "{live}"
    );

    // Operation cancellation of a finished operation, and an invalid envelope.
    let finished = switched["operation_id"].as_str().unwrap();
    c.call(
        &w,
        "post",
        "/api/v1/operations/{id}/cancel",
        &format!("/api/v1/operations/{finished}/cancel"),
        Some(json!({"request_id":Uuid::new_v4(),"admit_before":at(0)})),
    )
    .await;
    let mut stale = request("component", &component, "switch.set", json!({"on":false}));
    stale["confirmation_id"] = json!(Uuid::new_v4());
    let (status, _) = c
        .call(
            &w,
            "post",
            "/api/v1/operations",
            "/api/v1/operations",
            Some(stale),
        )
        .await;
    assert_eq!(status, 422);

    // Credentials: issue, read, rotate and revoke a reader.
    let (status, issued) = c
        .call(
            &w,
            "post",
            "/api/v1/credentials",
            "/api/v1/credentials",
            Some(json!({"request_id":Uuid::new_v4(),"admit_before":at(1),"principal":"contract-reader","scopes":["read"]})),
        )
        .await;
    assert_eq!(status, 200, "{issued}");
    let reader = issued["token"].as_str().unwrap().to_owned();
    c.call(
        &w,
        "get",
        "/api/v1/credentials/{principal}",
        "/api/v1/credentials/contract-reader",
        None,
    )
    .await;
    let (_, metadata) = c
        .call(
            &w,
            "get",
            "/api/v1/credentials/{principal}",
            "/api/v1/credentials/contract-reader",
            None,
        )
        .await;
    // A read-only principal is refused management reads with the error schema.
    let (status, _) = c
        .call_as(
            &w,
            &reader,
            "get",
            "/api/v1/configuration",
            "/api/v1/configuration",
            None,
        )
        .await;
    assert_eq!(status, 403);
    c.call(
        &w,
        "post",
        "/api/v1/credentials/{principal}/rotate",
        "/api/v1/credentials/contract-reader/rotate",
        Some(json!({"request_id":Uuid::new_v4(),"admit_before":at(1),"expected_revision":metadata["revision"]})),
    )
    .await;
    let (status, _) = c
        .call(
            &w,
            "post",
            "/api/v1/credentials/{principal}/revoke",
            "/api/v1/credentials/contract-reader/revoke",
            Some(json!({"request_id":Uuid::new_v4(),"admit_before":at(1)})),
        )
        .await;
    assert_eq!(status, 202);
    // Local Unix authority only: refused over TCP with the error schema.
    for (method, template) in [
        ("get", "/api/v1/credentials/bootstrap"),
        ("post", "/api/v1/credentials/bootstrap"),
        ("post", "/api/v1/credentials/setup-code"),
    ] {
        let body =
            (method == "post").then(|| json!({"request_id":Uuid::new_v4(),"admit_before":at(1)}));
        let (status, _) = c.call(&w, method, template, template, body).await;
        assert!(status >= 400);
    }

    // Browser sessions: exchange, resume with the cookie, change refused without CSRF, end.
    let response = w
        .client
        .post(format!("{}/api/v1/session", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let cookie = response
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let session: Value = response.json().await.unwrap();
    c.response("post", "/api/v1/session", status, &session);
    for method in ["get", "delete"] {
        tokio::time::sleep(Wait::from_millis(60)).await;
        let response = w
            .client
            .request(
                method.to_uppercase().parse().unwrap(),
                format!("{}/api/v1/session", w.url),
            )
            .header("cookie", &cookie)
            .header("x-csrf-token", session["csrf_token"].as_str().unwrap())
            .send()
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.bytes().await.unwrap();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        c.response(method, "/api/v1/session", status, &body);
    }
    c.call(
        &w,
        "post",
        "/api/v1/session/password/change",
        "/api/v1/session/password/change",
        Some(json!({"new_password":"short"})),
    )
    .await;
    // Unauthenticated sign-in routes.
    for (method, template, body) in [
        ("get", "/api/v1/session/setup", None),
        (
            "post",
            "/api/v1/session/setup",
            Some(json!({"setup_code":"000000","password":"short"})),
        ),
        (
            "post",
            "/api/v1/session/password",
            Some(json!({"password":"not the password"})),
        ),
        ("post", "/api/v1/session/open", Some(json!({}))),
    ] {
        tokio::time::sleep(Wait::from_millis(60)).await;
        let mut request = w.client.request(
            method.to_uppercase().parse().unwrap(),
            format!("{}{template}", w.url),
        );
        if let Some(body) = &body {
            request = request.json(body);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let body: Value = response.json().await.unwrap();
        c.response(method, template, status, &body);
    }

    // UI language packs without a configured source.
    let (status, _) = c
        .call(
            &w,
            "put",
            "/api/v1/ui/languages/{locale}",
            "/api/v1/ui/languages/de",
            None,
        )
        .await;
    assert_eq!(status, 422);
    let (status, removed) = c
        .call(
            &w,
            "delete",
            "/api/v1/ui/languages/{locale}",
            "/api/v1/ui/languages/de",
            None,
        )
        .await;
    assert_eq!((status, &removed["removed"]), (200, &json!(false)));

    // The caller's UI settings: the defaults, a saved change and a write at a stale revision.
    let (status, stored) = c
        .call(
            &w,
            "get",
            "/api/v1/ui/settings",
            "/api/v1/ui/settings",
            None,
        )
        .await;
    assert_eq!((status, &stored["revision"]), (200, &json!(0)), "{stored}");
    let mut settings = stored["settings"].clone();
    settings["notifications"]["presentation"] = json!("panel");
    let (status, saved) = c
        .call(
            &w,
            "put",
            "/api/v1/ui/settings",
            "/api/v1/ui/settings",
            Some(json!({"expected_revision":0,"settings":settings})),
        )
        .await;
    assert_eq!((status, &saved["revision"]), (200, &json!(1)), "{saved}");
    let (status, refused) = c
        .call(
            &w,
            "put",
            "/api/v1/ui/settings",
            "/api/v1/ui/settings",
            Some(json!({"expected_revision":0,"settings":settings})),
        )
        .await;
    assert_eq!(
        (status, refused["code"].as_str()),
        (409, Some("revision_conflict")),
        "{refused}"
    );

    // Artifacts: a staged profile upload and its download.
    let payload = b"contract artifact".repeat(64);
    let digest = hex::encode(sha2::Sha256::digest(&payload));
    let response = w
        .client
        .post(format!("{}/api/v1/artifacts", w.url))
        .bearer_auth(&w.token)
        .header("content-type", "application/octet-stream")
        .header("x-zeesm-artifact-kind", "profile")
        .header("x-zeesm-artifact-length", payload.len().to_string())
        .header("x-zeesm-artifact-sha256", &digest)
        .body(payload.clone())
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let artifact: Value = response.json().await.unwrap();
    c.response("post", "/api/v1/artifacts", status, &artifact);
    assert_eq!(status, 201, "{artifact}");
    let response = w
        .client
        .get(format!(
            "{}/api/v1/artifacts/{}",
            w.url,
            artifact["artifact_id"].as_str().unwrap()
        ))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["x-zeesm-artifact-sha256"]
            .to_str()
            .unwrap(),
        digest
    );
    assert_eq!(response.bytes().await.unwrap().as_ref(), payload.as_slice());
    c.exercised
        .lock()
        .unwrap()
        .insert(("get".into(), "/api/v1/artifacts/{id}".into()));

    // Transient refusals carry the retry delay in the body as well as in Retry-After.
    let refusal = json!({"code":"configuration_in_progress","message":"A configuration operation is already pending.","request_id":null,"retry_after_ms":1000});
    c.named("Error", &refusal);
    assert!(c.invalid(
        "Error",
        &json!({"code":"x","message":"y","request_id":null,"token":"z"})
    ));

    let mut missing = c.unexercised();
    missing.retain(|(_, path)| path != "/api/v1/zha/ws");
    assert!(
        missing.is_empty(),
        "documented routes without contract coverage: {missing:?}"
    );
    c.finish();
}

/// One WebSocket connection whose every frame is validated against the published contract.
pub(super) struct Client<'a> {
    pub(super) c: &'a Contract,
    pub(super) socket: Socket,
    /// Notifications that arrived while waiting for a response.
    pub(super) notices: Vec<Value>,
    pub(super) called: BTreeSet<String>,
    ids: u64,
}
impl<'a> Client<'a> {
    pub(super) async fn open(c: &'a Contract, w: &World, token: &str) -> Self {
        Self {
            c,
            socket: connect(w, token).await,
            notices: vec![],
            called: BTreeSet::new(),
            ids: 0,
        }
    }
    /// Send a request and return its whole response frame.
    pub(super) async fn request(&mut self, method: &str, params: Value) -> Value {
        self.ids += 1;
        let id = format!("r{}", self.ids);
        self.called.insert(method.to_owned());
        send(&mut self.socket, &id, method, params).await;
        loop {
            let frame = next_frame(&mut self.socket)
                .await
                .expect("connection closed before the response");
            if frame["id"] == json!(id) {
                self.c.frame(Some(method), &frame);
                return frame;
            }
            self.c.frame(None, &frame);
            self.notices.push(frame);
        }
    }
    /// A successful call's result.
    pub(super) async fn call(&mut self, method: &str, params: Value) -> Value {
        let response = self.request(method, params).await;
        assert!(response.get("error").is_none(), "{method}: {response}");
        response["result"].clone()
    }
    /// The next notification: one kept while waiting for a response, or a new frame.
    pub(super) async fn notice(&mut self) -> Option<Value> {
        if !self.notices.is_empty() {
            return Some(self.notices.remove(0));
        }
        let frame = next_frame(&mut self.socket).await?;
        self.c.frame(None, &frame);
        assert!(frame.get("id").is_none(), "unexpected response {frame}");
        Some(frame)
    }
    /// Notifications up to and including the first one `stop` accepts.
    pub(super) async fn until(&mut self, stop: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut seen = vec![];
        loop {
            let frame = self.notice().await.expect("connection closed");
            let done = stop(&frame);
            seen.push(frame);
            if done {
                return seen;
            }
        }
    }
}

#[tokio::test]
async fn websocket_methods_and_notifications_match_the_published_contract() {
    let w = World::start(false).await;
    let c = Contract::load(&w).await;
    let (resource, component) = w.component().await;
    let mut ws = Client::open(&c, &w, &w.token).await;
    ws.call("server.info", json!({})).await;
    for collection in ["networks", "resources", "groups", "operations", "profiles"] {
        ws.call(
            "inventory.page",
            json!({"collection":collection,"limit":10}),
        )
        .await;
    }
    ws.call("state.get", json!({"resource_id":resource})).await;
    for method in [
        "network.map.get",
        "network.checkup.get",
        "network.traffic.get",
        "network.settings.get",
    ] {
        ws.call(method, json!({"network_id":NETWORK})).await;
    }
    ws.call(
        "actions.list",
        json!({"target":{"kind":"component","id":component}}),
    )
    .await;
    let subscription = ws
        .call(
            "stream.subscribe",
            json!({"filter":{"kinds":["state","operation","resource.upsert","network"]}}),
        )
        .await;
    assert_eq!(subscription["mode"], "snapshot");
    let snapshot = ws
        .until(|f| f["method"] == "stream.snapshot.end")
        .await
        .iter()
        .map(|f| f["method"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(snapshot.first().unwrap(), "stream.snapshot.begin");
    assert!(snapshot.iter().any(|k| k == "stream.snapshot.page"));
    let receipt = ws
        .call(
            "operations.submit",
            request("component", &component, "switch.set", json!({"on":true})),
        )
        .await;
    let operation = receipt["operation_id"].clone();
    ws.until(|f| {
        let change = &f["params"]["change"];
        change["kind"] == "operation"
            && change["data"]["operation_id"] == operation
            && change["data"]["status"] == "succeeded"
    })
    .await;
    ws.call("operations.get", json!({"operation_id":operation}))
        .await;
    ws.call("operations.get", json!({})).await;
    let toggled = ws
        .call(
            "operations.submit",
            request("component", &component, "switch.toggle", json!({})),
        )
        .await;
    // Cancelling may find the toggle already finished; either answer follows the contract.
    ws.request(
        "operations.cancel",
        json!({"operation_id":toggled["operation_id"],"request_id":Uuid::new_v4(),"admit_before":at(0)}),
    )
    .await;
    assert_eq!(
        ws.call(
            "stream.unsubscribe",
            json!({"subscription_id":subscription["subscription_id"]}),
        )
        .await,
        json!({})
    );
    let follower = ws.call("logs.follow", json!({"after":"0"})).await;
    let lines = ws.until(|f| f["method"] == "logs.lines").await;
    assert_eq!(
        lines.last().unwrap()["params"]["subscription_id"],
        follower["subscription_id"]
    );
    ws.call(
        "logs.unfollow",
        json!({"subscription_id":follower["subscription_id"]}),
    )
    .await;
    let methods = c.websocket()["methods"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>();
    assert_eq!(ws.called, methods, "every documented method was called");
    // JSON-RPC errors: unknown method, invalid parameters and an application refusal.
    for (method, params, code) in [
        ("missing.method", json!({}), -32601),
        ("stream.subscribe", json!({"filter":{"typo":[]}}), -32602),
        (
            "actions.list",
            json!({"target":{"kind":"resource","id":Uuid::new_v4()}}),
            -32000,
        ),
    ] {
        let response = ws.request(method, params).await;
        assert_eq!(response["error"]["code"], code, "{response}");
    }
    ws.socket.close(None).await.unwrap();
    c.finish();
}
