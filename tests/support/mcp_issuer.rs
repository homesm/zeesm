//! Deployment validation with an external OAuth 2.0 / OpenID Connect issuer: the pinned,
//! unmodified oidc-provider (tests/fixtures/oidc-issuer) serving HTTPS under a private
//! certificate authority, as a local authorization server would. A client follows the
//! gateway's protected-resource metadata to the issuer's discovery document and token
//! endpoint; the gateway checks the issuer's tokens, keys, audience, issuer, expiry, clock skew
//! and enrolled subjects.
use super::*;

const MODULES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/oidc-issuer/node_modules/oidc-provider/package.json"
);
const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/oidc-issuer/issuer.mjs"
);
const OTHER_RESOURCE: &str = "https://other.invalid/mcp";

struct External {
    child: tokio::process::Child,
    settings: Value,
    path: std::path::PathBuf,
    url: String,
}
impl External {
    async fn start(dir: &std::path::Path, name: &str, mut settings: Value) -> Self {
        let port = port();
        let url = format!("https://127.0.0.1:{port}");
        settings["issuer"] = json!(url);
        settings["port"] = json!(port);
        let path = dir.join(format!("{name}.json"));
        let child = Self::spawn(&path, &settings).await;
        Self {
            child,
            settings,
            path,
            url,
        }
    }
    async fn spawn(path: &std::path::Path, settings: &Value) -> tokio::process::Child {
        use tokio::io::AsyncBufReadExt;
        std::fs::write(path, settings.to_string()).unwrap();
        let mut child = tokio::process::Command::new("node")
            .arg(SCRIPT)
            .arg(path)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .expect("Node 22 or later on PATH");
        let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let ready = tokio::time::timeout(Wait::from_secs(20), async {
            while let Some(line) = lines.next_line().await.unwrap() {
                if line == "ready" {
                    return true;
                }
            }
            false
        })
        .await
        .expect("the issuer did not start within 20 s");
        assert!(ready, "the issuer exited before it was ready");
        child
    }
    /// Restart the issuer process with changed settings; its keys and port stay.
    async fn restart(&mut self, changes: Value) {
        self.child.kill().await.unwrap();
        let mut settings = self.settings.clone();
        for (key, value) in changes.as_object().unwrap() {
            settings[key] = value.clone();
        }
        self.child = Self::spawn(&self.path, &settings).await;
    }
}
/// What a client does: ask the issuer for an access token for `resource`.
async fn access(client: &Client, endpoint: &str, id: &str, scope: &str, resource: &str) -> String {
    let response = client
        .post(endpoint)
        .basic_auth(id, Some(format!("{id}-secret")))
        .form(&[
            ("grant_type", "client_credentials"),
            ("scope", scope),
            ("resource", resource),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["token_type"], "Bearer", "{body}");
    body["access_token"].as_str().unwrap().to_owned()
}
pub(super) fn header(token: &str) -> Value {
    serde_json::from_slice(&B64.decode(token.split('.').next().unwrap()).unwrap()).unwrap()
}
pub(super) fn claims_of(token: &str) -> Value {
    serde_json::from_slice(&B64.decode(token.split('.').nth(1).unwrap()).unwrap()).unwrap()
}
/// Each check comes from its own loopback address: the refusals this test provokes on purpose
/// would otherwise meet the per-source authentication-failure limit.
static SOURCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(10);
/// The status of a tools/list request, polling every two seconds until it is `expected` or
/// `within` seconds elapse.
pub(super) async fn becomes(w: &World, token: &str, expected: u16, within: u64) -> u16 {
    let deadline = tokio::time::Instant::now() + Wait::from_secs(within);
    loop {
        let source = SOURCE.fetch_add(1, Ordering::SeqCst);
        assert!(source < 250, "out of loopback source addresses");
        let client = Client::builder()
            .local_address(std::net::IpAddr::from([127, 0, 0, source]))
            .build()
            .unwrap();
        let status = client
            .post(format!("{}/mcp", w.url))
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2026-07-28")
            .header("Mcp-Method", "tools/list")
            .json(&message("2026-07-28", "tools/list", json!({})))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16();
        if status == expected || tokio::time::Instant::now() >= deadline {
            return status;
        }
        tokio::time::sleep(Wait::from_secs(2)).await;
    }
}
pub(super) async fn enrol(
    w: &World,
    discovery: &Value,
    ca: &std::path::Path,
    subjects: &[(&str, &[&str])],
) {
    use super::super::configuration_apply_tests::*;
    let (current, mut config) = candidate(w).await;
    config.mcp = zeesm::config::Mcp {
        enabled: true,
        resource: format!("{}/mcp", w.url),
        issuer: discovery["issuer"].as_str().unwrap().into(),
        jwks_url: discovery["jwks_uri"].as_str().unwrap().into(),
        jwks_ca_file: Some(ca.to_path_buf()),
        principals: subjects
            .iter()
            .map(|(subject, scopes)| zeesm::config::McpPrincipal {
                subject: (*subject).into(),
                scopes: scopes.iter().map(|s| (*s).into()).collect(),
                networks: vec![],
                resources: vec![],
            })
            .collect(),
        excluded_networks: vec![],
    };
    let receipt = accepted(w, &application(&config, &current["revision"])).await;
    assert_eq!(
        outcome(w, receipt["operation_id"].as_str().unwrap()).await["status"],
        "succeeded"
    );
}

#[tokio::test]
#[ignore = "requires Node 22+ and the pinned oidc-provider installed with npm ci in tests/fixtures/oidc-issuer"]
async fn mcp_http_external_oidc_issuer_discovery_keys_claims_skew_and_enrolment() {
    let installed: Value = serde_json::from_slice(
        &std::fs::read(MODULES).expect("run npm ci --ignore-scripts in tests/fixtures/oidc-issuer"),
    )
    .unwrap();
    assert_eq!(installed["version"], "9.12.2");
    let w = World::start(false).await;
    super::provider::authority(w.dir.path());
    let ca = w.dir.path().join("ca.pem");
    let resource = format!("{}/mcp", w.url);
    let settings = json!({
        "certificate": w.dir.path().join("loopback.pem"),
        "key": w.dir.path().join("loopback.key"),
        "key_file": w.dir.path().join("issuer-keys.json"),
        "resources": [resource, OTHER_RESOURCE],
        "jwks_max_age": 5,
        "clients": [
            {"client_id":"assistant","client_secret":"assistant-secret","scope":"read control","ttl":300},
            {"client_id":"newcomer","client_secret":"newcomer-secret","scope":"read","ttl":300},
            {"client_id":"brief","client_secret":"brief-secret","scope":"read","ttl":3},
        ],
    });
    let mut issuer = External::start(w.dir.path(), "issuer", settings.clone()).await;
    let pem = std::fs::read(&ca).unwrap();
    let http = Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap())
        .build()
        .unwrap();

    // Discovery: the administrator copies the issuer and key-set address into the gateway.
    let discovery: Value = http
        .get(format!("{}/.well-known/openid-configuration", issuer.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(discovery["issuer"], issuer.url);
    assert!(
        discovery["grant_types_supported"]
            .as_array()
            .unwrap()
            .contains(&json!("client_credentials")),
        "{discovery}"
    );
    enrol(
        &w,
        &discovery,
        &ca,
        &[("assistant", &["read", "control"]), ("brief", &["read"])],
    )
    .await;
    // A client starts from the gateway: protected-resource metadata names the issuer.
    let metadata: Value = w
        .client
        .get(format!(
            "{}/.well-known/oauth-protected-resource/mcp",
            w.url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(metadata["resource"], resource);
    assert_eq!(metadata["authorization_servers"], json!([issuer.url]));
    let endpoint = discovery["token_endpoint"].as_str().unwrap().to_owned();
    let token = access(&http, &endpoint, "assistant", "read control", &resource).await;
    let first = header(&token);
    assert_eq!(first["typ"], "at+jwt", "{first}");
    assert_eq!(first["alg"], "EdDSA", "{first}");
    assert_eq!(claims_of(&token)["aud"], resource);
    assert_eq!(claims_of(&token)["sub"], "assistant");
    let listing = rpc(&w, &token, "2026-07-28", "tools/list", json!({})).await;
    assert!(listing["result"]["tools"].is_array(), "{listing}");
    let (_, component) = w.component().await;
    let receipt = tool(
        &w,
        &token,
        "2026-07-28",
        "execute",
        json!({"request":request("component",&component,"switch.set",json!({"on":true}))}),
    )
    .await;
    let id = receipt["result"]["structuredContent"]["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{receipt}"));
    assert_eq!(w.complete(id).await["status"], "succeeded");
    // Token scopes narrow the subject's grant.
    let reader = access(&http, &endpoint, "assistant", "read", &resource).await;
    let refused = tool(
        &w,
        &reader,
        "2026-07-28",
        "execute",
        json!({"request":request("component",&component,"switch.set",json!({"on":false}))}),
    )
    .await;
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["code"],
        "permission_denied"
    );

    // Audience: a token the issuer minted for another resource.
    let elsewhere = access(&http, &endpoint, "assistant", "read", OTHER_RESOURCE).await;
    assert_eq!(becomes(&w, &elsewhere, 401, 0).await, 401);
    // Subject: an issuer client that is not enrolled, then enrolled without a restart.
    let newcomer = access(&http, &endpoint, "newcomer", "read", &resource).await;
    assert_eq!(becomes(&w, &newcomer, 401, 0).await, 401);
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    enrol(
        &w,
        &discovery,
        &ca,
        &[
            ("assistant", &["read", "control"]),
            ("brief", &["read"]),
            ("newcomer", &["read"]),
        ],
    )
    .await;
    assert_eq!(becomes(&w, &newcomer, 200, 0).await, 200);
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    // Issuer: the same keys behind another issuer address.
    let mut impostor_settings = settings.clone();
    impostor_settings["key_file"] = issuer.settings["key_file"].clone();
    let impostor = External::start(w.dir.path(), "impostor", impostor_settings).await;
    let impostor_token = access(
        &http,
        &format!("{}/token", impostor.url),
        "assistant",
        "read",
        &resource,
    )
    .await;
    assert_eq!(header(&impostor_token)["kid"], first["kid"]);
    assert_eq!(becomes(&w, &impostor_token, 401, 0).await, 401);
    drop(impostor);
    // Expiry: exact, without grace.
    let brief = access(&http, &endpoint, "brief", "read", &resource).await;
    let expires = claims_of(&brief)["exp"].as_i64().unwrap();
    assert_eq!(becomes(&w, &brief, 200, 0).await, 200);
    while Utc::now().timestamp() <= expires {
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    assert_eq!(becomes(&w, &brief, 401, 0).await, 401);
    // The issuer itself does not revoke self-contained JWT access tokens: the token stays
    // usable at the gateway until it expires, as documented.
    let revoked = access(&http, &endpoint, "assistant", "read", &resource).await;
    let revocation = http
        .post(format!("{}/token/revocation", issuer.url))
        .basic_auth("assistant", Some("assistant-secret"))
        .form(&[("token", revoked.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(revocation.status(), 400);
    assert_eq!(
        revocation.json::<Value>().await.unwrap()["error"],
        "unsupported_token_type"
    );
    assert_eq!(becomes(&w, &revoked, 200, 0).await, 200);
    // Withdrawing the subject locally ends its authority at once.
    enrol(
        &w,
        &discovery,
        &ca,
        &[("brief", &["read"]), ("newcomer", &["read"])],
    )
    .await;
    assert_eq!(becomes(&w, &revoked, 401, 0).await, 401);
    enrol(
        &w,
        &discovery,
        &ca,
        &[("assistant", &["read", "control"]), ("brief", &["read"])],
    )
    .await;

    // Clock skew: an issuer clock 20 s ahead is tolerated, 60 s ahead is not, and one far
    // behind issues tokens that have already expired.
    for (offset, expected) in [(20, 200), (60, 401), (-400, 401)] {
        issuer.restart(json!({"clock_offset_seconds":offset})).await;
        let skewed = access(&http, &endpoint, "assistant", "read", &resource).await;
        assert_eq!(
            becomes(&w, &skewed, expected, 0).await,
            expected,
            "offset {offset}"
        );
    }
    // Rotation: a new signing key in front of the old one is fetched within the key set's
    // five-second freshness; a retired key stops verifying once that freshness lapses.
    issuer.restart(json!({"rotate":true})).await;
    let rotated = access(&http, &endpoint, "assistant", "read", &resource).await;
    assert_ne!(header(&rotated)["kid"], first["kid"]);
    assert_eq!(becomes(&w, &rotated, 200, 8).await, 200);
    assert_eq!(becomes(&w, &token, 200, 0).await, 200);
    issuer.restart(json!({"rotate":false,"retire":true})).await;
    assert_eq!(becomes(&w, &token, 401, 12).await, 401);
    assert_eq!(becomes(&w, &rotated, 200, 0).await, 200);
    // Throughout, API control did not depend on the issuer.
    drop(issuer);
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
