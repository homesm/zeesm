use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
#[path = "mcp_authelia.rs"]
mod authelia;
#[path = "mcp_http_bounds.rs"]
mod bounds;
#[path = "mcp_contract.rs"]
mod contract;
#[path = "mcp_issuer.rs"]
mod issuer;
#[path = "mcp_provider.rs"]
mod provider;
#[path = "mcp_saturation.rs"]
mod saturation;

struct Issuer {
    key: Ed25519KeyPair,
    document: Arc<Mutex<Value>>,
    cache: Arc<Mutex<String>>,
    hits: Arc<AtomicUsize>,
    delay_ms: Arc<AtomicUsize>,
    status: Arc<AtomicUsize>,
    bearer_leaks: Arc<AtomicUsize>,
    url: String,
    task: tokio::task::JoinHandle<()>,
}
fn key() -> Ed25519KeyPair {
    let encoded = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    Ed25519KeyPair::from_pkcs8(encoded.as_ref()).unwrap()
}
fn jwk(key: &Ed25519KeyPair, kid: &str) -> Value {
    json!({"kid":kid,"kty":"OKP","crv":"Ed25519","alg":"EdDSA","use":"sig","key_ops":["verify"],"x":B64.encode(key.public_key().as_ref())})
}
fn signed(key: &Ed25519KeyPair, header: Value, claims: Value) -> String {
    let input = format!(
        "{}.{}",
        B64.encode(serde_json::to_vec(&header).unwrap()),
        B64.encode(serde_json::to_vec(&claims).unwrap())
    );
    format!(
        "{input}.{}",
        B64.encode(key.sign(input.as_bytes()).as_ref())
    )
}
impl Issuer {
    async fn start() -> Self {
        let key = key();
        let document = Arc::new(Mutex::new(json!({"keys":[jwk(&key,"one")]})));
        let cache = Arc::new(Mutex::new("max-age=300".to_owned()));
        let hits = Arc::new(AtomicUsize::new(0));
        let delay_ms = Arc::new(AtomicUsize::new(0));
        let status = Arc::new(AtomicUsize::new(200));
        let bearer_leaks = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = axum::Router::new().route(
            "/keys",
            axum::routing::get({
                let document = document.clone();
                let hits = hits.clone();
                let cache = cache.clone();
                let delay_ms = delay_ms.clone();
                let status = status.clone();
                let bearer_leaks = bearer_leaks.clone();
                move |headers: axum::http::HeaderMap| {
                    let document = document.clone();
                    let hits = hits.clone();
                    let cache = cache.clone();
                    let delay_ms = delay_ms.clone();
                    let status = status.clone();
                    let bearer_leaks = bearer_leaks.clone();
                    async move {
                        use axum::response::IntoResponse;
                        hits.fetch_add(1, Ordering::SeqCst);
                        if headers.contains_key("authorization") {
                            bearer_leaks.fetch_add(1, Ordering::SeqCst);
                        }
                        tokio::time::sleep(Wait::from_millis(
                            delay_ms.load(Ordering::SeqCst) as u64
                        ))
                        .await;
                        (
                            axum::http::StatusCode::from_u16(status.load(Ordering::SeqCst) as u16)
                                .unwrap(),
                            [
                                ("cache-control", cache.lock().unwrap().clone()),
                                ("location", "/keys".into()),
                            ],
                            axum::Json(document.lock().unwrap().clone()),
                        )
                            .into_response()
                    }
                }
            }),
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            key,
            document,
            cache,
            hits,
            delay_ms,
            status,
            bearer_leaks,
            url,
            task,
        }
    }
    fn claims(&self, w: &World, scope: &str) -> Value {
        json!({"iss":self.url,"sub":"integration-client","aud":format!("{}/mcp",w.url),"exp":Utc::now().timestamp()+300,"iat":Utc::now().timestamp(),"scope":scope})
    }
    fn token(&self, w: &World, scope: &str) -> String {
        signed(
            &self.key,
            json!({"alg":"EdDSA","kid":"one","typ":"at+jwt"}),
            self.claims(w, scope),
        )
    }
}
impl Drop for Issuer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn enable(w: &World, issuer: &Issuer, resources: Vec<Uuid>) -> zeesm::config::Config {
    enable_with(
        w,
        issuer,
        resources,
        &["read", "control", "network.manage", "diagnostics"],
    )
    .await
}
/// Enrol the issuer's `integration-client` subject with these configured scopes.
async fn enable_with(
    w: &World,
    issuer: &Issuer,
    resources: Vec<Uuid>,
    scopes: &[&str],
) -> zeesm::config::Config {
    use super::configuration_apply_tests::*;
    let (current, mut config) = candidate(w).await;
    config.mcp = zeesm::config::Mcp {
        enabled: true,
        resource: format!("{}/mcp", w.url),
        issuer: issuer.url.clone(),
        jwks_url: format!("{}/keys", issuer.url),
        jwks_ca_file: None,
        principals: vec![zeesm::config::McpPrincipal {
            subject: "integration-client".into(),
            scopes: scopes.iter().map(|s| (*s).into()).collect(),
            networks: vec![],
            resources,
        }],
        excluded_networks: vec![],
    };
    let receipt = accepted(w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    config
}
/// Scoped API credentials written together, with one restart.
async fn credentials(w: &mut World, grants: &[(&str, &[&str])]) {
    let mut config = std::fs::read_to_string(&w.config).unwrap();
    for (principal, scopes) in grants {
        let path = w.dir.path().join(format!("{principal}.token"));
        std::fs::write(&path, hex::encode(rand::random::<[u8; 32]>())).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        config.push_str(&format!(
            "\n[[api.credentials]]\nprincipal={principal:?}\ntoken_file={:?}\nscopes={scopes:?}\nresources=[]\n",
            path.to_string_lossy()
        ));
    }
    std::fs::write(&w.config, config).unwrap();
    w.restart().await;
}
fn credential(w: &World, principal: &str) -> String {
    std::fs::read_to_string(w.dir.path().join(format!("{principal}.token"))).unwrap()
}
fn message(version: &str, method: &str, params: Value) -> Value {
    let mut params = params;
    if version == "2026-07-28" {
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":version,"io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"independent-http-fixture","version":"1"}});
    }
    json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
}
async fn rpc(w: &World, token: &str, version: &str, method: &str, params: Value) -> Value {
    let mut request = w
        .client
        .post(format!("{}/mcp", w.url))
        .bearer_auth(token)
        .header("accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", version)
        .header("Mcp-Method", method);
    if let Some(name) = params["name"].as_str() {
        request = request.header("Mcp-Name", name);
    }
    let response = request
        .json(&message(version, method, params))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    assert!(!response.headers().contains_key("mcp-session-id"));
    let text = response.text().await.unwrap();
    serde_json::from_str(&text).unwrap_or_else(|_| {
        let data = text
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .next_back()
            .unwrap_or_else(|| panic!("{text}"));
        serde_json::from_str(data).unwrap()
    })
}
async fn tool(w: &World, token: &str, version: &str, name: &str, arguments: Value) -> Value {
    rpc(
        w,
        token,
        version,
        "tools/call",
        json!({"name":name,"arguments":arguments}),
    )
    .await
}

#[tokio::test]
async fn mcp_http_versions_share_scoped_operations_and_durable_retry() {
    let mut w = World::start(false).await;
    let issuer = Issuer::start().await;
    assert_eq!(
        w.client
            .post(format!("{}/mcp", w.url))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    enable(&w, &issuer, vec![]).await;
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    assert_eq!(
        issuer.hits.load(Ordering::SeqCst),
        0,
        "idle connector fetched keys"
    );
    let metadata = w
        .client
        .get(format!(
            "{}/.well-known/oauth-protected-resource/mcp",
            w.url
        ))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(metadata["resource"], format!("{}/mcp", w.url));
    let token = issuer.token(&w, "read control diagnostics network.manage");
    let (_, component) = w.component().await;
    let mut retained = None;
    for version in ["2025-11-25", "2026-07-28"] {
        if version == "2025-11-25" {
            let result=rpc(&w,&token,version,"initialize",json!({"protocolVersion":version,"capabilities":{},"clientInfo":{"name":"fixture","version":"1"}})).await;
            assert_eq!(result["result"]["protocolVersion"], version, "{result}");
        } else {
            let result = rpc(&w, &token, version, "server/discover", json!({})).await;
            assert!(
                result["result"]["supportedVersions"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(version))
            );
        }
        let listing = rpc(&w, &token, version, "tools/list", json!({})).await;
        assert_eq!(listing["result"]["tools"].as_array().unwrap().len(), 14);
        let devices = tool(&w, &token, version, "list_devices", json!({"limit":1})).await;
        assert_eq!(
            devices["result"]["structuredContent"]["items"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let body = request("component", &component, "switch.set", json!({"on":true}));
        let receipt = tool(&w, &token, version, "execute", json!({"request":body})).await;
        let id = receipt["result"]["structuredContent"]["operation_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{receipt}"))
            .to_owned();
        assert_eq!(
            super::configuration_apply_tests::outcome(&w, &id).await["status"],
            "succeeded"
        );
        let repeated = tool(&w, &token, version, "execute", json!({"request":body})).await;
        assert_eq!(repeated["result"]["structuredContent"]["operation_id"], id);
        retained = Some((body, id));
    }
    assert_eq!(
        issuer.hits.load(Ordering::SeqCst),
        1,
        "valid cached key was refetched"
    );
    w.restart().await;
    let (body, id) = retained.unwrap();
    let receipt = tool(&w, &token, "2026-07-28", "execute", json!({"request":body})).await;
    assert_eq!(receipt["result"]["structuredContent"]["operation_id"], id);
    let status = tool(
        &w,
        &token,
        "2026-07-28",
        "operation_status",
        json!({"operation_id":id}),
    )
    .await;
    assert_eq!(status["result"]["structuredContent"]["status"], "succeeded");
}

#[tokio::test]
async fn mcp_http_rejects_untrusted_claims_and_intersects_token_and_resource_grants() {
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    let devices = w.get("/api/v1/resources").await["items"]
        .as_array()
        .unwrap()
        .clone();
    let resource = devices[0]["id"].as_str().unwrap();
    enable(&w, &issuer, vec![resource.parse().unwrap()]).await;
    let token = issuer.token(&w, "read");
    for typ in ["application/at+jwt", "at+JWT"] {
        let typed = signed(
            &issuer.key,
            json!({"alg":"EdDSA","kid":"one","typ":typ}),
            issuer.claims(&w, "read"),
        );
        let result = tool(&w, &typed, "2026-07-28", "list_devices", json!({})).await;
        assert!(result["result"]["structuredContent"]["items"].is_array());
    }
    let listing = tool(&w, &token, "2026-07-28", "list_devices", json!({})).await;
    assert_eq!(
        listing["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let invisible = tool(
        &w,
        &token,
        "2026-07-28",
        "describe_device",
        json!({"resource_id":devices[1]["id"]}),
    )
    .await;
    assert_eq!(invisible["result"]["isError"], true);
    let (_, component) = w.component().await;
    let denied = tool(
        &w,
        &token,
        "2026-07-28",
        "execute",
        json!({"request":request("component",&component,"switch.set",json!({"on":true}))}),
    )
    .await;
    assert_eq!(denied["result"]["isError"], true);
    for index in 0..12 {
        let mut claims = issuer.claims(&w, "read");
        let mut header = json!({"alg":"EdDSA","kid":"one","typ":"at+jwt"});
        match index {
            0 => claims["iss"] = json!("https://untrusted.invalid"),
            1 => claims["aud"] = json!(format!("{}/api", w.url)),
            2 => claims["exp"] = json!(Utc::now().timestamp() - 1),
            3 => claims["nbf"] = json!(Utc::now().timestamp() + 60),
            4 => claims["sub"] = json!("unmapped"),
            5 => header["typ"] = json!("JWT"),
            6 => header["alg"] = json!("HS256"),
            7 => header["crit"] = json!(["unknown"]),
            8 => header["jku"] = json!("http://127.0.0.1:1/untrusted"),
            9 => claims["scope"] = json!("control"),
            10 => claims["scope"] = json!("read".repeat(300)),
            _ => {}
        }
        let token = if index == 11 {
            signed(&key(), header, claims)
        } else {
            signed(&issuer.key, header, claims)
        };
        let client = Client::builder()
            .local_address(std::net::IpAddr::from([127, 0, 0, index + 2]))
            .build()
            .unwrap();
        let response = client
            .post(format!("{}/mcp", w.url))
            .bearer_auth(token)
            .json(&message("2026-07-28", "tools/list", json!({})))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            if index == 9 { 403 } else { 401 },
            "case {index}: {}",
            response.text().await.unwrap()
        );
        assert!(
            response
                .headers()
                .get("www-authenticate")
                .unwrap()
                .to_str()
                .unwrap()
                .contains("resource_metadata=")
        );
    }
    assert_eq!(issuer.hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn mcp_http_jwks_rotation_expiry_and_invalid_key_sets_fail_closed() {
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    *issuer.cache.lock().unwrap() = "max-age=1".into();
    enable(&w, &issuer, vec![]).await;
    let token = issuer.token(&w, "read");
    let result = tool(&w, &token, "2026-07-28", "list_devices", json!({})).await;
    assert!(result["result"]["structuredContent"]["items"].is_array());
    let next = key();
    *issuer.document.lock().unwrap() = json!({"keys":[jwk(&next,"two")]});
    tokio::time::sleep(Wait::from_millis(1100)).await;
    let token2 = signed(
        &next,
        json!({"alg":"EdDSA","kid":"two","typ":"at+jwt"}),
        issuer.claims(&w, "read"),
    );
    let result = tool(&w, &token2, "2026-07-28", "list_devices", json!({})).await;
    assert!(result["result"]["structuredContent"]["items"].is_array());
    assert_eq!(issuer.hits.load(Ordering::SeqCst), 2);
    assert_eq!(
        w.client
            .post(format!("{}/mcp", w.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    *issuer.document.lock().unwrap() = json!({"keys":[jwk(&next,"two"),jwk(&next,"two")]});
    tokio::time::sleep(Wait::from_millis(1100)).await;
    assert_eq!(
        w.client
            .post(format!("{}/mcp", w.url))
            .bearer_auth(&token2)
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    let hits = issuer.hits.load(Ordering::SeqCst);
    assert_eq!(
        w.client
            .post(format!("{}/mcp", w.url))
            .bearer_auth(&token2)
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    assert_eq!(
        issuer.hits.load(Ordering::SeqCst),
        hits,
        "failed refresh was not throttled"
    );
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":false})
        )
        .await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn mcp_http_live_grant_change_invalidates_inflight_authority_and_disabling_removes_routes() {
    use super::configuration_apply_tests::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    enable(&w, &issuer, vec![]).await;
    let token = issuer.token(&w, "read control network.manage");
    let (_, component) = w.component().await;
    let operation = request("component", &component, "switch.set", json!({"on":true}));
    let body = message(
        "2026-07-28",
        "tools/call",
        json!({"name":"execute","arguments":{"request":operation}}),
    )
    .to_string();
    let host = w.url.trim_start_matches("http://");
    let mut socket = tokio::net::TcpStream::connect(host).await.unwrap();
    let header = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMcp-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\nMcp-Name: execute\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    socket.write_all(header.as_bytes()).await.unwrap();
    socket.write_all(&body.as_bytes()[..1]).await.unwrap();
    for _ in 0..100 {
        if issuer.hits.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Wait::from_millis(10)).await;
    }
    assert_eq!(issuer.hits.load(Ordering::SeqCst), 1);
    tokio::time::sleep(Wait::from_millis(100)).await;
    let (current, mut config) = candidate(&w).await;
    config.mcp.principals[0].scopes = vec!["read".into()];
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    socket.write_all(&body.as_bytes()[1..]).await.unwrap();
    let mut response = String::new();
    tokio::time::timeout(Wait::from_secs(5), socket.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    assert!(response.contains("\"isError\":true"), "{response}");
    let reduced = tool(
        &w,
        &token,
        "2026-07-28",
        "execute",
        json!({"request":operation}),
    )
    .await;
    assert_eq!(reduced["result"]["isError"], true);
    let operations = w.get("/api/v1/operations").await;
    assert!(
        !operations["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|op| op["request_id"] == operation["request_id"])
    );
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    let (current, mut config) = candidate(&w).await;
    config.mcp.enabled = false;
    config.mcp.jwks_url = "not-a-url".into();
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    assert_eq!(
        w.client
            .post(format!("{}/mcp", w.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(
        w.client
            .get(format!(
                "{}/.well-known/oauth-protected-resource/mcp",
                w.url
            ))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":false})
        )
        .await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn mcp_http_transport_bounds_origin_and_expiry_preserve_daemon_control() {
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    enable(&w, &issuer, vec![]).await;
    let token = issuer.token(&w, "read control");
    let endpoint = format!("{}/mcp", w.url);
    let challenge = w.client.post(&endpoint).send().await.unwrap();
    assert_eq!(challenge.status(), 401);
    assert!(
        !challenge
            .headers()
            .get("www-authenticate")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("error=")
    );
    assert!(
        challenge
            .headers()
            .get("www-authenticate")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("/.well-known/oauth-protected-resource/mcp")
    );
    for (header, value) in [
        ("host", "untrusted.invalid"),
        ("origin", "https://untrusted.invalid"),
    ] {
        assert_eq!(
            w.client
                .post(&endpoint)
                .bearer_auth(&token)
                .header(header, value)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    assert_eq!(
        issuer.hits.load(Ordering::SeqCst),
        0,
        "denied origin fetched signing keys"
    );
    for (body, status) in [
        ("x".repeat(256 * 1024 + 1), 413),
        (format!("{}0{}", "[".repeat(33), "]".repeat(33)), 400),
    ] {
        let response = w
            .client
            .post(&endpoint)
            .bearer_auth(&token)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
    }
    assert_eq!(
        w.client
            .get(&endpoint)
            .bearer_auth(&token)
            .header("accept", "text/event-stream")
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    assert_eq!(
        w.client
            .delete(&endpoint)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    assert_eq!(
        w.client
            .post(&endpoint)
            .bearer_auth(&token)
            .header("accept", "application/json, text/event-stream")
            .header("Mcp-Protocol-Version", "2026-07-28")
            .json(&message("2026-07-28", "tools/list", json!({})))
            .send()
            .await
            .unwrap()
            .status(),
        400,
        "missing 2026 method metadata accepted"
    );
    assert_eq!(
        w.client
            .get(format!("{}/api/v1/resources", w.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        401,
        "OAuth token leaked into own API authentication"
    );
    let mut claims = issuer.claims(&w, "read");
    claims["exp"] = json!(Utc::now().timestamp() + 1);
    let short = signed(
        &issuer.key,
        json!({"alg":"EdDSA","kid":"one","typ":"at+jwt"}),
        claims,
    );
    let response = tool(&w, &short, "2026-07-28", "list_devices", json!({})).await;
    assert!(response["result"]["structuredContent"]["items"].is_array());
    tokio::time::sleep(Wait::from_millis(1100)).await;
    assert_eq!(
        w.client
            .post(&endpoint)
            .bearer_auth(&short)
            .send()
            .await
            .unwrap()
            .status(),
        401,
        "expired token accepted from a cache"
    );
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn mcp_http_accepts_independent_rsa_and_p256_signatures_and_rejects_algorithm_confusion() {
    use std::io::Write;
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    let mut keys = vec![jwk(&issuer.key, "one")];
    let mut paths = vec![];
    for algorithm in ["RS256", "ES256"] {
        let path = w.dir.path().join(format!("{algorithm}.pem"));
        let mut generator = Command::new("openssl");
        generator
            .args([
                "genpkey",
                "-algorithm",
                if algorithm == "RS256" { "RSA" } else { "EC" },
                "-pkeyopt",
                if algorithm == "RS256" {
                    "rsa_keygen_bits:2048"
                } else {
                    "ec_paramgen_curve:P-256"
                },
                "-out",
            ])
            .arg(&path)
            .stderr(Stdio::null());
        assert!(generator.status().unwrap().success());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let public = if algorithm == "RS256" {
            let output = Command::new("openssl")
                .args(["rsa", "-noout", "-modulus", "-in"])
                .arg(&path)
                .output()
                .unwrap();
            assert!(output.status.success());
            let text = String::from_utf8(output.stdout).unwrap();
            json!({"kty":"RSA","n":B64.encode(hex::decode(text.trim().strip_prefix("Modulus=").unwrap()).unwrap()),"e":"AQAB","alg":algorithm,"kid":algorithm})
        } else {
            let output = Command::new("openssl")
                .args(["pkey", "-pubout", "-outform", "DER", "-in"])
                .arg(&path)
                .output()
                .unwrap();
            assert!(output.status.success());
            let point = &output.stdout[output.stdout.len() - 65..];
            assert_eq!(point[0], 4);
            json!({"kty":"EC","crv":"P-256","x":B64.encode(&point[1..33]),"y":B64.encode(&point[33..]),"alg":algorithm,"kid":algorithm})
        };
        keys.push(public);
        paths.push((algorithm, path));
    }
    *issuer.document.lock().unwrap() = json!({"keys":keys});
    enable(&w, &issuer, vec![]).await;
    for (algorithm, path) in paths {
        let header = json!({"typ":"at+jwt","alg":algorithm,"kid":algorithm});
        let input = format!(
            "{}.{}",
            B64.encode(header.to_string()),
            B64.encode(issuer.claims(&w, "read").to_string())
        );
        let mut signer = Command::new("openssl")
            .args(["dgst", "-sha256", "-sign"])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        signer
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let signature_output = signer.wait_with_output().unwrap();
        assert!(signature_output.status.success());
        let signature = if algorithm == "ES256" {
            let der = signature_output.stdout;
            assert_eq!(der[0], 0x30);
            assert_eq!(der[2], 2);
            let n = der[3] as usize;
            let r = &der[4..4 + n];
            assert_eq!(der[4 + n], 2);
            let m = der[5 + n] as usize;
            let s = &der[6 + n..6 + n + m];
            let mut raw = vec![0u8; 64];
            let r = if r.len() == 33 {
                assert_eq!(r[0], 0);
                &r[1..]
            } else {
                r
            };
            let s = if s.len() == 33 {
                assert_eq!(s[0], 0);
                &s[1..]
            } else {
                s
            };
            raw[32 - r.len()..32].copy_from_slice(r);
            raw[64 - s.len()..].copy_from_slice(s);
            raw
        } else {
            signature_output.stdout
        };
        let token = format!("{input}.{}", B64.encode(signature));
        let response = tool(&w, &token, "2026-07-28", "list_devices", json!({})).await;
        assert!(response["result"]["structuredContent"]["items"].is_array());
        let confused = signed(
            &issuer.key,
            json!({"typ":"at+jwt","alg":"EdDSA","kid":algorithm}),
            issuer.claims(&w, "read"),
        );
        assert_eq!(
            w.client
                .post(format!("{}/mcp", w.url))
                .bearer_auth(confused)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
    }
    assert_eq!(issuer.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mcp_http_tools_share_discovery_dangerous_actions_and_queued_cancellation() {
    let w = World::start_options(false, 400).await;
    let issuer = Issuer::start().await;
    enable(&w, &issuer, vec![]).await;
    let token = issuer.token(&w, "read control diagnostics network.manage");
    let (resource, component) = w.component().await;
    for (name, args) in [
        ("list_networks", json!({})),
        ("network_settings", json!({"network_id":NETWORK})),
        ("describe_device", json!({"resource_id":resource})),
        ("read_state", json!({"resource_id":resource})),
        ("diagnostics", json!({})),
        (
            "available_actions",
            json!({"target_kind":"component","target_id":component}),
        ),
    ] {
        let result = tool(&w, &token, "2026-07-28", name, args).await;
        assert_ne!(result["result"]["isError"], true, "{name}: {result}");
        assert!(
            result["result"]["structuredContent"].is_object(),
            "{name}: {result}"
        );
    }
    // Health and the runtime summary need `read`, as over HTTP; logs need `diagnostics`.
    let reader = issuer.token(&w, "read");
    for name in ["runtime_summary", "diagnostics"] {
        let result = tool(&w, &reader, "2026-07-28", name, json!({})).await;
        assert_ne!(result["result"]["isError"], true, "{name}: {result}");
    }
    let runtime = tool(&w, &reader, "2026-07-28", "runtime_summary", json!({})).await;
    let logs = &runtime["result"]["structuredContent"]["logs"];
    assert_eq!(logs["line_limit"], 1024, "{runtime}");
    assert_eq!(logs["byte_limit"], 262144, "{runtime}");
    // The device description carries the shared on-demand signal record.
    let described = tool(
        &w,
        &token,
        "2026-07-28",
        "describe_device",
        json!({"resource_id":resource}),
    )
    .await;
    let signal = &described["result"]["structuredContent"]["signal"];
    assert_eq!(signal["path"], "last_hop", "{described}");
    assert_eq!(signal["resource_id"], resource.as_str(), "{described}");
    // Diagnostics carry each network's on-demand checkup under the same grants.
    let diagnostics = tool(&w, &token, "2026-07-28", "diagnostics", json!({})).await;
    let checkup = &diagnostics["result"]["structuredContent"]["networks"][0]["checkup"];
    assert_eq!(checkup["network_id"], NETWORK, "{diagnostics}");
    assert!(checkup["findings"].is_array(), "{diagnostics}");
    // And its traffic statistics, here switched off: no table, nothing counted.
    let traffic = &diagnostics["result"]["structuredContent"]["networks"][0]["traffic"];
    assert_eq!(traffic["network_id"], NETWORK, "{diagnostics}");
    assert_eq!(traffic["enabled"], false, "{diagnostics}");
    assert_eq!(traffic["memory_bytes"], 0, "{diagnostics}");
    let first = tool(
        &w,
        &token,
        "2026-07-28",
        "execute",
        json!({"request":request("component",&component,"switch.set",json!({"on":false}))}),
    )
    .await;
    let queued = tool(
        &w,
        &token,
        "2026-07-28",
        "execute",
        json!({"request":request("component",&component,"switch.set",json!({"on":true}))}),
    )
    .await;
    let id = queued["result"]["structuredContent"]["operation_id"]
        .as_str()
        .unwrap();
    let denied=tool(&w,&issuer.token(&w,"read network.manage"),"2026-07-28","cancel_operation",
        json!({"operation_id":id,"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})).await;
    assert_eq!(
        denied["result"]["isError"], true,
        "token without control cancelled a queued operation: {denied}"
    );
    let cancelled=tool(&w,&token,"2026-07-28","cancel_operation",json!({"operation_id":id,"request_id":Uuid::new_v4(),"admit_before":(Utc::now()+Duration::seconds(30)).to_rfc3339()})).await;
    assert_ne!(cancelled["result"]["isError"], true, "{cancelled}");
    assert_eq!(w.complete(id).await["status"], "cancelled");
    assert_eq!(
        w.complete(
            first["result"]["structuredContent"]["operation_id"]
                .as_str()
                .unwrap()
        )
        .await["status"],
        "succeeded"
    );
    // Discovery marks dangerous actions; the gateway runs them on the scope alone.
    let actions = tool(
        &w,
        &token,
        "2026-07-28",
        "available_actions",
        json!({"target_kind":"resource","target_id":resource}),
    )
    .await;
    let items = actions["result"]["structuredContent"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("{actions}"));
    let flag = |action: &str| {
        items
            .iter()
            .find(|item| item["action"] == action)
            .unwrap_or_else(|| panic!("{action}: {actions}"))["dangerous"]
            .clone()
    };
    assert_eq!(flag("device.forget"), true);
    assert_eq!(flag("device.rename"), false);
    let prepare = |body: Value| {
        w.client
            .post(format!("{}/mcp", w.url))
            .bearer_auth(&token)
            .header("accept", "application/json, text/event-stream")
            .header("Mcp-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", "tools/call")
            .header("Mcp-Name", "prepare_management")
            .json(&body)
            .send()
    };
    let mut call = message(
        "2026-07-28",
        "tools/call",
        json!({"name":"prepare_management","arguments":{"request":request("component",&component,"switch.set",json!({"on":true}))}}),
    );
    // A tool that does not exist is an error in the answer to a well-formed request; a request
    // without its required metadata is itself malformed (MCP 2026-07-28, "Per-request protocol
    // fields").
    let removed = prepare(call.clone()).await.unwrap();
    assert_eq!(removed.status(), 200);
    let removed: Value = removed.json().await.unwrap();
    assert_eq!(removed["error"]["code"], -32602, "{removed}");
    assert!(removed.get("result").is_none(), "{removed}");
    call["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientCapabilities")
        .unwrap();
    let malformed = prepare(call).await.unwrap();
    assert_eq!(malformed.status(), 400);
    let malformed: Value = malformed.json().await.unwrap();
    assert_eq!(malformed["error"]["code"], -32602, "{malformed}");
    let mut forget = request(
        "resource",
        &resource,
        "device.forget",
        json!({"detach":true}),
    );
    forget["expected_revision"] =
        w.get(&format!("/api/v1/resources/{resource}")).await["revision"].clone();
    let refused = tool(
        &w,
        &issuer.token(&w, "read control"),
        "2026-07-28",
        "execute",
        json!({"request":forget}),
    )
    .await;
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    let manager = issuer.token(&w, "read network.manage");
    let result = tool(
        &w,
        &manager,
        "2026-07-28",
        "execute",
        json!({"request":forget}),
    )
    .await;
    let completed = w
        .complete(
            result["result"]["structuredContent"]["operation_id"]
                .as_str()
                .unwrap_or_else(|| panic!("{result}")),
        )
        .await;
    assert_eq!(completed["status"], "succeeded", "{completed}");
    assert_eq!(
        completed["result"]["local_record_removed"], true,
        "{completed}"
    );
}

#[tokio::test]
async fn mcp_http_jwks_bounds_and_provider_failure_preserve_core_control() {
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    let good = jwk(&issuer.key, "one");
    let mut private = good.clone();
    private["d"] = json!("invalid-private-parameter");
    let mut encryption = good.clone();
    encryption["key_ops"] = json!(["encrypt"]);
    let invalid = [
        json!({"keys":(0..17).map(|i|{let mut v=good.clone();v["kid"]=json!(i.to_string());v}).collect::<Vec<_>>()}),
        json!({"keys":[good],"padding":"x".repeat(65536)}),
        json!({"keys":[private]}),
        json!({"keys":[encryption]}),
        json!({"keys":[{"kid":"one","kty":"RSA","alg":"RS256","n":B64.encode([0;256]),"e":"AQAB"}]}),
        json!({"keys":{}}),
    ];
    for document in invalid {
        *issuer.document.lock().unwrap() = document;
        enable(&w, &issuer, vec![]).await;
        let response = w
            .client
            .post(format!("{}/mcp", w.url))
            .bearer_auth(issuer.token(&w, "read"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 503);
        assert!(w.get("/api/v1/health").await["networks"].is_array());
    }
    *issuer.document.lock().unwrap() = json!({"keys":[jwk(&issuer.key,"one")]});
    enable(&w, &issuer, vec![]).await;
    let response = tool(
        &w,
        &issuer.token(&w, "read"),
        "2026-07-28",
        "list_devices",
        json!({}),
    )
    .await;
    assert!(response["result"]["structuredContent"]["items"].is_array());
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn coordinator_settings_mcp_uses_shared_actions_without_resetting_connector() {
    use super::configuration_apply_tests::*;
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    enable(&w, &issuer, vec![]).await;
    let (current, mut config) = candidate(&w).await;
    config.mcp.principals[0]
        .scopes
        .push("configuration.manage".into());
    let receipt = accepted(&w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(&w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    let token = issuer.token(
        &w,
        "read control diagnostics network.manage configuration.manage",
    );
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    for version in ["2025-11-25", "2026-07-28"] {
        let (current, mut config) = candidate(&w).await;
        config.networks[0].name = format!("MCP settings {version}");
        let body =
            super::network_configuration_tests::edit(&config.networks[0], &current["revision"]);
        let result = tool(&w, &token, version, "execute", json!({"request":body})).await;
        let receipt = &result["result"]["structuredContent"];
        assert_eq!(
            outcome(
                &w,
                receipt["operation_id"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{result}"))
            )
            .await["status"],
            "succeeded"
        );
        let retry = tool(&w, &token, version, "execute", json!({"request":body})).await;
        assert_eq!(
            retry["result"]["structuredContent"]["operation_id"],
            receipt["operation_id"]
        );
        let listing = tool(&w, &token, version, "list_devices", json!({"limit":1})).await;
        assert_eq!(
            listing["result"]["structuredContent"]["items"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    assert_eq!(
        issuer.hits.load(Ordering::SeqCst),
        1,
        "coordinator edits replaced the MCP key cache"
    );
}

#[tokio::test]
async fn mcp_http_backup_export_persists_canonical_oauth_principal() {
    use super::backup_export_tests::{control, done, stop};
    use super::configuration_apply_tests::{accepted, application, candidate, outcome};
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    enable(&w, &issuer, vec![]).await;
    let (current, mut config) = candidate(&w).await;
    config.mcp.principals[0].scopes.push("backup.manage".into());
    let applied = accepted(&w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(&w, applied["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    stop(&w).await;
    let key = zeesm::backup_archive::generate_identity();
    let token = issuer.token(&w, "read backup.manage");
    let body = control(
        &w,
        "network.backup.export",
        json!({"recipients":[key.to_public().to_string()]}),
    )
    .await;
    let r = tool(&w, &token, "2026-07-28", "execute", json!({"request":body})).await;
    let id = r["result"]["structuredContent"]["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"));
    let op = done(&w, id).await;
    assert_eq!(op["status"], "succeeded", "{op}");
    let conn = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
    let principal: String = conn
        .query_row("SELECT principal FROM artifacts WHERE id=?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(principal.starts_with("mcp:"));
}

#[tokio::test]
async fn mcp_http_coordinator_snapshot_retains_oauth_authority_and_ready_state() {
    use super::backup_export_tests::{control, done};
    use super::configuration_apply_tests::{accepted, application, candidate, outcome};
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    enable(&w, &issuer, vec![]).await;
    let (current, mut config) = candidate(&w).await;
    config.mcp.principals[0].scopes.push("backup.manage".into());
    let applied = accepted(&w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(&w, applied["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
    let token = issuer.token(&w, "read backup.manage");
    for version in ["2025-11-25", "2026-07-28"] {
        let body = control(&w, "network.backup", json!({})).await;
        let r = tool(&w, &token, version, "execute", json!({"request":body})).await;
        let id = r["result"]["structuredContent"]["operation_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{r}"));
        let op = done(&w, id).await;
        assert_eq!(op["status"], "succeeded", "{op}");
        let db = rusqlite::Connection::open(w.dir.path().join("data/zeesm.sqlite")).unwrap();
        let principal: String = db
            .query_row("SELECT principal FROM operations WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(principal.starts_with("mcp:"));
    }
    assert_eq!(
        w.get(&format!("/api/v1/networks/{NETWORK}")).await["state"],
        "ready"
    );
}
